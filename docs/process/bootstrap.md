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

The workspace is at the scaffolding-complete / pre-implementation
state. Cargo workspace builds; 11 v0.1 crate stubs are present;
the xtask layer rule is wired; the stewardship docs, ADRs 0001-
0008, and design docs are in place. **No implementation code has
landed yet.**

The v0.1 implementation work begins after this scaffolding lands.
The plan for the next ~90 days is per
`~/projects/dreamvm-docs/first-90-days/discussion.md`, but the
canonical workspace-level *Now* item lives in `docs/process/plan.md`.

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
7. After each chunk, dispatch a fresh-eyes review per loop Q9.

## Reading order

Required:

- `CLAUDE.md` -- project bootstrap, disciplines, pitfalls.
- `docs/process/loop.md` -- working loop, reflection questions,
  routing table.
- `docs/process/plan.md` -- current state, *Now* / *Up next* /
  *Recent discoveries* / *Open questions*.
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

For the deep design rationale that led to the workspace shape:

- `~/projects/dreamvm-docs/CLAUDE.md` -- the design-exploration
  agent bootstrap with the topic inventory.
- The specific topic dir in `~/projects/dreamvm-docs/` that
  matches the area you are touching (e.g., `dispatcher-internals/`
  for the interpreter, `gc-strategy/` for GC, `jit-cranelift/`
  for JIT).

For recent activity:

- `git log --oneline -50`.

## Re-grounding

Context fades during long sessions or after compaction. When you
catch yourself unsure about a type signature, a convention, or why
a decision was made, re-read the relevant doc rather than guessing.
The design-exploration directory (`~/projects/dreamvm-docs/`) is
the deepest reference when a stewardship doc or ADR points at an
axis but does not have the full reasoning. A few seconds of
re-reading prevents expensive mistakes.
