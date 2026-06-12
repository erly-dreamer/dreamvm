# Substrate-progress measurement -- cumulative effect (2026-06-12)

A re-run of both perf oracles on current `main` HEAD to QUANTIFY the
cumulative effect of the substrate optimizations that landed this session
versus the 2026-06-12 baselines. This is a measurement-only document: no
source was changed; only the release binary was built and the two
harnesses (`scripts/perf-throughput.sh`, `scripts/perf-spawn-rss.sh`) were
run.

Every number below is from an actual harness run on this host. No
fabricated numbers. The throughput harness equality-checks DREAM against
`erl` on every workload (it fails loud on a mismatch) -- all five workloads
produced identical results on both VMs across every run. No correctness
bug; the gaps are pure performance.

## What landed (the changes being measured)

Measured at HEAD `75b02cd5` (`docs(adr): 0013 narrow Term representation`).
The substrate work in the measured tree, newest-first:

- **A1 -- hoist `cur_module` Arc clone out of per-instruction dispatch**
  (`perf(interp): hoist cur_module Arc clone out of the per-instruction
  dispatch path`). Eliminates a per-instruction atomic RMW
  (Arc clone/drop) on the dispatch hot path -- ~24M atomic ops removed on
  fib(25). This is the change expected to move the fib / call-recursion
  ratio.
- **young-heap grow-on-demand** (`perf(gc): young heap grows on demand
  instead of eager 233-slot alloc`). Each process no longer eagerly
  allocates a 233-slot young heap at spawn; it grows on demand. ~4 kB/proc
  memory.
- **Task.module -> Arc** (the Arc-wrapping that A1 builds on). ~30 kB/proc
  memory by sharing the module table per task rather than per-process
  copies.

(NOTE on parallelism: A2 inline-arithmetic and the Environment-field
decomposition chunks were landing in PARALLEL while these measurements
ran. `5aedd3c8 refactor(sched): Environment scalar fields to
atomics/RwLock (decomposition chunk 2)` IS in the measured HEAD; the A2
inline-arithmetic work is NOT yet at this HEAD. This doc measures HEAD
`75b02cd5` as it stood -- it does not wait for A2.)

## Environment

- Date: 2026-06-12
- HEAD: `75b02cd5` on `main` (via worktree branch `agent-slot-3` at
  current main HEAD).
- Host: Linux x86_64, 32 logical CPUs (shared dev box, NOT quiesced --
  same caveat as the baseline docs).
- **CONTENTION CAVEAT (important).** These measurements were taken while
  3 sibling agents were actively building / benching. Load average during
  the runs ranged from ~4 to ~10 (15-min avg ~8-9 throughout). This is the
  noisiest possible measurement condition. To compensate: throughput was
  run at REPS=11 (median of 11 timed runs, 1 warm-up discarded) and
  repeated 3x; RSS was run 2x. Per-workload confidence is annotated below.
- DREAM: release build of `dreamvm-cli` (`cargo build --release -p
  dreamvm-cli`), driven via the `dream run <beam> <m:f/a> <args>` headless
  path. Single-scheduler, same as the baseline.
- C BEAM oracle: mise-pinned `erl`, OTP 29.0.1.
- Fixtures: the committed `.beam` files at
  `crates/dreamvm-test-fixtures/fixtures/` -- the SAME bytes both VMs load.

Methodology is unchanged from the baseline docs (startup-floor subtraction
on the DREAM side, in-process `erlang:monotonic_time` on the erl side; the
ratio is on COMPUTE, not raw wall-clock). See
`perf-throughput-2026-06-12.md` and `perf-spawn-rss-2026-06-12.md` for the
full method writeups.

## 1. Throughput -- before / after

Baseline = the "New exact ratios (REPS=7)" table in
`perf-throughput-2026-06-12.md` (the in-process-timer exact ratios, which
are the current-method numbers; the earlier `[C-floor]` lower-bound table
is superseded there too).

Three REPS=11 runs at HEAD `75b02cd5`. DREAM compute (D-cmp) is the stable
signal -- it is well above DREAM's ~3.5 ms boot floor and barely moves run
to run. The *ratio* swings more than D-cmp because erl's C-cmp is tiny
(1.7-2.0 ms for ring, ~50-53 ms for fib) and jitters under contention, so
small absolute C-cmp noise moves the ratio by several x. Read D-cmp as the
DREAM-side truth and the ratio as "approximately N x, +/- contention".

DREAM D-cmp (ms), three runs:

