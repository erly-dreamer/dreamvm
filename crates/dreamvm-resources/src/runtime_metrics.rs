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
    reentrant_same_seat: Option<u64>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl UserCpuScope {
    /// Open a scope using the runtime's safe user-mode thread sampler.
    ///
    /// # Panics
    ///
    /// Panics if nested scopes use different sampling coordinates or the
    /// thread exhausts its scope identities. Scopes must close in stack order.
    pub fn enter(metrics: &Arc<RuntimeMetrics>, sample: fn() -> Option<u64>) -> Self {
        let id = NEXT_USER_CPU_SCOPE.with(|next| {
            let id = next
                .get()
                .checked_add(1)
                .expect("CPU scope identity exhausted");
            next.set(id);
            id
        });
        let reentrant_outer_id = CURRENT_USER_CPU.with(|current| {
            let mut slot = current.borrow_mut();
            let outer = slot.as_mut()?;
            assert!(
                std::ptr::fn_addr_eq(outer.sample, sample),
                "nested CPU scopes keep one current-thread sampling coordinate"
            );
            if Arc::ptr_eq(&outer.metrics, metrics) {
                let outer_id = outer.id;
                outer.id = id;
                Some(outer_id)
            } else {
                None
            }
        });
        if let Some(outer_id) = reentrant_outer_id {
            return Self {
                id,
                sample,
                previous: None,
                reentrant_same_seat: Some(outer_id),
                _thread: std::marker::PhantomData,
            };
        }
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
                metrics: Arc::clone(metrics),
                sample,
                start_us: sampled,
            });
            previous
        });
        Self {
            id,
            sample,
            previous,
            reentrant_same_seat: None,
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
        if let Some(outer_id) = self.reentrant_same_seat {
            CURRENT_USER_CPU.with(|current| {
                let mut slot = current.borrow_mut();
                let seat = slot.as_mut().expect("a CPU scope retains its current seat");
                assert_eq!(seat.id, self.id, "CPU scopes close in calling-stack order");
                seat.id = outer_id;
            });
            return;
        }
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

/// Default logical dirty-IO seats, matching the pinned OTP default (`ERTS_DIRTY_IO_SCHEDULERS`).
///
/// Can be overridden at VM boot via the `+SDio` flag.
pub const DIRTY_IO_SCHEDULERS: usize = 10;

/// Queued and executing native work for one declared dirty kind.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DirtyWorkCounts {
    pub queued: u64,
    pub executing: u64,
}

#[derive(Debug, Default)]
struct DirtyWorkOwner {
    counts: [DirtyWorkCounts; 2],
    seats: [Vec<DirtySeat>; 2],
    cpu_online: usize,
    initialized: bool,
    wall_enabled: bool,
    wall_epoch: Option<Instant>,
}

#[derive(Debug, Default)]
struct DirtySeat {
    occupied: bool,
    running: Option<Instant>,
    active_ns: u64,
}

impl DirtySeat {
    fn settle(&mut self, now: Instant, enabled: bool) {
        if let Some(start) = self.running {
            if enabled {
                self.active_ns = self.active_ns.saturating_add(
                    u64::try_from(now.saturating_duration_since(start).as_nanos())
                        .unwrap_or(u64::MAX),
                );
            }
            self.running = Some(now);
        }
    }
}

/// One exact dirty-call admission, retired on refusal, completion, or unwind.
#[doc(hidden)]
pub struct DirtyWorkScope {
    metrics: Arc<RuntimeMetrics>,
    index: usize,
    executing: bool,
    seat: Option<usize>,
    admission: Option<crate::blocking_pool::BlockingAdmission>,
}

