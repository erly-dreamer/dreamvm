# 0007: Versioning and 1.0 stability

Status: Accepted
Date: 2026-05-26

## Context

DREAM is pre-1.0. Pre-1.0 versioning conventions (`0.x.y`) signal
that the API is allowed to change between minor versions. DREAM
leans into this: the design exploration is closed but the
implementation is new, and locking the API too early would
introduce backcompat constraints before the consumer profiles have
actually shipped anything against DREAM.

Post-1.0, the calculus inverts: real users depend on stability,
Hyrum's Law applies (every observable behaviour is a contract),
and renaming a public function is a breaking change with real
cost.

## Decision

### Pre-1.0 (v0.1 through v0.x)

- **No backcompat shims.** Renaming, restructuring, and deleting
  public surface is fine. Each milestone is the new shape.
- **No deprecation cycles.** Items are deleted, not deprecated.
- **No `#[non_exhaustive]` on public enums.** Adding a variant is
  a breaking change pre-1.0; that is the point. `#[non_exhaustive]`
  is for managing post-1.0 changes; pre-1.0 we make the change.
- **No backcompat re-exports.** If a type moves crates, the old
  location goes away.
- **No "// removed: X" comments.** Removed code is gone; git log
  carries the history.
- **Dead variants, unused fields, and unused functions get deleted.**
  Per `docs/stewardship/simplicity.md`.

The milestone deliverables are committed (v0.1 = factorial; v0.5 =
Phoenix LiveView clustered), but the shape of the APIs that get
there can move freely.

### The 1.0 trigger

The 1.0 commitment lands when:

- **The v0.6 production-grade gate is met:** DREAM is a drop-in
  BEAM replacement with no known incompatibilities, comparable-or-
  better performance vs C BEAM on the named workloads, and an empty
  BEAM-shaped backlog. (v0.5 shipped the Phoenix LiveView clustered
  acceptance gate; v0.6 is the production-grade milestone -- see
  `docs/design/02-roadmap.md`.)
- At least one external consumer is using DREAM in production
  (or a representative production-shape workload).
- The API has been through at least one "soak period" of ~3 months
  with no major restructurings.

The 1.0 sweep is a single coordinated pass:

1. Add `#[non_exhaustive]` to all public enums where post-1.0
   variant additions are anticipated.
2. Walk every public function signature and review for stability.
3. Walk every public type and review for stability.
4. Remove or move any module that should not be public.
5. Lock the supported OTP range explicitly.
6. Tag 1.0; cut a release announcement.

After 1.0, semver is strict: breaking changes are 2.0; non-breaking
changes are 1.x.

### Post-1.0

- Hyrum's Law applies. Every observable behaviour is a contract.
  This includes timing properties, error message phrasing, and
  log output format.
- API stability is a real constraint. Renaming a public function
  is a breaking change.
- BEAM compatibility is **still non-negotiable** post-1.0; that
  is not a stability decision, it is a project-identity decision.
- Deprecation cycles begin: items are deprecated with a `#[deprecated]`
  attribute pointing at the replacement, removed in the next major.

## Consequences

- Pre-1.0 contributors can move fast. No "we can't change this
  because someone might depend on it" arguments hold weight.
- Pre-1.0 consumers know what they are signing up for. The version
  number is honest.
- The 1.0 sweep is a real chunk of work, not a version-bump-and-
  call-it-done. It is sized accordingly in the v0.6 / 1.0 roadmap.
- Post-1.0, DREAM gets harder to evolve. That is the cost of
  committing to stability; we pay it deliberately, not by accident.

## What this does not say

- BEAM compatibility is not a pre-1.0 affordance. DREAM's BEAM-
  compatibility commitment holds pre-1.0 and post-1.0. The 1.0
  sweep does not touch BEAM semantics; it touches the Rust API
  surface.
- The pinned OTP version may bump pre-1.0 and post-1.0; bumping
  is per `docs/stewardship/ecosystem-citizenship.md` either way.
- Pre-1.0 freedom is about DREAM's Rust API. The CLI surface, the
  config file format, and the `.beam` semantic guarantees may
  stabilise earlier than 1.0 if real consumers depend on them.
  Per-surface stability declarations live in the relevant scope
  doc.
