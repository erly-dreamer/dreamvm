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

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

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

/// Build the `statistics(scheduler_wall_time)` result on `vm`.
///
/// Returns the atom `undefined` when the feature has never been enabled (OTP's
/// disabled-default behaviour). Otherwise returns a list of
/// `{SchedulerId, ActiveTime, TotalTime}` triples sorted by scheduler id, where
/// `ActiveTime` is the per-scheduler accumulated busy microseconds and
/// `TotalTime` is the shared wall microseconds since enable. `ActiveTime` is
/// clamped to `TotalTime` so clock skew between the slot timer and the wall
/// epoch can never produce a ratio above 1.0.
///
/// EVERY normal scheduler appears in the list, `1..=N` where `N` is
/// [`VmRegistries::total_schedulers`] (the fixed `+S N:M` total). A
/// scheduler that flushed no busy time this interval appears with
/// `ActiveTime = 0` -- matching OTP, which gathers one record per scheduler
/// regardless of activity. At the shipped N=1 default this is the single
/// `{1, ActiveTime, TotalTime}` entry.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl::gather_sched_wall_time_result/1`
/// (collects the per-scheduler `{Id, Active, Total}` triples into the list);
/// the per-scheduler data originates in `erl_process.c`
/// (`erts_get_sched_wall_time` writes a record per scheduler).
///
/// # Panics
///
/// Panics if `vm.sched_wall_enabled_at`'s `Mutex` is poisoned, i.e. a prior
/// holder of the lock panicked while holding it (also reachable transitively
/// through [`total_us_since_enable`]). The internal `"static atom"`
/// `.expect()` cannot actually fail: every literal passed is a fixed ASCII
/// string.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn statistics_result_on(vm: &VmRegistries) -> Term {
    use std::sync::atomic::Ordering;
    let atom = |s: &str| Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"));

    // `undefined` only when the feature was never enabled (no epoch stamped).
    // Once enabled-then-disabled, the last interval is still readable (OTP keeps
    // the records until re-init); the epoch is the never-enabled sentinel.
    let total = total_us_since_enable(vm);
    let ever_enabled = vm
        .sched_wall_enabled_at
        .lock()
        .expect("sched_wall_enabled_at poisoned")
        .is_some();
    if !ever_enabled && !vm.wall_time_enabled.load(Ordering::Relaxed) {
        return atom("undefined");
    }

    // OTP gathers one record PER normal scheduler -- `erl_process.c`'s
    // `erts_get_sched_wall_time` writes a record for every scheduler, and
    // `erts_internal:gather_sched_wall_time_result/1` collects all N into the
    // list, with `Active=0` for any scheduler that was idle this interval. We
    // mirror that exactly: enumerate `1..=N` (the fixed total-scheduler count
    // plumbed in by the runtime at pool startup) rather than only schedulers that
    // happened to flush busy time. An idle scheduler thus still appears with
    // `Active=0`. At the shipped N=1 default this is the single
    // `{1, Active, Total}` entry, identical to the historical behaviour; the
    // earlier `(1,0)` empty-map fallback is subsumed by the `1..=N` walk (N>=1).
    let active_map = {
        let map = vm
            .sched_wall_active_us
            .lock()
            .expect("sched_wall_active_us poisoned");
        map.clone()
    };
    let n = vm
        .total_schedulers
        .load(Ordering::Relaxed)
        .max(1) // never emit an empty list: at least the main scheduler.
        .min(u32::MAX as usize) as u32;
    let entries: Vec<(u32, u64)> = (1..=n)
        .map(|id| (id, active_map.get(&id).copied().unwrap_or(0)))
        .collect();

    // Build back-to-front so the head is the lowest scheduler id.
    let mut list = Term::nil();
    for (id, active) in entries.into_iter().rev() {
        let active = active.min(total); // Active <= Total by construction.
        let triple = Term::tuple(vec![
            Term::from(id as i64),
            Term::from(active as i64),
            Term::from(total as i64),
        ]);
        list = Term::cons(triple, list);
    }
    list
}

