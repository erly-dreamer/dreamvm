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

    // Live per-normal-scheduler run-queue snapshot for
    // `run_queue{,_lengths{,_all}} / active_tasks{,_all} / total_* / run_queues`.
    // Each entry is `(run_queue_len, executing)` in scheduler-id order. The
    // scheduler pool installs the observer at startup (over the per-scheduler
    // crossbeam stealers + `AsyncBifVmState` cells); when no pool is installed
    // -- the synchronous no-runtime boot (escript / `dream_erl` / epp) and unit
    // tests -- we fall back to a quiescent single-scheduler snapshot: the
    // calling scheduler is executing THIS BIF, and nothing is queued.
    //
    // OTP list/tuple length = `erts_no_run_queues` (the FIXED total-scheduler
    // count, not the adjustable online count) plus the dirty run queues, so the
    // normal span uses `total_schedulers`.
    let run_queue_snapshot = || -> Vec<(u64, bool)> {
        use std::sync::atomic::Ordering;
        let vm = dreamvm_bif_erlang::vm_registries::current_or_fallback();
        if let Some(snap) = vm.run_queue_snapshot()
            && !snap.is_empty()
        {
            return snap;
        }
        let n = vm.total_schedulers.load(Ordering::Relaxed).max(1);
        let mut v = vec![(0u64, false); n];
        v[0].1 = true; // the calling scheduler is running this BIF.
        v
    };

    // Per-normal-scheduler run-queue lengths (waiting processes), one i64 per
    // scheduler in id order.
    let normal_lengths =
        |snap: &[(u64, bool)]| -> Vec<i64> { snap.iter().map(|&(len, _)| len as i64).collect() };
    // Per-normal-scheduler active-task counts: run-queue length plus 1 when the
    // scheduler is executing a process (OTP's `ERTS_RUNQ_FLG_EXEC` add-on).
    let normal_actives = |snap: &[(u64, bool)]| -> Vec<i64> {
        snap.iter()
            .map(|&(len, exec)| len as i64 + i64::from(exec))
            .collect()
    };
    // DREAM dispatches dirty-CPU / dirty-IO work to tokio blocking threads with
    // no tracked run-queue backlog, so the dirty slots always report 0 -- an
    // honest length for a queue DREAM does not maintain. OTP always emits them,
    // so appending `dirty` zeros preserves the list/tuple shape: the non-`_all`
    // keys carry 1 dirty-CPU slot, the `_all` keys 2 (dirty-CPU + dirty-IO), and
    // `run_queues` always both.
    let with_dirty = |mut vals: Vec<i64>, dirty: usize| -> Vec<i64> {
        vals.extend(std::iter::repeat_n(0i64, dirty));
        vals
    };
    let list_of = |vals: &[i64]| -> Term {
        let mut list = Term::nil();
        for &v in vals.iter().rev() {
            list = Term::cons(int(v), list);
        }
        list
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
        // `{{input, TotalBytesIn}, {output, TotalBytesOut}}` -- node-wide I/O
        // byte counters, summed over DREAM's two host-byte sources.
        //
        // OTP: `erl_bif_info.c::statistics_1` (`am_io` arm) sums the global
        // `bytes_in` / `bytes_out` aggregates -- every byte that crossed the
        // port I/O layer. DREAM splits that flow across three chokepoints, all
        // summed here:
        //
        //   1. `dreamvm_port::io_accounting::totals()` -- bytes through the
        //      port driver layer: `port_command/2` output and port-message
        //      input (spawned ports, the `{fd, 0, 1}` console handshake port).
        //   2. The console (`standard_io` / `standard_error` / host stdin)
        //      byte counters on `VmRegistries` -- `io:format` / `io:put_chars`
        //      output via the raw `std::io::stdout`/`stderr` fast path (which
        //      bypasses the port driver), plus `prim_tty:read_nif` stdin input.
        //      Without this term a `-noshell` `io:format` -- the common case --
        //      left the output counter frozen at 0.
        //   3. the current VM's typed `IoAccounting` -- bytes
        //      through the `gen_tcp` / `gen_udp` sockets. In C BEAM these are
        //      `inet_drv` ports, so their wire bytes count toward
        //      `statistics(io)` (verified against a live OTP 29 oracle: a
        //      `gen_tcp:send` of N advances the output total by N). DREAM's
        //      native tokio sockets bypass the port layer, so `dreamvm-bif-inet`
        //      captures this VM-owned handle in each socket before send/recv
        //      completions move off the scheduler slot.
        //
        // The three sources are disjoint (a given byte takes exactly one path),
        // so summing does not double-count. Deliberately still NOT counted,
        // matching live OTP oracles: file I/O via the `file` BIFs (a 100 MB
        // `file:write` moves `statistics(io)` by 0 -- the `efile` NIF does not
        // touch the aggregates) and the modern `socket` NIF module
        // (`prim_socket`, which does not flow through `inet_drv`).
        "io" => {
            let (port_in, port_out) = dreamvm_port::io_accounting::totals();
            let vm = dreamvm_bif_erlang::vm_registries::current_or_fallback();
            let (con_in, con_out) = vm.io_byte_totals();
            let (sock_in, sock_out) = vm.io_accounting.totals();
            let input = tuple(vec![
                atom("input"),
                int((port_in + con_in + sock_in) as i64),
            ]);
            let output = tuple(vec![
                atom("output"),
                int((port_out + con_out + sock_out) as i64),
            ]);
            Some(tuple(vec![input, output]))
        }
        // `RunQueueLength` -- number of processes waiting in the scheduler run
        // queues (NOT the total process count).
        //
        // OTP: `erts/emulator/beam/bif.c::statistics_1` (`am_run_queue` arm)
        // calls `erts_runqs_to_read_count()` which walks all normal run queues
        // and sums the enqueued-process counts. This is the number of processes
        // WAITING to be scheduled, excluding the one currently executing.
        //
        // Prior bug: returned `process_table.len()` (total process count). With
        // 32 startup processes, this produced `{run_queue, 32}` and caused
        // `run_queue_lengths` to render as the charlist `" "` ([32] = ASCII
        // space), making `recon:node_stats` print a wrong value.
        //
        // DREAM single-scheduler: the currently-executing process is running,
        // not queued. Returning 0 is the correct proxy for a quiescent
        // single-scheduler node -- no contested run queue at the instant this BIF
        // is called (the calling process IS executing). The mathematical invariant
        // `run_queue == total_run_queue_lengths == lists:sum(run_queue_lengths)`
        // must hold: all three arms return 0 to keep it consistent.
        //
        // OTP source: `erts/preloaded/src/erlang.erl::statistics/1` spec
        // line 9390; `bif.c::statistics_1` (`am_run_queue`) ->
        // `erts_run_queues_len(NULL, 1, 0, 0)`: the sum of every normal + dirty-CPU
        // run-queue length. Equals `total_run_queue_lengths == sum(run_queue_lengths)`.
        // DREAM's dirty queues contribute 0, so this is the sum of the live
        // per-normal-scheduler queue depths.
        "run_queue" => {
            let snap = run_queue_snapshot();
            Some(int(normal_lengths(&snap).iter().sum()))
        }
        // `[RunQueueLength]` -- one entry per NORMAL scheduler followed by the
        // dirty run queues. OTP `bif.c::statistics_1` (`am_run_queue_lengths`):
        // the list length is `erts_no_run_queues + ERTS_NUM_DIRTY_CPU_RUNQS` for
        // the plain key and `+ ERTS_NUM_DIRTY_IO_RUNQS` for `_all` -- i.e. the
        // plain key ALREADY carries the single dirty-CPU slot (verified against a
        // live OTP 29 `+S 4` oracle: `run_queue_lengths` = a 5-element list, one
        // per normal scheduler + 1, `_all` = 6). Each entry is `rq->len` (waiting
        // processes; the executing one has been popped off the queue).
        // OTP spec: `statistics(run_queue_lengths) -> [non_neg_integer()]`.
        "run_queue_lengths" => {
            let snap = run_queue_snapshot();
            Some(list_of(&with_dirty(normal_lengths(&snap), 1)))
        }
        "run_queue_lengths_all" => {
            let snap = run_queue_snapshot();
            Some(list_of(&with_dirty(normal_lengths(&snap), 2)))
        }
        // `[ActiveTasks]` -- per NORMAL scheduler `rq->len + (executing ? 1 : 0)`,
        // followed by the dirty slots. OTP `bif.c::statistics_1`
        // (`am_active_tasks`) sets `incl_active_sched`, so a busy scheduler's
        // count is its queue depth plus one for the process it is running
        // (`run_queues_len_aux`, `ERTS_RUNQ_FLG_EXEC`). DREAM sources the
        // executing bit from each scheduler's `AsyncBifVmState` current pid. Same
        // dirty-slot shape as `run_queue_lengths` (plain = +1 dirty-CPU, `_all` =
        // +2). OTP spec: `statistics(active_tasks) -> [non_neg_integer()]`.
        "active_tasks" => {
            let snap = run_queue_snapshot();
            Some(list_of(&with_dirty(normal_actives(&snap), 1)))
        }
        "active_tasks_all" => {
            let snap = run_queue_snapshot();
            Some(list_of(&with_dirty(normal_actives(&snap), 2)))
        }
        // `ActiveTasks` total (scalar) -- sum of the per-scheduler active-task
        // counts (`sum(active_tasks)`). The dirty slots add 0. OTP spec:
        // `statistics(total_active_tasks) -> non_neg_integer()`.
        "total_active_tasks" | "total_active_tasks_all" => {
            let snap = run_queue_snapshot();
            Some(int(normal_actives(&snap).iter().sum()))
        }
        // `TotalRunQueueLengths` -- sum of the per-scheduler queue lengths
        // (`sum(run_queue_lengths)`), equal to `run_queue`. OTP spec:
        // `statistics(total_run_queue_lengths) -> non_neg_integer()`.
        "total_run_queue_lengths" | "total_run_queue_lengths_all" => {
            let snap = run_queue_snapshot();
            Some(int(normal_lengths(&snap).iter().sum()))
        }
        // `[{SchedId, ActiveUs, TotalUs}]` when measurement is enabled;
        // `undefined` otherwise.
        //
        // OTP: `statistics(scheduler_wall_time)` returns `undefined` when the
        // feature is disabled (default), or a list of 3-tuples when enabled.
        // Each tuple is `{pos_integer(), non_neg_integer(), non_neg_integer()}`:
        // scheduler-id (1-based), active microseconds, total microseconds.
        //
        // Delegates to the per-scheduler accessor (faithful at +S>1; the
        // single-scheduler N=1 default is the one-element list it returns).
        //
        // OTP source: `erts/preloaded/src/erlang.erl::statistics/1` ->
        // `gather_sched_wall_time_result`; underlying data from
        // `erts/emulator/beam/erl_process.c::erts_get_sched_wall_time`.
        "scheduler_wall_time" | "scheduler_wall_time_all" => {
            Some(dreamvm_bif_erlang::scheduler_wall_time::statistics_result())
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
        // OTP source: `erl_bif_info.c:4301` (`ERTS_IS_ATOM_STR "run_queues"`) ->
        // `erts_run_queues_len(qszs, 0, 0, 1)`: run-queue LENGTHS (not active
        // tasks) over `erts_no_run_queues + ERTS_NUM_DIRTY_RUNQS` queues -- i.e.
        // the `run_queue_lengths_all` list rendered as a tuple (normal + both
        // dirty queues). Verified against a live OTP 29 `+S 4` oracle:
        // `run_queues` = `{1,0,0,0,0,0}` (4 normal + dirty-CPU + dirty-IO), head
        // matching `run_queue_lengths` (1), not `active_tasks` (2).
        //
        // DISTINCT from `run_queue` (scalar total) and `run_queue_lengths` (list).
        // A hidden key (not in public OTP docs) used by internal ERTS tools;
        // `lists:sum(tuple_to_list(run_queues)) == total_run_queue_lengths_all`.
        "run_queues" => {
            let snap = run_queue_snapshot();
            Some(tuple(
                with_dirty(normal_lengths(&snap), 2)
                    .into_iter()
                    .map(int)
                    .collect(),
            ))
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

    /// Serialise every test that reads/writes the process-wide fallback
    /// run-queue observer or `total_schedulers`: they mutate a shared
    /// `current_or_fallback()` cell, so parallel runs would clobber each other.
    static RUN_QUEUE_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let _guard = RUN_QUEUE_GUARD.lock().unwrap_or_else(|e| e.into_inner());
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

    /// Extract `(In, Out)` from `statistics(io)`'s `{{input,In},{output,Out}}`.
    fn io_pair(t: &Term) -> (i64, i64) {
        let ReprView::Tuple(outer) = t.view() else {
            panic!("statistics(io) must be a 2-tuple, got {t:?}");
        };
        assert_eq!(outer.len(), 2, "statistics(io) outer arity");
        let take = |e: &Term| -> i64 {
            let ReprView::Tuple(p) = e.view() else {
                panic!("statistics(io) element must be a 2-tuple, got {e:?}");
            };
            match p[1].view() {
                ReprView::Int(n) => n,
                other => panic!("statistics(io) count must be an integer, got {other:?}"),
            }
        };
        (take(&outer[0]), take(&outer[1]))
    }

    /// `statistics(io)`'s output total includes the console (`io:format`) byte
    /// flow, not just port-driver bytes -- the v0.6 fix for the historical
    /// frozen `{{input,0},{output,0}}` on a `-noshell` `io:format`.
    ///
    /// DELTA-based (the absolute is VM-internal, not byte-matchable to C BEAM):
    /// the console counter the `io:format` host-write path feeds lives on
    /// `VmRegistries`; bumping it must be reflected in the summed `statistics(io)`
    /// output total. Off-slot the BIF reads the same process-wide fallback the
    /// bump targets, so the `>= N` delta holds (robust to sibling port traffic).
    #[test]
    fn statistics_io_includes_console_output_bytes() {
        let (_in_before, out_before) =
            io_pair(&stats("io").expect("statistics(io) must return Some"));

        let n = 64u64;
        dreamvm_bif_erlang::vm_registries::current_or_fallback().add_io_output(n);

        let (_in_after, out_after) =
            io_pair(&stats("io").expect("statistics(io) must return Some"));

        assert!(
            out_after - out_before >= n as i64,
            "statistics(io) output must include the console byte flow: \
             advanced by {} (expected >= {n}); the pre-fix path only summed port bytes",
            out_after - out_before
        );
    }

    #[test]
    fn statistics_io_includes_current_vm_socket_wire_bytes() {
        let (in_before, out_before) =
            io_pair(&stats("io").expect("statistics(io) must return Some"));
        let vm = dreamvm_bif_erlang::vm_registries::current_or_fallback();
        vm.io_accounting.record_input(37);
        vm.io_accounting.record_output(19);

        let (in_after, out_after) = io_pair(&stats("io").expect("statistics(io) must return Some"));
        assert!(in_after - in_before >= 37);
        assert!(out_after - out_before >= 19);
    }

    /// Decode a proper list of small integers into a `Vec<i64>`.
    fn list_ints(t: &Term) -> Vec<i64> {
        let mut out = Vec::new();
        let mut walk = t.clone();
        while let ReprView::Cons(h, tl) = walk.view() {
            match h.view() {
                ReprView::Int(n) => out.push(n),
                other => panic!("list element must be an integer, got {other:?}"),
            }
            let next = tl.clone();
            walk = next;
        }
        assert!(
            matches!(walk.view(), ReprView::Nil),
            "must be a proper (nil-terminated) list, got tail {:?}",
            walk
        );
        out
    }

    fn tuple_ints(t: &Term) -> Vec<i64> {
        match t.view() {
            ReprView::Tuple(elems) => elems
                .iter()
                .map(|e| match e.view() {
                    ReprView::Int(n) => n,
                    other => panic!("tuple element must be an integer, got {other:?}"),
                })
                .collect(),
            other => panic!("expected a tuple, got {other:?}"),
        }
    }

    fn scalar_int(t: &Term) -> i64 {
        match t.view() {
            ReprView::Int(n) => n,
            other => panic!("expected a scalar integer, got {other:?}"),
        }
    }

    /// The multi-scheduler `statistics/1` run-queue family: install a live
    /// observer for a synthetic 3-normal-scheduler pool and assert the OTP-29
    /// SHAPES + invariants byte-for-byte against a live `+S` oracle's structure:
    ///
    ///   - `run_queue_lengths`      -> N + 1 (one dirty-CPU slot)
    ///   - `run_queue_lengths_all`  -> N + 2 (dirty-CPU + dirty-IO)
    ///   - `active_tasks{,_all}`    -> same lengths, each >= the queue length
    ///   - `total_run_queue_lengths == sum(run_queue_lengths) == run_queue`
    ///   - `total_active_tasks == sum(active_tasks)`
    ///   - `run_queues` (tuple) == `run_queue_lengths_all` rendered as a tuple
    ///
    /// The synthetic snapshot: scheduler 1 has 2 queued + is executing, scheduler
    /// 2 has 3 queued idle, scheduler 3 empty idle. This mirrors an OTP `+S 3`
    /// gather where one scheduler is busy with a backlog.
    #[test]
    fn statistics_run_queue_family_shapes_and_invariants() {
        let _guard = RUN_QUEUE_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        // OTP list length uses the FIXED total-scheduler count, so pin it to N.
        let vm = dreamvm_bif_erlang::vm_registries::current_or_fallback();
        vm.total_schedulers
            .store(3, std::sync::atomic::Ordering::Relaxed);
        // (2 queued, executing), (3 queued, idle), (0 queued, idle).
        let snap = vec![(2u64, true), (3u64, false), (0u64, false)];
        vm.install_run_queue_observer(std::sync::Arc::new(move || snap.clone()));

        let rql = list_ints(&stats("run_queue_lengths").expect("Some"));
        let rql_all = list_ints(&stats("run_queue_lengths_all").expect("Some"));
        let at = list_ints(&stats("active_tasks").expect("Some"));
        let at_all = list_ints(&stats("active_tasks_all").expect("Some"));
        let trql = scalar_int(&stats("total_run_queue_lengths").expect("Some"));
        let tat = scalar_int(&stats("total_active_tasks").expect("Some"));
        let rq = scalar_int(&stats("run_queue").expect("Some"));
        let rqs = tuple_ints(&stats("run_queues").expect("Some"));

        // Shapes: N + 1 (dirty-CPU) and N + 2 (dirty-CPU + dirty-IO).
        assert_eq!(
            rql,
            vec![2, 3, 0, 0],
            "run_queue_lengths = normal + dirty-CPU"
        );
        assert_eq!(
            rql_all,
            vec![2, 3, 0, 0, 0],
            "run_queue_lengths_all = normal + dirty-CPU + dirty-IO"
        );
        // active = queue len + (executing ? 1 : 0); dirty slots 0.
        assert_eq!(at, vec![3, 3, 0, 0], "active_tasks adds the EXEC flag");
        assert_eq!(at_all, vec![3, 3, 0, 0, 0]);

        // Elementwise: active >= run-queue length.
        for (a, l) in at.iter().zip(rql.iter()) {
            assert!(
                a >= l,
                "active_tasks[{a}] must be >= run_queue_lengths[{l}]"
            );
        }

        // Sum invariants (byte-matched to a live oracle's arithmetic).
        assert_eq!(
            trql,
            rql.iter().sum::<i64>(),
            "total_run_queue_lengths == sum(rql)"
        );
        assert_eq!(rq, trql, "run_queue == total_run_queue_lengths");
        assert_eq!(
            tat,
            at.iter().sum::<i64>(),
            "total_active_tasks == sum(active_tasks)"
        );

        // run_queues is run_queue_lengths_all as a tuple.
        assert_eq!(
            rqs, rql_all,
            "run_queues tuple == run_queue_lengths_all list"
        );

        // All non-negative.
        assert!(rql.iter().chain(at.iter()).all(|&v| v >= 0));

        // Clean up the process-wide fallback so sibling tests see no observer.
        *vm.run_queue_observer.lock().unwrap() = None;
        vm.total_schedulers
            .store(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// With no pool observer installed (the synchronous no-runtime boot: escript
    /// / `dream_erl` / epp), `statistics/1` falls back to a quiescent
    /// single-scheduler snapshot: the calling scheduler is executing THIS BIF,
    /// nothing queued. The invariants still hold and the shapes stay OTP-faithful.
    #[test]
    fn statistics_run_queue_fallback_is_single_quiescent_scheduler() {
        let _guard = RUN_QUEUE_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        // Ensure no observer is installed for this assertion.
        let vm = dreamvm_bif_erlang::vm_registries::current_or_fallback();
        *vm.run_queue_observer.lock().unwrap() = None;
        vm.total_schedulers
            .store(1, std::sync::atomic::Ordering::Relaxed);

        let rql = list_ints(&stats("run_queue_lengths").expect("Some"));
        let at = list_ints(&stats("active_tasks").expect("Some"));
        let trql = scalar_int(&stats("total_run_queue_lengths").expect("Some"));
        let tat = scalar_int(&stats("total_active_tasks").expect("Some"));

        // N=1 normal + 1 dirty-CPU slot.
        assert_eq!(rql, vec![0, 0], "fallback: nothing queued");
        assert_eq!(
            at,
            vec![1, 0],
            "fallback: the calling scheduler is executing"
        );
        assert_eq!(trql, 0);
        assert_eq!(tat, 1);
    }
}
