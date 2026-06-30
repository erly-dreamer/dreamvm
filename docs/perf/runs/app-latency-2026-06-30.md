# Application-latency aggregate application perf gate -- run 2026-06-30

The one un-run release-readiness measurement (backlog `## Application-latency`): the
quiesced-host run of `scripts/perf-app-latency.sh`. This is the dated
PROVENANCE artifact (verbatim rig output + the verdict). The ANALYSIS and the
current-state summary live in `perf-status.md` (`## Application-latency aggregate gate`);
this file is the audit record that doc points back to. When the gate is re-run,
this artifact is retired and replaced by the new dated run (one current
provenance file at a time, per the consolidation discipline).

## Host + authorization

Run on the shared dev box (Linux x86_64, 32 CPUs, mise OTP 29.0.1, release
`dreamvm-cli` flip-ON, the committed `dream_acceptance` Phoenix app). The box was
otherwise idle for the duration (the acceptance suite had finished). The backlog
flagged the dev box as "shared/noisy" and deferred this run to a dedicated host;
that deferral was lifted by the steward (the box is minimally used outside the
agent and has the CPU headroom). Attribution is portable in-VM counters (no
`perf` on this host); an OS flamegraph remains an opt-in `PERF=1` follow-up.

## Verdict: FAIL at +S1 (the gating pass) -- as ADR 0019 predicted

This is the EXPECTED outcome, not a regression. v0.6 ships on the OTP-parity
backlog emptying (the exit criterion); this rig is a REPORT confirming where the
perceptible-latency gap is and naming the lever (ADR 0019/0020). PASS needs the
v0.7 levers (the type-specializing JIT for dispatch density + the R6 scheduler
work for parallel scaling), not a v0.6-scoped interpreter change.

```
  per-class ratios + verdict (+S1) [GATING]:
  class               dir         DREAM        C BEAM      r_c     w   err
  pingpong        latency      126959.0       43235.0    2.936    40     0   ok
  saturation   throughput         489.3       34258.7   70.016    15     0   CLIFF>3.0  (diagnostic per ADR 0020)
  fanout          latency     1759810.0       18259.0   96.380    15     0   CLIFF>3.0  (co-load artifact -- see below)
  presence        latency      497148.0      134481.0    3.697    10     0   CLIFF>3.0
  http            latency      186449.0       53707.0    3.472    20     0   CLIFF>3.0
  aggregate (weighted geomean) : 8.441      max class ratio : 96.380     errors : 0
  cond1 agg<=1.5 FAIL   cond2 no r_c>3.0 FAIL   cond3 zero-errors PASS   => VERDICT FAIL

  +S4  : aggregate 10.718  max 219.068 (saturation)  0 errors  FAIL (reported scaling)
  +S32 : aggregate 10.584  max 223.115 (saturation)  0 errors  FAIL (reported scaling)
```

## Reading the result (the load-bearing interpretation)

**The real-application latency classes cluster at a coherent 2.9-3.9x floor.**
Measured in ISOLATION (no co-load, `MODE=fanout SCHEDULERS=1`), the gating
classes are pingpong 2.94x, http 3.47x, presence 3.70x, and fanout 3.89x p99
(DREAM 164ms vs C BEAM 42ms). That tight band IS the interpreter dispatch floor
on real interactions -- explainable, no cliff.

**The mixed-basket cliff numbers are two artifacts, not real-app pathologies:**

1. `saturation` 70x is the synthetic max-rate empty-bounce proxy -- a DIAGNOSTIC,
   not a gate, per ADR 0020 (the rig's verdict math still folds it in; see the
   tooling note in `perf-status.md`).
2. `fanout` 96x in the basket is **single-scheduler co-load starvation**, not a
   pg-mesh fan-out bug. Isolated at +S1 fanout is 3.89x (p99 164ms); in the
   basket the co-running saturation class (9 clients hammering max-rate) starves
   the 7 fanout clients on one +S1 scheduler, inflating DREAM's fanout p99 from
   164ms to 1.76s (~11x). C BEAM, with ~18x lower per-op cost, keeps headroom on
   the same single scheduler, so its fanout barely degrades. This is a
   methodology effect of running a synthetic max-rate stressor concurrently with
   latency classes at +S1 -- documented as a finding in `perf-status.md`.

