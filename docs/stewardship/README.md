# Stewardship

Working notes on DREAM's direction, trust model, goals, and
deliberate non-goals. The intent is to make the project's posture
explicit so that any proposed work -- a feature, a refactor, a
library upgrade, an API change, a breaking-change call, an
observation surfaced during a review -- can be evaluated against a
stable reference instead of restated intuition.

These docs are about long-lived guiding principles, not about any
particular review or report. They name the axes the project takes
seriously, the disciplines that hold them up, and the directions that
are explicitly out of scope. They should outlive any particular
finding, proposal, or working pass.

A dense summary of every doc in this directory lives in the project's
top-level `CLAUDE.md`. The files below are the authority on each axis
when an axis is in play.

## Layout

- `posture.md` -- what DREAM is, who it is for, the v0.5 acceptance
  test, the project's stage, and the recurring disciplines.
- `goals-and-non-goals.md` -- testable shipping criteria the project
  optimizes for, and the explicit non-objectives it declines.
- `scope-and-completeness.md` -- DREAM's per-milestone "ready"
  definition. Distinguishes out-of-domain scope cuts (permanent,
  principled) from deferred entries (engineering-bounded, with
  concrete reasons). Per-milestone deliverables are non-negotiable
  once committed.
- `beam-compatibility.md` -- the load-bearing axis. What
  BEAM-compatible means, how deviations are surfaced, when
  extensions are allowed (additive only), and the discipline of
  citing OTP source rather than inferring behaviour.
- `trust-model.md` -- per-tier trust posture. v0.1-v0.4
  single-tenant; v0.5+ multi-tenant hardening per the
  `~/projects/dreamvm-docs/multi-tenant-security/` roadmap.
- `resilience.md` -- how DREAM's runtime behaves when things go
  wrong (errors as values, the interpreter staying in defined
  states, fail-fast on invariant violations).
- `performance-bar.md` -- per-crate budget shape, the BEAM-relative
  baseline (DREAM should not be embarrassingly slower at v0.1; it
  should be competitive by v0.5).
- `simplicity.md` -- the clarity bar DREAM code has to clear, when
  an abstraction earns its place, the layer rule, the codebase's
  functional flavor.
- `test-discipline.md` -- the real-`.beam`-fixture spine,
  differential testing against C BEAM (ADR 0008), when constructed
  inputs are acceptable, the failing-test-before-fix rule.
- `ecosystem-citizenship.md` -- filing OTP issues upstream, citing
  OTP source as authority, staying compatible with what BEAM tools
  expect, no silent OTP-version drift.
- `erly-boundary.md` -- where functionality lives (erly vs DREAM):
  erly = composable BYO-runtime primitives, DREAM = one opinionated VM
  assembly + first-class Rust processes. The "would a non-DREAM
  consumer want it?" test, the leaf/substrate/OTP-service sorting, and
  the erly-first "wrap erly, don't fork" policy.

## How to use these docs

When a piece of proposed work shows up -- a feature idea, a refactor
proposal, a library upgrade, an observation from a review pass, a
"this code feels off" instinct -- the question is not "is the
proposer wrong" but "does this map to something the project has
committed to or explicitly declined."

Common shapes:

- Work aligned with a stated goal: just do it.
- Work that lands on a stated non-goal: decline; the close note
  references the relevant doc so the next person sees why.
- Work that touches BEAM-compatibility: the bar is `beam-
  compatibility.md` -- additive extensions are welcome, semantic
  deviations are not, and the differential oracle (ADR 0008) is
  how we keep ourselves honest.
- Work that does not map to anything here: either it is plain
  maintenance (just do it) or it is a stewardship-level question
  the docs have not yet taken a position on. In the latter case,
  the conversation happens here, before the work, not in a
  refactor PR.

## What this directory is not

Not a marketing surface. Not a public security policy. Not an
exhaustive design document. Audience is the maintainer and the
agents working on the codebase. If a doc grows past one screen, it
probably wants to be split.
