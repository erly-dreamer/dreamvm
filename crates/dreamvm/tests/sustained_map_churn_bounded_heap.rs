//! Sustained real-workload regression probe: a long-running gen_server-style
//! accumulator that grows and churns a map across thousands of iterations must
//! run in BOUNDED heap and bounded time.
//!
//! ## Why this exists
//!
//! Three fixes landed on the substrate that together govern the memory profile
//! of a real Phoenix / OTP server process (a `gen_server` whose `State` is a map
//! it mutates on every `handle_call`):
//!
//! 1. **`maps:put/3` + siblings are persistent O(log n)** (perf: make maps:put
//!    persistent). Previously a `put` deep-copied the whole HAMT -> O(n) per
//!    put, O(n^2) to build an n-entry map by repeated puts.
//! 2. **Map-update opcodes stop deep-copying the whole HAMT** (interp fix). The
//!    `update_map_assoc` / `update_map_exact` bytecode path had the same O(n)
//!    copy-on-write blowup that `escript`/`erl_eval` hammered.
//! 3. **The generational GC bounds the old generation for a long-running
//!    allocator** (gc fix). Before, a process that allocated steadily and let
//!    the data die young could grow its old gen without bound because the
//!    major-GC trigger never fired on the right signal -> RSS climbed until the
//!    10GB watchdog reaped the daemon.
//!
//! A process that builds a map to `MAP_SIZE` entries, then on each of
//! `ITERATIONS` rounds rewrites every value (`maps:update`), inserts+removes a
//! churn key (`maps:put` / `maps:remove`), and discards the previous map, is the
//! minimal shape that exercises all three. The OLD behaviour: heap (and RSS)
//! grow with `ITERATIONS` (unbounded old gen) and the per-round cost grows with
//! `MAP_SIZE` (O(n) copy). The FIXED behaviour: peak `total_heap_size` is a
//! function of `MAP_SIZE` ALONE, flat across iteration count, and wall time is
//! linear in `ITERATIONS * log(MAP_SIZE)`.
//!
//! ## What the probe asserts (the regression bound)
//!
//! The fixture returns `{Sum, PeakHeapWords}` where `PeakHeapWords` is the max
//! `total_heap_size` (process_info) observed across the run. The test:
//!
//! - runs the churn loop for a SHORT horizon and a LONG horizon (10x more
//!   iterations over the same map size), and
//! - asserts the LONG-horizon peak heap is NOT materially larger than the
//!   SHORT-horizon peak (within a slack factor). A leaked old gen or an O(n)
//!   copy-on-write would make the long run's peak grow with iteration count;
//!   the bound catches that regression.
//!
//! It also asserts both runs complete (correct `Sum`) within the slot budget,
//! which catches an O(n^2) per-iteration blowup (the run would not finish).
//!
//! Real `.beam` bytecode compiled with the pinned OTP `erlc` -- no mocks (ADR
//! 0008). Skips clean when the pinned toolchain is absent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::{Term as EtfTerm, term_to_i64};

// Map size and iteration horizons. Deliberately MODEST -- enough to observe a
// flat-vs-growing heap signal, not a millions-of-ops stress run (the goal is
// bounded behaviour, not a throughput number).
//
// The horizons are tuned so the full SHORT+LONG probe fits inside the nextest
// slow-timeout cap (60 s) even under parallel-suite CPU contention: at
// MAP_SIZE=2000 the interpreter spends ~15 ms per churn iteration, so
// ITERS_LONG=500 (10x ITERS_SHORT) keeps the LONG run under ~10 s isolated
// and leaves ample slack for parallel load. The regression signal is
// unaffected: a leaked old gen or an O(n) copy-on-write scales the peak heap
// with the LONG/SHORT ratio, so a 10x ratio against the 1.5x bound is still
// an unambiguous catch.
const MAP_SIZE: i64 = 2_000;
const ITERS_SHORT: i64 = 50;
const ITERS_LONG: i64 = 500;

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

