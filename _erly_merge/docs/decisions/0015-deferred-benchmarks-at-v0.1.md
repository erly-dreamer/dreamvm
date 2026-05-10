# 0015: Deferred Criterion benchmarks at v0.1

Status: Accepted
Date: 2026-05-10

## Context

Most rizer crates have shipped v0.1 with a workload-described
performance budget and Criterion benchmarks "deferred." The pattern
is now consistent across roughly fifteen crates spanning every
phase shipped to date -- format readers (`rizer-cover`,
`rizer-msacc`, `rizer-instrument`, `rizer-fprof`, `rizer-cprof`,
`rizer-eprof`, `rizer-dets`, `rizer-disk-log`, `rizer-mnesia`,
`rizer-trace-events`, `rizer-ttb`, `rizer-ets-snapshot`),
view crates (`rizer-crashdump-resolver`, `rizer-crashdump-diff`),
analysis tier (`rizer-xref`), and protocol crates (`rizer-epmd`,
`rizer-erldist`, `rizer-rpc`, `rizer-cluster`, `rizer-explorer`,
`rizer-cookie`).

The `Performance budget` section of each scope doc names a workload
and budget, declines to commit to a measured number, and cites
"don't be embarrassing" against a cold path or "deferred until
a consumer surfaces a workload pressing the budget" against
warmer paths. `docs/stewardship/performance-bar.md` already
describes the framework; what it does not say is whether the
*deferral itself* is acceptable as policy or only as a
case-by-case dispensation.

The original plan.md open question framed the contrast point as
"a future crate that breaks the pattern (must measure at first
release because a consumer's latency budget forces it)." That
contrast point has not appeared. Every shipped crate has either
been cold path or had no consumer pushing on a latency number.

This ADR ratifies the pattern rather than continuing to treat
each deferral as bespoke.

## Decision

**Criterion benchmarks are not required for v0.1 readiness when
the deferral has an engineering reason that names the trigger.**
The trigger is the named contrast point: a measured workload from
a real consumer (internal rizer crate, external tool builder, or
operational deployment) pressing against the declared budget.
Deferral without a trigger is not allowed; the trigger is what
distinguishes "principled deferred" from "we forgot."

The acceptable v0.1 shapes for the `Benchmarks:` field of a
scope doc's `Performance budget` section are:

- **Cold-path crate.** "Don't be embarrassing." No benchmark
  warranted; the workload is one-shot startup, error
  formatting, fixture loading, or comparable. Honest naming
  suffices. Examples: `rizer-cookie`, `rizer-crashdump-diff`,
  `rizer-app-resource`.
- **Hot-path crate, deferred with trigger.** The crate has
  a hot path on paper but no consumer pressing it yet. The
  scope doc declares the workload, the budget, and the
  trigger that earns measured benchmarks (e.g.
  `rizer-ets-snapshot`'s "deferred until a snapshot-replay
  workload surfaces a per-row decode budget"). When the
  trigger fires, benchmarks land in a follow-on release;
  scope doc updates accordingly.
- **Hot-path crate, measured.** Crate ships with Criterion
  benchmarks at `crates/<name>/benches/*`. Required when the
  crate-domain workload has a measured consumer at v0.1 ship
  time. No current rizer crate satisfies this; `rizer-etf`
  is the leading 1.0 candidate and will likely flip to this
  shape when 1.0 lands.

The selection rule for which shape applies:

- Cold paths: shape 1.
- Hot paths without a consumer pushing the budget: shape 2.
  The trigger has to be specific enough that a maintainer
  reading it in six months knows what would force it.
- Hot paths with a consumer pushing the budget: shape 3.

A scope doc that picks shape 2 without naming a trigger is
incomplete; ADR 0005's release-readiness walk catches it.

## Consequences

**Gains.** v0.1 ships do not stall on speculative benchmark
infrastructure. Measurement comes when a real workload
exists, which is when the numbers can be defended; speculative
benchmarks against a workload that doesn't exist measure noise.
The deferred-with-trigger discipline is a positive forcing
function: the trigger is the artefact that says "this is
measurable now, here's why."

**Costs.** A hot-path crate without measured benchmarks at v0.1
is a release with a softer bar than rizer would have post-1.0.
The compromise is acknowledged: pre-1.0 we trade benchmark-as-
gate for ship velocity; post-1.0 (per ADR 0007) the bar tightens.

**Forecloses.** A future scope doc that says "Criterion
benchmarks deferred" without naming the trigger is incomplete.
A scope doc that says "Criterion benchmarks deferred until
later" is incomplete. "Later" is not a trigger.

**Does not foreclose.** A maintainer who decides that a
particular hot-path crate should ship with measured benchmarks
even without a consumer pushing the number can do that. This
ADR is about what is *required*, not about what is *forbidden*.
Adding benchmarks earlier than the trigger demands is welcome.

## Notes

`rizer-etf` is the leading 1.0 candidate and the natural first
crate to flip from shape 2 to shape 3. The trigger that earns it
is `rizer-erldist` or a future LSP / static-analysis pipeline
crate pressing the per-term decode budget on a measured workload;
when that fires, the `rizer-etf` Criterion target lands and this
ADR's deferral language no longer applies to it.

`rizer-etf-bench` as a separate benches crate is not needed: the
Criterion target lives at `crates/rizer-etf/benches/*` per
Cargo's standard layout. Adapter-style crate splits per
ADR 0003 are reserved for runtime-opinion concerns (salsa,
async); benchmark suites are not a runtime opinion.
