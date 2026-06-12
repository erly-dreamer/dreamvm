# Perf-throughput oracle -- first DREAM-vs-C-BEAM run (2026-06-12)

First run of `scripts/perf-throughput.sh`, the DREAM-vs-`erl` wall-clock
oracle named in `docs/stewardship/performance-bar.md` and flagged as the
single highest-leverage perf task in
`docs/process/perf-bar-measurement-2026-06-12.md`. Until this harness
existed, every Class-2 number was DREAM-only and **no workload could be
marked meets-bar / misses-bar** -- the perf bar ("within 1.5x C BEAM")
was unadjudicable. This is the first time it is adjudicated.

Every number below is from an actual run on this host. No fabricated
numbers. Results were equality-checked against `erl` on every workload
(the harness fails loud on a mismatch); all three covered workloads
produced **identical results** on both VMs -- no correctness bug found,
the gaps below are pure performance.

## Environment

- Date: 2026-06-12
- Host: Linux x86_64, 32 logical CPUs (shared dev box; not quiesced --
  indicative, not laboratory-grade, same caveat as the criterion sweep).
- DREAM: release build of `dreamvm-cli` (`cargo build --release`), driven
  via the `dream run <beam> <m:f/a> <args>` headless path.
- C BEAM oracle: mise-pinned `erl`, **OTP 29.0.1** (`mise exec -- erl`),
  driven via `erl -noshell -pa <fixtures> -eval '...' `.
- Fixtures: the committed `.beam` files at
  `crates/dreamvm-test-fixtures/fixtures/` -- the SAME bytes both VMs load.
- Reps: 7 timed runs per workload per VM, **median** reported; 1 warm-up
  discarded.

## Methodology -- why start-up floor subtraction is mandatory

A from-process wall-clock includes VM start-up. The two VMs boot on wildly
different timescales:

- **DREAM `dream run` boot floor: ~3.5 ms** (load one `.beam`, run, exit).
- **`erl` boot floor: ~127 ms** (boots the whole OTP runtime, then halts).

If we compared *raw* wall-clock, any workload whose actual compute is a few
ms would show C BEAM "losing" purely because its boot is ~35x slower -- a
statement about start-up, not throughput. The perf bar is about throughput.
So the harness measures each VM's boot floor once and reports
**startup-subtracted COMPUTE** time; **the bar verdict is on the compute
ratio**, not raw wall-clock.

A naive raw-wall-clock table (the first cut of this harness) reported all
three workloads "PASS within 1.5x" -- which was **wrong**: it was reading
erl's 120ms boot as if it were compute. The floor-subtracted table below is
the honest picture and tells the opposite story on two of three workloads.

### C-BEAM compute-floor caveat

C BEAM is fast enough that for the lighter sizes its compute lands *below*
the ~3ms from-process noise floor (boot dominates; subtracting it leaves
near-zero). Those rows carry `[C-floor]`: the compute ratio is a **lower
bound** on DREAM's disadvantage (DREAM is at least this much slower, likely
more). An exact in-VM compute oracle would need an in-process timer on both
sides -- a heavier rig. This from-process harness is the first, honest cut.

## Result table

Sizes: `ring(1000,1000)` = 1,000,000 hops; `sieve(2000)` = O(N^2)-ish list
sieve; `factorial(50000)` = a ~213k-digit bignum-multiply chain.

```
workload    | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio   | within-1.5x?
------------+----------+----------+----------+----------+---------+----------------
ring        |   214.46 |   131.28 |   211.01 |     3.96 |   53.33 | FAIL(>1.5x)
sieve       |   785.18 |   125.07 |   781.72 |     0.00 |     inf | FAIL(>1.5x) [C-floor]
factorial   |   459.34 |   787.62 |   455.89 |   660.30 |    0.69 | PASS
```

- `D-cmp` / `C-cmp` = startup-subtracted compute (raw minus that VM's boot).
- `ratio` = `D-cmp / C-cmp` -- the perf-bar number (<= 1.5 passes).
- `[C-floor]` = erl compute under the ~3ms noise floor; ratio is a lower bound.

## Verdict -- the headline v0.6 perf answer

The perf bar is **NOT met on 2 of 3 covered workloads**:

- **ring (process spawn + send + receive): ~53x slower than C BEAM. FAIL.**
  1,000,000 hops across 1000 processes. The dominant cost is process spawn /
  scheduling, not message volume -- consistent with the prior criterion
  sweep's soft X-register-scale signal (ring/n1000 was ~4-7x slower per hop
  than lower-process variants) and the ~32KB per-process register-file
  floor. This is now a **hard, C-BEAM-relative** number, not an internal
  scaling shape: DREAM's spawn/schedule hot path is ~50x off C BEAM.

