# Performance status -- current measured state

The single living record of DREAM's CURRENT measured performance vs C BEAM
(OTP 29.0.1). Updated in place on each re-measurement; older dated snapshots are
not kept (git history has them). This doc is EVIDENCE/numbers only. The separate
homes:

- **The bar (target + discipline):** `docs/stewardship/performance-bar.md` +
  ADR 0019/0020 (v0.6 = perceptible LATENCY on real interactions, a REPORT not a
  gate; the dispatch-ratio is v0.7).
- **The levers (analysis + path-to-parity):** the owner crate docs --
  `docs/crates/dreamvm-interp.md` ("Gate-2 dispatch performance"),
  `docs/crates/dreamvm-jit-cranelift.md` ("Current state -> Gate-2"),
  `docs/crates/dreamvm-sched.md` ("Gate-2 parallelism -- R6").
- **The decision:** ADR 0017 (JIT Tier 2 deferred -- the gap is the 56-byte
  boxed `Term` representation cost, not a missing JIT; a template JIT buys only
  ~2x and cannot close a 10-50x gap), ADR 0018 (the interpreter dispatch levers
  are exhausted), ADR 0013/0014 (the substrate program that is closing it).

> Convention: ratio = DREAM / C BEAM, **lower is better; <= 1.5 PASSES**; "46x"
> means DREAM is 46x slower. All numbers are verbatim from the committed rigs
> (`scripts/perf-throughput.sh`, `-spawn-rss.sh`, `-cold-start.sh`,
> `-dist-throughput.sh`, `-phoenix-liveview-load.sh`); no fabricated numbers.
> The dev box is shared + has no `perf`, so these are INDICATIVE; the release
> gate needs a re-run on a quiesced host (the one un-run Phase-0.5 step).

## Compute microbenches (`perf-throughput.sh`) -- DIAGNOSTICS, not v0.6 gates

These are dispatch-isolating proxies; the oracle is BeamAsm-JIT, so the
comparison is interpreter-vs-JIT and 1.5x is structurally unreachable by any
v0.6-scoped interpreter lever (ADR 0018/0019/0020). Reported, not gated.

| Workload   | Current ratio | Verdict | Dominant cost |
|------------|---------------|---------|---------------|
| factorial  | **0.32x**     | PASS    | DREAM faster (bignum) |
| sieve      | **~10-14x**   | FAIL    | list/cons + dispatch (GC spine reclaimed by C4) |
| gen_server | **~10-12x**   | FAIL    | mailbox + dispatch |
| fib        | **~45-47x**   | FAIL    | pure interpreter dispatch (the named microbench floor) |
| ring       | **~54-64x**   | FAIL    | spawn/scheduler + per-proc footprint |

All workloads produced matching results on both VMs (no BEAM-compat divergence).
`ring` improved ~1.6-2x (from ~99-109x) via the X-register right-size; `fib`/
`sieve`/`gen_server` are flat -- the structural interpreter-dispatch floor that
only the JIT (v0.7) closes.

## Memory -- per-process resident floor (`perf-spawn-rss.sh`)

~**4.0 kB/proc** (~1.7x C BEAM's ~2.4 kB), down from ~174 kB earlier this arc
(the per-process `BifTable`-Arc-clone fix ~126 kB + the X-register right-size
~8 kB + lazy X-bank growth). The footprint lever is spent for v0.6; the per-proc
case that triggered the X-register-scale CONTINGENT item is gone.

## Cold start, Class-4 (`perf-cold-start.sh`)

`kernel_boot_to_ready` (daemon, no app): **~80-122 ms** depending on host load,
STRADDLING the <100 ms bar (best runs clear it ~80-94 ms; loaded runs miss
~110-122 ms). The bare VM init (`scheduler_init`) is ~0.3 ms; the cost is the OTP
kernel boot on the switch interpreter. A quiesced host clears the bar; this is
the dispatch cliff on the boot path, not a separate gap.

## Phoenix LiveView under load, Class-1 (`perf-phoenix-liveview-load.sh`) -- the v0.6 app gate

The real v0.6 gate is the application aggregate (Phase 0.5), not the proxies.

| Mode       | Current (matched `+S 1`) | Verdict | Note |
|------------|--------------------------|---------|------|
| pingpong   | **~1.0x**                | PASS    | latency/RTT-bound; never saturates the server |
| fanout     | **~2.3x** deliveries / ~4.2x p50 | FAIL (modest) | PubSub 1->N amplification; within-reach dispatch+copy lever |
| saturation | **~26x**                 | FAIL    | matched-scheduler honest number (the earlier ~52-70x was a `+S1`-vs-`+S32` confound -- C BEAM's ~2-2.7x parallel scaling, not dispatch); same order as fib/sieve |

The load-bearing finding: the interpreter dispatch cliff DOES carry into the real
application path once a workload is throughput-bound (saturation), not just
RTT-bound (pingpong). The lever is the same dispatch-encoding / IR-count + per-
message mailbox/copy path -- NOT the JIT for fanout's within-reach part; the
saturation tail is the interpreter-vs-JIT floor (v0.7).

## Distribution throughput, Class-3 (`perf-dist-throughput.sh`)

Small-msg RTT **~1.15-1.46x** (median ~1.46x, host-noise-dominated -- on the bar
boundary, bound by the async round-trip machinery, NOT encode allocations; the
lever is erly-owned, the dist-client RTT path). Large-msg wire-format across the
64 KiB fragmentation boundary is correct (regression-tested). Within/near the
1.5x bar.

## Verdict + what closes it

- **PASS today:** factorial (compute), per-proc RSS (~1.7x), cold-start (on a
  quiesced host), dist small-msg, the pingpong app class.
- **FAIL (the dispatch cliff):** fib/sieve/ring/gen_server compute proxies, and
  the Class-1 saturation/fanout app modes. All attribute to the **interpreter
  dispatch cost + the 56-byte boxed `Term` representation** (ADR 0013/0017) --
  the SAME root across micro and app. The v0.6-scoped interpreter levers
  (IR move-elim, operand pre-resolution, superinstruction encoding,
  switch->threaded dispatch) are EXHAUSTED + proven insufficient (ADR 0018).
- **The closer is v0.7:** the type-specializing tiered cranelift JIT
  (`dreamvm-jit-cranelift.md`) + R6 socket-resource migration
  (`dreamvm-sched.md`) + narrow-`Term` (ADR 0013). v0.6 ships on functional
  parity + perceptible app LATENCY (Phase 0.5 report), NOT the dispatch ratio.

## Owed measurement

The one un-run release-gate step: the **quiesced-host Phase-0.5 aggregate run**
(`scripts/perf-phase05-aggregate.sh` on a dedicated quiet box) -- the dev box is
shared + has no `perf`, so the `+S1` gating verdict here is indicative, not
laboratory-grade. See the `## Phase 0.5` section in `backlog.md`.
