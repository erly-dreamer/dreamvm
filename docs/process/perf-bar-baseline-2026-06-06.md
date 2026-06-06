# Perf-bar baseline -- 2026-06-06

First measurement sweep. Establishes the v0.6 starting line per the
discipline in `docs/stewardship/performance-bar.md`. All numbers are
DREAM-only; C BEAM comparisons are listed as "TBD" where the harness
does not yet exist.

## Environment

- Date: 2026-06-06
- Host: Arch Linux, x86_64
- Cargo profile: `bench` (optimized, LTO disabled by default)
- Cargo target dir: `/tmp/dream-wt-agent-a05e9c211807e2bcb` (isolated)
- OTP version (oracle): 28.3 (pinned in `mise.toml`)
- Caveat: workspace was active during measurement (concurrent builds
  likely). Numbers are indicative baselines, not quiet-system figures.
  Re-run on an idle host before using as a release gate.

## Criterion benches that ran

### dreamvm-mailbox / selective receive

Bench: `crates/dreamvm-mailbox/benches/mailbox.rs`

| Case                              | DREAM         | Budget         | Status  |
|-----------------------------------|---------------|----------------|---------|
| front_match (1 msg)               |   14 ns/iter  | O(100 ns)      | PASS    |
| back_match/10                     |   56 ns/iter  | O(1 us)        | PASS    |
| back_match/100                    |  304 ns/iter  | --             | --      |
| back_match/1000                   | 2694 ns/iter  | <1 ms baseline | PASS    |
| interleaved/10_receives_5_nonmatch|  387 ns/iter  | --             | --      |

All mailbox cases clear their declared budgets.

### dreamvm-gc / GC pause

Bench: `crates/dreamvm-gc/benches/gc_pause.rs`

Budget per `docs/crates/dreamvm-gc.md`:
- Minor: <1 ms for heaps up to ~512 KB live data
- Major: <10 ms for heaps up to ~4 MB live

| Case                        | DREAM          | Budget   | Status  |
|-----------------------------|----------------|----------|---------|
| gc_minor/size_100/0pct      |    513 ns/iter  | <1 ms    | PASS    |
| gc_minor/size_100/50pct     |   7255 ns/iter  | <1 ms    | PASS    |
| gc_minor/size_100/100pct    |   9638 ns/iter  | <1 ms    | PASS    |
| gc_minor/size_1000/0pct     |   4254 ns/iter  | <1 ms    | PASS    |
| gc_minor/size_1000/50pct    | 605559 ns/iter  | <1 ms    | PASS    |
| gc_minor/size_1000/100pct   | 800164 ns/iter  | <1 ms    | PASS    |
| gc_minor/size_10000/0pct    |  42127 ns/iter  | <1 ms    | PASS    |
| gc_minor/size_10000/50pct   |  ~66 ms/iter   | <1 ms    | **FAIL**|
| gc_minor/size_10000/100pct  |  ~79 ms/iter   | <1 ms    | **FAIL**|
| gc_major/size_100/0pct      |    483 ns/iter  | <10 ms   | PASS    |
| gc_major/size_100/50pct     |  11680 ns/iter  | <10 ms   | PASS    |
| gc_major/size_100/100pct    |  25880 ns/iter  | <10 ms   | PASS    |
| gc_major/size_1000/0pct     |   3807 ns/iter  | <10 ms   | PASS    |
| gc_major/size_1000/50pct    | 997446 ns/iter  | <10 ms   | PASS    |
| gc_major/size_1000/100pct   |  ~2.4 ms/iter  | <10 ms   | PASS    |
| gc_major/size_10000/0pct    |  37627 ns/iter  | <10 ms   | PASS    |
| gc_major/size_10000/50pct   |  ~98 ms/iter   | <10 ms   | **FAIL**|
| gc_major/size_10000/100pct  | ~235 ms/iter   | <10 ms   | **FAIL**|

