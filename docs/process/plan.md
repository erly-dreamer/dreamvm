# DREAM plan

The rolling-resolution plan. Forward-looking. Detail decreases with
distance from *Now*. Past items are pruned.

Target: <=250 lines.

See `loop.md` for how to update this file. Per ADR 0005, per-crate
detail lives in `docs/crates/<name>.md`; this doc names work units
and points at the canonical detail rather than duplicating it.

## Update protocol

- *Now* holds the in-progress chunk plus its DoD. One chunk at a
  time per loop.md's single-stream rule.
- *Last completed* is capped at one item and overwritten on each
  chunk completion. Git log is the canonical history.
- A chunk is the DoD-reaching unit (the cohesive buildout commit
  per loop.md), not the commit count. Buildout + review-fix +
  status-flip is one chunk across two or three commits.
- *Recent discoveries* gets distilled and emptied at each loop
  step.
- *Eventually* points at the roadmap; do not duplicate the
  roadmap here.
- Each chunk entry: chunk name, then pointers to the canonical
  detail (scope doc, topic doc, first-90-days section). No
  inlined content.

## Now

**Scope-doc chunk for the v0.1 crate set.**

Write the 10 remaining `docs/crates/<name>.md` files in layer
order, following the template in
`docs/decisions/0005-per-crate-scope-docs.md` and the shape
established by `docs/crates/dreamvm-term.md`. Each scope doc
declares Status: not started, Milestone: v0.1.

Order (per `docs/design/01-architecture.md` layer map):

1. `dreamvm-loader` (layer 4)
2. `dreamvm-atom-table`, `dreamvm-error` (layer 5)
3. `dreamvm-ir`, `dreamvm-bif-erlang` (layer 6)
4. `dreamvm-interp`, `dreamvm` (layer 7)
5. `dreamvm-cli` (layer 8)
6. `dreamvm-test-harness`, `dreamvm-test-fixtures` (test infra)

### Definition of done (this chunk)

- 10 scope docs landed, ADR-0005 template followed.
- Each scope doc concrete enough that a fresh implementor can
  write the crate against it (the bar set by
  `dreamvm-term.md`).
- Plan.md *Up next* unchanged after the chunk (scope docs do not
  shift the implementation order).

### Carried-forward follow-ups (gated, with engineering reasons)

None.

## Up next (A: foundation implementations)

The bottom of the dependency graph. Each is one cohesive commit
per `loop.md`'s buildout discipline.

- **A1: dreamvm-term v0.1.** Scope:
  [`docs/crates/dreamvm-term.md`](../crates/dreamvm-term.md).
  Reference: `~/projects/dreamvm-docs/term-representation/`,
  decision-deck #2 / #3, ADR 0004.
- **A2: dreamvm-test-fixtures v0.1.** Scope:
  `docs/crates/dreamvm-test-fixtures.md` (lands in *Now*).
  Reference: `~/projects/dreamvm-docs/test-infrastructure/`,
  ADR 0008. Includes the xtask `gen-fixtures` subcommand and
  the committed `factorial.erl` / `factorial.beam` pair.
- **A3: dreamvm-error v0.1.** Scope:
  `docs/crates/dreamvm-error.md` (lands in *Now*). Reference:
  `~/projects/dreamvm-docs/error-model/`, decision-deck #14.
- **A4: dreamvm-atom-table v0.1.** Scope:
  `docs/crates/dreamvm-atom-table.md` (lands in *Now*).
  Reference: `~/projects/dreamvm-docs/atom-table/`,
  decision-deck #1.

## Soon (B: loader, IR, BIFs, interpreter)

The middle of the graph. Each chunk lands with at least one real
`.beam` fixture and a differential oracle entry.

- **B1: dreamvm-loader v0.1.** Scope:
  `docs/crates/dreamvm-loader.md` (lands in *Now*). Reference:
  `~/projects/dreamvm-docs/application-controller-bootstrap/`
  loader sections, first-90-days week 2.
