# 0005: Per-crate scope docs

Status: Accepted
Date: 2026-05-07

## Context

The bar for a `rizer` crate is "no obvious footguns, no
surprising missing functionality, production-safe with
reasonable confidence." Without a written scope, that bar is a
moving target. "Complete" becomes a vibe, and a crate either
never ships (perfectionism) or ships as a half-built
advertisement for itself (over-eagerness).

Every crate needs a finite, declared finish line for each
release it cuts. The first release we cut for a crate (typically
tagged v0.1) is held to the same ready bar as every subsequent
release: complete and fit for production use within its declared
domain. Version numbers are bookkeeping, not stages.

## Decision

Every crate in `crates/` has a matching scope doc at
`docs/crates/<name>.md`. The scope doc is required before the
crate has any non-test dependents in the workspace.

The doc declares, at minimum:

- **What this crate is.** One paragraph.
- **Scope.** What is in. Concrete API surface, formats /
  protocol versions covered, OTP versions targeted, and
  similar.
- **Out of scope.** What is explicitly not here, with reasoning.
  Each entry is classified as one of:
  - *Out of domain.* Permanent, principled scope cut. The crate
    is deliberately not the place for this. Out-of-domain
    entries get a one-line reasoning describing what kind of
    crate this is.
  - *Deferred (with engineering reason).* In-domain
    functionality that a reasonable third-party tool builder
    would expect, but which the current release ships without
    for a concrete engineering reason (upstream dep blocked,
    fixtures unavailable, fuzz infra not yet in workspace,
    measurement gap, etc.). "No internal rizer crate consumes
    this yet" is **not** a sufficient reason; that polls the
    wrong audience. "We will get to it later" is also **not**
    sufficient; without an engineering blocker, the right move
    is to do the work before the crate ships ready. See
    `docs/stewardship/scope-and-completeness.md` for the
    discriminator and the tool-builder test.

  This is the load-bearing section: it makes "complete" finite
  and honest.
- **Definition of done.** What this release covers, concretely.
  Specific. Subsequent releases append their own DoD entries
  rather than overwriting.
- **Performance budget.** The workload that matters and the
  bound. "Don't be embarrassing" is acceptable for cold-path
  crates as long as it is named.
- **Test strategy.** Real fixtures, property tests, fuzz
  targets, differential tests against OTP -- whichever apply.
- **Runtime stance.** Sans-io? Sync? Async-permitted? Inherits
  from a parent ADR? State it.
- **Status.** Not started / in progress / ready / shipped.
  Plus the version tag of the current or next release (v0.1,
  v0.2, etc.) as a separate line.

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

Status: not started | in progress | ready | shipped
Release: v0.1 (or current tag)
Layer: N (see xtask layer map)

## What this crate is

One paragraph.

## Scope

- Bullet list of what is in.

## Out of scope

Classify each entry as out-of-domain or deferred (with an
engineering reason). See
`docs/stewardship/scope-and-completeness.md`.

### Out of domain

- Bullet list of permanent, principled scope cuts with one-line
  reasoning each.

### Deferred (with engineering reason)

- Bullet list of in-domain entries with concrete engineering
  reasons. "No internal consumer yet" and "we will get to it
  later" are not valid reasons.

## Definition of done

- Bullet list of concrete deliverables for this release.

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

## Release-readiness checklist

When the implementing items for a release land and the
maintainer is about to bump `Status:` from `in progress` to
`ready`, walk this checklist. Skipping any of these has cost
the project audit cycles in the past.

- Every Definition-of-done bullet is either shipped or moved to
  Open questions / future work with a one-line rationale. A DoD
  bullet that quietly didn't ship is a contract gap; surface it
  rather than dropping it silently.
- Every Out-of-scope entry is classified as out-of-domain or
  deferred (with engineering reason). Out-of-domain entries
  have a one-line reasoning. Deferred entries have a specific
  engineering reason that is **not** "no internal rizer
  consumer yet" and **not** "we will get to it later." Run the
  tool-builder test in
  `docs/stewardship/scope-and-completeness.md` for any entry
  that is not obviously out-of-domain. A scope doc that fails
  this walk does not clear ready.
- The "Per-crate at-a-glance" table in
  `docs/design/02-roadmap.md` reflects the new status (`ready`)
  and the release tag.
- Every item the Scope section claims about the public API
  actually exists (functions named, error variants reachable).
  A scope-doc claim with no implementation is a worse footgun
  than no scope-doc claim at all.
- The Performance budget bullets describe what was measured. If
  a bullet's workload differs from what the benchmark covers,
  reframe the bullet honestly (or move the unmeasured slice to
  Open questions).
- Open questions reflect the post-implementation state: what
  was resolved is removed; what was deferred is recorded with a
  trigger for revisiting.
- Plan-level concerns that only matter to this crate live in
  the scope doc, not duplicated in `docs/process/plan.md` Open
  questions.

The release-readiness walk applies to every release the crate
cuts, not just the first. A ready bar that loosens for "later
releases" is a ready bar in name only.
