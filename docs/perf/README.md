# DREAM performance

This directory contains DREAM's current measurements, reproducible rigs, and
experiment notes. Negative results stay available when they explain why an
approach was rejected or provide a useful baseline for later work.

## The v0.7 performance goal (ADR 0023)

The v0.7 goal was parity with C BEAM where safe Rust permits it, with measured
unsafe alternatives behind feature flags. ADR 0023 defines the goal; ADRs 0009
and 0021 define the requirements for unsafe implementations.

- **Absolute aspiration, not a relative ceiling.** Close the gap as far as Rust
  allows; some BeamAsm tricks may not be safely replicable, and that is fine --
  we ship the best safe-Rust version and offer an unsafe variant behind a flag
  where the win justifies it.
- **Safe is the default; unsafe is opt-in behind a feature gate.** Per ADR 0009
  (perf-unsafe: per-crate feature, default-off, >=20% criterion evidence) and
  ADR 0021 (necessary-FFI: no safe wrapper, module-isolated). The shipped default
  build is always the safe path; the perf-max build opts into the unsafe variant.
- **Larger changes still need evidence.** A broad refactor is reasonable when a
  representative measurement identifies the design as the limiting factor.

## Experiment branches

Keep a parked experiment branch when its code is useful for comparison or a
later retry. Delete a branch after it merges; the commit history then owns the
implementation. A retained branch should make it possible to:

- go back and re-compare against a baseline or an alternative approach,
- lift code out of a parked experiment to seed a new idea,
- resurrect a lever when a dependency lands that changes its economics.

Pair a retained `perf/<lever>` branch with an `experiments/<lever>.md` note that
records the hypothesis, measurement, and reason it stopped.

If a squash would discard useful intermediate reasoning, capture that reasoning
in the experiment note or commit message before deleting the branch.

Record parked, unmerged work in [`branches.md`](branches.md) so `main` does not
describe implemented work as unstarted. Keep the row to a summary and a pointer
to the branch note. Remove it when the branch merges.

## The current v0.7 picture (re-baselined 2026-07-10)

The 2026-06-30 "corrected picture" that used to live here is history --
its levers (JIT Tier-2, R6 scheduler scaling, the NIF track,
narrow-Term) all SHIPPED. The current measured state is `status.md`;
the current analysis of record is `ideal/` (actual-vs-ideal codegen
budgets per scenario, from real DREAM dumps + OTP `+JDdump` dumps +
pinned counters). Headlines:

- **Compute rows are inside the 1.5x bar** (mutual 1.35x, fib 1.29x,
  callext 1.05x; tailchain / callext_bif / factorial FASTER than OTP)
  but not yet at ADR 0023 parity (~1.2x on counters). The residual is
  instruction count, decomposed with named causes in
  `ideal/recursion-rows.md`; the native-stack fork stays deferred with
  its trigger recorded there.
- **The process rows are the gap**: gen_server 7.57x, ring 2.98x,
  sieve 5.75x, and the real-code macro row -- `mix compile` at ~8.1x
  (`runs/macro-profiles-2026-07-10.md` carries the profile + ranked
  leads, headlined by the export-call-cache arc_swap load cost).
- **The lever map of record** is `docs/process/backlog.md` "the
  scheduler-seam program": R2a/R2b scheduler fast-resume shapes, W
  classified wake hints, the export-cache load cost, R1b, and the
  sieve allocation/GC row -- all building on the landed
  CurrentProcessSlot substrate
  (`runs/current-process-slot-2026-07-09.md`). Dependency tracks:
  cranelift 0.133.1 and Type-chunk plumbing
  (`ideal/type-chunk-plumbing.md`).
- **Subsystems never yet profiled** (socket/TLS, ETS, timers, counters,
  zlib/ETF, regex) have adjudicated levers + 12 new bench-row specs in
  `zeek-distillation-2026-07-09.md`.

Deeper, not-yet-measured candidates live in `investigate-later.md`.

## A negative perf result is not a failure

Two outcomes both count as wins, and neither is auto-discarded:

- **It improved performance.** Land it (with ADR-0009 criterion evidence if it
  added unsafe).