| workload   | run 1   | run 2   | run 3   | median  | baseline D-cmp |
|------------|---------|---------|---------|---------|----------------|
| ring       |  176.16 |  173.52 |  175.31 |  175.31 |        198.85  |
| sieve      |  789.41 |  792.04 |  783.42 |  789.41 |        777.49  |
| factorial  |  452.32 |  443.10 |  434.43 |  443.10 |        433.76  |
| fib        | 5000.85 | 5058.25 | 4957.72 | 5000.85 |       6195.25  |
| gen_server |   32.45 |   31.11 |   29.13 |   31.11 |         32.25  |

Ratio (D-cmp / C-cmp), three runs vs the 2026-06-12 exact baseline:

| workload   | baseline ratio | run 1   | run 2   | run 3   | observed range  | verdict |
|------------|----------------|---------|---------|---------|-----------------|---------|
| factorial  |          0.68x |   0.71x |   0.68x |   0.68x | 0.68-0.71x      | PASS    |
| gen_server |         17.50x |  18.18x |  17.91x |  16.31x | ~16-18x         | FAIL    |
| ring       |         98.44x | 102.96x |  98.48x |  87.39x | ~87-103x        | FAIL    |
| fib        |        124.91x |  94.77x |  99.70x |  95.76x | **~95-100x**    | FAIL    |
| sieve      |       1512.63x | 1464.59x| 1442.70x| 1469.83x| ~1443-1470x     | FAIL    |

## 2. The fib headline -- did A1 move it?

**Yes.** This is the win A1 was aimed at, and it materialized end-to-end.

- DREAM fib(35) compute: **6195 ms -> ~5001 ms** (median of 3 runs;
  4958-5058 ms spread). That is a **~19% reduction in DREAM-side compute**
  on the plain call/recursion hot path -- a real, repeatable drop, not
  noise (the DREAM D-cmp barely moves across the three runs: 5001 / 5058 /
  4958 ms, a ~2% spread).
- C-BEAM-relative ratio: **125x -> ~95-100x** (the band is ~95x at the
  steadier erl C-cmp values, drifting toward 100x when erl's ~50 ms compute
  jitters down). Call it **fib improved from ~125x to ~97x (+/- ~5x from
  erl-side contention jitter)**.

This is consistent with the A1 agent's own micro-measurement (fib n25
~70 -> 37 ms, n30 ~654 -> 427 ms -- roughly a 1.5x speedup at small N,
attenuating at larger N where other dispatch costs dominate). At fib(35)
the end-to-end win is ~19% / ~1.24x, not the ~1.5x seen at n25-30: the
hoisted atomic RMW was a fixed fraction of per-instruction cost, so its
relative weight shrinks as the rest of the dispatch loop (which A1 did not
touch) accumulates. **The win is real and it shows up in the C-BEAM ratio,
but it does not close the gap** -- fib is still ~97x off C BEAM. A1
chipped the dispatch loop; the dispatch loop is still the dominant
bottleneck.

## 3. Memory -- per-idle-proc RSS, before / after

Two full-ladder runs of `scripts/perf-spawn-rss.sh` (N = 0, 1000, 10000),
both stable to 0.1 kB on the per-proc marginal.

| N        | DREAM VmHWM kB (run1 / run2) | DREAM marginal kB/proc | erl marginal kB/proc |
|----------|------------------------------|------------------------|----------------------|
| 0 (base) | 13848 / 13868                | --                     | --                   |
| 1000     | 227752 / 227972              | 213.9 / 214.1          | 3.1 / 2.1            |
| 10000    | 2152544 / 2153888            | 213.9 / 214.0          | 2.5 / 2.4            |

- **DREAM per-proc marginal at N=10k: ~214.0 kB** (213.9-214.0 across two
  runs; the N=1000 and N=10000 marginals agree exactly, confirming a clean
  linear measurement -- all 10k procs were alive during the sample window).
- **Baseline (2026-06-12): 248.3 kB/proc.**
- **Delta: 248.3 -> 214.0 kB/proc = -34.3 kB/proc, a ~13.8% reduction.**
- Total RSS at N=10k: **2496 MB -> 2152 MB** (-344 MB, ~14% less for a
  10k-idle-process VM).
- C BEAM marginal unchanged at ~2.4 kB/proc. The DREAM/erl per-proc gap
  narrows from ~103x to ~86x (still a TRIGGER-CONFIRMED gap for the
  X-register-file-scale CONTINGENT item).