/// Drive the scheduler until `entry` exits, returning its exit value.
fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<EtfTerm, String> {
    #[cfg(feature = "test-observability")]
    dreamvm_interp::map_update_observation::reset_map_update_observation();
    // Bound both slots and wall time so a selected wait or slow continuation
    // reports its scheduler state before nextest's test timeout fires.
    let started = Instant::now();
    let deadline = Duration::from_secs(20);
    let mut parked_ms = 0u32;
    let mut waiting = 0u64;
    let mut resident_action_wait = 0u64;
    let mut yielded = 0u64;
    let mut first_drain = None;
    for slot in 0..50_000_000u64 {
        if slot & 1023 == 0 && started.elapsed() >= deadline {
            #[cfg(feature = "test-observability")]
            {
                use dreamvm_interp::map_update_observation::{
                    MapUpdateBackend, MapUpdateOperation, MapUpdateOutcome, MapUpdateSource,
                    take_map_update_observation,
                };
                let observation = take_map_update_observation();
                for operation in [MapUpdateOperation::Assoc, MapUpdateOperation::Exact] {
                    for source in [MapUpdateSource::Flat, MapUpdateSource::Hamt] {
                        let row = observation.site(MapUpdateBackend::Interpreter, operation, source);
                        eprintln!(
                            "map-progress {operation:?}/{source:?}: attempts={} completed={} aborted={} max_entries={}",
                            row.attempts(),
                            row.outcomes(MapUpdateOutcome::Completed),
                            row.outcomes(MapUpdateOutcome::Aborted),
                            row.max_source_entries(),
                        );
                    }
                }
            }
            return Err(format!(
                "entry exceeded {deadline:?} at slot {slot}; waiting={waiting}, \
                 resident_action_wait={resident_action_wait}, yielded={yielded}, \
                 first_drain={first_drain:?}"
            ));
        }
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                first_drain
                    .get_or_insert_with(|| (slot, started.elapsed(), sched.has_pending_traps()));
                // A trap in flight (offloaded module load) leaves the run queue
                // empty while work is still outstanding; that is not the
                // "drained before completing" this is looking for.
                if parked_ms < 5_000 && sched.park_for_pending_trap(1) {
                    parked_ms += 1;
                    continue;
                }
                return Err(format!(
                    "scheduler drained before entry completed at slot {slot}; \
                     waiting={waiting}, resident_action_wait={resident_action_wait}, \
                     yielded={yielded}, first_drain={first_drain:?}, \
                     pending_traps_now={}",
                    sched.has_pending_traps()
                ));
            }
            RunResult::Waiting(_) => waiting += 1,
            RunResult::ResidentActionWait(_) => resident_action_wait += 1,
            RunResult::Yielded(_) => yielded += 1,
            _ => {}
        }
    }
    Err(format!(
        "entry did not complete within the slot budget; waiting={waiting}, \
         resident_action_wait={resident_action_wait}, yielded={yielded}, \
         first_drain={first_drain:?}"
    ))
}

fn build_sched(
    dir: &Path,
) -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    let bytes = std::fs::read(dir.join("churn_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse probe");
    let module: DreamModule = lower(&repr, &dreamvm::build_bif_table()).expect("lower probe");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");
    (sched, module)
}

/// Spawn `run/2(MapSize, Iterations)` and drive it to exit, returning the
/// `{Sum, PeakHeapWords}` tuple as `(i64, i64)`.
fn run_probe(dir: &Path, map_size: i64, iters: i64) -> Result<(i64, i64), String> {
    let (mut sched, module) = build_sched(dir);
    let f = sched.atom_table().intern("run").expect("intern run");
    let entry_point = sched
        .prepare_selected_direct_entry(
            f,
            &[
                EtfTerm::Integer(i32::try_from(map_size).expect("bounded map size")),
                EtfTerm::Integer(i32::try_from(iters).expect("bounded iteration count")),
            ],
        )
        .expect("prepare churn entry");
    let entry = sched.spawn_activated_module(module, entry_point, SpawnOpts::default());
    let value = drive_to_exit(&mut sched, &entry)?;
    as_pair(&value).ok_or_else(|| format!("expected {{Sum, PeakHeap}} tuple, got {value:?}"))
}

fn as_pair(value: &EtfTerm) -> Option<(i64, i64)> {
    match value {
        EtfTerm::Tuple(elems) if elems.len() == 2 => {
            let a = term_to_i64(&elems[0])?;
            let b = term_to_i64(&elems[1])?;
            Some((a, b))
        }
        _ => None,
    }
}

/// Read this OS process's resident set size in KiB (Linux `/proc/self/statm`,
/// field 2 = resident pages). Best-effort; returns 0 if unavailable.
fn rss_kib() -> u64 {
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let pages: u64 = statm
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let page_kib = 4; // 4 KiB pages on this host.
    pages * page_kib
}