- **It did NOT improve performance but DID improve readability/clarity.** Still a
  win -- readability is a first-class goal (it compounds; reader-cost is real).
  Keep it; consider landing it on its readability merit alone, decoupled from the
  perf result. Record both the (null) perf number and the readability gain.

Only a change that improves neither perf nor readability is a true dead end -- and
even then, **park the branch, don't delete it** (per the retention policy): the
code or the negative result may seed a later idea.

## The meter -- how we measure

- **The application-latency rig** (`scripts/perf-app-latency.sh` + the per-class
  `scripts/perf-phoenix-liveview-load.sh`): the realistic mixed Phoenix/OTP
  workload vs OTP 29.0.1 at matched `+S`. The primary v0.7 progress meter. (This
  is the rig formerly labelled "Phase 0.5" -- a meaningless marker now shed.)
- **Microbench diagnostics** (`scripts/perf-throughput.sh`): fib/sieve/ring/
  gen_server/factorial. Dispatch-isolating; fib is the documented interpreter
  floor, report-only, never a gate.
- **Others**: `perf-spawn-rss.sh` (per-proc memory), `perf-cold-start.sh`
  (boot-to-ready), `perf-dist-throughput.sh` (dist RTT). Rig designs:
  `docs/design/remaining-perf-rigs.md`. `just native-boundary-bench` measures
  codec and resident native-service round trips through the public Rust facade;
  its comparison boundary is documented in `docs/rust-interop/15-performance.md`.

`perf` WORKS on this box (user-space sampling + hardware counters;
confirmed 2026-07-08). The measurement discipline: focused hardware
counters are the decision signal (`instructions:u` is deterministic to
~0.02% under load; wall swings several percent); counters AND
interleaved wall together for keep/reject (lower instructions can still
lose cycles -- twice-measured lesson); cross-VM counter comparisons
REQUIRE OTP pinned `+S 1:1 +sbwt none` plus per-VM boot subtraction or
they are boot-contaminated (`scripts/perf-counters.sh` enforces both;
see `ideal/README.md` for the full rules and `status.md` for the caveat
that corrected a same-day wrong claim). **Always A/B interleaved on a
quiet host; dispatch-count is not a wall-clock proxy** (the C12-C16
lesson).

## Files

- `status.md` -- the living current measured state (numbers only).
- `ideal/` -- the actual-vs-ideal codegen study (2026-07-09): per-
  scenario budgets, the seam design of record (process-rows), the
  reduction/fairness model, the Type-chunk plumbing design, and the
  cross-VM measurement rules (README).
- `runs/` -- dated verbatim run artifacts, including every negative
  result (the do-not-repeat evidence base).
- `experiments/` -- the lab notebook: one file per lever, on `TEMPLATE.md`.
- `investigate-later.md` -- deeper unmeasured-win candidates, to scope
  when capacity allows.
- `zeek-distillation-2026-07-09.md` -- the adjudicated residue of the
  22.5k-line zeek/perf-ideas branch (levers, 12 bench-row specs, and
  the ignore list; never re-mine the branch).
- `branches.md` -- the main-side ledger of unmerged perf branches.
- `quiet-host-measurement.md` -- host-quieting rules for wall-clock runs.
- `rigs/` -- committed repro rigs (e.g. the trace-config UAF escript).

Scripts (in `scripts/`): `perf-throughput.sh` (the wall-clock verdict
table), `perf-counters.sh` (hardware-counter report, cross-VM-safe),
`perf-daemon.sh` (multi-scheduler +S N counter report through both VMs'
`erl -noshell -eval` front door -- the R2-seam production gauge;
per-S boot baselines), `perf-macro.sh` (mix-compile + boot macro
sampler), plus the app-latency / spawn-rss / cold-start / dist rigs.

## How to run an experiment

1. Branch `perf/<lever>` off current `main`.
2. Open / update `experiments/<lever>.md` (the template) -- hypothesis, method.
3. A/B against the relevant rig on a quiet host; record before -> after in the
   file's Result section.
4. Land if it clears the perf bar (with ADR-0009 criterion evidence if it adds
   unsafe), OR if it improves readability even with a null perf result (a
   readability win is still a win -- land it on that merit). Otherwise **park the
   branch + write the result** (perf number AND any readability note) -- do not
   delete it.
5. Only delete the branch once merged to `main`.
