# Make the meter trustworthy -- app-latency gate methodology

- **Lever**: reconcile the application-latency gate with the decided methodology
  so it measures real-application latency, not latency-under-synthetic-stressor.
- **Branch**: `perf/meter-fix` (both shipped chunks landed straight to `main` --
  this is meter tooling, not a speculative perf lever, so it follows chunk 1's
  pattern; no parked branch to retain).
- **Status**: chunk 1 (verdict math) LANDED; chunk 2 (basket recomposition)
  LANDED. chunk 3 (attribution faithfulness) open.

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
2. **(M) Basket recomposition -- LANDED 2026-06-30.** The diagnostics are no
   longer run as concurrent co-load. `MixWeights::default()` in
   `crates/dreamvm-acceptance/src/ws_load.rs` is now `[40, 0, 15, 10, 20]`:
   `saturation` is weighted 0, so `pick()` never assigns it and `run_mixed`
   drives only the 4 real-app classes (pingpong/fanout/presence/http)
   concurrently. `scripts/perf-app-latency.sh` defaults `MIX_WEIGHTS` to
   `40,0,15,10,20` and its verdict-payload builder now SKIPS any class weighted 0
   (so saturation is dropped from the gate cleanly, not emitted as a misleading
   degenerate row); the fail-loud guard still fires for any gating class
   (weight > 0) missing from a leg. The `saturation` diagnostic stays measured in
   ISOLATION by the sibling `scripts/perf-phoenix-liveview-load.sh`; `fib` via
   `scripts/perf-throughput.sh`. The Rust driver tests
   (`pick_lands_in_the_right_cumulative_band` etc., 9/9) + the verdict unit tests
   (`test_perf_app_latency_verdict.py`, all green) + an end-to-end payload-builder
   smoke (4 gating classes, saturation absent, verdict computes) all pass. With
   chunk 1 (math) + chunk 2 (inputs) both landed, the rig now measures real-app
   latency under a realistic mix -- the co-load starvation artifact is gone.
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
- chunk 2 (basket recomposition): LANDED 2026-06-30. saturation weighted 0 in the
  default gating basket (`MixWeights::default()` -> `[40,0,15,10,20]`); the
  mixed driver runs only the 4 real-app classes concurrently; the script's
  payload builder drops weight-0 classes. The gate now measures each class's own
  ratio (the isolated ~2.9-3.9x band) instead of the single-+S1-scheduler
  co-load starvation (which had inflated fanout to 96x). End-to-end verified
  offline; the live re-run on a quiet host is the remaining confirmation (it
  needs the mise OTP toolchain + built acceptance ebins).
- chunk 3 (attribution faithfulness): still open -- switch the attribution
  sampling to in-daemon cluster-rpc into the live node.