The 214.0 kB figure lands exactly on the "post young-heap 214.1 kB"
intermediate number the session noted -- i.e. the full cumulative effect of
Task.module->Arc (~30 kB expected) plus young-heap grow-on-demand (~4 kB
expected) is fully captured here. Observed -34.3 kB vs the ~34 kB the two
changes were each estimated to save: **the memory wins materialized
essentially as predicted, no page-rounding loss** (these are large
per-proc allocations -- tens of kB -- so they are well above page-rounding
granularity and the savings pass straight through to VmHWM).

## 4. Honest assessment -- which wins materialized end-to-end

| change | target | predicted | end-to-end result | materialized? |
|--------|--------|-----------|-------------------|----------------|
| A1 (hoist cur_module Arc clone) | fib / call-recursion compute | faster dispatch | fib D-cmp 6195 -> ~5001 ms (-19%), ratio 125x -> ~97x | **YES -- real, repeatable, shows in the C-BEAM ratio** |
| Task.module -> Arc | ~30 kB/proc | -30 kB/proc | part of the -34.3 kB/proc total | **YES** |
| young-heap grow-on-demand | ~4 kB/proc | -4 kB/proc | part of the -34.3 kB/proc total | **YES** |

What did NOT move (and why that's expected):

- **factorial (0.68x), sieve (~1450x), gen_server (~17x)** are essentially
  unchanged vs baseline. None of the three landed changes targets the
  bignum-multiply path (factorial), the list-allocation path (sieve), or
  the behaviour-call message-passing loop's dominant cost (gen_server);
  the small run-to-run wiggle on these is contention noise, not a regression
  or a win. factorial's tiny apparent improvement (433.76 -> 443.10 ms
  D-cmp, i.e. slightly *slower*) is within run-to-run noise -- treat
  factorial as flat.

- **ring (~87-103x)** straddles the baseline 98.44x. There is no
  clear ring delta from these changes -- the band brackets the baseline.
  A1 touches dispatch, which ring exercises, but ring's dominant cost is
  spawn/schedule, not the per-instruction dispatch atomic. Call ring
  **unchanged within noise**.

The headline: **the one targeted compute win (A1 on fib) materialized in
the end-to-end C-BEAM ratio (~125x -> ~97x), and both memory wins
materialized in full (~248 -> ~214 kB/proc).** The other four throughput
workloads were not targeted by this batch and did not move -- consistent
with the changes' stated scope. Cumulative throughput improvement is
concentrated entirely on fib/call-recursion (~19% DREAM-side); cumulative
memory improvement is ~14% per idle proc across the board.

## 5. Confidence / caveats

- **High confidence**: the memory delta (214.0 vs 248.3 kB/proc) -- two
  runs agree to 0.1 kB, N=1000 and N=10000 marginals agree, and the figure
  matches the independently-noted intermediate measurement. Page-rounding
  is not a factor at this allocation size.
- **High confidence**: the fib DREAM-side compute drop (~6195 -> ~5001 ms,
  ~2% run-to-run spread). The DREAM number is steady; A1 moved it.
- **Medium confidence on the exact fib RATIO** (~95-100x): the erl-side
  C-cmp (~50-53 ms) jitters under the sibling-agent contention, which moves
  the ratio by ~5x without DREAM changing. The direction and magnitude
  (~125x -> ~97x, roughly -20%) are solid; the precise ratio is +/- ~5x.
- **The ring ratio (~87-103x) is the noisiest row** -- erl's ring C-cmp is
  the smallest absolute compute (~1.7-2.0 ms), so contention jitter there
  dominates the ratio. No reliable ring delta can be claimed from this
  batch; report ring as flat within noise.
- All five workloads passed the correctness equality check against `erl`
  on every run. No harness failures, no sampling-window misses, no
  build/disk/ENOSPC issues on this slot.

## How to re-run

```bash
DREAM_BIN=<release-build> REPS=11 bash scripts/perf-throughput.sh
DREAM_BIN=<release-build> bash scripts/perf-spawn-rss.sh
```

Both are intentionally out of `just preflight` / CI (external OTP
toolchain, backgrounded processes, tens of seconds), the same discipline
as the baseline docs.

## Cross-references

- Baseline throughput: `docs/process/perf-throughput-2026-06-12.md`
  (factorial 0.68x, gen_server 17.5x, ring 98x, fib 125x, sieve 1513x).
- Baseline RSS: `docs/process/perf-spawn-rss-2026-06-12.md` (248.3 kB/proc
  at N=10k; X-register-file-scale CONTINGENT trigger CONFIRMED).
- Measured commits: A1 (`perf(interp): hoist cur_module Arc clone out of
  the per-instruction dispatch path`), young-heap (`perf(gc): young heap
  grows on demand instead of eager 233-slot alloc`), and the
  Task.module->Arc wrapping A1 builds on.
