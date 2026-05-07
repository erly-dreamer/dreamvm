# 0005: Per-crate scope docs

Status: Accepted
Date: 2026-05-07

## Context

The bar for a `rizer` crate is "no obvious footguns, no
surprising missing functionality, production-safe with
reasonable confidence." Without a written scope, that bar is a
moving target. "Complete" becomes a vibe, and a crate either
never ships (perfectionism) or ships as a half-built advertisement
for itself (over-eagerness).

Every crate needs a finite, declared finish line for its current
release.

## Decision

Every crate in `crates/` has a matching scope doc at
`docs/crates/<name>.md`. The scope doc is required before the
crate has any non-test dependents in the workspace.

The doc declares, at minimum:

- **What this crate is.** One paragraph.
- **Scope.** What is in. Concrete API surface, formats / protocol
  versions covered, OTP versions targeted, and similar.
- **Out of scope.** What is explicitly not here, with reasoning.
  This is the load-bearing section: it makes "complete" finite.
- **Definition of done for v0.1.** What the first usable
  release looks like. Specific.
- **Performance budget.** The workload that matters and the
  bound. "Don't be embarrassing" is acceptable for cold-path
  crates as long as it is named.
- **Test strategy.** Real fixtures, property tests, fuzz
  targets, differential tests against OTP -- whichever apply.
- **Runtime stance.** Sans-io? Sync? Async-permitted? Inherits
  from a parent ADR? State it.
- **Status.** Not started / in progress / v0.1 ready / shipped.

The doc is not a ceremony. It is the artifact that lets a future
contributor (human or agent) tell whether a crate is ready, what
"ready" means, and whether their pull request keeps it that way.

## Consequences

- Writing a crate starts with writing the scope doc. This is
  friction; it is the friction that prevents premature scope.
- Reviewing a crate's PR includes reviewing the scope doc. PRs
  that grow scope without updating the doc are surfacing a
  scope question that needs an explicit decision.
- A doc per crate adds maintenance load. The load is justified
  by the alternative being "complete" as a moving goalpost.
- An empty `docs/crates/` directory is a signal that the
  workspace is just `xtask`, not that we forgot to write
  anything.

## Template

```markdown
# rizer-<name>

Status: not started | in progress | v0.1 ready | shipped
Layer: N (see xtask layer map)

## What this crate is

One paragraph.

## Scope

- Bullet list of what is in.

## Out of scope

- Bullet list of what is explicitly not here, with reasoning.

## Definition of done for v0.1

- Bullet list of concrete deliverables.

## Performance budget

- Workload: ...
- Budget: ...
- Benchmarks: ...

## Test strategy

- Real fixtures: ...
- Property tests: ...
- Fuzz targets: ...
- Differential tests against OTP: ...

## Runtime stance

Sans-io / sync-only / async-permitted / inherits from ADR NNNN.
```

## v0.1-close checklist

When the implementing items for a crate land and the maintainer
is about to bump `Status:` from `in progress` to `v0.1 ready`,
walk this checklist. Skipping any of these has cost the project
audit cycles in the past.

- Every Definition-of-done bullet is either shipped or moved to
  Open questions / future work with a one-line rationale. A DoD
  bullet that quietly didn't ship is a contract gap; surface it
  rather than dropping it silently.
- The "Per-crate at-a-glance" table in `docs/design/02-roadmap.md`
  reflects the new status (`v0.1 ready`).
- Every item the Scope section claims about the public API
  actually exists (functions named, error variants reachable).
  A scope-doc claim with no implementation is a worse footgun
  than no scope-doc claim at all.
- The Performance budget bullets describe what was measured. If
  a bullet's workload differs from what the benchmark covers,
  reframe the bullet honestly (or move the unmeasured slice to
  Open questions).
- Open questions reflect the post-implementation state: what was
  resolved is removed; what was deferred is recorded with a
  trigger for revisiting.
- Plan-level concerns that only matter to this crate live in the
  scope doc, not duplicated in `docs/process/plan.md` Open
  questions.
