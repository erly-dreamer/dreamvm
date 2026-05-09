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

**Phase 8 in progress.** Source-analysis foundations: focused
crates with clear shape, purpose, and notional consumer profile
(language servers, static analyzers, deployment tooling, forensic
inspectors). Per `docs/stewardship/scope-and-completeness.md`,
the bar for adding a crate is clear shape + purpose + notional
consumer profile -- a *named* external consumer is not required.
All four phase-8 candidates clear that bar and have stayed
anticipated long enough; building them out now.

Phase-8 crates to land:
- `rizer-gleam-cache` (layer 2): **shipped.** Parser for Gleam
  per-module type cache files (Cap'n Proto packed framing).
  Vendored schema from Gleam 1.15.0; five reproducible fixtures
  built from committed `.gleam` sources; nested-shape and field-
  presence assertions; parse-path InvalidUtf8 trigger test. See
  `docs/crates/rizer-gleam-cache.md`.
- `rizer-core-erlang` (layer 3): **shipped.** Typed Core Erlang
  AST (25 cerl-tree variants + Module). v0.1 ships `from_term`
  (ETF decoder; the natural input from
  `compile:forms(_, [to_core, binary])`) and a best-effort
  `render` matching `core_pp.erl`. Text parser deferred with
  engineering reason (porting core_parse.yrl + core_scan.erl is
  its own focused release). 8 oracle fixtures + per-fixture
  structural sentinels via `gen-core-erlang-oracle`. See
  `docs/crates/rizer-core-erlang.md`.
- `rizer-source` (layer 2): **shipped.** Tree-sitter + rowan
  source parsing for Erlang / Elixir / Gleam. `parse(language,
  source) -> ParsedSource` with byte-range / line-column
  helpers, lossless round-trip via synthetic `$gap` tokens for
  whitespace bytes between named tree-sitter nodes. Three
  fixtures per language; FxHash-based `SyntaxKind` for
  cross-process determinism. See `docs/crates/rizer-source.md`.
- `rizer-project` (layer 3): **shipped.** Mix / rebar3 / Gleam
  project layout discovery via filesystem-and-heuristics (NOT
  subprocess-driven; probe-tool adapter deferred). Detects single-
  app, umbrella / multi-app, and Gleam packages. Five committed
  fixture trees; 63 tests. No rizer workspace deps. See
  `docs/crates/rizer-project.md`.

Cadence per crate: PM-written scope doc, Sonnet implementation,
fresh-eyes chunk-boundary review, followups in the same commit,
status flip to ready. Phase-8 cumulative review at the end.

## Up next

- **Phase 8 cumulative review.** Cross-chunk audit after the
  four crates land. Same discipline as phase-7.5: ADR 0004
  consolidation candidates, doc drift, by-design candidates,
  ADR amendments earned.
- **Phase-6 scope-doc deferred follow-ons** (small): the
  rizer-spec-diff per-position consumer-facing data and the
  rizer-beam-diff BehavioursDiff per-side classification.
  These wait for a typing-lattice consumer (rizer-spec-diff)
  and additional rizer-beam-diff consumers respectively. No
  action this phase.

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
