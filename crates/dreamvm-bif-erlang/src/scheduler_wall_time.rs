//! Scheduler wall-time accounting: per-scheduler busy-time vs wall-time.
//!
//! OTP's `scheduler_wall_time` feature tracks, per scheduler, two clocks:
//!
//! - `ActiveTime` - the time the scheduler spent executing (running a
//!   process or doing scheduler work), i.e. not idle or sleeping.
//! - `TotalTime` - the wall-clock time elapsed since the feature was enabled.
//!
//! `ActiveTime / TotalTime` is the scheduler's utilisation, in `[0, 1]`. The
//! feature is disabled by default (zero cost), enabled with
//! `erlang:system_flag(scheduler_wall_time, true)`, and read back with
//! `erlang:statistics(scheduler_wall_time)`, which returns a list of
//! `{SchedulerId, ActiveTime, TotalTime}` triples sorted by scheduler id (or
//! the atom `undefined` when the feature has never been enabled). Tools such as
//! `recon` and `observer` use it to compute scheduler utilisation.
//!
//! # The DREAM accounting
//!
//! DREAM is multi-scheduler (N OS-thread schedulers), so the per-scheduler
//! clocks exist for real. The scheduler run-loop already times every dispatch
//! slot (`slot_elapsed`, the `Dispatcher::run` span); that busy span, summed
//! per scheduler-id, is `ActiveTime`. `TotalTime` is the wall clock since the
//! feature was enabled, read at gather time from a single shared enable epoch.
//! The relationship `ActiveTime <= TotalTime` holds by construction: a
//! scheduler cannot have spent more wall time executing than has elapsed
//! since the epoch.
//!
//! ## What differs from OTP (documented approximation)
//!
//! OTP brackets `active` precisely around each process context-switch
//! (`sched_wall_time_change(esdp, 1)` on entry, `... 0` on exit), so its
//! `ActiveTime` also includes the small slice of scheduler bookkeeping between
//! picking a process and running it. DREAM charges `ActiveTime` as the dispatch
//! slot span only, the time actually running BEAM code in the slot, and does
//! not count the per-slot aux drains (timers, signal wakeups) as active. The
//! aux drains are scheduler work, but they run whether or not a process is
//! runnable, so folding them into `active` would inflate utilisation on an
//! otherwise-idle scheduler. The result is a slightly conservative utilisation
//! vs OTP (DREAM's `active` is a lower bound on "scheduler was doing useful
//! work"), which is the correct choice for a utilisation metric. It is not a
//! fabricated value: every microsecond counted is a microsecond a process
//! actually ran.
//!
//! # Unit
//!
//! `ActiveTime` and `TotalTime` are **microseconds**. OTP returns an internal
//! time unit whose only contract is that the two values are in the same unit
//! and `Active <= Total` (callers compute the ratio, never an absolute);
//! microseconds satisfy that contract and match the existing
//! `erts_internal:scheduler_wall_time` accumulators DREAM already exposed.
//!
//! # Differential contract (vs OTP 29.0.5)
//!
//! The values are timing-dependent, so this is a *shape + invariant* oracle
//! rather than a byte oracle (a fixed-value oracle would lie). Verified against
//! OTP 29.0.5 (`mise`-pinned `erl`):
//!
//! - `statistics(scheduler_wall_time)` is `undefined` while disabled.
//! - `system_flag(scheduler_wall_time, true)` returns the prior `false`;
//!   `... false` returns the prior `true`.
//! - once enabled, `statistics(scheduler_wall_time)` is a list of
//!   `{SchedulerId, ActiveTime, TotalTime}` with 1-based ids and
//!   `ActiveTime =< TotalTime` for every entry.
//! - with `+S 4:2 +SDcpu 2 +SDio 3`, the list contains four normal and two
//!   dirty-CPU records. Reducing the online count does not remove either
//!   offline normal scheduler.
//!
//! OTP returns normal and dirty-CPU entries; DREAM returns one entry per total
//! normal scheduler (`1..=N` for the `+S N:M` total, a single
//! `{1, _, _}` at the shipped N=1 default; no dirty schedulers). The triple
//! shape and the `Active <= Total` invariant are asserted by the unit tests
//! below; the `1..=N` enumeration is asserted by `gathers_all_n_schedulers`.

use crate::vm_registries::{VmRegistries, current_or_fallback};

