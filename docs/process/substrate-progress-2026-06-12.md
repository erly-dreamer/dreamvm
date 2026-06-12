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

---

## Update 2: post-A2 + K3 (current main)

Re-run of both oracles on current `main` HEAD after two more substrate
changes landed on top of the Update-1 tree. Same method, same fixtures,
same release `dream run` path. No source changed; only the release binary
was rebuilt and the two harnesses re-run. All five throughput workloads
again produced identical results to `erl` on every run (correctness
equality check passed throughout) -- the gaps remain pure performance.

### What landed since Update 1 (the changes being measured)

- **A2 -- inline small-int arithmetic fast path** (`perf(interp): inline
  small-int arithmetic fast path in gc_bif dispatch`). Fast-paths the
  small-int `+ - * div rem` and the six comparisons directly in the
  `gc_bif` dispatch, skipping the generic BIF-table double-clone. The
  authoring agent's own micro-bench measured fib n25 -31.7%, n30 -33.6%,
  n35 -35.1% (on top of A1). This is the change expected to move fib hard.
- **K3 -- fire minor GC on heap pressure, not every slot** (`perf(gc):
  fire minor GC on heap pressure, not every slot`). Sieve minor-GC fires
  dropped 123 -> 8 (15.4x fewer). The authoring agent noted single-process
  sieve wall-clock was about the same (~0.78s) but the old per-slot gate
  spiked to 1.3-1.4s under contention while the new pressure-gated path
  stays stable.

### Environment

- Date: 2026-06-12.
- HEAD: current `main` (worktree branch `agent-slot-1`). A2
  (`perf(interp): inline small-int arithmetic fast path in gc_bif
  dispatch`) and K3 (`perf(gc): fire minor GC on heap pressure, not every
  slot`) are both in the measured tree, on top of the Update-1 changes.
- Host: Linux x86_64, 32 logical CPUs (shared dev box, NOT quiesced).
- **CONTENTION CAVEAT (important).** Heavy parallel-agent contention
  throughout. Load average during the *throughput* runs was ~8.5-9.7
  (15-min avg ~8.9). Load *fell* to ~2-3 by the time the RSS runs ran
  (siblings drained). To compensate: throughput was run at REPS=11 (median
  of 11 timed runs, 1 warm-up discarded), three times; RSS twice. Per-row
  confidence is annotated below.
- DREAM: release build of `dreamvm-cli`. C BEAM: mise-pinned `erl`, OTP
  29.0.1. Fixtures: committed `.beam` files (same bytes both VMs load).
- DREAM start-up floor measured at 3.49 ms this session (subtracted from
  D-cmp); erl uses an in-process `monotonic_time` compute timer.

### 1. Throughput -- cumulative vs the original 2026-06-12 baseline

Three REPS=11 runs at current HEAD. As in Update 1, DREAM compute (D-cmp)
is the stable signal; the *ratio* swings more because erl's C-cmp is tiny
(0.5 ms for sieve, 1.3-1.7 ms for ring, 51-60 ms for fib) and jitters
under contention. Read D-cmp as DREAM-side truth and the ratio as
"approximately N x, +/- contention".

DREAM D-cmp (ms), three runs at current HEAD:

| workload   | run 1   | run 2   | run 3   | median  | Update-1 D-cmp | orig baseline D-cmp |
|------------|---------|---------|---------|---------|----------------|---------------------|
| ring       |  171.65 |  183.19 |  174.06 |  174.06 |        175.31  |              198.85 |
| sieve      |  787.19 |  815.48 |  775.30 |  787.19 |        789.41  |              777.49 |
| factorial  |  388.63 |  400.87 |  391.34 |  391.34 |        443.10  |              433.76 |
| fib        | 3711.97 | 3757.27 | 3492.63 | 3711.97 |       5000.85  |             6195.25 |
| gen_server |   29.47 |   31.43 |   35.22 |   31.43 |         31.11  |               32.25 |

Ratio (D-cmp / C-cmp), three runs vs the original 2026-06-12 exact
baseline:

