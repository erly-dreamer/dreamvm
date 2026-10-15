# Scheduler performance candidates

## Separate branch for monitor-only post-GC heap observation

**Idea:** In `run_loop/mod.rs`, skip the monitor-only `heap_scope.observation()`
when `gc_did_run` is false, keeping its original collecting position before
`complete_running_selected_system_gc`. Leave the existing completion branch
and all pre-GC/max-heap observations unchanged. A test-only compile-time flag
selects this private peer; ordinary production remains the original baseline.

**Verdict:** inconclusive. The target short-yielding jobs show no qualified
CPU/cycle improvement, despite about 0.36% fewer instructions. Compute costs
+1.731%/+0.711% CPU for one/four owners. Delete this separate-guard peer;
this does not reject a different implementation sharing the existing branch.
No fixed minimum gain or cold-path exclusion is involved.

**Evidence:** Measured on 2026-10-15 against the current scheduler after the
empty-autoload and rooted-service/PID cleanup. Intel Core Ultra 9 285HX/Linux,
pinned CPU2 or physical CPUs2–5, ordinary default-release System-allocator
libtest builds. Seven alternating A/A pairs precede seven alternating A/B
pairs. CPU is wait4 child user+system time; instructions/cycles are userspace
counters including the common launcher. Host/background snapshots and ranges
are retained; no builds ran during timing. Real one/four wired scheduler
owners run committed BEAM fixtures via `run_entry`, with setup, module loading,
spawn/result checks and final-owner teardown included. Tail is one compute
job per owner; yield repeats short yielding processes; allocation repeatedly
builds a live 20000-element list; self-GC repeatedly runs an explicit minor
collection. Allocation8/four owners means two fixture jobs per owner, not a
long-running application sample. Exact results and slot digests agree.

| Work | Total | Owners | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| tail | 1048576 | 1 | -0.002 | +0.424 | +1.731 | +0.188 |
| tail | 1048576 | 4 | +0.000 | +0.649 | +0.711 | -0.281 |
| yield | 4096 | 1 | -0.370 | -0.064 | -0.013 | +0.487 |
| yield | 4096 | 4 | -0.363 | +0.796 | -0.178 | +1.773 |
| allocate | 8 | 1 | -0.000 | +0.185 | +0.084 | -0.252 |
| allocate | 8 | 4 | +0.010 | +0.141 | -0.098 | -2.055 |
| self-gc | 1024 | 1 | -0.169 | -0.204 | -0.171 | +0.077 |
| self-gc | 1024 | 4 | -0.155 | -0.261 | -0.775 | +1.545 |

Build each peer with
`cargo test -p dreamvm-sched --release --lib --no-run --message-format=json`;
only the private peer has `DREAM_HEAP_MONITOR_ONLY_GC=1` at compile time.
Run the frozen executable with `--ignored --exact
run_loop::module_load::heap_monitor_perf::fixed_work --nocapture`, setting
`DREAM_HEAP_MONITOR_WORK`, `DREAM_HEAP_MONITOR_TOTAL` and
`DREAM_HEAP_MONITOR_CPUS` from the table. The maintained
`scripts/perf-fixed-compare.py --task-cpu wait4-total` runner supplies the
pinned A/A and A/B comparisons. Feature-enabled coverage separately proves
noncollecting target slots and actual collecting controls; timed binaries
have no test-observability feature. Integration-library monitor consumers are
not covered by the test-only selector.

**Source:** The original capture block becomes the following; every existing
consumer is gated by `gc_did_run`, so fallback zeros are unused.

```rust
if gc_did_run {
    let observation = heap_scope.observation();
    gc_heap_young = observation.young_len;
    gc_heap_old = observation.old_len;
} else {
    gc_heap_young = 0;
    gc_heap_old = 0;
}
```

**Reopen when:** A changed compiler/layout or a different representative
consumer establishes a real CPU/cycle benefit for this separate guard. A
branch-sharing shape is a distinct candidate and requires its own comparison.
