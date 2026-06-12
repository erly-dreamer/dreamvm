# Perf-bar measurement -- 2026-06-12

Second perf-bar measurement sweep (research thread #6). Re-runs the
criterion suite against current `main` and compares against the
2026-06-06 baseline (`docs/process/perf-bar-baseline-2026-06-06.md`)
and the targets in `docs/stewardship/performance-bar.md`.

Every number below is from an actual criterion run on this host. No
fabricated numbers. Where a workload was not measured, it is named
explicitly as "not measured this pass" with the reason.

## Environment

- Date: 2026-06-12
- Host: AMD RYZEN AI MAX+ 395 (Radeon 8060S), 32 logical CPUs,
  Arch Linux x86_64 (kernel 7.0.11-arch1-1).
- Cargo profile: `bench` (optimized).
- Cargo target dir: `/home/devuser/dream-slot-1-disk` (on-disk,
  isolated worktree target -- NOT /tmp).
- OTP (oracle): **29.0.1** per `mise.toml` (`erlang = "29.0.1"`).
  NOTE: `performance-bar.md` and the 2026-06-06 baseline doc both
  still say "OTP 28.3". That is stale doc drift -- the active pin
  (and therefore the fixture/oracle reference) is 29.0.1. Flagged
  below; needs a doc-sync fix in the next grooming pass.
- Caveat: this is a 32-core dev host; nproc-32 means low contention
  during single-threaded criterion runs, but the box is shared with
  other agents. Numbers are indicative; for a release gate, re-run on
  a quiesced host. The baseline carried the same caveat, so the
  deltas below are apples-to-apples in spirit but not laboratory-grade.

## Hardware note vs baseline

The 2026-06-06 baseline ran on an unnamed "Arch Linux, x86_64" host.
This sweep ran on the Ryzen AI MAX+ 395. **If the baseline ran on
different silicon, absolute deltas conflate hardware with code
change.** Treat the microbench deltas below as "same order, watch the
regressors," not as a precise code-attributable percentage. The new
Class-2 workloads (ring / sieve / gen_server) have no baseline at all
-- they are first measurements.

## Class 2 -- compute-bound microbenchmarks (NEW this pass)

These three benches did not exist at the 2026-06-06 baseline; the
baseline doc listed them as "NOT MEASURED" with a measurement plan.
They now exist (`crates/dreamvm/benches/{ring,sieve,gen_server_ping_pong}.rs`)
and ran clean. First numbers:

### ring (process spawn + send + receive)

`ring:run(N, K)` -- N processes in a ring, token passed K laps;
total hops = N*K (held at ~100k across variants).

| Case                  | Median   | Per-hop | Notes                        |
|-----------------------|----------|---------|------------------------------|
| ring/n10_k10000       | 29.97 ms | ~300 ns | 10 procs, 10000 laps         |
| ring/n100_k1000       | 16.68 ms | ~167 ns | 100 procs, 1000 laps         |
| ring/n1000_k100       | 117.4 ms | ~1.17 us| 1000 procs, 100 laps         |

Observation: same total hop count (100k), but n1000_k100 is ~7x
slower than n100_k1000 and ~4x slower than n10_k10000. The cost is
dominated by **process spawn**, not message passing. 1000 processes
means 1000 register-file allocations at the current ~32KB floor.
This is direct evidence relevant to the X-register-scale CONTINGENT
item (see CONTINGENT section). C BEAM comparison: NOT MEASURED (no
throughput harness yet) -- so the *bar* verdict (within 1.5x C BEAM)
cannot be rendered; only the internal scaling shape is established.

### sieve (compute-bound, list-intensive)

`sieve:run(N)` -- list-comprehension Sieve of Eratosthenes up to N.

| Case        | Median   | Notes                                |
|-------------|----------|--------------------------------------|
| sieve/n100  | 1.04 ms  | 25 primes                            |
| sieve/n1000 | 203.1 ms | 168 primes                           |
| sieve/n5000 | 9.74 s   | 669 primes (10-sample run, see note) |

Observation: scaling is steep (n1000->n5000 is ~48x for 5x N),
consistent with the ~O(N^2) trial-division list sieve in the fixture.
This is a property of the *fixture algorithm*, not necessarily a VM
defect -- but the absolute n5000 number (9.7s) is large enough that
a C BEAM comparison is the only way to know if DREAM's list/recursion
hot path is within the bar. NOT MEASURED against C BEAM.

Harness note: `sieve/n5000` at criterion's default 100 samples needs
~969s (16 min). I re-ran sieve alone with `--sample-size 10` to get a
clean n5000 median in ~100s. n100/n1000 reproduced within noise on the
re-run (1.04ms, 203ms), confirming stability. No harness code changed;
this is a CLI-flag invocation. A standing `--sample-size` override for
the n5000 case would be a reasonable bench-ergonomics follow-up (noted
in CONTINGENT/no-trigger -> bench-ergonomics).

### gen_server ping-pong (behaviour-call hot path)

`ping_pong_bench:run(N)` -- start a g1_counter gen_server, issue N
`gen_server:call/2` round-trips, read final count, stop server.

| Case                       | Median   | Marginal per-call | Notes        |
|----------------------------|----------|-------------------|--------------|
| gen_server_ping_pong/n10   | 1.74 ms  | --                | incl. start/stop |
| gen_server_ping_pong/n100  | 3.74 ms  | ~22 us/call       |              |
| gen_server_ping_pong/n1000 | 23.79 ms | ~23.8 us/call     |              |

Observation: per-call marginal cost is stable at ~22-24 us once the
fixed gen_server start/stop (~1.7ms) is amortised. The n10 case is
dominated by startup. A gen_server round-trip exercises two mailbox
sends + two selective receives + handle_call dispatch + reply -- ~24us
is plausible for that on the interpreter. C BEAM comparison: NOT
MEASURED. Bar verdict deferred to the throughput harness.

## Class 2 -- factorial (existing baseline point)

`crates/dreamvm-interp/benches/dispatch.rs`. Budget per
`docs/crates/dreamvm-interp.md`: O(10 us) for factorial(20).

| Case                 | 2026-06-12 | 2026-06-06 | Delta  | Budget   | Status |
|----------------------|------------|------------|--------|----------|--------|
| interp/factorial20   | 30.6 us    | 26.6 us    | +15%   | O(10 us) | over budget (~3x); REGRESSION vs baseline |
| interp/factorial5    | 38.5 us    | 31.5 us    | +22%   | O(10 us) | known artifact (see below); also up |

The factorial(5) > factorial(20) inversion the baseline flagged
persists (BatchSize::SmallInput amortisation / setup-clone artifact).
factorial(20) is the primary point and it **regressed ~15%** vs the
baseline (26.6us -> 30.6us). Two confounds: (a) different host silicon
(see hardware note); (b) OTP fixture bump 28.3 -> 29.0.1 may have
regenerated factorial.beam with different bytecode. Cannot attribute
the +15% to a VM code change without a same-host re-run of the old
SHA. Recorded as a **watch item**, not a confirmed regression -- see
CONTINGENT/no-trigger note on factorial.

## Internal microbenchmarks (no C BEAM target)

| Case                          | 2026-06-12 | 2026-06-06 | Delta  | Budget    | Status |
|-------------------------------|------------|------------|--------|-----------|--------|
| bif_dispatch/add_x1000        | 15.78 ns/call | 15.86 ns | ~flat | O(10 ns) | borderline (stable) |
| bif_dispatch/mul_x1000        | 15.75 ns/call | 15.69 ns | ~flat | O(10 ns) | borderline (stable) |
| bif_dispatch/lookup_add       | 24.5 ns    | 24 ns      | ~flat  | O(100 ns) | PASS |
| mailbox/front_match           | 18.6 ns    | 14 ns      | +33%   | O(100 ns) | PASS (within budget; up vs baseline) |
| mailbox/back_match/10         | 42.9 ns    | 56 ns      | -23%   | O(1 us)   | PASS (improved) |
| mailbox/back_match/100        | 313 ns     | 304 ns     | ~flat  | --        | -- |
| mailbox/back_match/1000       | 2.81 us    | 2.69 us    | +4%    | <1 ms     | PASS |
| mailbox/interleaved/10r_5nm   | 379 ns     | 387 ns     | ~flat  | --        | PASS |
| arith_add_interp (jit bench)  | 25.4 us    | 20.3 us    | +25%   | --        | baseline-only metric; up |
| arith_add_jit (jit bench)     | 36.8 us    | 30.0 us    | +23%   | --        | JIT shim overhead, as documented |

The bif-dispatch and mailbox cases are stable within noise / hardware
variance. The arith_jit bench numbers (interp 25us, jit 37us for a
single GcBif2 leaf) reconfirm the baseline finding: the Tier-1 JIT
shim-dispatch model adds ~10us cache-lookup overhead and only breaks
even on multi-op leaves. This is a known, documented property, not a
new regression.

The cross-the-board ~+15-33% uptick on several microbench cases
(front_match, factorial, arith_interp) relative to the baseline is
most consistent with a **host/silicon difference** (the baseline host
is unnamed) plus the OTP fixture bump, not a code regression -- the
cases that involve no .beam fixture and minimal allocation
(bif_dispatch) are flat, while the heavier paths drifted up together.
A same-host A/B against the baseline SHA would settle it; that is the
clean follow-up.

## GC pause (dreamvm-gc)

`crates/dreamvm-gc/benches/gc_pause.rs`. Budget per
`docs/crates/dreamvm-gc.md`: minor <1ms (heaps <=512KB live), major
<10ms (<=4MB live). The baseline's headline was that the 10k/high-live
cases were FIXED (HashSet liveness) to sub-ms; this pass confirms they
stay fixed.

### gc_minor (budget <1ms)

| Case                       | 2026-06-12 | 2026-06-06 | Budget | Status |
|----------------------------|------------|------------|--------|--------|
| gc_minor/size_100/0pct     | 494 ns     | 513 ns     | <1 ms  | PASS   |
| gc_minor/size_100/50pct    | 3.08 us    | 7.26 us    | <1 ms  | PASS   |
| gc_minor/size_100/100pct   | 3.41 us    | 9.64 us    | <1 ms  | PASS   |
| gc_minor/size_1000/0pct    | 4.14 us    | 4.25 us    | <1 ms  | PASS   |
| gc_minor/size_1000/50pct   | 22.99 us   | 605 us     | <1 ms  | PASS   |
| gc_minor/size_1000/100pct  | 30.47 us   | 800 us     | <1 ms  | PASS   |
| gc_minor/size_10000/0pct   | 40.31 us   | 42.13 us   | <1 ms  | PASS   |
| gc_minor/size_10000/50pct  | 237.3 us   | ~316 us    | <1 ms  | PASS   |
| gc_minor/size_10000/100pct | 310.8 us   | ~683 us    | <1 ms  | PASS   |

### gc_major (budget <10ms)

| Case                       | 2026-06-12 | 2026-06-06 | Budget | Status |
|----------------------------|------------|------------|--------|--------|
| gc_major/size_100/0pct     | 472 ns     | 483 ns     | <10 ms | PASS   |
| gc_major/size_100/50pct    | 3.20 us    | 11.68 us   | <10 ms | PASS   |
| gc_major/size_100/100pct   | 4.83 us    | 25.88 us   | <10 ms | PASS   |
| gc_major/size_1000/0pct    | 3.74 us    | 3.81 us    | <10 ms | PASS   |
| gc_major/size_1000/50pct   | 28.07 us   | 997 us     | <10 ms | PASS   |
| gc_major/size_1000/100pct  | 42.62 us   | ~2.4 ms    | <10 ms | PASS   |
| gc_major/size_10000/0pct   | 36.60 us   | 37.63 us   | <10 ms | PASS   |
| gc_major/size_10000/50pct  | 292.8 us   | ~295 us    | <10 ms | PASS   |
| gc_major/size_10000/100pct | 449.6 us   | ~451 us    | <10 ms | PASS   |

All 18 GC cases PASS their budgets with wide margin. The 0pct and
high-N/high-live cases (10k) reproduce the baseline within noise,
confirming the HashSet-liveness fix holds. The mid-range 50pct/100pct
cases at size 100/1000 show dramatically *lower* numbers than the
baseline (e.g. minor/1000/100pct 30us vs 800us; major/1000/50pct 28us
vs 997us). That is a ~20-30x apparent improvement on those specific
cases. Two candidate explanations: (a) the baseline's mid-range
numbers were taken on a contended host (the baseline doc explicitly
warns "workspace was active during measurement"); (b) a real
allocation/promotion improvement landed between the two sweeps. The
0pct and 10k cases being stable while the mid-live small-heap cases
dropped points more at measurement noise in the *baseline* than at a
code change here. Either way: no regression, every case green. The
safe-GC path clears budget by a wide margin -> the `unsafe-arena`
ADR-0009 path stays unevidenced (correct, deferred).

## What was NOT measured this pass (honest gaps)

These remain unmeasured -- the same gaps the 2026-06-06 baseline
documented. None acquired a harness since then.

- **Class 1 -- Phoenix LiveView under load** (throughput, Presence
  churn, PubSub broadcast, rolling reload). No automated load rig
  (`wrk`/`k6` + two-node cluster). Acceptance proves *correctness*
  (`just acceptance` 11/0 per the Phase 6.3-CLOSED memory), not
  *throughput-under-load*. NOT MEASURED.
- **Class 3 -- distribution throughput** (raw small/large/fragmented
  message throughput, erpc round-trip, cluster formation time). No
  two-node perf harness. NOT MEASURED.
- **Class 4 -- cold start** (daemon boot-to-ready; Phoenix app cold
  start). `scripts/perf-cold-start.sh` referenced in
  performance-bar.md still does not exist. The v0.5 ~1030ms
  Phoenix-app figure remains the last datapoint. Building the release
  CLI + a reliable boot-to-ready timer is a rig of its own and was
  out of budget for a criterion-focused pass. NOT MEASURED.
- **C BEAM comparison for ANY workload.** `scripts/perf-throughput.sh`
  (the DREAM-vs-erl wall-clock oracle named in performance-bar.md)
  still does not exist. Every Class-2 number above is DREAM-only.
  Because the bar is defined as "within 1.5x C BEAM," **no workload
  can be marked meets-bar / misses-bar yet** -- only internal budgets
  and scaling shapes are assessable. This is the single biggest gap
  blocking a real perf-bar verdict.
- **ETS lookup/insert at depth.** performance-bar.md Class 2 names it;
  no criterion bench exists (`ets_basic_test.erl` does a single
  lookup). NOT MEASURED -- so the CATree / decentralized_counters
  CONTINGENT items have **no** measurement to trigger on. See below.
- **fibonacci.** performance-bar.md / baseline name it; no fixture,
  no bench. NOT MEASURED (factorial + sieve cover the function-call /
  recursion hot path in the interim).

## CONTINGENT triggers

Per `docs/stewardship/scope-and-completeness.md` and the
`backlog.md` "v0.6-CONTINGENT -- gated on perf bar" section, a
CONTINGENT item triggers ONLY if a measurement actually shows the
gap. No speculative triggers.

### TRIGGERED (with the number)

**None confirmed-triggered this pass.** Every CONTINGENT item's
trigger requires *either* a C BEAM comparison (which we don't have)
*or* a multi-scheduler contention measurement (which the criterion
single-threaded suite doesn't produce). The strongest signal is the
X-register one below, but it is a **soft** signal, not a hard trigger,
because its formal trigger is "memory floor appears in the perf bar"
and we have no memory-footprint instrumentation in these benches.

### SOFT SIGNAL -- worth flagging, not yet a hard trigger

- **X-register file scale** (NaN-boxing / tagged-pointer rep).
  Formal trigger: "per-proc memory floor (32KB * 10k = 320MB) appears
  in perf bar." The ring bench gives an *indirect* signal: ring/n1000
  (1000 live processes) is ~4-7x slower per hop than the lower-process
  variants at identical total hop count (117ms vs 16.7ms for n100).
  The dominant cost is spawn, and spawn cost scales with the register
  file. This is consistent with the 32KB floor mattering at process
  scale. **But** it is a *time* signal inferred from spawn, not the
  *memory-footprint* measurement the trigger names, and ring at N=1000
  is not yet the 10k-process workload the floor estimate is about.
  Recommendation: this earns a **dedicated spawn-footprint measurement**
  (peak RSS at 10k idle processes) before X-reg scale is triggered.
  Appended to backlog as a measurement-prerequisite, NOT as a trigger.

### NO-TRIGGER (measured-but-cannot-assess, or measured-within-bar)

- **JIT Tier 2.** Trigger: "Tier 1 + LatencyPolicy + multi-scheduler
  does not meet the perf bar." The interpreter hot-path numbers
  (factorial 30us, arith 25us, gen_server 24us/call) are DREAM-only;
  without the C BEAM oracle we cannot say they miss the 1.5x bar.
  arith_jit reconfirms Tier-1 shim overhead but that is a known,
  documented break-even property, not a bar miss. **NO TRIGGER** --
  blocked on the C BEAM throughput harness, not within-bar-confirmed.
- **CATree ETS backend** + **decentralized_counters.** Trigger:
  concurrent ETS contention under multi-scheduler. **No ETS bench
  exists and no multi-scheduler contention harness exists.** Cannot
  trigger. NO TRIGGER (un-measurable this pass).
- **Lock-free atom-table read path.** Trigger: atom-intern throughput
  in multi-scheduler profiles. No such profile this pass. NO TRIGGER.
- **HAMT transition for maps > 32 entries.** Trigger:
  Phoenix.Presence with many users in perf bar. The Phoenix-under-load
  rig is unmeasured, so the large-map path is unexercised here. NO
  TRIGGER.
- **unsafe-gc arena / unsafe-threaded-dispatch / unsafe-mailbox.**
  Per ADR 0009, need >=20% improvement evidence on a realistic
  workload. The safe GC path clears its budget by a wide margin (see
  GC table -- all cases sub-ms minor / sub-10ms major). mailbox
  back_match/1000 at 2.8us is far under the 1ms unsafe-arena trigger.
  **NO TRIGGER** -- the safe path meets budget, so the unsafe variants
  stay deferred (the correct outcome).
- **compile_pattern/1 perf-bar measurement** (Aho-Corasick). Not
  exercised by any current bench. NO TRIGGER (un-measured).
- **SelectVal Box<[...]> vs Vec / streaming .beam load.** No criterion
  data isolates these. NO TRIGGER.

## Bench-ergonomics follow-up (no VM source change)

- `sieve/n5000` needs `--sample-size 10` to finish in reasonable time
  (969s -> ~100s). Consider a per-case `sample_size` override in
  `sieve.rs` for the n5000 case (criterion `group.sample_size(10)`),
  or drop n5000 from the default run and gate it behind a feature/env
  flag. Low priority; recorded so the next runner is not surprised by
  a 16-minute bench.

## Summary verdict

- **3 new Class-2 workloads measured** (ring, sieve, gen_server
  ping-pong) -- first DREAM numbers, internal scaling shapes
  established.
- **All internal-budget benches PASS** their declared per-crate
  budgets (mailbox, GC, bif-dispatch lookup). bif arith dispatch
  borderline-O(10ns) as before; factorial ~3x its O(10us) target as
  before.
- **No CONTINGENT item hard-triggers.** One soft signal (X-reg scale,
  via ring spawn cost) flagged with a recommended follow-up
  measurement. The rest are blocked on harnesses that still don't
  exist (C BEAM oracle, ETS bench, multi-scheduler contention,
  Phoenix-under-load).
- **The dominant gap is unchanged since 2026-06-06:** no C BEAM
  comparison harness. Until `scripts/perf-throughput.sh` exists, the
  perf bar ("within 1.5x C BEAM") cannot be adjudicated for any
  workload. That harness is the highest-leverage next perf task.
</content>
</invoke>
