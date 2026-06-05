# Bootstrap: orienting a fresh agent

The entry point for a new agent picking up DREAM. Read this first
after `CLAUDE.md`. It points at the rest of the doc tree; it does
not duplicate it.

## Project posture in one paragraph

DREAM is a Rust BEAM-compatible VM built on top of erly's
foundation crates. The compatibility contract is non-negotiable:
`.beam` files DREAM loads produce behaviourally-equivalent results
to C BEAM on the same inputs, with additive extensions only.
Layered architecture enforced by `cargo xtask check-layers`;
identity types defined once in `erly-symbols`; real `.beam`
fixtures plus differential testing against the pinned OTP version.
Pre-1.0; right design wins; no backcompat shims; dead variants get
deleted. Read `CLAUDE.md` for the full posture, disciplines, and
common pitfalls.

## Current state

v0.5 shipped: a 3-node DREAM cluster running Phoenix LiveView with
PubSub + Presence cross-node, TLS, and hot code reload. v0.6 is the
current target -- drop-in BEAM replacement, full OTP parity, no known
incompatibilities, comparable-or-better performance vs C BEAM. The
current *Now* item and phase detail live in `docs/process/plan.md`;
the milestone arc is in `docs/design/02-roadmap.md`.

## Environment setup

A fresh agent needs the following before driving implementation:

- **BEAM toolchain.** Run `mise install` once in the repo root.
  `mise.toml` pins Erlang, Elixir, Gleam versions; differential
  tests, fixture compilation, and oracle generation all run
  against these. `mise current` verifies what is active.
- **OTP source.** Clone `erlang/otp` at full depth to
  `~/github/erlang/otp/`. Cited throughout for design decisions
  and oracle authoring.
- **erly checkout.** DREAM consumes erly via path dependency at
  `../erly/`. Make sure that checkout is present and at the
  intended commit before building.
- **Rust toolchain.** Standard `rustup` install; `Cargo.toml`
  pins edition 2024 and MSRV 1.85. No nightly features in use.
- **`just`.** Install via package manager. `just gate` is the
  pre-commit gate; `just preflight` is the pre-push gate.

## How to make progress

1. Read `CLAUDE.md` end-to-end (project posture, disciplines,
   pitfalls).
2. Read `docs/process/loop.md` (the working loop -- short, read
   it whole).
3. Read `docs/process/plan.md` for the current *Now* item.
4. Pick the work: the *Now* item if continuing in-flight, or the
   next *Up next* item if *Now* has reached its definition of
   done.
5. Read the relevant per-crate scope doc(s) in `docs/crates/`.
6. Implement, test, commit per the loop.
7. After each chunk, dispatch a fresh-eyes review per loop Q10.

## Reading order

Required:

- `CLAUDE.md` -- project bootstrap, disciplines, pitfalls.
- `docs/process/loop.md` -- working loop, reflection questions,
  routing table.
- `docs/process/plan.md` -- current state, *Now* / *Up next* /
  *Recent discoveries* / *Open questions*.
- `docs/process/backlog.md` -- the durable queue behind *Now*
  (cross-cutting work + per-crate survey pointers + standing
  background threads). Consulted when choosing the next item, not
  needed for orientation.
- `docs/process/smoke-test-discipline.md` -- the validation
  pattern from the design-exploration arc; applicable to chunky
  implementation milestones too.

When designing or implementing a specific crate:

- `docs/crates/<name>.md` -- the per-crate scope doc.
- `docs/decisions/` -- the relevant ADRs (linked from the scope
  doc).
- `docs/stewardship/` -- the axis-specific doc when an axis is in
  play.
- `docs/design/01-architecture.md` -- the layer map and crate
  tiering.
- `docs/design/02-roadmap.md` -- the milestone-by-milestone arc.

For recent activity:

- `git log --oneline -50`.

## Re-grounding

Context fades during long sessions or after compaction. When you
catch yourself unsure about a type signature, a convention, or why
a decision was made, re-read the relevant doc rather than guessing.
A few seconds of re-reading prevents expensive mistakes.