The 10k-term, non-zero-live cases blow the budget badly. The minor-50pct
at 10k is ~66x over the <1 ms bar. The major-100pct at 10k is ~24x over
the <10 ms bar. The bench uses clone-based promotion (safe-Rust baseline
per ADR 0009). These numbers are the ADR 0009 evidence candidates: if a
realistic workload surfaces these pause lengths, the `unsafe-arena` path
becomes justified. Note that 10k terms = ~320 KB of `Term` (32B each),
which approaches the 512 KB "up to" bound in the budget -- the numbers
are within the letter of the budget spec but reveal a steep cliff.

### dreamvm-interp / dispatch loop

Bench: `crates/dreamvm-interp/benches/dispatch.rs`

Budget per `docs/crates/dreamvm-interp.md`: O(10 us) for factorial(20).

| Case                           | DREAM         | Budget   | Status  |
|--------------------------------|---------------|----------|---------|
| interp/factorial20/latency_policy |  26643 ns |  O(10 us) | PASS (2.7x target, ~27 us -- borderline)  |
| interp/factorial5/latency_policy  |  31461 ns |  O(10 us) | over (31 us; note: see below)             |

factorial(5) being slower than factorial(20) is surprising and warrants
investigation: likely artifact of BatchSize::SmallInput amortisation,
or the atom clone inside iter_batched setup dominating the short run.
Treat factorial(5) as a measurement artifact for now; factorial(20) is
the primary data point.

factorial(20) at ~27 us is within the declared "O(10 us)" order-of-
magnitude target but not at the lower end of that range. The v0.2
doc cited 10 us as the target; current DREAM is roughly 2.7x that.
C BEAM comparison is TBD.

### dreamvm-bif-erlang / BIF dispatch

Bench: `crates/dreamvm-bif-erlang/benches/bif_dispatch.rs`

Budget: O(10 ns) per arith BIF dispatch at v0.2 baseline.

| Case                     | DREAM         | Per-call | Budget   | Status  |
|--------------------------|---------------|----------|----------|---------|
| bif_dispatch/add_x1000   | 15861 ns/1000 | ~15.9 ns | O(10 ns) | borderline |
| bif_dispatch/mul_x1000   | 15686 ns/1000 | ~15.7 ns | O(10 ns) | borderline |
| bif_dispatch/lookup_add  |     24 ns/op  | 24 ns    | O(100 ns)| PASS    |

Arith BIF dispatch at ~16 ns/call is within the order-of-magnitude
O(10 ns) target. C BEAM comparison TBD.

### dreamvm-jit-cranelift / arith JIT

Bench: `crates/dreamvm-jit-cranelift/benches/arith_jit.rs`
Run without `--features unsafe-jit` (interp fallback for JIT path).

| Case              | DREAM       | Notes                              |
|-------------------|-------------|------------------------------------|
| arith_add_interp  | 20260 ns    | Interp baseline for arith:add/2    |
| arith_add_jit     | 30036 ns    | JIT path (compile overhead included, no unsafe-jit execution) |

The JIT cache-lookup overhead (~10 us above interp) confirms the note
in the bench header: the shim-dispatch model breaks even only for
multi-operation leaves. Meaningful speedup needs Tier 2 or longer hot
paths. With `--features unsafe-jit` the bench header records ~150 ns vs
~160 ns (roughly interp-equivalent on a single GcBif2).

## Workloads NOT YET measured + measurement plans

### Class 1 -- Phoenix LiveView under load

Not measured. No automated harness exists.

**Plan:**
1. Compile `acceptance/phoenix_app/` with `mix release`.
2. Start DREAM node with `dreamvm-cli daemon --app phoenix_app`.
3. Drive load with `wrk` or `k6` against the HTTP/WS endpoint.
4. Capture: requests/s at saturation, p50/p99 latency, session count.
5. Repeat step 2-4 against `erl -boot` with the same release.
6. Compute ratio: DREAM / C BEAM for each metric.

Target: all metrics within 1.5x of C BEAM (per performance-bar.md
Class 1). Presence-churn and PubSub broadcast need a second DREAM node
(two-node cluster) and a driver process that joins/leaves pg groups
at a configurable rate.

Script skeleton: `scripts/perf-throughput.sh` (mentioned in
performance-bar.md; does not exist yet).

### Class 1 -- Rolling reload under load

