# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=150 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell.

See `loop.md` for how to update this file.

## Update protocol

- Work moves *out* of *Now* when complete (deleted, not struck
  through).
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.

## Now

**Phase 8 complete.** Source-analysis foundations shipped. Four
focused crates earned their place via clear shape + purpose +
notional consumer profile, even without a named external consumer
in hand:

- `rizer-gleam-cache` (layer 2): Gleam per-module type cache
  reader. Vendored schema from Gleam 1.15.0 (Cap'n Proto packed
  framing); five reproducible fixtures.
- `rizer-core-erlang` (layer 3): typed Core Erlang AST + ETF
  decoder + best-effort text renderer. Text parser deferred with
  engineering reason; 8 oracle fixtures via
  `gen-core-erlang-oracle`.
- `rizer-source` (layer 2): tree-sitter + rowan source parsing
  for Erlang / Elixir / Gleam. Lossless round-trip via synthetic
  `$gap` tokens; FNV-1a-hashed `SyntaxKind` for cross-process
  determinism (now a `by-design.md` entry).
- `rizer-project` (layer 3): Mix / rebar3 / Gleam project layout
  discovery via filesystem-and-heuristics. Probe-tool adapter
  deferred to a future focused crate.

Phase-8 cumulative review followups: `01-architecture.md`
promotes the four crates out of the "anticipated" block;
plan.md and by-design corrected for FNV-1a-vs-FxHash drift and
the `$gap` token rationale; scope docs flagged for the dep-
extraction-deferral inconsistency in rizer-project (corrected
in same commit). No ADR 0004 / 0011 violations found.

## Up next

*No active follow-on chunks queued.* The two phase-6 scope-doc
deferred items (rizer-spec-diff per-position, rizer-beam-diff
BehavioursDiff per-side classification) wait for forcing
functions. Phase 9's `rizer-trace-events` stays anticipated. Move
items into *Now* when something earns promotion.

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** All foundation and
  protocol crates now at v0.1 ready. `rizer-etf` is the
  confirmed leading 1.0 candidate: exercised without surface
  gaps across phases 3, 6, and 7. Trigger is a consumer that
  wants the SemVer / Hyrum's Law contract ADR 0007 names; none
  exists yet. Revisit when one appears.
- **`LowLevelInstruction` consolidation.** rizer-relup
  defines a strict-subset enum to type-enforce the relup
  invariant; rizer-appup defines a unified enum carrying
  both high-level and low-level. Reconciliation
  (probably splitting rizer-appup::Instruction into
  HighLevel + LowLevel + a sum) earns its place when
  rizer-hcr-safety confirms which representation
  consumers prefer. Not earned at v0.1.
- **Deferred-benchmark ADR.** All three protocol crates and
  most format crates v0.1-readied with workload-described
  performance budgets and Criterion benchmarks deferred.
  Pattern is consistent across most crates. ADR not yet
  earned -- a future crate that breaks the pattern (must
  measure at first release because a consumer's latency
  budget forces it) is the contrast point that earns the
  ADR.

- **rizer-spec-diff per-position consumer-facing data.** The
  internal classification compares per-position to produce
  the `ParameterNarrowed` verdict, but the consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Details in
  `docs/crates/rizer-spec-diff.md` Deferred section.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