- **B2: dreamvm-ir v0.1.** Scope: `docs/crates/dreamvm-ir.md`
  (lands in *Now*). Reference:
  `~/projects/dreamvm-docs/dispatcher-internals/` IR sections,
  decision-deck #5 (fixed-size instructions), first-90-days
  week 3.
- **B3: dreamvm-bif-erlang v0.1 (hand-written).** Scope:
  `docs/crates/dreamvm-bif-erlang.md` (lands in *Now*).
  Reference: `~/projects/dreamvm-docs/bif-integration/`, ADR
  0003 (macro deferred to v0.2), first-90-days weeks 5 + 8.
- **B4: dreamvm-test-harness v0.1.** Scope:
  `docs/crates/dreamvm-test-harness.md` (lands in *Now*).
  Reference: `~/projects/dreamvm-docs/test-infrastructure/`,
  first-90-days week 10.
- **B5: dreamvm-interp v0.1.** Scope:
  `docs/crates/dreamvm-interp.md` (lands in *Now*). Reference:
  `~/projects/dreamvm-docs/dispatcher-internals/`,
  `~/projects/dreamvm-docs/process-model/`, first-90-days weeks
  4-6 + week 9.

## Eventually (C: top-level, hardening, ship)

- **C1: dreamvm + dreamvm-cli v0.1.** Scopes:
  `docs/crates/dreamvm.md`, `docs/crates/dreamvm-cli.md` (both
  land in *Now*). Reference:
  `~/projects/dreamvm-docs/cli-and-config/`, first-90-days
  weeks 6 + 9. DoD: `dreamvm-cli run factorial.beam fact 20`
  prints `2432902008176640000`.
- **C2: differential oracle coverage pass.** Reference: ADR
  0008, `~/projects/dreamvm-docs/test-infrastructure/`,
  first-90-days week 10. Generates + commits oracles for
  `dreamvm-bif-erlang`, `dreamvm-interp`, `dreamvm-loader`.
- **C3: CI workflow.** GitHub Actions running `just preflight`
  on PR + push. Reference: first-90-days week 1 day 2.
- **C4: release-readiness walks per ADR 0005.** Per-crate
  `Status: ready` bump after walking the checklist in
  `docs/decisions/0005-per-crate-scope-docs.md` for each of the
  11 crates.
- **C5: tag v0.1.0.** Bump `workspace.package.version` from
  `0.0.0` to `0.1.0`. Release notes, README finalization.
  Reference: first-90-days week 12.

Cross-references for the full v0.1 picture:

- `docs/design/02-roadmap.md` -- per-crate at-a-glance table,
  v0.1 success criterion, dependency timing.
- `~/projects/dreamvm-docs/roadmap/discussion.md` -- the
  exploration the workspace roadmap synthesises.
- `~/projects/dreamvm-docs/first-90-days/discussion.md` --
  week-by-week tactical detail. Stale crate-list section now
  corrected; week-by-week sequencing remains the canonical
  pacing reference.

v0.2+ items graduate from *Eventually* into *Soon* once the v0.1
release-readiness chunk (C4 / C5) lands.

## Recent discoveries

(empty)

## Open questions

- **erly-concurrency Wave 2 landing date.** DREAM v0.3 cannot
  start until `erly-erldist-tokio`, `erly-rpc-tokio`,
  `erly-epmd-tokio` ship at erly. v0.1-v0.2 are insulated. Confirm
  timing before v0.3 work begins.

Closed by the current plan shape (recorded here for the next
maintainer):

- Workspace package version: bumped to `0.1.0` in C5; v0.0.0
  until then.
- `dreamvm-test-fixtures` shape: directory of `.erl` sources +
  committed `.beam` outputs, regenerated by xtask
  `gen-fixtures`. Lands in A2.
- CI host: GitHub Actions; chunk C3.
- Chunk granularity: one cohesive commit per crate per loop.md;
  status flip + plan sync is a second commit per crate.