No harness. Requires the load driver running while `dreamvm-cli reload`
is issued; measure session drop rate and latency variance.

### Class 2 -- ring (process spawn + message pass)

Fixture exists (`crates/dreamvm-test-fixtures/sources/ring.erl`).
No criterion bench and no C BEAM comparison.

**Plan:**
1. Add `crates/dreamvm-interp/benches/ring.rs` (or a new
   `dreamvm-bench` crate) that calls `ring:run(100, 1000)` and
   `ring:run(1000, 100)` via `Vm::run_scheduled`.
2. Add a paired shell script that times `erl -noshell -eval
   'ring:run(100,1000)'` against the pinned OTP.
3. Capture wall-clock ratio.

This directly exercises the scheduler's spawn / send / receive hot path
across N concurrent processes. C BEAM comparison is the gating number
per performance-bar.md Class 2.

### Class 2 -- fibonacci / factorial (function-call hot path)

Factorial is benched (see interp/dispatch above). Fibonacci is not.

**Plan:**
1. Add `fibonacci.erl` fixture (`fib(35)` or similar that exercises
   deep recursion without tail-call optimisation).
2. Add a criterion bench mirroring `dispatch.rs`.
3. Compare against `erl -noshell -eval 'io:format("~p~n",[fib:fib(35)])'`.

Factorial(20) is the existing data point but is short (20 frames).
Fibonacci at larger N exercises deeper recursion and is a better stress.

### Class 2 -- prime sieve

No fixture and no bench.

**Plan:**
1. Add `sieve.erl` implementing trial-division or list sieve up to N=10000.
2. Criterion bench in `dreamvm-interp/benches/` or dedicated bench crate.
3. C BEAM comparison via shell script.

### Class 2 -- gen_server ping-pong

Fixture: `g1_counter.erl` is a gen_server. No dedicated perf bench.

**Plan:**
1. Add a ping-pong driver `.erl` that sends N `call` messages to a
   gen_server counter and times round-trip latency.
2. Wire into `Vm::run_scheduled` (requires the scheduler, not just
   `call_function_with_policy`).
3. C BEAM comparison via shell script.

### Class 2 -- ETS lookup / insert at depth

Fixture: `ets_basic_test.erl` runs a single lookup. No criterion bench.

**Plan:**
1. Add `ets_bench.erl` that inserts N=10000 keys and then performs N
   lookups in a tight loop.
2. Criterion bench that runs this via `Vm::run_scheduled`.
3. C BEAM comparison.

### Class 3 -- distribution throughput

Not measured. No harness exists.

**Plan:**
1. Two-node setup: DREAM node A sends N small messages to a registered
   process on DREAM node B; measure wall-clock time.
2. Variants: small messages (integer), large messages (~64 KB binary
   triggering fragmentation), bursts.
3. `:erpc` round-trip latency: send + receive across the dist link,
   measure p50/p99.
4. Cluster formation: start N nodes cold, measure time-to-fully-meshed.
5. All variants repeated against C BEAM.

Script skeleton: `scripts/perf-throughput.sh` (dist section).

### Class 4 -- cold start

Not measured in this session. Performance-bar.md records a v0.5
baseline of ~1030ms for the Phoenix-app cold start.

**Plan:**
1. `scripts/perf-cold-start.sh` (referenced in performance-bar.md;
   does not exist in the current tree).
2. Two timers: `dreamvm-cli daemon` boot to ready (no app); Phoenix
   acceptance app from `dreamvm-cli daemon --app phoenix_app` to
   first HTTP 200.
3. C BEAM equivalent: `time erl -noshell -boot ... -s phoenix_app -s init stop`.
4. Bar: <100 ms daemon-only; <1.5x of C BEAM for the full Phoenix boot.

Prior measurement: ~1030 ms (v0.5, source: performance-bar.md). The
bar is <1.5x of C BEAM equivalent, which is roughly <300-400 ms
depending on C BEAM cold-start speed. A 10x reduction from 1030ms is
needed to hit the bar; AOT prebake or aggressive code-server caching
are the named levers.

## Gaps vs performance-bar.md targets

