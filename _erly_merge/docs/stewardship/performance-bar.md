# Performance bar

Erly's crates are meant to be reachable for production-like
workloads without surprise. Each crate declares a budget against
a workload that matters; benchmarks measure against the budget;
the budget is enforced or honestly named "don't be embarrassing"
for cold-path crates.

This is not a goal-post-shifted optimization target. It is the
bar that lets a tool builder or service developer hook a erly
crate into a real workload without a profile of their own to
discover surprises. Long-running cluster-peer services may
declare stricter per-deployment budgets at their application
layer; foundation-crate budgets are the floor those depend on.

## Per-crate budget, declared

Every crate's scope doc has a Performance budget section. The
section answers three things:

- **Workload.** What does the crate do under realistic load?
  "Decode N ETF messages per second on commodity x86_64." "Open
  N dist connections in steady state." "Parse a beam file of
  shape X." Specific enough that a benchmark can target it.
- **Budget.** The number we are committing to. "Under 5
  microseconds per encode of a small term." "Under 1ms for a
  full handshake on localhost." "Don't be embarrassing." The
  last is acceptable for cold-path crates as long as it is
  named.
- **Benchmarks.** Where is this measured? Criterion target at
  `crates/<name>/benches/*`. Deferred-with-reason is
  acceptable when the crate's domain has not yet been
  exercised end-to-end and the budget would be guessed; the
  deferral has to be honest (see `scope-and-completeness.md`).

A scope doc that names a budget without a measurement path is
incomplete. A scope doc that names "don't be embarrassing" as
its budget is fine if the workload genuinely is cold-path; not
if we are dodging the question.

### Idle CPU draw at the pool tier

Pool crates (`erly-dist-pool-blocking`,
`erly-dist-pool-tokio`) must respect an idle CPU budget of
~zero on a Raspberry Pi-class deployment. The blocking pool
achieves this via worker threads parked in `select(2)` at
kernel level; the tokio pool via parked tasks. Neither pool
should produce constant scheduler activity in the absence
of real I/O.

This is a stewardship-level constraint (the toolbox supports
Pi-class deployments, per `06-concurrency-direction.md`),
not just per-crate budget guidance. Designs that need
periodic wakeups (timer-based liveness probes, periodic
fan-out, etc.) implement them as on-demand triggers, not as
constant ticks.

**This bounds the idle state, not every form of spinning.**
Every clause above is qualified: *idle* draw, activity *in the
absence of real I/O*, *periodic* wakeups, *constant* ticks.
Spinning briefly while an operation is genuinely outstanding is
none of those, and reading this section as a blanket ban on
busy-polling is a misreading that has already cost one design
decision.

OTP itself ships bounded busy-wait, on by default, as a tunable:
`-sbwt` sets the scheduler busy-wait threshold, with `-sbwtdcpu`
and `-sbwtdio` for the dirty schedulers
(`erts/emulator/beam/erl_init.c`). The defaults are `medium` for
normal schedulers and `short` for both dirty kinds
(`erts/emulator/beam/erl_process.c`). A BEAM scheduler spins
before it sleeps; matching that is parity, not deviation.

So a spin-then-park design is permitted where it earns its
place, provided all four hold:

- **The steady idle state is still parked.** Nothing outstanding
  means no spinning, and the Pi-class ~zero-idle budget above is
  unchanged.
- **The spin is bounded**, by a threshold rather than running
  until work arrives. Prefer OTP's shape -- named tiers a
  deployment can pick -- over a raw microsecond count.
- **The default is conservative.** A Pi-class deployment must not
  regress by upgrading; if in doubt, default it off and let the
  latency-sensitive caller opt in.
- **It is measured**, to the same standard as anything else here.
  A spin that does not clear the measurement noise floor is
  burning power for nothing.

Per-`with_peer` latency at the blocking pool: target single-
digit microseconds (channel send + pipe write + scheduler
wakeup). At the tokio pool: similar (task wakeup + channel
send).

