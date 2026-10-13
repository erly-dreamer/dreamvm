# ADR 0023: v0.7 performance goal: parity-or-best-safe-Rust (drop the 1.5x ceiling)

Status: accepted (2026-06-30)

Supersedes the v0.6 "within 1.5x of C BEAM" perf bar (ADR 0019/0020) for v0.7
onward. Builds on ADR 0009 (feature-gated unsafe performance) and ADR 0021
(necessary-FFI carve-out). Relates to ADR 0013 (narrow-Term), 0014
(multi-scheduler), 0017/0018 (JIT trigger).

## Context

The "within 1.5x of C BEAM" bar was introduced for v0.6 (ADR 0019) and then
softened to a perceptible-latency REPORT (ADR 0020) because the dispatch-bound
classes are interpreter-vs-JIT comparisons unreachable by any v0.6-scoped
interpreter lever. Through v0.6 we kept deferring perf work to v0.7: the JIT,
the R6 scheduler scaling, NIFs, io_uring all moved out. v0.6 shipped as an
OTP-fidelity milestone with perf explicitly a report, not a gate.

v0.7 is "the performance + native-code release." A relative ceiling ("1.5x
slower is acceptable") is the wrong target for it. A drop-in BEAM replacement
should aim to be *as fast as the thing it replaces*, and where it cannot be (a
BeamAsm assembly trick that has no safe-Rust equivalent), it should be as fast as
safe Rust allows, with the option to go further behind an explicit unsafe flag.

The 2026-06-30 application-latency run gives us attributed evidence: the real-app
latency floor is a coherent 2.9-3.9x (dispatch density, 18x reductions), GC is a
non-factor, and throughput is flat across `+S` (a serialization defect, not a
missing primitive). The levers are known and bounded (the JIT, the R6 scheduler
work, the boxed-term data-model cluster). The goal should match the ambition of
the milestone, not a v0.6 compromise.

## Decision

**The v0.7 performance goal is parity-or-better: as fast as C BEAM, or as fast as
we can get it in safe Rust, with unsafe wins behind feature-gated variants.**

1. **Absolute aspiration, not a relative ceiling.** The target is C-BEAM parity
   (ratio -> 1.0) on each workload class. "1.5x" is no longer a passing bar; it is
   a waypoint. Where parity is structurally unreachable in safe Rust (e.g. a
   hand-written BeamAsm assembly sequence with no safe equivalent), the bar is
   "the best safe-Rust implementation," with the residual gap documented and
   honest, not hidden behind a generous ratio.

2. **Safe is the default; unsafe is opt-in behind a feature gate.** Per ADR 0009,
   a perf-unsafe path lives behind a per-crate Cargo feature (default OFF) with
   measured evidence on a realistic workload that the gain pays for the unsafe
   code, before it enters CI; per
   ADR 0021, a necessary-FFI path (no safe wrapper exists) is module-isolated with
   the safety argument written at the call site. The shipped default build is
   always the safe path; the perf-max build opts into the unsafe variant. A lever
   that needs unsafe to reach parity ships BOTH: a safe default that is "as fast as
   safe Rust gets" and a gated unsafe variant that closes the rest.

3. **Nothing is off the table.** A larger refactoring arc (e.g. arena-allocating
   all boxed terms, killing intra-process atomic refcounts, a flat tuple layout,
   refcounted binaries) is in scope if the measured payoff justifies it. v0.7 is
   explicitly an experimentation program; some levers will not pan out, and a
   negative result is a durable asset (see the branch-retention discipline below).
   **A readability win counts as a win.** If an experiment does not move
   performance but improves readability/clarity, that is a positive outcome, not
   something to discard: readability is a first-class goal (reader-cost
   compounds), and such a change may land on its readability merit alone,
   decoupled from the null perf result. Only a change that improves neither perf
   nor readability is a dead end, and even then the branch is parked, not
   deleted.

4. **Perf is GATED in v0.7, but on the application classes, not the synthetic
   proxies.** The application-latency rig (formerly "Phase 0.5") is the v0.7
   progress meter and the release gate. Settled gate composition (the methodology
   decision, `docs/perf/experiments/meter-fix.md`):
   - **The gating basket is the real-application classes only** (`pingpong`,
     `fanout`, `presence`, `http`), run concurrently (the realistic mix). The
     aggregate geomean + anti-cliff + zero-error condition are computed over
     these and only these.
   - **The synthetic dispatch proxies (fib, max-rate saturation) are report-only
     DIAGNOSTICS** (ADR 0019/0020): run in ISOLATION, never as concurrent
     co-load (co-load starves the gating classes on one scheduler and distorts
     them), reported but never gating. They are at the interpreter floor the JIT
     closes.
   - **`+S`:** matched `+S1` is the primary dispatch-isolated gate; `+S{4,32}`
     are the scaling gate.
   The v0.7 ship criterion: the application-latency aggregate reaches
   parity-or-best at `+S1` AND the basket scales toward parity across `+S` AND
   NIFs are functional. The verdict tooling enforces the diagnostic exclusion
   (`perf_app_latency_verdict.py`, unit-tested); the basket-recomposition (stop
   running the diagnostics as co-load) is the remaining meter-fix chunk.

5. **Measure everything; keep the lab notebook.** Every lever is an experiment
   with a `perf/<lever>` branch and a `docs/perf/experiments/<lever>.md` logbook,
   A/B'd interleaved on a quiet host against the rig. Dispatch-count is not a
   wall-clock proxy (the C12-C16 lesson): criterion evidence, not counters.

6. **Branch-retention discipline.** Perf-related branches are KEPT until merged.
   A parked or rejected `perf/<lever>` branch is not deleted: it is the code we
   go back to, compare against, or lift to seed a new idea. The experiment file is
   the branch's logbook (how far it got, why it stopped). Only delete a perf
   branch after it has merged to `main`. This is operative policy, not advice; it
   is stated in `docs/perf/README.md`.

## Consequences

- The v0.7 perf gate is harder and more honest than v0.6's: parity-or-best on the
  real-application classes, with the residual documented rather than absorbed by a
  1.5x allowance. A workload that lands at 1.4x is no longer "passing": it is a
  named remaining gap with a lever.
- Large data-model refactors become legitimate v0.7 work (the boxed-term arena +
  atomic-refcount cluster, flat tuples, refc binaries, ETS keyed-select). These
  were out of bounds under the "don't pull dispatch-ratio levers ahead of parity"
  v0.6 rule (ADR 0020); that rule lifts for v0.7.
- The unsafe surface will grow, but only behind default-off feature gates with
  benchmark evidence (ADR 0009) or as module-isolated necessary-FFI (ADR 0021).
  Auditing stays bounded because the safe default is always shippable and the
  unsafe variant is opt-in. A reviewer can always build + ship the safe path.
- The application-latency rig graduates from a v0.6 report to the v0.7 release
  gate. It must be reconciled with ADR 0020's diagnostic scope first (the
  saturation-as-diagnostic + co-load methodology fixes tracked in the backlog and
  `docs/perf/`) so the gate measures the right thing.
- `docs/perf/` is the durable home for the program: the goal (this ADR), the
  meter (`status.md` + the rigs), the lab notebook (`experiments/`), the dated
  runs (`runs/`), and the deeper-investigation queue (`investigate-later.md`).

## Amendment (2026-07-10): the v0.7 ship gate vs the standing program

Steward decision (Daniel, 2026-07-10, recorded by the perf campaign):
the parity-or-better GOAL stands as the PROGRAM, but the v0.7 SHIP
GATE reverts to the original 1.5x-class bar. Rationale: the campaign
took six of nine wall rows FASTER than C BEAM and closed every named
pathology; the remaining distance (sieve/ring/gen_server + the macro
rows) is owned by two large structural programs (the Gate-2 JIT
generalization and the process-row end-state) whose implementation
tails are deliberately scheduled AROUND the v0.8 Rust<->BEAM interop
work rather than ahead of it, landing through v0.8-parallel work and
the v0.9 polish window. The hard-problem DESIGN SHELF
(`docs/process/backlog.md` "The hard-problem design shelf") carries
the fully-worked designs so the tails are executable without
re-derivation. Parity-or-better remains the acceptance bar for those
programs when they land; this amendment only re-times them.