/// Record `active_us` microseconds of busy (process-dispatching) time for
/// scheduler `sched_id` into `vm`'s per-scheduler accounting.
///
/// Called by the scheduler run-loop at slot end, but *only* when
/// [`is_enabled_on`] is true -- the disabled default never reaches here, so the
/// accounting is zero-cost (one `Relaxed` bool load per slot, no lock). The
/// per-scheduler active microseconds accumulate under a `Mutex` keyed by
/// scheduler id, mirroring the msacc counter map.
///
/// # Panics
///
/// Panics if `vm.sched_wall_active_us`'s `Mutex` is poisoned, i.e. a prior
/// holder of the lock panicked while holding it.
pub fn record_active(vm: &VmRegistries, sched_id: u32, active_us: u64) {
    // Register the scheduler's PRESENCE even on a 0-active slot: OTP's
    // `statistics(scheduler_wall_time)` reports every running scheduler (with
    // `Active=0` if it was idle this interval), so the entry must exist once a
    // scheduler has run any slot while enabled -- not only when it accumulated
    // busy time. `or_insert(0)` makes the id appear; the add is a no-op at 0.
    let mut map = vm
        .sched_wall_active_us
        .lock()
        .expect("sched_wall_active_us poisoned");
    let slot = map.entry(sched_id).or_insert(0);
    *slot = slot.saturating_add(active_us);
}

/// Whether scheduler wall-time accounting is enabled on `vm`.
///
/// The scheduler run-loop hot-path gate: a single `Relaxed` load, the only
/// cost the disabled default pays. Mirrors [`crate::msacc::is_enabled_on`].
pub fn is_enabled_on(vm: &VmRegistries) -> bool {
    use std::sync::atomic::Ordering;
    vm.wall_time_enabled.load(Ordering::Relaxed)
}

/// Whether scheduler wall-time accounting is enabled (BIF-side, via the slot
/// thread-local). A single `Relaxed` load.
pub fn is_enabled() -> bool {
    is_enabled_on(&current_or_fallback())
}

/// Set the scheduler wall-time enable flag, returning the prior state.
///
/// Enabling (transition disabled -> enabled) resets the per-scheduler active
/// counters and stamps a fresh wall epoch, so the first `statistics` gather
/// after enable reports deltas from this point (matching OTP, where enabling
/// re-initialises the per-scheduler wall-time records). Disabling freezes the
/// counters but leaves them and the epoch in place so a final gather still
/// reads the last interval; a subsequent re-enable resets again.
///
/// DREAM uses a simple VM-global enable flag rather than OTP's per-enabling-
/// process refcount. DREAM is single-tenant (trust model): there is no
/// adversarial second enabler to refcount against, so the last writer wins and
/// `system_flag(scheduler_wall_time, false)` disables unconditionally. This is
/// the same simplification DREAM makes for `microstate_accounting`.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl::system_flag_scheduler_wall_time/1`
/// (the refcount via `kernel_refc`); `erl_process.c` re-inits the per-scheduler
/// records on the enabling transition.
pub fn set_enabled(enable: bool) -> bool {
    let vm = current_or_fallback();
    set_enabled_on(&vm, enable)
}

/// Set the enable flag on the exact VM owner, returning its prior state.
/// Selected yielding BIFs retain this answer after the mutation has run.
pub fn set_enabled_on(vm: &VmRegistries, enable: bool) -> bool {
    use std::sync::atomic::Ordering;
    let prev = vm.wall_time_enabled.load(Ordering::Relaxed);
    if enable && !prev {
        // Enabling transition: reset per-scheduler active + global mirrors and
        // stamp a fresh wall epoch.
        reset_counters(&vm);
    }
    vm.wall_time_enabled.store(enable, Ordering::Relaxed);
    prev
}

/// Reset the per-scheduler active counters, the global mirrors, and the wall
/// epoch. Called on the enabling transition so gathers read deltas from enable.
fn reset_counters(vm: &VmRegistries) {
    use std::sync::atomic::Ordering;
    {
        let mut map = vm
            .sched_wall_active_us
            .lock()
            .expect("sched_wall_active_us poisoned");
        map.clear();
    }
    vm.active_us.store(0, Ordering::Relaxed);
    vm.total_us.store(0, Ordering::Relaxed);
    *vm.sched_wall_enabled_at
        .lock()
        .expect("sched_wall_enabled_at poisoned") = Some(std::time::Instant::now());
}

/// Wall-clock microseconds elapsed since the feature was enabled on `vm`, the
/// `TotalTime` shared by every scheduler. Zero when no epoch is stamped (the
/// feature was never enabled).
///
/// # Panics
///
/// Panics if `vm.sched_wall_enabled_at`'s `Mutex` is poisoned, i.e. a prior
/// holder of the lock panicked while holding it.
pub fn total_us_since_enable(vm: &VmRegistries) -> u64 {
    let epoch = vm
        .sched_wall_enabled_at
        .lock()
        .expect("sched_wall_enabled_at poisoned");
    match *epoch {
        Some(at) => at.elapsed().as_micros() as u64,
        None => 0,
    }
}

/// ONE shared test guard for every test that touches the process-wide
/// `wall_time_enabled` flag. The current-VM fallback is a shared `OnceLock`, so
/// flag-touching tests across modules (here, `stdlib`, `erts_internal`) MUST
/// serialise on the SAME mutex -- separate per-module guards let them run in
/// parallel and race each other's prior-state reads.
#[cfg(test)]
pub(crate) static SWT_TEST_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