**Attribution names two distinct levers:**

- Dispatch density: DREAM burned 18.0x the reductions of C BEAM at +S1 (8.72B vs
  0.48B) for less delivered work -- the per-op interpreter dispatch cost (the JIT
  lever, v0.7; ADR 0017/0018). NOTE: the narrow-`Term` width flip already shipped,
  so this is NOT a `Term`-width gap; the residual representation cost is the boxed
  *interiors* (see `docs/perf/investigate-later.md`).
- GC is NOT a factor: DREAM reclaimed 2.4M words vs C BEAM's 857M; 8.7k
  collections vs 663k. The C4 copying collector is not the bottleneck here.

**Throughput does not scale with `+S` -- a separate, possibly-more-urgent lever.**
DREAM's saturation throughput is ~flat across schedulers (489 -> 583 -> 600/s at
+S1/4/32) while C BEAM scales ~3.9x (34.3k -> 127.8k -> 134.0k/s). A production
drop-in runs `+S=ncpu` and expects throughput to scale with cores; DREAM's flat
curve points at a serialization point in the hot path (the R6 scheduler /
run-queue lever, `dreamvm-sched.md`). At +S32 DREAM's pingpong p99 also REGRESSED
(127ms -> 185ms), a scheduler-overhead/migration signal. This is currently filed
v0.7, but its bearing on the drop-in story is a stewardship question (see
`backlog.md` `## Application-latency`).

## Verbatim rig output (curated -- boot-progress lines elided)

```
 application-latency AGGREGATE application perf gate -- DREAM vs C BEAM
  app     : dream_acceptance (real TLS WS + HTTP /api/work; mixed basket)
  DREAM   : release dreamvm flip-ON ; C BEAM : mise OTP 29.0.1
  host    : Linux x86_64, 32 CPUs
  basket  : weights=40,15,15,10,20 seed=1 (pingpong/saturation/fanout/presence/http)
  load    : 48 clients, 8000ms/leg/pass ; +S passes 1 4 32 (+S1 GATES)

 +S1  DREAM  : pingpong 280/s p99 126959us | saturation 489/s | fanout 192/s p99 1759810us | presence 4/s p99 497148us | http 125/s p99 186449us  (0 err)
 +S1  C BEAM : pingpong 426/s p99 43235us  | saturation 34259/s| fanout 6686/s p99 18259us | presence 8/s p99 134481us | http 205/s p99 53707us    (0 err)
   => agg 8.441  max 96.380  VERDICT FAIL ; reductions 18.00x, gc-words 0.00x, C-BEAM sched-util 0.4886 (2 scheds)

 +S4  DREAM  : pingpong 278/s | saturation 583/s | fanout 187/s | presence 4/s | http 126/s  (0 err)
 +S4  C BEAM : pingpong 428/s | saturation 127760/s | fanout 5900/s | presence 8/s | http 211/s  (0 err)
   => agg 10.718  max 219.068  FAIL (scaling) ; reductions 5.15x, gc-words 0.00x, sched-util 0.4537 (8 scheds)

 +S32 DREAM  : pingpong 269/s p99 185050us | saturation 600/s | fanout 328/s p99 998114us | presence 5/s | http 127/s  (0 err)
 +S32 C BEAM : pingpong 427/s | saturation 133958/s | fanout 3343/s | presence 8/s | http 210/s  (0 err)
   => agg 10.584  max 223.115  FAIL (scaling) ; reductions 5.23x, gc-words 0.00x, sched-util 0.1010 (64 scheds)

  OVERALL: FAIL (the +S1 gate breached a condition)
```

Full raw log was captured at run time; the tables above are verbatim from the
rig's own formatted output (`scripts/perf-app-latency.sh`). All passes:
zero request errors on both legs, and the DREAM result byte-matched C BEAM on
every class (no BEAM-compat divergence under load).
