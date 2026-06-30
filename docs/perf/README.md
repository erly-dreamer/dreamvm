# DREAM performance -- the v0.7 program + lab notebook

This directory is DREAM's performance working area: the current measured state,
the experiment lab notebook (every lever we try, including the failures), the
dated gate-run artifacts, and the deeper-investigation queue. It exists so that
as we push toward v0.7 we can always reference what we tried, compare against it,
and pick code back up.

## The v0.7 performance goal (ADR 0023)

v0.7 is the performance + native-code release. The bar is **NOT** "within 1.5x
of C BEAM" -- that was a v0.6 compromise we kept feeding by deferring. The v0.7
goal is **parity-or-better: as fast as C BEAM, or as fast as we can get it in
safe Rust**, with unsafe wins behind feature-gated variants.

- **Absolute aspiration, not a relative ceiling.** Close the gap as far as Rust
  allows; some BeamAsm tricks may not be safely replicable, and that is fine --
  we ship the best safe-Rust version and offer an unsafe variant behind a flag
  where the win justifies it.
- **Safe is the default; unsafe is opt-in behind a feature gate.** Per ADR 0009
  (perf-unsafe: per-crate feature, default-off, >=20% criterion evidence) and
  ADR 0021 (necessary-FFI: no safe wrapper, module-isolated). The shipped default
  build is always the safe path; the perf-max build opts into the unsafe variant.
- **Nothing is off the table.** A larger refactoring arc is in scope if it can
  significantly improve performance. Most of this work is experimentation; some
  levers will not pan out -- that is expected and is why we keep the notebook.

## Branch-retention policy (READ THIS)

**Perf-related branches are kept around until they are merged in.** Do not delete
a `perf/<lever>` branch when an experiment stalls or a result is negative. We
keep them so we can:

- go back and re-compare against a baseline or an alternative approach,
- lift code out of a parked experiment to seed a new idea,
- resurrect a lever when a dependency lands that changes its economics.

Every experiment has a `perf/<lever>` branch and a matching
`experiments/<lever>.md` logbook. A parked or rejected experiment keeps BOTH --
the branch is the code, the file is the "how far it got and why it stopped." A
negative result is a durable asset, not a dead end. Only delete a perf branch
after it has merged to `main` (its content is then in history).

## The corrected v0.7 picture (research, 2026-06-30)

A deep research pass corrected several stale premises -- act on the corrected
ones, not the old roadmap prose:

- **The narrow-`Term` keystone already shipped.** The 56->8 byte tagged-word flip
  landed (`Term(u64)`, compile-asserted `size_of==8`). It closed the per-proc
  memory floor and banked the immediate-small-int win. The old roadmap/status
  language calling the "56-byte boxed Term" the root cause is **doc rot** (being
  corrected). The remaining narrow-`Term` work (immediate atom/pid/port) is a
  *secondary* lever -- see [[experiments/narrow-term-immediate-identity]].
- **The real dispatch keystone is the JIT**, which narrow-`Term` unblocked. The
  interpreter dispatch levers are *spent* (superinstructions reverted, threaded
  dispatch a measured regression) -- do not re-pull them. The JIT trigger (ADR
  0017/0018) is now effectively armed for the real-app classes (2.9-3.9x, in
  template reach). See [[experiments/jit-tier2]] and [[experiments/dispatch-levers]].
- **Parallel scaling (R6) is bounded, not a rebuild, and deserves co-headline
  billing.** The flat-`+S` curve is not a missing primitive (R6/M1-M5 shipped) --
  it is two redistribution mechanisms switched OFF by one migration-FIFO defect
  plus an over-conservative socket pin. The "deep reactor rebuild" is largely
  already done. See [[experiments/scheduler-decoupled-delivery]] (~3-6 day
  enabler) and [[experiments/scheduler-socket-pin]].

## The v0.7 lever map + sequencing

Two orthogonal gap-closers (dispatch ratio AND parallel scaling) plus a
native-code track. GC is a measured non-factor -- not a v0.7 lever.

1. **Make the meter trustworthy (first, small).** Reconcile the app-latency
   verdict tooling + co-load methodology with ADR 0020 (see `status.md` + the
   backlog Application-latency residuals). The rig is the v0.7 progress
   instrument; it must measure the right thing before we A/B against it.
2. **Parallel scaling (R6) -- co-headline.** [[experiments/scheduler-decoupled-delivery]]
   (the enabler, re-arms steal -> compute scaling) then
   [[experiments/scheduler-socket-pin]] (serving scaling). Highest-confidence win.
3. **The type-specializing JIT (Tier 2) -- the dispatch keystone.**
   [[experiments/jit-tier2]]. Orthogonal to R6; run alongside.
4. **NIFs -- the native-code track.** [[experiments/nif-abi]] (decide the A/B/C
   ABI fork first). Mostly independent.
5. **Secondary / late:** [[experiments/narrow-term-immediate-identity]] (atom/pid/
   port immediates), [[experiments/cold-start]] (boot bytecode; high leverage for
   the Gleam/escript/mix noshell story), [[experiments/dist-io-uring]] (erly-owned,
   marginal), [[experiments/dispatch-levers]] (mostly spent -- residual only).
6. **In parallel, always:** the differential-testing tail (see the backlog).

Deeper, not-yet-measured wins surfaced by the data-model investigations live in
`investigate-later.md` -- the queue of levers to scope when the headline ones land
or stall.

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
  `docs/design/remaining-perf-rigs.md`.

Attribution is portable in-VM counters (reductions / GC / throughput-scaling) --
the dev box has no `perf`; an OS flamegraph is an opt-in `PERF=1` where the host
permits. **Always A/B interleaved on a quiet host; dispatch-count is not a
wall-clock proxy** (the C12-C16 lesson).

## Files

- `status.md` -- the living current measured state (numbers only).
- `runs/` -- dated verbatim gate-run artifacts (the app-latency report).
- `experiments/` -- the lab notebook: one file per lever, on `TEMPLATE.md`.
- `investigate-later.md` -- deeper unmeasured-win candidates from the data-model
  investigations, to scope later.

## How to run an experiment

1. Branch `perf/<lever>` off current `main`.
2. Open / update `experiments/<lever>.md` (the template) -- hypothesis, method.
3. A/B against the relevant rig on a quiet host; record before -> after in the
   file's Result section.
4. Land if it clears the bar (with ADR-0009 criterion evidence if it adds unsafe);
   otherwise **park the branch + write the negative result** -- do not delete it.
5. Only delete the branch once merged to `main`.
