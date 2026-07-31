# Stewardship

Working notes on erly's direction, trust model, goals, and
deliberate non-goals. The intent is to make the project's
posture explicit so that any proposed work -- a feature, a
refactor, a library upgrade, an API change, a breaking-change
call, an observation surfaced during a review -- can be
evaluated against a stable reference instead of restated
intuition.

These docs are about long-lived guiding principles, not about
any particular review or report. They name the axes the project
takes seriously, the disciplines that hold them up, and the
directions that are explicitly out of scope. They should outlive
any particular finding, proposal, or working pass.

**Principles, not statute.** These steer; they are not set in
stone. Their job is to make the default choice the good one so
that most decisions do not need re-litigating -- which is most
valuable early, when there is no precedent to reason from. A
principle yields to a stronger reason, and the bar for that is
evidence, not preference: a measurement, an OTP behaviour we
verified, a case the principle's author did not have. When one
does yield, revise the doc in the same change as the code, and
say what moved -- so the next reader inherits the better rule
rather than a contradiction between the doc and the tree. Two
things to avoid in both directions: treating a principle as
unchallengeable when the evidence has moved, and reading a
narrowly-scoped rule more broadly than it is written.

A dense summary of every doc in this directory lives in the
project's top-level `AGENTS.md` "Stewardship" section. The files
below are the authority on each axis when an axis is in play.

## Layout

- `posture.md` -- what erly is, who it is for (tool builders
  and long-running Rust-side cluster-peer services), the
  Erlang / Elixir / Gleam asymmetry, the project's stage, and
  the recurring disciplines that hold it together.
- `goals-and-non-goals.md` -- testable shipping criteria the
  project optimizes for, and the explicit non-objectives it
  declines work against.
- `scope-and-completeness.md` -- the erly-specific axis that
  resolves the tension between "no speculative work" and
  "toolbox-grade completeness." Distinguishes out-of-domain
  scope cuts (permanent, principled) from deferred entries
  (engineering-bounded, with concrete reasons). States the
  ready bar: every release is complete and fit for production
  within its declared domain.
- `trust-model.md` -- per-tier trust posture: format crates,
  protocol crates, adapter crates, analysis crates, application
  crates. What we protect, what we do not.
- `resilience.md` -- how erly's crates behave when things go
  wrong (errors as values, state machines staying in defined
  states, hard caps as correctness bounds), and where fail-fast
  is the right answer instead of graceful degradation.
- `performance-bar.md` -- per-crate budget shape, the
  not-doing-unnecessary-work principle, the readability bound,
  the hot-path versus cold-path split.
- `simplicity.md` -- the clarity bar code in erly has to clear,
  when an abstraction earns its place, the layer-cuts-are-
  load-bearing rule, and the codebase's functional flavor.
- `test-discipline.md` -- the real-fixture spine, differential
  testing against OTP (ADR 0008), when constructed-input tests
  are acceptable, the failing-test-before-fix rule.
- `ecosystem-citizenship.md` -- filing OTP issues upstream,
  citing OTP source as authority, staying compatible with what
  tools expect, no silent OTP-version drift.
- `multi-otp-fixtures.md` -- when a crate earns multi-OTP
  fixture coverage, where the version-tagged fixtures live,
  the `--otp <vsn>` xtask interface and `mise exec` plumbing,
  the CI lane shape.
- `peer-otp-range.md` -- the supported peer-OTP range a
  consumer can target with a erly-built tool, distinct from
  the canonical reference pinned in `mise.toml`. Per-crate-tier
  policy, lower-bound default (oldest `otp-matrix.toml` row),
  and the `Peer-OTP:` scope-doc declaration.
- `capability-family-shape.md` (renamed from `live-family-shape.md`)
  -- the recurring shape every capability-family crate triplet
  (sans-io codec + `-blocking` + `-tokio`) follows per ADR 0029:
  trigger-and-collect vs lifecycle-and-stream pattern, entry
  points, common deps, common out-of-scope, BadRpc lifting, and
  cleanup guarantee classes. Saves each scope doc from re-deriving
  the cross-cutting structure.
- `substrate-conformance.md` -- the discipline that the
  cross-substrate conformance battery in
  `erly-node-substrate-conformance::run_all` is the executable
  spec of `NodeSubstrate`. Every implementor (`erly-node-blocking`,
  `erly-node-tokio`, a future BYO-substrate consumer) passes `run_all`; battery
  scenarios pin OTP-correct values rather than asserting
  cross-substrate agreement, so shared bugs fail too, not only
  divergences.
- `triage.md` -- consolidated routing logic for evaluating
  proposed work. The underlying docs remain the authority on
  each axis.
- `roadmap/` -- direction items that are stated goals or
  considered directions but not currently scheduled work. See
  `roadmap/README.md` for the current items. Distinct from
  `docs/design/02-roadmap.md`, which sequences the crate work.

`docs/by-design.md` is a sibling to this directory: it captures
specific callouts ("someone might ask about this exact thing")
in a single digest. This stewardship directory is the
generalized guidance; by-design records specific decisions that
pin down recurring concrete questions.

## How to use these docs

When a piece of proposed work shows up -- a feature idea, a
refactor proposal, a library upgrade, an observation from a
review pass, a "this code feels off" instinct -- the question
is not "is the proposer wrong" but "does this map to something
the project has committed to or explicitly declined." `triage.md`
is the routing tool; the other docs are the authority on each
axis.

Common shapes:

- Work aligned with a stated goal: just do it.
- Work that lands on a stated non-goal: decline; the close note
  references the relevant doc so the next person sees why.
- Work tied to a roadmap item: append to that roadmap file's
  "Observations" section as context for when the direction is
  taken up. Do not open it as standalone work on the strength
  of a roadmap-only relevance.
- Work that does not map to anything here: either it is plain
  maintenance (just do it) or it is a stewardship-level
  question the docs have not yet taken a position on. In the
  latter case, the conversation happens here, before the work,
  not in a refactor PR.

## What this directory is not

Not a marketing surface. Not a public security policy. Not an
exhaustive design document. Audience is the maintainer and the
agents working on the codebase. If a doc grows past one screen,
it probably wants to be split.