#[test]
fn sustained_map_churn_runs_in_bounded_heap() {
    let erlc = match OtpInstallation::discover().and_then(|otp| otp.executable("erlc")) {
        Ok(erlc) => erlc,
        Err(error) => {
            eprintln!("SKIP sustained_map_churn_bounded_heap: {error}");
            return;
        }
    };

    let dir = unique_tmpdir("sustained-map-churn");

    // A gen_server-style accumulator: build a MapSize-entry map, then on each
    // round rewrite every value (maps:update on existing keys), insert+remove a
    // churn key (maps:put / maps:remove), fold a running sum out of it, and
    // discard the previous map. Track the peak total_heap_size across the run.
    //
    // build_map/2 grows the map by repeated maps:put -- exactly the path the
    // O(n^2) -> O(log n) fix targets. churn/3 rewrites via maps:update -- the
    // update-map-opcode copy-on-write fix path. Discarding the prior map every
    // round, with the data dying young, is the allocator shape the GC old-gen
    // bound governs.
    compile(
        &erlc,
        &dir,
        "churn_probe",
        // Uses ONLY native maps BIFs (put/3, update/3, remove/2, keys/1,
        // values/1, size/1) plus list recursion -- no maps:fold/maps:map
        // stdlib body, so the bare in-process scheduler needs no extra module
        // on its code path. put/update/remove are exactly the persistent /
        // copy-on-write paths the three fixes touch.
        "-module(churn_probe).\n\
         -export([run/2]).\n\
         \n\
         run(MapSize, Iters) ->\n\
             M0 = build_map(MapSize, #{}),\n\
             {Sum, Peak} = loop(Iters, M0, peak()),\n\
             {Sum, Peak}.\n\
         \n\
         build_map(0, M) -> M;\n\
         build_map(N, M) -> build_map(N - 1, maps:put(N, N * 2, M)).\n\
         \n\
         loop(0, M, Peak) ->\n\
             %% Sum every value to force the map live + a deterministic result.\n\
             Sum = sum_list(maps:values(M), 0),\n\
             {Sum, Peak};\n\
         loop(N, M, Peak) ->\n\
             %% Rewrite every value: maps:update over existing keys (the\n\
             %% update-map-opcode / persistent-update path).\n\
             M1 = churn(maps:keys(M), M, N),\n\
             %% Insert then remove a churn key so each round allocates a fresh\n\
             %% map that immediately dies, stressing the young-gen / old-gen\n\
             %% boundary the GC fix bounds.\n\
             M2 = maps:remove(churn_key, maps:put(churn_key, N, M1)),\n\
             loop(N - 1, M2, max(Peak, peak())).\n\
         \n\
         churn([], M, _N) -> M;\n\
         churn([K | Ks], M, N) ->\n\
             churn(Ks, maps:update(K, K + N, M), N).\n\
         \n\
         sum_list([], A) -> A;\n\
         sum_list([V | Vs], A) -> sum_list(Vs, A + V).\n\
         \n\
         peak() ->\n\
             {total_heap_size, H} = process_info(self(), total_heap_size),\n\
             H.\n",
    );

    let rss_before = rss_kib();

    // SHORT horizon: establishes the baseline peak heap for this map size.
    let t_short = std::time::Instant::now();
    let (sum_short, peak_short) = run_probe(&dir, MAP_SIZE, ITERS_SHORT)
        .unwrap_or_else(|e| panic!("short-horizon churn run failed: {e}"));
    let dur_short = t_short.elapsed();
    let rss_after_short = rss_kib();

    // LONG horizon: 10x the iterations over the SAME map size. If the old gen
    // leaks or maps:put copies, the peak heap grows with iteration count.
    let t_long = std::time::Instant::now();
    let (sum_long, peak_long) = run_probe(&dir, MAP_SIZE, ITERS_LONG)
        .unwrap_or_else(|e| panic!("long-horizon churn run failed: {e}"));
    let dur_long = t_long.elapsed();
    let rss_after_long = rss_kib();

    // Correctness: the final sum is independent of iteration count. The last
    // churn round is `loop(1, ...)`, which rewrites every key K to K + 1 (and
    // the churn_key put/remove nets to nothing), so the surviving values are
    // K + 1 for K in 1..MapSize regardless of how many rounds ran.
    let expected_sum: i64 = (1..=MAP_SIZE).map(|k| k + 1).sum();
    assert_eq!(
        sum_short, expected_sum,
        "short-horizon sum mismatch: the churn loop did not rewrite every key"
    );
    assert_eq!(
        sum_long, expected_sum,
        "long-horizon sum mismatch: the churn loop did not rewrite every key"
    );

    // The regression bound: 10x the iterations must NOT materially grow the
    // peak process heap. A leaked old gen or an O(n) copy-on-write would make
    // peak_long scale with ITERS_LONG / ITERS_SHORT (~10x). Allow generous
    // slack (1.5x) for GC timing jitter -- the regression signal is ~10x, so a
    // 1.5x bound is unambiguous.
    let bound = peak_short + peak_short / 2;
    assert!(
        peak_long <= bound,
        "BOUNDED-HEAP REGRESSION: long-horizon ({ITERS_LONG} iters) peak heap {peak_long} words \
         exceeds 1.5x the short-horizon ({ITERS_SHORT} iters) peak {peak_short} words (bound \
         {bound}). The peak heap of a discard-state churn loop must be a function of MAP_SIZE \
         alone, flat across iteration count. Growth with iteration count means the GC old-gen \
         bound or the persistent-maps:put fix regressed."
    );

    eprintln!(
        "sustained_map_churn: map_size={MAP_SIZE} \
         short(iters={ITERS_SHORT}): peak_heap={peak_short} words, {:?}; \
         long(iters={ITERS_LONG}): peak_heap={peak_long} words, {:?}; \
         peak ratio={:.2}x; \
         RSS: before={rss_before}KiB after_short={rss_after_short}KiB after_long={rss_after_long}KiB",
        dur_short,
        dur_long,
        peak_long as f64 / peak_short.max(1) as f64,
    );

    let _ = std::fs::remove_dir_all(&dir);
}