- **sieve (list-compute, O(N^2) trial-division): >>1.5x. FAIL [C-floor].**
  DREAM spends ~782ms where C BEAM's compute is under the 3ms noise floor
  (a few ms). DREAM's list-allocation + recursion hot path is dramatically
  behind C BEAM here. (The fixture algorithm is O(N^2), but it is the SAME
  algorithm on both VMs, so the gap is a VM property, not the fixture's.)
  The exact ratio needs an in-VM timer on the erl side; it is "many tens of
  x at least."

- **factorial (bignum-multiply chain): 0.69x -- DREAM is FASTER. PASS.**
  fact(50000), a long chain of growing bignum multiplies. DREAM's bignum
  arithmetic path beats C BEAM's by ~1.45x here. The one workload where
  DREAM is comfortably inside (and ahead of) the bar.

So: **DREAM clears the perf bar on bignum arithmetic but misses it badly on
the process-spawn and list-compute hot paths.** This is exactly the kind of
C-BEAM-relative verdict the prior sweep could not produce. It points the
v0.6 perf work at the scheduler/spawn path and the interpreter's
list/recursion hot path -- not at bignum.

These two FAILs are CONTINGENT-item signals, but note the harness measures
**single-scheduler `dream run`**, not the multi-scheduler runtime; some of
the gap may close under the production scheduler config. Re-run under the
daemon path once that headless drive exists (see "blocked" + follow-ups).

## Coverage

**Covered** (run cleanly on DREAM headless via `dream run` AND on `erl`,
results equality-checked):

- `ring` -- `ring:run/2` (spawn + send + receive).
- `sieve` -- `sieve:run/1` (list-compute).
- `factorial` -- `factorial:fact/1` (recursion + bignum).

**Blocked** (skipped loudly by the harness, never faked):

- **gen_server ping-pong** (`ping_pong_bench:run/1`). BLOCKED on DREAM:
  `dream run` single-shot loads only the *target* module and has no lazy
  code-server, so the cross-module call `g1_counter:start_link` raises
  `undef`. `erl` runs it fine. It unblocks when the headless run path
  resolves modules on the code path (`--pa`) the way the daemon code server
  does. DREAM-side perf is covered by criterion meanwhile
  (`crates/dreamvm/benches/gen_server_ping_pong.rs`).
- **fibonacci** -- no committed fixture; factorial covers the recursion hot
  path in the interim (per performance-bar.md Class 2).

## How to re-run

```bash
just perf-throughput                 # build release + measure (median of 7)
REPS=11 just perf-throughput         # tighter median
DREAM_BIN=<path> bash scripts/perf-throughput.sh   # skip the build
```

The recipe is intentionally OUT of `just preflight` / CI (it spawns an
external OTP toolchain and takes tens of seconds), exactly like the
criterion benches.

## Follow-ups (backlog)

1. **ring ~53x / sieve >>1.5x are hard FAILs** -- these are now
   C-BEAM-relative perf-bar misses on the spawn and list-compute hot paths.
   They belong in the v0.6 perf-bar tracking as confirmed gaps (not soft
   signals), feeding the scheduler/spawn and interpreter-list optimization
   work. The X-register-scale CONTINGENT item now has a hard ring signal
   alongside the prior soft one.
2. **Unblock gen_server ping-pong** by giving the headless `dream run` path
   (or a dedicated `dream eval`-style runner) a code server that resolves
   `--pa` modules lazily, the way the daemon does. Then add it as a 4th
   covered workload (behaviour-call hot path).
3. **Add an in-VM compute timer on the erl side** to replace the `[C-floor]`
   lower bound with an exact ratio for the light-compute workloads (sieve at
   small N, future microbenches). Optional; the floor-subtracted from-process
   number already adjudicates the bar for the heavy cases.
4. **Re-measure under the multi-scheduler daemon runtime**, not just
   single-scheduler `dream run`, once a headless daemon-drive exists -- the
   ring/sieve gap may differ under the production scheduler config.
5. **fibonacci fixture** -- add a `fib.erl`/`.beam` fixture so the
   function-call hot path has its own non-bignum workload (factorial mixes in
   bignum, which flatters DREAM and may mask a function-call regression).