## Working principle

Performance comes from **not doing unnecessary work in the first
place**, far more than from optimizing a hot path after the
fact.

Each piece of work has a cost. Individually most are cheap; the
cost compounds across an entire pipeline. A 0.3ms-per-call
overhead looks fine in isolation; six of them per request times
a thousand requests is visible latency. Watch the compounding,
not just the individual microbenchmark.

## Readability is the bound

Optimizations that obscure intent trade a forever cost (every
future reader) against a one-time benefit. Decline that trade by
default.

**Worth doing without a benchmark** because the win is obvious
in shape and readability is preserved or improved:

- Consolidating redundant traversals, dispatches, lookups.
- Picking the right data structure for a known access pattern
  (HashMap when there are repeated lookups; Vec when iteration
  dominates; an index struct when the map is built once and
  consulted many times).
- Avoiding a clearly unnecessary allocation, clone, or
  conversion.
- Localized refactors where the optimized form is also the
  cleaner form.

**Need a benchmark, profile, or repro before they land** because
the readability cost is real:

- Clever encoding, lookup, or layout schemes that change how the
  code reads (`SmallVec` over `Vec`, custom interner, etc.).
- Big-O claims without a realistic N. A linear scan over a
  small fixed set is often the right shape; the constant-factor
  win of HashMap is not free.
- Optimizations on idle or rarely-hit paths (CLI startup, error
  formatting, fixture-loading helpers).
- Anything that asks the reader to look up a comment to
  understand what the code is doing.

Measurement is a tiebreaker for the second list, not a gate on
the first.

## Hot paths and cold paths

The split is per-crate, declared in the scope doc. Examples:

- **Hot.** `erly-etf` decode of a single term, `erly-erldist`
  state machine event handling, `erly-rpc` encode of a `call`,
  any per-message work in a streaming decoder. These get
  measured; regressions block merges.
- **Cold.** Connection setup, scope-doc-time configuration,
  one-shot CLI initialisation, error formatting, fixture
  loaders. "Don't be embarrassing" is acceptable; a regression
  here does not block merges absent a stewardship-level
  decision.

The split is not a hierarchy ("hot is more important"). Cold
paths still have to work; they just do not have to be fast.

## Hard caps on the input side

Format and protocol crates carry process-wide caps that bound
runaway inputs (see `trust-model.md` for the threat-model
framing):

- Term-arity caps in ETF decoders.
- Frame-size caps in dist / EPMD framing.
- Per-crate variants for bigint limbs, binary size, atom-table
  size.

These are correctness bounds, not performance targets. Workloads
pressing against them usually indicate something upstream went
wrong, not that the cap should grow.

## What we do not act on without a profile

Categories that surface in reviews but are speculation absent
measurement. Decline these unless a profile on a real workload
disagrees:

- "This `Vec` should be a `SmallVec` because the realistic N is
  small." Maybe. Profile first.
- "This `Arc<str>` should be a custom interner." Possibly. The
  underlying allocator is usually amortizing this; speculation
  about churn without measurement is the wrong starting point.
- "This `HashMap` should be a `BTreeMap` for cache locality."
  Possible but unlikely; profile.

The exceptions are textbook algorithmic patterns whose absence
has a known cost (apply-cache in BDD-shaped algorithms, streaming
walks where materializing is exponential). Those we act on
without a profile because the pattern is well understood.

## Implications for triage

- A real performance regression against a declared budget on a
  real workload is in scope and earns priority.
- "This could be faster" without a workload, a budget, or a
  measurement is declined. Reference this doc.
- A scope doc that names a budget without a measurement path
  is incomplete; the release-readiness walk in ADR 0005
  catches this.
- Foundation-crate dependents that defeat a foundation's
  budget (re-walking what was already walked, re-allocating
  what should have been borrowed) are in scope: the
  foundation's budget assumed a calling pattern that the
  dependent broke.
