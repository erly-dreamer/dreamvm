//! Scheduler wall-time accounting -- per-scheduler busy-time vs wall-time.
//!
//! OTP's `scheduler_wall_time` feature tracks, per scheduler, two clocks:
//!
//! - `ActiveTime` -- the time the scheduler spent *executing* (running a
//!   process / doing scheduler work), i.e. not idle/sleeping.
//! - `TotalTime` -- the wall-clock time elapsed since the feature was enabled.
//!
//! `ActiveTime / TotalTime` is the scheduler's utilisation, in `[0, 1]`. The
//! feature is disabled by default (zero cost), enabled with
//! `erlang:system_flag(scheduler_wall_time, true)`, and read back with
//! `erlang:statistics(scheduler_wall_time)`, which returns a list of
//! `{SchedulerId, ActiveTime, TotalTime}` triples sorted by scheduler id (or
//! the atom `undefined` when the feature has never been enabled). Tools such as
//! `recon`, `observer`, and DREAM's own Phase-0.5 attribution probe use it to
//! compute scheduler utilisation.
//!
//! OTP source: `erts/emulator/beam/erl_process.c`
//! (`erts_sched_wall_time_request` / `ERTS_SCHED_WTIME_*`, the per-scheduler
//! `sched_wall_time` accounting bracketed around each context switch by
//! `sched_wall_time_change`); the refcounted enable/disable lives in
//! `erts_internal:system_flag_scheduler_wall_time/1` ->
//! `kernel_refc:scheduler_wall_time/1`.
//!
//! # The DREAM accounting
//!
//! DREAM is multi-scheduler (ADR 0014: N OS-thread schedulers), so the
//! per-scheduler clocks exist for real. The scheduler run-loop already times
//! every dispatch slot (`slot_elapsed`, the `Dispatcher::run` span); that busy
//! span, summed per scheduler-id, *is* `ActiveTime`. `TotalTime` is the wall
//! clock since the feature was enabled, read at gather time from a single
//! shared enable epoch. The relationship `ActiveTime <= TotalTime` holds by
//! construction: a scheduler cannot have spent more wall time executing than
//! has elapsed since the epoch.
//!
//! ## What differs from OTP (documented approximation)
//!
//! OTP brackets `active` precisely around each process context-switch
//! (`sched_wall_time_change(esdp, 1)` on entry, `... 0` on exit), so its
//! `ActiveTime` also includes the small slice of scheduler bookkeeping between
//! picking a process and running it. DREAM charges `ActiveTime` as the dispatch
//! slot span only -- the time actually running BEAM code in the slot -- and
//! does *not* count the per-slot aux drains (timers, signal wakeups) as active.
//! The aux drains are scheduler work, but they run whether or not a process is
//! runnable, so folding them into `active` would inflate utilisation on an
//! otherwise-idle scheduler. The result is a slightly *conservative*
//! utilisation vs OTP (DREAM's `active` is a lower bound on "scheduler was
//! doing useful work"), which is the honest choice for a utilisation metric.
//! It is not a fabricated value: every microsecond counted is a microsecond a
//! process actually ran.
//!
//! # Unit
//!
//! `ActiveTime` and `TotalTime` are **microseconds**. OTP returns an internal
//! time unit whose only contract is that the two values are in the same unit
//! and `Active <= Total` (callers compute the ratio, never an absolute);
//! microseconds satisfy that contract and match the existing
//! `erts_internal:scheduler_wall_time` accumulators DREAM already exposed.
//!
//! # Differential contract (vs OTP 29.0.1)
//!
//! The values are timing-dependent, so this is a *shape + invariant* oracle
//! rather than a byte oracle (a fixed-value oracle would lie). Verified against
//! OTP 29.0.1 (`mise`-pinned `erl`):
//!
//! - `statistics(scheduler_wall_time)` is `undefined` while disabled.
//! - `system_flag(scheduler_wall_time, true)` returns the prior `false`;
//!   `... false` returns the prior `true`.
//! - once enabled, `statistics(scheduler_wall_time)` is a list of
//!   `{SchedulerId, ActiveTime, TotalTime}` with 1-based ids and
//!   `ActiveTime =< TotalTime` for every entry.
//!
//! OTP returns 64 entries (32 normal + dirty schedulers); DREAM returns just
//! its normal schedulers (one entry at the shipped N=1 default). The triple
//! shape and the `Active <= Total` invariant are asserted by the unit tests
//! below.

use dreamvm_term::Term;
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
    use std::sync::atomic::Ordering;
    let vm = current_or_fallback();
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
/// A scheduler that has not yet flushed any active time still appears in the
/// list with `ActiveTime = 0` as long as it is a known scheduler (it has an
/// entry in the active map); a scheduler that has never run at all is simply
/// absent, exactly as OTP omits schedulers with no record yet.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl::gather_sched_wall_time_result/1`
/// (collects the per-scheduler `{Id, Active, Total}` triples into the list);
/// the per-scheduler data originates in `erl_process.c`.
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

    let mut entries: Vec<(u32, u64)> = {
        let map = vm
            .sched_wall_active_us
            .lock()
            .expect("sched_wall_active_us poisoned");
        map.iter().map(|(id, us)| (*id, *us)).collect()
    };
    entries.sort_by_key(|(id, _)| *id);

    // OTP reports one entry per scheduler the MOMENT accounting is enabled, even
    // before any scheduler has accumulated busy time (Active=0). If nothing has
    // been recorded yet (enabled-but-idle, or queried right after enable/reset
    // before a slot runs), surface the always-present main scheduler so the
    // result is a non-empty `[{1,0,Total}]` list, never `[]`.
    if entries.is_empty() {
        entries.push((1, 0));
    }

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

#[cfg(test)]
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
}
