# Make the meter trustworthy -- app-latency gate methodology

- **Lever**: reconcile the application-latency gate with the decided methodology
  so it measures real-application latency, not latency-under-synthetic-stressor.
- **Branch**: `perf/meter-fix`
- **Status**: chunk 1 (verdict math) LANDED; chunk 2 (basket recomposition) open.

## The decision (settled 2026-06-30)

The gate's job (ADR 0020/0023): *perceptible latency on a realistic mixed
application workload* vs C BEAM. Two defects distorted it.

1. The verdict tooling folded the synthetic `saturation` class into the
   aggregate + anti-cliff, though ADR 0020 demotes the synthetic proxies (fib,
   max-rate saturation) to diagnostics.
2. The synthetic `saturation` class ran as **concurrent co-load** in the mixed
   basket, starving the real-app latency classes on one +S1 scheduler -- fanout
   measured 3.89x in isolation but 96x in the basket (single-scheduler
   starvation, not a fan-out pathology).

**Decision:**

- **The gating basket is the real-application classes only**: `pingpong`,
  `fanout`, `presence`, `http`. They run CONCURRENTLY -- *that* is the realistic
  mix (a Phoenix app serves these request types together). The aggregate geomean
  + anti-cliff are computed over these, and only these.
- **`saturation` + `fib` are DIAGNOSTICS**: dispatch-isolating throughput
  proxies (a real app does not generate a max-rate empty/pipelined bounce as part
  of its latency-sensitive mix). They are run in **isolation** (never as
  co-load), reported but **never gating** -- no aggregate, anti-cliff, or
  zero-error contribution.
- **`+S`**: matched **`+S1`** is the primary dispatch-isolated gate; `+S{4,32}`
  are mandatory-reported scaling and, per ADR 0023, the v0.7 ship criterion also
  requires the basket to scale toward parity (the R6 lever
  [[scheduler-decoupled-delivery]] / [[scheduler-socket-pin]]). So +S1 = the
  clean dispatch gate; +S{4,32} = the scaling gate.

Why this is right: it makes the rig measure what its name says (real-application
latency under a realistic mix), removes the artifact (synthetic co-load
starvation), and aligns the tooling with ADR 0020. The flat-`+S` finding is still
captured -- by the real-app basket's own +S{4,32} scaling curve, not by a
synthetic stressor.

## Sub-chunks

1. **(S) Verdict math -- LANDED.** `scripts/perf_app_latency_verdict.py`:
   `DIAGNOSTIC_CLASSES = {"saturation", "fib"}` are excluded from the aggregate,
   anti-cliff, and zero-error condition; reported with a `diag` marker + a
   `gating: false` field. `test_perf_app_latency_verdict.py` updated + green
   (a 50x / degenerate / errored saturation leg cannot fail the gate; only the
   real-app classes do; case (f) proves the exclusion).
2. **(M) Basket recomposition -- OPEN.** Stop running the diagnostics as
   concurrent co-load. The mixed-basket driver (`crates/dreamvm-acceptance/
   src/ws_load.rs` `run_mixed` + `MixWeights::default`) and `scripts/
   perf-app-latency.sh` should drive only the 4 real-app classes concurrently for
   the gate, and run `saturation` (+ `fib` via `perf-throughput.sh`) as separate
   ISOLATED diagnostic passes. Until this lands, the verdict math is correct but
   the gating-class numbers are still measured under saturation co-load (a known
   over-pessimism); chunk 1 makes the *math* right, chunk 2 makes the *inputs*
   right.
3. **(S) Attribution faithfulness (carried from the backlog).** Switch the
   attribution sampling from the standalone-aligned-node form to in-daemon
   cluster-rpc sampling into the live node (more faithful; portable today).

## Attribution target

The rig validates against itself (the verdict is offline-unit-tested). The
end-to-end check: re-run `scripts/perf-app-latency.sh` after chunk 2 and confirm
the gating-class numbers match their isolated-mode numbers (fanout ~3.9x, not
96x) -- i.e. the co-load artifact is gone.

## Risks

Low. The verdict change is covered by the unit test. The basket recomposition
must keep the rig's self-skip-green + resource-guard discipline and the wire-byte
oracle for the WS driver; it changes what load is applied, not the measurement
machinery.

## Dependencies / sequencing

Useful early (so A/B numbers on other levers are trustworthy) but NOT a gate on
starting other levers -- nothing ships until v0.7 and we work in parallel.

## Safe/unsafe

Fully safe. No ADR 0009/0021 trigger.

## Result

- chunk 1 (verdict math): LANDED 2026-06-30. saturation no longer gates;
  unit-test-proven. Readability bonus: the `diag` row + `gating` field make the
  table self-documenting about what counts.