| workload   | orig baseline | run 1   | run 2   | run 3   | observed range | cumulative move | confidence |
|------------|---------------|---------|---------|---------|----------------|-----------------|------------|
| factorial  |         0.68x |   0.58x |   0.60x |   0.61x | 0.58-0.61x     | ~0.68 -> ~0.60x | medium     |
| gen_server |        17.50x |  14.85x |  12.52x |  19.37x | ~12.5-19.4x    | flat (noise)    | low        |
| ring       |        98.44x | 105.76x | 107.07x | 132.67x | ~106-133x      | flat (noise)    | low        |
| fib        |       124.91x |  66.57x |  63.10x |  68.26x | **~63-68x**    | 125x -> ~66x    | high(dir)  |
| sieve      |      1512.63x | 1558.79x| 1586.54x| 1566.25x| ~1559-1587x    | flat            | medium     |

### 2. The fib headline -- A2 took it from ~97x to ~66x

**This is the big cumulative win.** A2's inline-arithmetic fast path moved
fib well beyond what A1 alone did.

- DREAM fib(35) compute, cumulative: **6195 ms (orig) -> ~5001 ms (post-A1,
  Update 1) -> ~3712 ms (now, post-A2)**. The current three-run D-cmp is
  3712 / 3757 / 3493 ms (median 3712, ~7% spread -- DREAM-side is steady
  even under load).
- That is a **~26% further DREAM-side drop on top of A1** (5001 -> 3712 ms)
  and a **~40% cumulative drop from the original baseline** (6195 -> 3712
  ms, a 1.67x speedup on the plain call/recursion + small-int-arithmetic
  hot path).
- C-BEAM-relative ratio, cumulative: **125x (orig) -> ~97x (post-A1) ->
  ~66x (now)**. The current band is ~63-68x across the three runs.
- This is consistent with the A2 agent's own micro-bench (fib n35 -35.1%
  on top of A1): A1 took fib ~125x -> ~97x (~-22%), A2 took ~97x -> ~66x
  (a further ~-32% on the ratio). The two dispatch wins compound.

**Confidence:** HIGH on direction and magnitude (the DREAM D-cmp is steady
to ~7% and dropped from 5001 to 3712 ms -- unambiguously A2). The exact
*ratio* is ~66x +/- ~3x: erl's fib C-cmp (~51-60 ms) jitters under
contention, which moves the ratio without DREAM changing. Call it
**fib ~66x (+/- ~3x), cumulatively down from 125x -- a ~1.9x ratio
improvement from the TIER-A dispatch work**.

It still FAILS the 1.5x bar by ~44x. The dispatch + arithmetic wins chipped
the gap nearly in half but did not close it; per-instruction dispatch is
still the dominant fib bottleneck.

### 3. The other four workloads -- did A2/K3 move them?

- **sieve (~1566x, was ~1513x baseline / ~1450x in Update 1).** K3 changed
  *when* minor GC fires (15.4x fewer fires), not the list-allocation cost
  that dominates sieve compute. The single-process D-cmp here (~787 ms) is
  statistically flat vs both the original baseline (777 ms) and Update 1
  (789 ms) -- well within run-to-run noise. **K3's value is stability under
  contention, not single-stream speed**, exactly as its author flagged:
  the old per-slot gate spiked to 1.3-1.4s under load, the new
  pressure-gated path holds ~0.78s. This measurement was taken at a
  moment of lower load, so it cannot independently reproduce the
  contention-spike-avoidance benefit; the single-stream number is flat,
  which is the expected and reported outcome. Treat sieve as **flat on
  raw compute, stabilized under contention** (confidence: medium on the
  flat-compute claim; the stability claim is taken from K3's authoring
  measurement, not re-measured here under matched load).

- **factorial (~0.60x, was 0.68x).** factorial PASSES the bar (DREAM is
  *faster* than C BEAM on bignum multiply). The apparent improvement
  (D-cmp 434 -> 391 ms, ratio 0.68 -> 0.60x) is partly real-looking but
  erl's factorial C-cmp also drifted (642-674 ms here vs the baseline's
  reference), so the ratio shift is mostly erl-side jitter. No A2/K3 change
  targets the bignum path. Treat factorial as **flat-to-slightly-better,
  still comfortably PASS** (confidence: medium).