impl DirtyWorkScope {
    /// Enter actual worker execution only while the reserved seat is online.
    ///
    /// An offline reservation is released and returns `false`, retaining the
    /// queued call and its bounded credit for asynchronous reacquisition.
    ///
    /// # Panics
    ///
    /// Panics if invoked twice or the executing count overflows.
    pub fn try_start(&mut self) -> bool {
        assert!(!self.executing, "one admitted dirty call starts once");
        let mut counts = self
            .metrics
            .dirty_work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let seat = self
            .seat
            .expect("a dirty callback owns an execution seat before submission");
        if self.index == 0 && seat >= counts.cpu_online {
            assert!(
                counts.seats[self.index][seat].occupied
                    && counts.seats[self.index][seat].running.is_none(),
                "only an unstarted reservation can defer"
            );
            counts.seats[self.index][seat].occupied = false;
            self.seat = None;
            drop(counts);
            self.metrics.dirty_notify.notify_waiters();
            return false;
        }
        let now = Instant::now();
        assert!(
            counts.seats[self.index][seat].occupied
                && counts.seats[self.index][seat].running.is_none(),
            "one reserved dirty seat starts one callback"
        );
        counts.seats[self.index][seat].running = Some(now);
        let count = &mut counts.counts[self.index];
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
        true
    }
    /// Bind the existing bounded submission credit before waiting for a seat.
    ///
    /// # Panics
    ///
    /// Panics if this admission already carries a submission credit.
    pub fn with_admission(mut self, admission: crate::blocking_pool::BlockingAdmission) -> Self {
        assert!(
            self.admission.is_none(),
            "one dirty call has one bounded submission credit"
        );
        self.admission = Some(admission);
        self
    }

    /// Transfer the exact pre-wait submission credit to the blocking backend.
    ///
    /// # Panics
    ///
    /// Panics if this call did not reserve its backend credit.
    pub fn take_admission(&mut self) -> crate::blocking_pool::BlockingAdmission {
        self.admission
            .take()
            .expect("an admitted dirty call retains its backend credit")
    }

    /// Claim one idle online seat without parking a physical worker.
    ///
    /// # Panics
    ///
    /// Panics if the VM has not prepared its fixed execution seats.
    pub fn try_acquire_seat(&mut self) -> bool {
        if self.seat.is_some() {
            return true;
        }
        let mut owner = self
            .metrics
            .dirty_work
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(
            owner.initialized,
            "dirty seats are admitted before callback publication"
        );
        let limit = if self.index == 0 {
            owner.cpu_online
        } else {
            owner.seats[1].len()
        };
        if let Some(index) = owner.seats[self.index]
            .iter()
            .take(limit)
            .position(|seat| !seat.occupied)
        {
            owner.seats[self.index][index].occupied = true;
            self.seat = Some(index);
            true
        } else {
            false
        }
    }

    /// Await a logical seat while retaining bounded credit and no resident words.
    ///
    /// # Panics
    ///
    /// Panics if the VM has not prepared its fixed execution seats.
    pub async fn acquire_seat(&mut self) {
        loop {
            let notified = Arc::clone(&self.metrics.dirty_notify).notified_owned();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.try_acquire_seat() {
                return;
            }
            notified.await;
        }
    }
}

impl Drop for DirtyWorkScope {
    fn drop(&mut self) {
        let mut counts = self
            .metrics
            .dirty_work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = &mut counts.counts[self.index];
        let occupied = if self.executing {
            &mut count.executing
        } else {
            &mut count.queued
        };
        *occupied = occupied
            .checked_sub(1)
            .expect("one exact dirty admission retires once");
        if let Some(index) = self.seat {
            let enabled = counts.wall_enabled;
            let seat = &mut counts.seats[self.index][index];
            seat.settle(Instant::now(), enabled);
            seat.running = None;
            seat.occupied = false;
            drop(counts);
            // Only releasing a seat can make a seat waiter runnable here.
            self.metrics.dirty_notify.notify_waiters();
        }
    }
}

const METRIC_STRIPES: usize = 64;

#[repr(align(128))]
#[derive(Debug, Default)]
struct MetricStripe {
    reductions: AtomicU64,
    context_switches: AtomicU64,
}

static NEXT_METRIC_STRIPE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

thread_local! {
    static THREAD_METRIC_STRIPE: std::cell::Cell<usize> =
        const { std::cell::Cell::new(usize::MAX) };
}

#[cold]
#[inline(never)]
fn assign_thread_metric_stripe() -> usize {
    let idx = NEXT_METRIC_STRIPE.fetch_add(1, Ordering::Relaxed) & (METRIC_STRIPES - 1);
    THREAD_METRIC_STRIPE.set(idx);
    idx
}

#[inline]
fn metric_stripe_index() -> usize {
    let idx = THREAD_METRIC_STRIPE.get();
    if idx < METRIC_STRIPES {
        idx
    } else {
        assign_thread_metric_stripe()
    }
}