/// Build the `statistics(scheduler_wall_time)` result on the current VM (the
/// slot thread-local, with a process-wide fallback). See [`statistics_result_on`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn statistics_result() -> Term {
    statistics_result_on(&current_or_fallback())
}

/// ONE shared test guard for every test that touches the process-wide
/// `wall_time_enabled` flag. The current-VM fallback is a shared `OnceLock`, so
/// flag-touching tests across modules (here, `stdlib`, `erts_internal`) MUST
/// serialise on the SAME mutex -- separate per-module guards let them run in
/// parallel and race each other's prior-state reads.
#[cfg(test)]
pub(crate) static SWT_TEST_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    use super::SWT_TEST_GUARD as GUARD;

    struct ResetOnDrop;
    impl Drop for ResetOnDrop {
        fn drop(&mut self) {
            let vm = current_or_fallback();
            use std::sync::atomic::Ordering;
            vm.wall_time_enabled.store(false, Ordering::Relaxed);
            // Clear the epoch so a sibling test starts from never-enabled.
            *vm.sched_wall_enabled_at.lock().unwrap() = None;
            vm.sched_wall_active_us.lock().unwrap().clear();
            // Restore the shipped N=1 default so a sibling test (and the real
            // runtime fallback) starts from a single-scheduler view.
            vm.online_schedulers.store(1, Ordering::Relaxed);
            vm.total_schedulers.store(1, Ordering::Relaxed);
        }
    }

    fn list_elems(list: &Term) -> Vec<Term> {
        let mut out = Vec::new();
        let mut cur = list.clone();
        loop {
            match cur.view() {
                ReprView::Cons(h, t) => {
                    out.push(h.clone());
                    cur = t.clone();
                }
                ReprView::Nil => break,
                other => panic!("improper list: {other:?}"),
            }
        }
        out
    }

    fn triple_ints(t: &Term) -> (i64, i64, i64) {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                let int = |x: &Term| match x.view() {
                    ReprView::Int(n) => n,
                    other => panic!("not an int: {other:?}"),
                };
                (int(&elems[0]), int(&elems[1]), int(&elems[2]))
            }
            other => panic!("expected a 3-tuple, got {other:?}"),
        }
    }

    #[test]
    fn never_enabled_returns_undefined() {
        let _g = GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        // Fresh start: no epoch, disabled.
        let vm = current_or_fallback();
        *vm.sched_wall_enabled_at.lock().unwrap() = None;
        use std::sync::atomic::Ordering;
        vm.wall_time_enabled.store(false, Ordering::Relaxed);
        let res = statistics_result();
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "undefined"),
            "never-enabled wall-time must return undefined, got {res:?}"
        );
    }

    #[test]
    fn enable_returns_prior_state() {
        let _g = GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        let vm = current_or_fallback();
        use std::sync::atomic::Ordering;
        vm.wall_time_enabled.store(false, Ordering::Relaxed);
        let prior = set_enabled(true);
        assert!(!prior, "enabling returns the prior (disabled) state");
        assert!(is_enabled(), "now enabled");
        let prior2 = set_enabled(false);
        assert!(prior2, "disabling returns the prior (enabled) state");
        assert!(!is_enabled(), "now disabled");
    }

    #[test]
    fn record_then_gather_shapes_triples_with_active_le_total() {
        let _g = GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        set_enabled(true);
        let vm = current_or_fallback();
        // Two total schedulers so both recorded entries are enumerated; the
        // `ResetOnDrop` restores N=1 for siblings.
        use std::sync::atomic::Ordering;
        vm.total_schedulers.store(2, Ordering::Relaxed);

        // Record busy time for two schedulers. Total wall is tiny (just elapsed
        // since enable), so the per-scheduler active is clamped to it -- still a
        // valid Active <= Total triple, which is the invariant under test.
        record_active(&vm, 1, 500);
        record_active(&vm, 2, 300);
        record_active(&vm, 1, 100); // accumulates into scheduler 1

        let res = statistics_result();
        let items = list_elems(&res);
        assert_eq!(items.len(), 2, "one triple per recorded scheduler");

        // Sorted by id: scheduler 1 then 2.
        let (id1, active1, total1) = triple_ints(&items[0]);
        let (id2, active2, total2) = triple_ints(&items[1]);
        assert_eq!(id1, 1);
        assert_eq!(id2, 2);
        assert!(active1 <= total1, "scheduler 1: Active <= Total");
        assert!(active2 <= total2, "scheduler 2: Active <= Total");
        assert_eq!(total1, total2, "every scheduler shares the wall TotalTime");
        assert!(total1 >= 0);
    }

    #[test]
    fn enable_resets_prior_counters() {
        let _g = GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        set_enabled(true);
        let vm = current_or_fallback();
        record_active(&vm, 1, 9999);
        // Re-enable from a disabled state resets the ACCUMULATED active.
        set_enabled(false);
        set_enabled(true);
        let res = statistics_result();
        let items = list_elems(&res);
        // OTP reports the (always-present) scheduler with Active=0 after a reset
        // -- re-enable clears the COUNTER, it does not remove the scheduler. The
        // prior 9999 is gone. (The sibling `dreamvm-sched` integration test pins
        // this non-empty shape; an empty `[]` was the earlier buggy behavior.)
        assert_eq!(
            items.len(),
            1,
            "one entry (the reset scheduler), got {items:?}"
        );
        let (id, active, _total) = triple_ints(&items[0]);
        assert_eq!(id, 1, "the always-present main scheduler");
        assert_eq!(active, 0, "re-enable resets the accumulated active to 0");
    }

    #[test]
    fn gathers_all_n_schedulers_with_idle_zero() {
        let _g = GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        set_enabled(true);
        let vm = current_or_fallback();
        use std::sync::atomic::Ordering;

        // Three total schedulers but only one online (`+S 3:1`), and only
        // scheduler 2 has recorded activity. OTP gathers one record PER normal
        // scheduler regardless of online state or activity, so the result must
        // list all three (1, 2, 3) with 1 and 3 idle (Active=0).
        vm.total_schedulers.store(3, Ordering::Relaxed);
        vm.online_schedulers.store(1, Ordering::Relaxed);
        record_active(&vm, 2, 250);

        let res = statistics_result();
        let items = list_elems(&res);
        assert_eq!(
            items.len(),
            3,
            "one entry per normal scheduler, got {items:?}"
        );

        let (id1, active1, total1) = triple_ints(&items[0]);
        let (id2, active2, total2) = triple_ints(&items[1]);
        let (id3, active3, total3) = triple_ints(&items[2]);
        assert_eq!((id1, id2, id3), (1, 2, 3), "ids enumerated 1..=N in order");
        assert_eq!(active1, 0, "scheduler 1 idle: Active=0");
        assert_eq!(active3, 0, "scheduler 3 idle: Active=0");
        // Scheduler 2 recorded 250us, clamped to the (tiny) shared wall total.
        assert_eq!(
            active2,
            250i64.min(total2),
            "scheduler 2 reports its recorded active"
        );
        assert!(active1 <= total1 && active2 <= total2 && active3 <= total3);
        assert_eq!(total1, total2, "every scheduler shares the wall TotalTime");
        assert_eq!(total2, total3, "every scheduler shares the wall TotalTime");
    }

    #[test]
    fn n1_default_yields_single_entry() {
        let _g = GUARD.lock().unwrap();
        let _r = ResetOnDrop;
        set_enabled(true);
        let vm = current_or_fallback();
        // The shipped default: total_schedulers == 1. Even with activity
        // recorded for a (nonexistent at N=1) scheduler 2, only `1..=1` is
        // enumerated -- exactly one entry, identical to the historical behaviour.
        record_active(&vm, 1, 400);
        record_active(&vm, 2, 999);
        let res = statistics_result();
        let items = list_elems(&res);
        assert_eq!(items.len(), 1, "N=1 default yields exactly one entry");
        let (id, _active, _total) = triple_ints(&items[0]);
        assert_eq!(id, 1, "the single normal scheduler");
    }
}