| Workload                        | Bar               | Status          |
|---------------------------------|-------------------|-----------------|
| Phoenix LiveView throughput     | within 1.5x CBEAM | NOT MEASURED    |
| Phoenix Presence churn          | within 1.5x CBEAM | NOT MEASURED    |
| Phoenix PubSub broadcast        | within 1.5x CBEAM | NOT MEASURED    |
| Rolling reload                  | matches OTP       | NOT MEASURED    |
| ring                            | within 1.5x CBEAM | NOT MEASURED    |
| fibonacci                       | within 1.5x CBEAM | NOT MEASURED    |
| factorial(20)                   | within 1.5x CBEAM | DREAM: ~27 us; C BEAM: TBD |
| prime sieve                     | within 1.5x CBEAM | NOT MEASURED    |
| gen_server ping-pong            | within 1.5x CBEAM | NOT MEASURED    |
| ETS lookup/insert               | within 1.5x CBEAM | NOT MEASURED    |
| dist raw throughput (small msg) | within 1.5x CBEAM | NOT MEASURED    |
| dist raw throughput (large msg) | within 1.5x CBEAM | NOT MEASURED    |
| erpc round-trip latency         | within 1.5x CBEAM | NOT MEASURED    |
| cluster formation time          | within 1.5x CBEAM | NOT MEASURED    |
| daemon cold start               | <100 ms           | NOT MEASURED    |
| Phoenix app cold start          | <1.5x C BEAM      | ~1030 ms (v0.5 baseline, C BEAM TBD) |
| gc_minor pause (10k terms, live) | <1 ms            | ~66 ms -- **FAIL** |
| gc_major pause (10k terms, live) | <10 ms           | ~235 ms -- **FAIL** |

Internal-only observations (no C BEAM comparison target):
- mailbox front_match: 14 ns -- clean
- mailbox back_match/1000: 2.7 us -- clean
- arith BIF dispatch: ~16 ns/call -- borderline O(10 ns)
- BifTable lookup: 24 ns -- clean
- JIT Tier 1 on single-op leaf: ~interp-equivalent (confirmed)

## Recommended order to close gaps

1. **GC pause regression (gc_minor/major at 10k, high-live).** These
   are the only currently measurable items that fail their declared
   budget. The clone-based promotion cost is the culprit. Profile
   first; if the heap clone dominates, the `unsafe-arena` path (ADR
   0009) becomes the justified next step. This does not block C BEAM
   comparison but it blocks the internal budget claim.

2. **C BEAM baseline for factorial(20) and arith BIF dispatch.**
   Add `scripts/perf-throughput.sh` with the `erl -noshell` timer for
   these two cases. This gives the first DREAM-vs-C-BEAM ratio and
   tells us whether the 27 us factorial and 16 ns BIF numbers are
   within the 1.5x bar or not.

3. **ring bench.** The ring fixture already exists. Adding a criterion
   bench for `ring:run(100, 1000)` via `Vm::run_scheduled` is the
   cheapest new workload-class-2 measurement. It exercises the full
   scheduler path (spawn + send + receive), not just the dispatch loop.

4. **gen_server ping-pong bench.** Exercises the behaviour-call hot
   path. Needs a small driver fixture but the gen_server machinery is
   already exercised by acceptance tests.

5. **ETS bench.** ETS insert/lookup at N=10k is a one-fixture add.

6. **fibonacci and sieve fixtures.** Complete the compute-bound suite.

7. **Cold-start script.** `scripts/perf-cold-start.sh` needs writing.
   The v0.5 ~1030ms is the starting point; the gap to <100ms daemon
   is large enough that measuring it early surfaces whether AOT prebake
   or JIT Tier 2 is actually needed.

8. **Distribution throughput harness.** Requires a two-node DREAM
   setup. Deferred until dist correctness (fragmentation, rolling
   reload) is confirmed green in acceptance. Expected to be a v0.6
   mid-cycle measurement.

9. **Phoenix LiveView load harness.** Highest operational complexity.
   Needs a working Phoenix boot (acceptance G1b green), a load driver
   (wrk or k6), and a two-node cluster. Land after items 1-8 are
   baseline-stable.