/// VM-lifetime runtime statistics.
#[derive(Debug)]
pub struct RuntimeMetrics {
    started_at: Instant,
    stripes: Box<[MetricStripe; METRIC_STRIPES]>,
    user_cpu_us: AtomicU64,
    user_cpu_available: AtomicBool,
    last: Mutex<LastCalls>,
    dirty_work: Mutex<DirtyWorkOwner>,
    dirty_notify: Arc<tokio::sync::Notify>,
}

impl RuntimeMetrics {
    /// Start a fresh VM metrics epoch with zero counters and baselines.
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            stripes: Box::new(std::array::from_fn(|_| MetricStripe::default())),
            user_cpu_us: AtomicU64::new(0),
            user_cpu_available: AtomicBool::new(true),
            last: Mutex::new(LastCalls::default()),
            dirty_work: Mutex::new(DirtyWorkOwner::default()),
            dirty_notify: Arc::new(tokio::sync::Notify::new()),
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
        counts.counts[index].queued = counts.counts[index]
            .queued
            .checked_add(1)
            .expect("dirty queue count overflow");
        DirtyWorkScope {
            metrics: Arc::clone(self),
            index,
            executing: false,
            seat: None,
            admission: None,
        }
    }

    /// Read CPU and IO queue and execution counts from their sole VM owner.
    pub fn dirty_work_snapshot(&self) -> [DirtyWorkCounts; 2] {
        self.dirty_work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .counts
    }

    /// Prepare fixed per-kind logical execution seats before native admission.
    ///
    /// # Errors
    ///
    /// Returns allocation failure without publishing a partial seat set.
    ///
    /// # Panics
    ///
    /// Panics if a configured VM changes its fixed dirty seat composition.
    pub fn prepare_dirty_seats(
        &self,
        cpu: usize,
        cpu_online: usize,
        io: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        let mut owner = self.dirty_work.lock().unwrap_or_else(|e| e.into_inner());
        if owner.initialized {
            assert_eq!(
                (owner.seats[0].len(), owner.seats[1].len()),
                (cpu, io),
                "fixed VM dirty execution identities cannot change after admission"
            );
            return Ok(());
        }
        let mut cpu_seats = Vec::new();
        let mut io_seats = Vec::new();
        cpu_seats.try_reserve_exact(cpu)?;
        io_seats.try_reserve_exact(io)?;
        cpu_seats.resize_with(cpu, DirtySeat::default);
        io_seats.resize_with(io, DirtySeat::default);
        owner.seats = [cpu_seats, io_seats];
        owner.cpu_online = cpu_online;
        owner.initialized = true;
        Ok(())
    }

    /// Gate future CPU admissions without interrupting already executing calls.
    ///
    /// # Panics
    ///
    /// Panics if the online count exceeds initialized CPU seats.
    pub fn set_dirty_cpu_online(&self, online: usize) {
        let mut owner = self.dirty_work.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            !owner.initialized || online <= owner.seats[0].len(),
            "valid dirty online count"
        );
        owner.cpu_online = online;
        drop(owner);
        self.dirty_notify.notify_waiters();
    }

    /// Settle normal and dirty owners under one locked transition instant.
    ///
    /// The caller holds its normal-home owner before entering this boundary.
    /// The callback must not reenter the dirty owner.
    pub fn set_dirty_wall_time(&self, enable: bool, settle_normal: impl FnOnce(Instant)) {
        let mut owner = self.dirty_work.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        settle_normal(now);
        let previous = owner.wall_enabled;
        if previous == enable {
            return;
        }
        for seats in &mut owner.seats {
            for seat in seats {
                seat.settle(now, previous);
                if enable {
                    seat.active_ns = 0;
                }
            }
        }
        if enable {
            owner.wall_epoch = Some(now);
        }
        owner.wall_enabled = enable;
    }

    /// Gather normal and dirty rows under one locked snapshot instant.
    ///
    /// The caller holds its normal-home owner. The normal-row callback must
    /// not reenter this dirty owner.
    ///
    /// # Errors
    ///
    /// Returns allocation failure without partial row publication.
    ///
    /// # Panics
    ///
    /// Panics if enabled seats are unprepared or configured IDs exceed u32.
    pub fn dirty_wall_time_snapshot(
        &self,
        include_io: bool,
        normal_rows: impl FnOnce(
            Instant,
        )
            -> Result<Vec<(u32, u64, u64)>, std::collections::TryReserveError>,
    ) -> Result<Vec<(u32, u64, u64)>, std::collections::TryReserveError> {
        let mut owner = self.dirty_work.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut rows = normal_rows(now)?;
        assert!(
            owner.initialized && owner.wall_enabled,
            "enabled dirty wall seats are prepared"
        );
        let total = u64::try_from(
            now.saturating_duration_since(owner.wall_epoch.expect("dirty wall epoch"))
                .as_micros(),
        )
        .unwrap_or(u64::MAX);
        let count =
            owner.seats[0]
                .len()
                .saturating_add(if include_io { owner.seats[1].len() } else { 0 });
        rows.try_reserve_exact(count)?;
        let enabled = owner.wall_enabled;
        let mut id = u32::try_from(rows.len()).expect("configured home identities fit u32");
        for seats in owner.seats.iter_mut().take(if include_io { 2 } else { 1 }) {
            for seat in seats {
                seat.settle(now, enabled);
                id = id
                    .checked_add(1)
                    .expect("configured dirty identity fits u32");
                rows.push((id, seat.active_ns / 1_000, total));
            }
        }
        Ok(rows)
    }

    /// Add reductions completed by interpreter/JIT, GC, or native scheduling.
    #[inline]
    pub fn add_reductions(&self, reductions: u64) {
        if reductions != 0 {
            self.stripes[metric_stripe_index()]
                .reductions
                .fetch_add(reductions, Ordering::Relaxed);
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
    #[inline]
    pub fn add_context_switch(&self) {
        self.stripes[metric_stripe_index()]
            .context_switches
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Actual opened scheduling slots across this VM's scheduler homes.
    #[must_use]
    pub fn context_switches(&self) -> u64 {
        self.stripes.iter().fold(0u64, |total, stripe| {
            total.wrapping_add(stripe.context_switches.load(Ordering::Relaxed))
        })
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
        self.stripes.iter().fold(0u64, |total, stripe| {
            total.wrapping_add(stripe.reductions.load(Ordering::Relaxed))
        })
    }

    /// `{Total, SinceLastCall}` for the schedule-out-based counter.
    #[cfg(test)]
    pub(crate) fn reductions(&self) -> (u64, u64) {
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
    #[cfg(test)]
    pub(crate) fn exact_reductions(&self, in_flight: u64) -> (u64, u64) {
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
    #[cfg(test)]
    pub(crate) fn wall_clock(&self) -> (u64, u64) {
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
    fn queued_dirty_cancellation_does_not_wake_seat_waiters() {
        use super::DirtyWorkKind;
        use std::future::Future;
        use std::sync::atomic::AtomicUsize;
        use std::task::{Context, Poll, Wake, Waker};

        struct CountWake(AtomicUsize);
        impl Wake for CountWake {
            fn wake(self: Arc<Self>) {
                self.wake_by_ref();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        for kind in [DirtyWorkKind::Cpu, DirtyWorkKind::Io] {
            for executing in [false, true] {
                for waiting in [1, 16, 128] {
                    let metrics = Arc::new(RuntimeMetrics::new());
                    metrics.prepare_dirty_seats(1, 1, 1).unwrap();
                    let mut occupied = metrics.admit_dirty_work(kind);
                    assert!(occupied.try_acquire_seat());
                    if executing {
                        assert!(occupied.try_start());
                    }
                    let counter = Arc::new(CountWake(AtomicUsize::new(0)));
                    let waker = Waker::from(Arc::clone(&counter));
                    let mut context = Context::from_waker(&waker);
                    let mut waiters: Vec<_> = (0..waiting)
                        .map(|_| metrics.admit_dirty_work(kind))
                        .collect();
                    let mut futures: Vec<_> = waiters
                        .iter_mut()
                        .map(|waiter| Box::pin(waiter.acquire_seat()))
                        .collect();
                    for future in &mut futures {
                        assert_eq!(future.as_mut().poll(&mut context), Poll::Pending);
                    }
                    // Neither kind's queued retirement releases an execution
                    // seat, including while the other kind's callers wait.
                    for cancelled_kind in [DirtyWorkKind::Cpu, DirtyWorkKind::Io] {
                        drop(metrics.admit_dirty_work(cancelled_kind));
                        assert_eq!(counter.0.load(Ordering::Relaxed), 0);
                    }
                    // Both an unstarted reservation and a running callback
                    // release real capacity and must wake every registered wait.
                    drop(occupied);
                    assert_eq!(counter.0.load(Ordering::Relaxed), waiting);
                    assert_eq!(futures[0].as_mut().poll(&mut context), Poll::Ready(()));
                    for future in futures.iter_mut().skip(1) {
                        assert_eq!(future.as_mut().poll(&mut context), Poll::Pending);
                    }
                    drop(futures);
                    drop(waiters);
                    for counts in metrics.dirty_work_snapshot() {
                        assert_eq!((counts.queued, counts.executing), (0, 0));
                    }
                    assert!(metrics.admit_dirty_work(kind).try_acquire_seat());
                }
            }
        }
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
        queued_vm.prepare_dirty_seats(1, 1, 1).unwrap();
        let mut cpu = queued_vm.admit_dirty_work(super::DirtyWorkKind::Cpu);
        assert!(cpu.try_acquire_seat());
        let mut waiting = queued_vm.admit_dirty_work(super::DirtyWorkKind::Cpu);
        assert!(!waiting.try_acquire_seat());
        assert_eq!(queued_vm.dirty_work_snapshot()[0].queued, 2);
        drop(waiting); // Cancelling a queued call never releases its sibling seat.
        let mut replacement = queued_vm.admit_dirty_work(super::DirtyWorkKind::Cpu);
        assert!(!replacement.try_acquire_seat());
        drop(replacement);
        assert_eq!(isolated_vm.dirty_work_snapshot()[0].queued, 0);
        drop(cpu); // Submission refusal or cancellation before execution.
        assert_eq!(queued_vm.dirty_work_snapshot()[0].queued, 0);
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut io = queued_vm.admit_dirty_work(super::DirtyWorkKind::Io);
            assert!(io.try_acquire_seat());
            assert!(io.try_start());
            let snapshot = queued_vm.dirty_work_snapshot();
            assert_eq!(snapshot[1].queued, 0);
            assert_eq!(snapshot[1].executing, 1);
            panic!("exercise dirty callback retirement");
        }));
        assert!(unwind.is_err());
        assert_eq!(queued_vm.dirty_work_snapshot()[1].executing, 0);
        let mut after_unwind = queued_vm.admit_dirty_work(super::DirtyWorkKind::Io);
        assert!(after_unwind.try_acquire_seat());
        drop(after_unwind);

        // A reserved seat is not executing. Shrinking before physical entry
        // defers it, while an already running callback can finish normally.
        let transition_vm = Arc::new(RuntimeMetrics::new());
        transition_vm.prepare_dirty_seats(2, 2, 1).unwrap();
        let mut running = transition_vm.admit_dirty_work(super::DirtyWorkKind::Cpu);
        assert!(running.try_acquire_seat());
        assert!(running.try_start());
        let mut reserved = transition_vm.admit_dirty_work(super::DirtyWorkKind::Cpu);
        assert!(reserved.try_acquire_seat());
        transition_vm.set_dirty_cpu_online(1);
        assert!(!reserved.try_start());
        let deferred_counts = transition_vm.dirty_work_snapshot()[0];
        assert_eq!((deferred_counts.queued, deferred_counts.executing), (1, 1));
        assert!(!reserved.try_acquire_seat());
        transition_vm.set_dirty_cpu_online(2);
        assert!(reserved.try_acquire_seat());
        assert!(reserved.try_start());
        transition_vm.set_dirty_cpu_online(1);
        drop(reserved);
        drop(running);
        let finished_counts = transition_vm.dirty_work_snapshot()[0];
        assert_eq!((finished_counts.queued, finished_counts.executing), (0, 0));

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
                let _nested = UserCpuScope::enter(&child, sample_scripted_cpu);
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
                let _nested = UserCpuScope::enter(&child, sample_scripted_cpu);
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
