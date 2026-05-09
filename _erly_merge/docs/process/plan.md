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

**Phase 7 complete.** Both crates shipped at v0.1 ready
and the cumulative review pass is done.

What landed in phase 7:
- `rizer-code-server-model` (layer 5): static, sans-io
  model of the BEAM code-server load/purge/age state
  machine. Four `would_*` pure operations, predicate
  queries, `Snapshot::validate`, property tests over the
  two-version invariant.
- `rizer-hcr-safety` (layer 7): the HCR safety analyzer.
  Multi-input `HcrSafetyInput`, `SafetyReport` with typed
  `FindingKind` variants covering spec, export, behaviour,
  gen_server state-shape, code-server-state, appup
  alignment, and attribute findings.
- Fixture infrastructure: `cargo xtask gen-hcr-safety-fixtures`
  compiles five BEAM-pair fixture categories (safe-recompile,
  export-removed, spec-narrowed, gen-server-state-shape,
  callback-added) against the `mise.toml`-pinned OTP.
- ADR and by-design entries earned by phase-7 consumer
  validation.

Cumulative-review followups also landed: plan.md rolled
forward, relup/release input-shape docstring aligned with
v0.1 deferral, GenServerStateShapeChange severity-confidence
mapping documented, rizer-spec-diff per-parameter granularity
corrected, rizer-beam-diff BehavioursDiff membership gap
recorded.

## Up next

- **Phase 8 scoping.** Phase 8 (`rizer-source`,
  `rizer-project`, `rizer-app-resource`, `rizer-core-erlang`,
  optionally `rizer-gleam-cache`) stays anticipated until a
  static-analyzer-shaped consumer surfaces the need. No
  implementation without a scope doc and a clear consumer
  profile per the stewardship discipline.
- **Phase-6 scope-doc gap follow-on** (small): the
  rizer-spec-diff per-position consumer-facing data and the
  rizer-beam-diff BehavioursDiff per-side membership fields
  are now recorded as deferred in their scope docs with
  engineering-trigger language. These land when an additional
  consumer surfaces the need; no action required now.
- **ADR 0010 pattern write-up.** Five view-crate exemplars
  now carry the oracle-inheritance pattern (rizer-beam-diff,
  rizer-spec-diff, rizer-appup, rizer-relup, rizer-release).
  The ADR amendment was tracked in Open questions; still
  pending a focused commit to elevate it from per-scope-doc
  prose to a first-class ADR amendment. Earns its place when
  the next view crate enters the roadmap.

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
- **View-/diff-crate oracle-inheritance pattern (ADR 0008
  amendment, now earned).** Five view-style crates shipped
  without a dedicated differential oracle (rizer-beam-diff,
  rizer-spec-diff, rizer-appup, rizer-relup, rizer-release),
  each inheriting from oracle-backed upstream crates. Pattern
  documented per-scope-doc only; ADR amendment earns its place
  when the next view crate enters the roadmap. Tracked in
  *Up next*.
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
- **rizer-beam-diff BehavioursDiff per-side membership.**
  `BehavioursDiff` exposes only deltas (added / removed).
  rizer-hcr-safety's gen_server state detector worked
  around this by re-extracting from `CompiledModule.attributes`.
  Stable `old_members` / `new_members` fields land when an
  additional consumer surfaces the need. Details in
  `docs/crates/rizer-beam-diff.md` Deferred section.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
