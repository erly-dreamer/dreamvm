# Reduction accounting under monomorphization -- design space

The question (steward, 2026-07-09): when the JIT has monomorphized a
region (types proven, ops inlined), can reduction accounting be
pre-baked more aggressively -- different weights, bulk charges, or
disabled outright -- and can that feed back into simpler, faster
generated code?

## What reductions are FOR (the contract)

Reductions exist to bound how long a process can hold a scheduler
before yielding (fairness + responsiveness), and to drive
suspend/resume points (receive, distribution backpressure). OTP's
contract is coarse by design: ~1 reduction per call-ish unit, yield at
4000. Nothing BEAM-observable depends on exact per-op weights except
statistics(reductions)-style introspection and trace/coverage points;
what IS observable is the ORDER of yields relative to signal handling
and message ingest.

DREAM's obligations, ranked:

1. A process must not starve others: bounded work per slot (hard).
2. statistics(reductions) etc must stay plausible and monotone; exact
   OTP-equal counts are NOT required (OTP's own counts differ across
   versions and flavors).
3. Yield points must remain safe states (no held borrows, consistent
   frame state) -- already guaranteed by construction.

## The design space

- S0 (today): per-block aggregated charges (fused lea), burst clamp
  min(fcalls, 4096) per native entry, per-yield scheduler round-trip.
- S1 bulk pre-bake: one charge per region ITERATION or per node on the
  dominant edge, weights = sum of the interpreter weights the region
  replaces (fidelity to obligation 2 at region granularity). Removes
  the split charges in the recursion bodies (recursion-rows item 3).
  Cost model unchanged otherwise. Cheap, keep-ready.
- S2 monomorphic re-weighting: a monomorphized node does less WORK
  than its interpreter equivalent (no dispatch, no tag checks), so its
  weight could shrink toward native cost, letting a process do MORE
  work per slot. This changes fairness against interpreted processes
  (a JIT process gets a bigger CPU share per "reduction"). OTP has the
  same asymmetry between emulator and asm flavors and does not correct
  for it -- weights model CALLS, not cycles. Verdict: do NOT re-weight
  by measured native cost; keep call-count-shaped weights (obligation 1
  fairness is per-call-ish, and cross-process fairness stays flavor-
  independent). Re-weighting buys nothing the burst does not already
  buy, and costs comparability.
- S3 disable-in-region (throughput mode): drop reduction checks inside
  a proven-terminating or bounded region, charging once at exit. The
  burst clamp is ALREADY this, bounded at 4096. Raising the burst only
  helps if the per-yield cost is high -- which is the actual problem
  (see below). DREAM_JIT_FAST_RESUME=N batches yield/resume cycles
  without scheduler round-trips and measured mutual 1.16x -> 0.74x,
  i.e. the ENTIRE remaining mutual gap and more is yield-boundary
  overhead, not in-loop reduction checks (dec+jle predicts perfectly).
- S4 full disable (no preemption): unbounded slot; violates obligation
  1 for any multi-process workload. Only defensible for single-process
  batch runs under an explicit opt-in flag. Measurement value only:
  it is the UPPER BOUND for what S1-S3 + seam work can recover.

## The reframe this study commits to

The reduction CHECK is 2 instructions and predicts perfectly; it is
not the cost. The cost is what happens when it FIRES: DREAM's yield
saves NativeRecursionYieldState (heap-cloning the live continuation
stack Vec), returns through the hook, re-enters the scheduler
(HashMap task lookup, context teardown/setup), and resumes by
re-materializing the region (~2500 cycles/yield measured). OTP's
equivalent is ~tens of instructions (save p->i, copy live x-regs,
schedule_next off a run queue, stack stays put).

So the monomorphization dividend should be spent on the YIELD PATH,
not the check:

- R1: pool the yield-state continuation buffer -- TRIED AND REJECTED
  (2026-07-09, `../runs/yield-state-pooling-2026-07-09.md`). The
  premise was wrong: the buffers are tiny and malloc/free was ~0.01%;
  the drop_in_place<NativeRecursionYieldState> profile row is the
  `Arc<[NativeRecursionSite]>` refcount churn, and pool bookkeeping
  cost more instructions than it saved everywhere. The surviving
  lever is R1b: stop storing the sites Arc in the parked state and
  re-derive sites from the JIT cache at resume/materialize (the
  resume path already has module+function+arity). Needs its own lane
  (resume/materialize signature change).
- R2: same-process fast resume at the scheduler: if the yielded
  process is still the best runnable candidate, skip park/enqueue/
  re-lookup and re-enter directly with fairness bookkeeping (this is
  the honest version of DREAM_JIT_FAST_RESUME -- it consults the run
  queue instead of blindly looping N times, so fairness is preserved
  and it can be DEFAULT-ON).
- R3: S1 bulk charges in the generated bodies (small, mechanical).

R1+R2 aim to turn the measured 0.74x fast-resume ceiling into the
default behavior without the fairness asterisk. If they land, S3/S4
lose their reason to exist and the env knobs can eventually retire.

## Fairness guardrails for R2

- The re-entered process consumes its remaining slot budget only; a
  fresh burst never exceeds min(fcalls, burst).
- Wake-ups staged by the yielding slot (ctx.wakeups, timers, signals)
  drain BEFORE the same-process re-entry decision; a newly-runnable
  higher-priority process wins.
- The recursion_fairness test suite plus a two-process starvation
  fixture (compute loop vs ticker) gate the flip; the ticker's
  latency distribution must not degrade vs baseline.
