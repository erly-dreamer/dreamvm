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

**Keep PARKED / rejected experiment branches; DELETE merged ones.** The
retention is about the experiments that did NOT land -- do not delete a
`perf/<lever>` branch when it stalls or the result is negative. We keep those so
we can:

- go back and re-compare against a baseline or an alternative approach,
- lift code out of a parked experiment to seed a new idea,
- resurrect a lever when a dependency lands that changes its economics.

Every such experiment keeps BOTH its `perf/<lever>` branch and its matching
`experiments/<lever>.md` logbook -- the branch is the code, the file is the "how
far it got and why it stopped." A negative result is a durable asset, not a dead
end.

Once a branch MERGES to `main`, DELETE it promptly (local + origin). Its content
is in `main`'s history, so keeping the branch is just noise -- we would look at
`main`'s log, never the merged branch. (If the merge was a squash, the branch's
granular per-commit history is not in `main`; capture anything worth keeping in
the squash commit message + the `experiments/` logbook BEFORE deleting.)

**Reflect parked work in `main` (READ THIS TOO).** Retention keeps the DETAILED
docs on the branch, but `main` is the authoritative record of current state -- so
landed-but-unmerged work must still be visible from `main`, or `main` silently
lies (it will call landed work "unstarted" and the next agent redoes it). The
rule: when a branch **parks** -- you end a session with landed work that is NOT
an obvious fast-follow / same-session merge -- add or refresh its row in
[`branches.md`](branches.md) (the `main`-side ledger of unmerged perf branches:
what landed, current state, why unmerged, pointer to the branch docs). A branch
that merges this session needs no row. Keep it a POINTER, not a copy -- the
branch stays the single detailed source, or the two diverge. If a `main` doc
would actively mislead (an `investigate-later.md` lever that is really done on a
branch), leave a one-line `(LANDED on perf/<branch> -- see branches.md)` in place
rather than a stale "unstarted" claim.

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

## The v0.7 lever map

Two orthogonal gap-closers (dispatch ratio AND parallel scaling) plus a
native-code track. GC is a measured non-factor -- not a v0.7 lever. **Nothing
ships until v0.7, and we work things in parallel** -- so this is a set, not a
priority queue. There is no artificial "do X before Y"; the only ordering that
matters is genuine technical dependency (noted explicitly below). The two
headline closers -- the JIT and R6 scheduler scaling -- are similar urgency;
pick up either (or both, in parallel) freely.

- **Parallel scaling (R6) -- headline.** [[experiments/scheduler-decoupled-delivery]]
  (re-arms steal -> compute scaling) + [[experiments/scheduler-socket-pin]]
  (serving scaling). *True dependency*: socket-pin's migration is only FIFO-safe
  after decoupled-delivery lands -- so within R6, decoupled-delivery comes first;
  R6 as a whole has no ordering vs the JIT.
- **The type-specializing JIT (Tier 2) -- headline.** [[experiments/jit-tier2]].
  Orthogonal to R6; run alongside. (Its precondition -- narrow-`Term` -- already
  shipped.)
- **NIFs -- the native-code track.** [[experiments/nif-abi]]. Decide the A/B/C
  ABI fork (NIF-0) before the rest of its own chunks; independent of the others.
- **Make the meter trustworthy.** Reconcile the app-latency verdict tooling +
  co-load basket with the decided methodology ([[experiments/meter-fix]]). Useful
  early so A/B numbers are trustworthy, but not a gate on starting other levers.
- **Secondary:** [[experiments/narrow-term-immediate-identity]] (atom/pid/port
  immediates), [[experiments/cold-start]] (boot bytecode; high leverage for the
  Gleam/escript/mix noshell story), [[experiments/dist-io-uring]] (erly-owned,
  marginal), [[experiments/dispatch-levers]] (mostly spent -- residual only).
- **In parallel, always:** the differential-testing tail (see the backlog).

Deeper, not-yet-measured wins surfaced by the data-model investigations live in
`investigate-later.md` -- the queue of levers to scope when capacity allows.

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
4. Land if it clears the perf bar (with ADR-0009 criterion evidence if it adds
   unsafe), OR if it improves readability even with a null perf result (a
   readability win is still a win -- land it on that merit). Otherwise **park the
   branch + write the result** (perf number AND any readability note) -- do not
   delete it.
5. Only delete the branch once merged to `main`.