- **gen_server (~12.5-19.4x, was 17.5x) and ring (~106-133x, was 98x)**
  are the two noisiest rows -- their erl C-cmp is the smallest absolute
  compute ( gen_server ~1.8-2.5 ms, ring ~1.3-1.7 ms), so contention
  jitter on the erl side dominates the ratio. Both bands bracket or
  straddle their baselines. No A2/K3 change targets the message-passing or
  spawn/schedule paths. Report both as **flat within noise** (confidence:
  LOW -- do not read a delta into either direction from this batch).

### 4. Memory -- per-idle-proc RSS, cumulative

Two full-ladder runs of `scripts/perf-spawn-rss.sh` (N = 0, 1000, 10000):

| N        | DREAM VmHWM kB (run1 / run2) | DREAM marginal kB/proc | erl marginal kB/proc |
|----------|------------------------------|------------------------|----------------------|
| 0 (base) | 13992 / (baseline)           | --                     | --                   |
| 1000     | 228500 / 228552              | 214.5 / 214.8          | 2.3 / 2.3            |
| 10000    | 2163216 / 2158656            | 214.9 / 214.5          | 2.4 / 2.4            |

- **DREAM per-proc marginal: ~214.6 kB** (214.5-214.9 across two runs and
  both N tiers -- a clean linear measurement).
- **Original baseline (2026-06-12): 248.3 kB/proc. Cumulative delta:
  248.3 -> ~214.6 kB/proc = -33.7 kB/proc, ~13.6% reduction.**
- This is essentially identical to the Update-1 figure (214.0 kB/proc).
  **A2 and K3 do not touch per-process memory** (A2 is dispatch-path, K3
  is GC-timing), so the memory floor is unchanged from Update 1 -- exactly
  as expected. The Task.module->Arc (~30 kB) + young-heap grow-on-demand
  (~4 kB) wins from the prior batch are what this -33.7 kB reflects; this
  batch neither added to nor eroded them.
- C BEAM marginal unchanged at ~2.4 kB/proc; DREAM/erl per-proc gap ~89-90x
  (X-register-file-scale CONTINGENT trigger remains CONFIRMED).

Confidence: HIGH. Two runs agree to ~0.4 kB; both N tiers agree; the figure
matches the independently-noted Update-1 measurement.

### 5. Cumulative summary -- the TIER-A dispatch arc

| metric            | orig baseline | post-A1 (Update 1) | now (post-A2/K3) | cumulative move        |
|-------------------|---------------|--------------------|------------------|------------------------|
| fib ratio         |        ~125x  |             ~97x   |     **~66x**     | 125x -> 66x (~1.9x)    |
| fib DREAM D-cmp   |     6195 ms   |          5001 ms   |   **3712 ms**    | -40% (1.67x faster)    |
| per-proc RSS      |    248.3 kB   |          214.0 kB  |   **214.6 kB**   | -33.7 kB (~13.6%)      |
| sieve ratio       |       ~1513x  |            ~1450x  |     ~1566x       | flat (K3 = stability)  |
| factorial ratio   |        0.68x  |             0.68x  |     ~0.60x       | flat-to-better, PASS   |
| ring ratio        |        98x    |              ~98x  |     ~106-133x    | flat within noise      |
| gen_server ratio  |        17.5x  |              ~17x  |     ~12.5-19.4x  | flat within noise      |

**Headline: the TIER-A dispatch wins (A1 cur_module hoist + A2 inline
small-int arithmetic) took fib from 125x to ~66x off C BEAM (~1.9x ratio
improvement, -40% DREAM-side compute); the memory wins from the prior
batch hold at ~248 -> ~214.6 kB/proc; sieve's K3 change is a
contention-stability win, not a raw-compute win, and reads flat on
single-stream compute as expected.** No workload crossed the 1.5x bar
(factorial already passed it); fib's gap to the bar narrowed from ~123x to
~44x. No harness failures, no ENOSPC, no correctness mismatches this
session.

**Confidence ledger:** fib cumulative drop = HIGH (steady DREAM D-cmp);
exact fib ratio = ~66x +/- ~3x (erl-side jitter); RSS = HIGH; sieve raw
compute = medium-flat (stability claim inherited from K3 author, not
re-measured under matched load); factorial = medium (flat-to-better,
PASS); ring + gen_server = LOW (noisiest rows, report flat, claim no
delta).
