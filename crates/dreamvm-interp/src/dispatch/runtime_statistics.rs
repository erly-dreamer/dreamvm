//! `erlang:statistics/1` BIF handler.
//!
//! Provides `statistics_value` which maps an `erlang:statistics/1` key to its
//! BEAM-faithful value, and the `stats_last_call` sub-module that tracks
//! per-key delta state across successive calls.

use dreamvm_term::Term;

use crate::ProcessBifCtx;

// ---------------------------------------------------------------------------
// statistics/1 -- last-call delta tracking
// ---------------------------------------------------------------------------

/// Per-key last-call timestamps for `erlang:statistics/1` delta tracking.
///
/// OTP's `statistics(wall_clock)` / `statistics(runtime)` / `statistics(reductions)`
/// return `{TotalSinceStart, DeltaSinceLastCall}`. The delta tracks the
/// difference between successive calls. DREAM implements this with
/// per-key `AtomicI64` last-call values stored in process-global statics.
///
/// Thread-safety note: these globals are safe under the current
/// single-scheduler model (only one scheduler thread calls into them). If
/// multi-scheduler is added, the per-key atomics provide sequentially-
/// consistent reads but the {total, delta} tuple computation is not atomic
/// across all three values -- a known limitation documented in
/// `docs/crates/dreamvm-bif-erlang.md` *Deferred*.
mod stats_last_call {
    use std::sync::atomic::{AtomicI64, Ordering};

    /// Last wall-clock timestamp read (milliseconds since epoch).
    pub(super) static WALL_CLOCK: AtomicI64 = AtomicI64::new(-1);
    /// Last runtime timestamp read (same as wall_clock at v0.6 single-scheduler).
    pub(super) static RUNTIME: AtomicI64 = AtomicI64::new(-1);
    /// Last reductions-proxy timestamp read (monotonic ns).
    pub(super) static REDUCTIONS: AtomicI64 = AtomicI64::new(-1);

    /// Swap the stored last value for `cell`, returning the delta between
    /// `current` and the prior stored value. Returns `(total, delta)` where
    /// `total = current` and `delta = current - prev` (or 0 on first call).
    pub(super) fn swap_delta(cell: &AtomicI64, current: i64) -> (i64, i64) {
        let prev = cell.swap(current, Ordering::Relaxed);
        let delta = if prev < 0 {
            0
        } else {
            current.saturating_sub(prev)
        };
        (current, delta)
    }
}

