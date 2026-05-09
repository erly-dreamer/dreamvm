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

**Phase 7.5 complete.** Focused-toolbox follow-on ships: two new
crates, their cumulative review, and the review followups.

What landed in phase 7.5:
- `rizer-app-resource` (layer 3): `.app` / `.app.src` parser.
  ApplicationResource struct, five field extractors, real-fixture
  oracle against the pinned OTP toolchain.
- `rizer-crashdump` (layer 3): `erl_crash.dump` reader. Full
  section index, typed projections for header, atoms, processes,
  ports, ETS tables, distribution, memory. Differential oracle
  (`gen-crashdump-oracle`) against crashdump_viewer. Seven memory
  fields asserted.
- `BehavioursDiff` per-side membership fields recorded as deferred
  in rizer-beam-diff scope doc.
- Phase-7.5 cumulative review followups: `MonitorTarget`
  consolidated into rizer-symbols (ADR 0004); oracle test asserts
  all 7 memory fields; with-distribution.dump self-referential
  oracle limitation documented; rizer-hcr-safety layer line
  corrected; architecture and roadmap docs updated; discipline
  lessons in by-design and ADR 0011 amendment.

## Up next

- **Phase 8 scoping.** `rizer-source`, `rizer-project`,
  `rizer-core-erlang`, and optionally `rizer-gleam-cache` stay
  anticipated until a static-analyzer-shaped consumer surfaces the
  need. No implementation without a scope doc and a clear consumer
  profile per the stewardship discipline.
- **Phase-6 scope-doc gap follow-on** (small): the
  rizer-spec-diff per-position consumer-facing data and the
  rizer-beam-diff BehavioursDiff per-side membership fields
  are recorded as deferred in their scope docs with
  engineering-trigger language. These land when an additional
  consumer surfaces the need; no action required now.
- *No active follow-on chunks queued.* Phase 8 stays
  anticipated (no consumer profile yet) and the two phase-6
  scope-doc gaps wait for forcing functions. Move items into
  *Now* when something earns promotion.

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
