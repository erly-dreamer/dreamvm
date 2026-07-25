# 0005: Per-crate scope docs

Status: Accepted
Date: 2026-05-26

## Context

The bar for a DREAM crate is "complete and fit for purpose within
its declared scope" -- per `docs/stewardship/scope-and-completeness.md`.
Without a written scope, that bar is a moving target. "Complete"
becomes a vibe, and a crate either never ships (perfectionism) or
ships as a partial implementation dressed up as principled cuts.

Every crate needs a finite, declared finish line for each milestone
it ships into. The first milestone is held to the same ready bar
as every subsequent milestone: complete and fit for purpose within
its declared scope. Version numbers are bookkeeping, not stages.

## Decision

Every crate in `crates/` has a matching scope doc at
`docs/crates/<name>.md`. The scope doc is required before the crate
has any non-test dependents in the workspace.

The doc declares, at minimum:

- **What this crate is.** One paragraph.
- **Scope.** What is in. Concrete API surface, BIF coverage,
  bytecode-version range, OTP-version range, etc.
- **Out of scope.** What is explicitly not here, with reasoning.
  Each entry is classified as one of:
  - *Out of domain.* Permanent, principled scope cut. The crate
    is deliberately not the place for this.
  - *Deferred (with engineering reason).* In-domain functionality
    not in the current milestone, with a concrete engineering
    reason. "No internal consumer yet" and "we will get to it
    later" are not valid reasons. See
    `docs/stewardship/scope-and-completeness.md`.
- **Definition of done.** What this milestone covers, concretely.
  Specific. Subsequent milestones append rather than overwriting.
- **Performance budget.** Workload + bound + benchmark methodology.
- **Test strategy.** Real `.beam` fixtures, property tests,
  differential oracles -- whichever apply.
- **Runtime stance.** Sans-io? Sync? Async-permitted? Inherits
  from a parent ADR? State it.
- **Status.** Not started / in progress / ready / shipped.
- **Milestone.** v0.1, v0.2, etc. Separate line.

The Status and Milestone lines, and the fixed heading list above, are
retired by the 2026-07-25 amendment at the end of this ADR; the
content requirements survive.

The doc is not a ceremony. It is the artifact that lets a future
contributor tell whether a crate is ready, what "ready" means, and
whether their PR keeps it that way.

## Consequences

- Writing a crate starts with writing the scope doc. This is
  friction; it is the friction that prevents premature scope.
- Reviewing a crate's PR includes reviewing the scope doc. PRs that
  grow scope without updating the doc surface a scope question
  that needs an explicit decision.
- A doc per crate adds maintenance load. The load is justified by
  the alternative being "complete" as a moving goalpost.

## Template

Superseded by the 2026-07-25 amendment below; kept for the record.
Do not copy it for a new crate -- read a recent scope doc instead.

```markdown
# dreamvm-<name>

Status: not started | in progress | ready | shipped
Milestone: v0.1 (or current tag)
Layer: N (see xtask layer_map)

## What this crate is

One paragraph.

## Scope

- Bullet list of what is in.

## Out of scope

Classify each entry as out-of-domain or deferred (with an engineering
reason). See `docs/stewardship/scope-and-completeness.md`.

### Out of domain

- Bullet list of permanent, principled scope cuts with one-line
  reasoning each.

### Deferred (with engineering reason)

- Bullet list of in-domain entries with concrete engineering
  reasons.

## Definition of done

- Bullet list of concrete deliverables for this milestone.

## Performance budget

- Workload: ...
- Budget: ...
- Benchmarks: ...

## Test strategy

- Real fixtures: ...
- Property tests: ...
- Differential tests against C BEAM: ...

## Runtime stance

Sans-io / sync-only / async-permitted / inherits from ADR NNNN.
```

## Release-readiness checklist

Before declaring a crate ready for a milestone it ships into, walk
this checklist:

- Every deliverable the doc commits to is either shipped or moved to
  open questions / future work with a one-line rationale.
- Every out-of-scope entry is classified as out-of-domain or
  deferred (with engineering reason). Deferred entries have a
  specific engineering reason that is **not** "no internal consumer
  yet" and **not** "we will get to it later."
- Every item the doc claims about the public API actually exists
  (functions named, error variants reachable).
- Where the crate carries a measured performance bound, the doc
  describes what was measured. A crate with no benchmark says
  nothing rather than inventing a budget.
- Open questions reflect the post-implementation state.

The release-readiness walk applies to every milestone the crate
ships into, not just the first.

## Amendments

**Required content, not required headings; readiness labels retired
(added 2026-07-25).**

The Decision above mandated a fixed section list and a literal
template including `Status:` and `Milestone:` lines and a
`## Performance budget` heading. A deliberate workspace-wide rewrite
retired that shape: readiness labels and milestone narration rotted
faster than the code they described, and
`docs/stewardship/documentation.md` names milestone and readiness
narration as a smell in docs a reader consults to understand current
behaviour. Provenance lives in git history, `CHANGELOG.md`, and the
annotated tags.

What this ADR requires now:

- Scope docs declare **content**, not headings. Every doc still says
  what the crate is, what is in scope, what is out (classified as
  out-of-domain or deferred-with-engineering-reason), its runtime
  stance, and how it is verified. The heading names and order are the
  author's call -- most docs land on Purpose ... Verification.
- **No `Status:` line and no `Milestone:` line.** A scope doc
  describes what the crate does today. `Layer: N` stays: it is a
  structural fact `cargo xtask check-layers` mirrors.
- **A `## Performance budget` section only where a budget exists** --
  a workload, a bound, and the benchmark that measured it. Crates
  with no measured bound omit the section rather than carrying an
  empty template stanza. `docs/stewardship/performance-bar.md`
  governs when a budget is required at all.

The substance requirements are unchanged and still binding: the
out-of-scope classification rules, the invalid-deferral-reason rules,
and the release-readiness walk. Only the ceremony was dropped.

A finding that a scope doc "is missing its `Status:` line,
`Milestone:` line, or `## Performance budget` section" is, on its own,
not a defect under this ADR.