/// Return the value for a recognised `erlang:statistics/1` key. Returns
/// `None` for an unrecognised key so the dispatch loop raises `badarg`.
///
/// OTP source: `erts/emulator/beam/bif.c::statistics_1`.
pub(crate) fn statistics_value(key: &str, ctx: &ProcessBifCtx<'_>) -> Option<Term> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let tuple = |elems: Vec<Term>| Term::tuple(elems);
    let int = |n: i64| Term::from(n);

    // Wall-clock: milliseconds since VM start (monotonic epoch).
    // OTP: `statistics(wall_clock) -> {TotalWallclockMs, DeltaMs}`.
    let wall_clock_ms = || -> i64 {
        // `monotonic_time_ns()` is not accessible from interp directly; replicate
        // the same computation using `std::time::Instant` via the same
        // `TimeEpoch` static that `bif_monotonic_time_*` uses.
        // We re-compute elapsed here rather than importing the BIF crate (layer
        // boundary: dreamvm-interp is layer 7, dreamvm-bif-erlang is layer 6).
        // The epoch Instant is captured at the same static as bif_monotonic_time_*
        // uses, so the value is consistent across BIF calls in the same process.
        //
        // OTP: `get_now` returns ms wall-clock since VM start
        // (`erl_time_sup.c::erts_get_wall_clock_time` / `do_time_nowms`).
        use std::time::Instant;
        static WALL_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let epoch = WALL_EPOCH.get_or_init(Instant::now);
        epoch.elapsed().as_millis() as i64
    };

    match key {
        // `{TotalWallMs, DeltaWallMs}`
        "wall_clock" => {
            let total = wall_clock_ms();
            let (t, d) = stats_last_call::swap_delta(&stats_last_call::WALL_CLOCK, total);
            Some(tuple(vec![int(t), int(d)]))
        }
        // `{TotalRuntimeMs, DeltaRuntimeMs}` -- single-scheduler: alias for wall_clock.
        // OTP distinguishes "CPU time" from "wall time"; DREAM has only wall time at
        // v0.6 (no separate CPU-time counter). Report wall_clock under both keys so
        // `eunit` timing arithmetic (which uses `statistics(runtime)`) works.
        "runtime" => {
            let total = wall_clock_ms();
            let (t, d) = stats_last_call::swap_delta(&stats_last_call::RUNTIME, total);
            Some(tuple(vec![int(t), int(d)]))
        }
        // `{TotalRed, DeltaRed}` -- proxy: nanoseconds elapsed since VM start,
        // cast to reductions. Not an accurate reduction count; satisfies callers
        // that only assert the value is non-negative and monotonically increasing.
        // OTP: `statistics(reductions) -> {Total, SinceLast}`, maintained by the
        // ERTS global reduction counter (`erts_proc_sched_data.r.n`).
        "reductions" | "exact_reductions" => {
            use std::time::Instant;
            static RED_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            let epoch = RED_EPOCH.get_or_init(Instant::now);
            let total_ns = epoch.elapsed().as_nanos() as i64;
            let (t, d) = stats_last_call::swap_delta(&stats_last_call::REDUCTIONS, total_ns);
            Some(tuple(vec![int(t), int(d)]))
        }
        // `{ContextSwitches, 0}` -- OTP always returns a trailing 0.
        // Proxy: process_table.len() is a lower bound (each live process has
        // undergone at least one context switch after the first reduction).
        "context_switches" => {
            let n = ctx.table.len() as i64;
            Some(tuple(vec![int(n), int(0)]))
        }
        // `{NumGcs, WordsReclaimed, 0}` -- node-wide GC aggregate.
        //
        // OTP: `erl_bif_info.c::statistics_1` (`am_garbage_collection` arm)
        // reads the global `garbage_collection.{no,reclaimed}` counters and
        // hard-codes the third element to 0 (historically "calls", now unused).
        //
        // DREAM's `dreamvm_gc::gc_totals()` returns `(num_gcs, words_reclaimed)`
        // accumulated at the scheduler's GC trigger site. "Words" == reclaimed
        // `Term` cells, each one machine word under DREAM's NaN-boxed packing
        // (see `dreamvm-gc::node_accounting` module docs for the faithful-unit
        // mapping and the boxed-payload nuance).
        "garbage_collection" => {
            let (num_gcs, words_reclaimed) = dreamvm_gc::gc_totals();
            Some(tuple(vec![
                int(num_gcs as i64),
                int(words_reclaimed as i64),
                int(0),
            ]))
        }
        // `{{input, TotalBytesIn}, {output, TotalBytesOut}}` -- node-wide port
        // I/O byte counters.
        //
        // OTP: `erl_bif_info.c::statistics_1` (`am_io` arm) sums the global
        // `bytes_in` / `bytes_out` aggregates. DREAM's
        // `dreamvm_port::io_accounting::totals()` accumulates bytes at the port
        // write (output) and drain (input) chokepoints. Exact for port-driver
        // traffic; DREAM's `inet`/`file` BIFs bypass the port layer and are out
        // of scope for this counter (see io_accounting module docs).
        "io" => {
            let (bytes_in, bytes_out) = dreamvm_port::io_accounting::totals();
            let input = tuple(vec![atom("input"), int(bytes_in as i64)]);
            let output = tuple(vec![atom("output"), int(bytes_out as i64)]);
            Some(tuple(vec![input, output]))
        }
        // `RunQueueLength` -- proxy: process table length.
        "run_queue" => {
            let n = ctx.table.len() as i64;
            Some(int(n))
        }
        // `[RunQueueLength]` per scheduler -- single scheduler: one-element list.
        "run_queue_lengths" | "run_queue_lengths_all" => {
            let n = ctx.table.len() as i64;
            let list = Term::cons(int(n), Term::nil());
            Some(list)
        }
        // `[ActiveTasks]` per scheduler -- single scheduler: one-element list.
        // OTP spec: `statistics(active_tasks) -> [non_neg_integer()]`.
        // Proxy: process table length (every live process is potentially active).
        // OTP source: `erts/preloaded/src/erlang.erl::statistics/1` spec line 9372.
        "active_tasks" | "active_tasks_all" => {
            let n = ctx.table.len() as i64;
            let list = Term::cons(int(n), Term::nil());
            Some(list)
        }
        // `ActiveTasks` total (scalar) -- proxy: process table length.
        // OTP spec: `statistics(total_active_tasks) -> non_neg_integer()`.
        // OTP source: `erts/preloaded/src/erlang.erl::statistics/1` spec line 9419.
        "total_active_tasks" | "total_active_tasks_all" => {
            let n = ctx.table.len() as i64;
            Some(int(n))
        }
        // `TotalRunQueueLengths` -- sum of per-scheduler queue lengths.
        // Single scheduler: equals `run_queue` proxy (process table length).
        // OTP spec: `statistics(total_run_queue_lengths) -> non_neg_integer()`.
        // OTP source: `erts/preloaded/src/erlang.erl::statistics/1` spec line 9423.
        "total_run_queue_lengths" | "total_run_queue_lengths_all" => {
            let n = ctx.table.len() as i64;
            Some(int(n))
        }
        // `[{SchedId, ActiveUs, TotalUs}]` when measurement is enabled;
        // `undefined` otherwise.
        //
        // OTP: `statistics(scheduler_wall_time)` returns `undefined` when the
        // feature is disabled (default), or a list of 3-tuples when enabled.
        // Each tuple is `{pos_integer(), non_neg_integer(), non_neg_integer()}`:
        // scheduler-id (1-based), active microseconds, total microseconds.
        //
        // DREAM has one scheduler; returns a single-element list.
        //
        // OTP source: `erts/preloaded/src/erlang.erl::statistics/1` ->
        // `gather_sched_wall_time_result`; underlying data from
        // `erts/emulator/beam/erl_process.c::erts_get_sched_wall_time`.
        "scheduler_wall_time" | "scheduler_wall_time_all" => {
            use std::sync::atomic::Ordering;
            let vm = dreamvm_bif_erlang::vm_registries::current_or_fallback();
            if !vm.wall_time_enabled.load(Ordering::Relaxed) {
                return Some(atom("undefined"));
            }
            let active = vm.active_us.load(Ordering::Relaxed) as i64;
            let total = vm.total_us.load(Ordering::Relaxed) as i64;
            // `{1, ActiveUs, TotalUs}` -- scheduler-id 1, single scheduler.
            let entry = tuple(vec![int(1), int(active), int(total)]);
            Some(Term::cons(entry, Term::nil()))
        }
        // microstate accounting: per-scheduler thread-state timing.
        //
        // Returns `undefined` when msacc is disabled (OTP's default), else a
        // list of one `#{type=>scheduler, id=>Id, counters=>#{State=>Ns,...}}`
        // map per scheduler that has accumulated time. The flag is toggled by
        // `erlang:system_flag(microstate_accounting, true|false|reset)`; the
        // scheduler slot loop accumulates the counters (see
        // `dreamvm_bif_erlang::msacc` for the faithful state subset).
        //
        // OTP source: `erl_bif_info.c::statistics_1` (`am_microstate_accounting`)
        // -> `erts_msacc_gather`.
        "microstate_accounting" => Some(dreamvm_bif_erlang::msacc::statistics_result()),

        // `{N1, N2, ...}` -- run queue lengths as a TUPLE (one element per run queue).
        //
        // OTP 29.0.1 probe: erlang:statistics(run_queues) ->
        //   {1,0,0,...,0}  -- a tuple with 34 elements on a 32-core machine
        //   (32 normal + 1 dirty-cpu + 1 dirty-io per the scheduler layout).
        // OTP source: statistics_1:4301 (ERTS_IS_ATOM_STR "run_queues").
        //
        // DISTINCT from `run_queue` (scalar total) and `run_queue_lengths` (list).
        // This is a hidden key (not in public OTP docs) used by internal ERTS tools.
        //
        // DREAM is single-scheduler: return a 1-tuple {N} where N is the current
        // run queue length proxy (process table length). This is consistent with the
        // single-scheduler model and gives tools a valid non-empty tuple to iterate.
        "run_queues" => {
            let n = ctx.table.len() as i64;
            Some(tuple(vec![int(n)]))
        }

        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_bif_erlang::ProcessBifTable;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::{ReprView, Term};
    use std::sync::Arc;

    use crate::ProcessBifCtx;

    fn make_atom_table() -> dreamvm_atom_table::AtomTable {
        dreamvm_atom_table::AtomTable::default()
    }

    fn stats(key: &str) -> Option<Term> {
        let atom_table = Arc::new(make_atom_table());
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let _pid = process_table.spawn(SpawnOpts::default());
        let process_bif_table = ProcessBifTable::new();
        let ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        super::statistics_value(key, &ctx)
    }

    // MS-1: statistics(run_queues) -- MISSING key; OTP returns a tuple.
    //
    // OTP 29.0.1 probe: erlang:statistics(run_queues) ->
    //   {1,0,0,...} -- a tuple with one element per run queue.
    // OTP source: statistics_1:4301 (ERTS_IS_ATOM_STR "run_queues").
    // DISTINCT from run_queue (scalar integer) and run_queue_lengths (list).
    // With DREAM single-scheduler, return a 1-tuple {N} where N = run queue length.
    #[test]
    fn statistics_run_queues_returns_tuple() {
        let t = stats("run_queues").expect(
            "statistics(run_queues) must return Some (OTP statistics_1:4301 returns a tuple)",
        );
        match t.view() {
            ReprView::Tuple(elems) => {
                assert!(
                    !elems.is_empty(),
                    "statistics(run_queues) tuple must have at least 1 element"
                );
                for (i, elem) in elems.iter().enumerate() {
                    assert!(
                        matches!(elem.view(), ReprView::Int(_)),
                        "statistics(run_queues) tuple element {i} must be integer, got {:?}",
                        elem
                    );
                }
            }
            other => panic!(
                "statistics(run_queues) must return a tuple (OTP returns {{N1,N2,...}}); \
                 got {other:?}"
            ),
        }
    }
}
