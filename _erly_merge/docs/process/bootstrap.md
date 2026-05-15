# Bootstrap: orienting a fresh agent

The entry point for a new agent picking up rizer. Read this first
after `CLAUDE.md` / `AGENTS.md`. It points at the rest of the doc
tree; it does not duplicate it.

## Project posture in one paragraph

`rizer` is a production-grade Rust toolbox for BEAM tool builders
AND long-running Rust-side BEAM-connected services: small focused
crates, sans-io foundations, identity types defined once, layered
architecture enforced by `cargo xtask check-layers`, real
fixtures plus differential testing against OTP. Pre-1.0; right
design wins, no backcompat, dead variants get deleted. Read
`CLAUDE.md` end-to-end for the full posture, disciplines, and
common pitfalls.

## Current state

Foundation tier is scope-doc-complete. Nine new scope docs landed
plus four widened in place: `rizer-anchor`, `rizer-dist-pool`,
`rizer-cluster-strategy`, `rizer-cluster-fanout`, `rizer-
erldist-tls-blocking`, `rizer-node`, `rizer-erl-rewrite`, `rizer-
cover-live`, plus the `rizer_companion` Erlang library; widened:
`rizer-erldist`, `rizer-erldist-blocking`, `rizer-rpc`,
`rizer-cluster`. Implementation is queued in five waves. The
current *Now* item in `plan.md` may be a different in-flight
buildout (the loop runs one stream at a time); the foundation
waves are *Up next*.

## Environment setup

A fresh agent needs the following before driving implementation:

- **BEAM toolchain.** Run `mise install` once in the repo root.
  `mise.toml` pins Erlang / Elixir / Gleam versions; differential
  tests, fixture regeneration, and oracle generation all run
  against these. `mise current` verifies what is active.
- **OTP source.** Clone `erlang/otp` at full depth to
  `~/github/erlang/otp/`. Cited throughout for design decisions
  and oracle probe authoring; full history is useful for "when
  did this change" questions.
- **Rust toolchain.** Standard `rustup` install; `Cargo.toml`
  pins the edition. No nightly features in use.
- **`just`.** Install via package manager. `just gate` is the
  pre-commit gate (~3s: fmt-check + check-layers); `just
  preflight` is the pre-push gate (full five-gate sweep).

## How to make progress

1. Read `CLAUDE.md` end-to-end (project posture, disciplines,
   pitfalls).
2. Read `docs/process/loop.md` (the working loop -- short, read
   it whole).
3. Read `docs/process/plan.md` for the current *Now* item and
   what's queued.
4. Pick the work: the *Now* item if you're continuing in-flight,
   or the next *Up next* item if *Now* is at DoD.
5. Read the relevant per-crate scope doc(s) in `docs/crates/`.
6. Implement, test, commit per the loop.
7. After each chunk, dispatch a fresh-eyes review (loop Q9). PM
   dispatches; do not delegate that dispatch to the implementer.

## Reading order

Required:

- `CLAUDE.md` / `AGENTS.md` -- project bootstrap, disciplines,
  pitfalls.
- `docs/process/loop.md` -- the working loop, reflection
  questions, routing table.
- `docs/process/plan.md` -- current state, *Now* / *Up next* /
  *Recent discoveries* / *Open questions*.

Design context:

- `docs/design/00-overview.md` -- ecosystem vision, tier sketch,
  the `erly-` / `rizer-` split direction.
- `docs/design/01-architecture.md` -- crate map, layer rules,
  node-shape spectrum (Mode A / B / C).
- `docs/design/02-roadmap.md` -- sequencing, foundation buildout
  at head, scope-doc pointers, status table.
- `docs/design/03-axes-of-growth.md` -- framework for evaluating
  proposed crates.
- `docs/design/05-production-patterns.md` -- shutdown
  coordination, deployment shapes, observability hooks, pool
  sharing, resource limits.

Per-task:

- `docs/crates/<name>.md` -- per-crate scope doc; the design
  contract for that crate. Read before touching the crate.
- `docs/companion/rizer_companion.md` -- Erlang-side companion
  library (peer-side helper for anchor cleanup and ETS key
  iteration).

Disciplines and decisions:

- `docs/stewardship/` -- `scope-and-completeness.md`,
  `simplicity.md`, `trust-model.md`, `resilience.md`,
  `test-discipline.md`, `performance-bar.md`,
  `ecosystem-citizenship.md`, `multi-otp-fixtures.md`,
  `triage.md` (routing tool when stewardship answer is not
  self-evident), and others.
- `docs/decisions/` -- ADRs 0001 through 0021. `README.md`
  indexes them.
- `docs/by-design.md` -- intentional asymmetries; "someone might
  ask about this exact thing" callouts.
- `docs/upstream-footguns.md` -- inward-facing ecosystem
  footguns audit checklist.
- `docs/upstream-issues.md` -- outward-facing list of things to
  file (or filed) upstream.

## First implementation steps

If you are starting implementation of the foundation buildout
today and `plan.md` *Now* is at DoD, the literal next action is
to land the first skeleton from Wave 1 (its workspace
`Cargo.toml` entry, `crates/xtask/src/main.rs::layer_map` entry,
and skeleton crate together in one commit). The canonical
sequence lives in `docs/design/02-roadmap.md` "First steps"
section (under "Foundation buildout (current)"). Summary:

- Add the nine new crates to the workspace `Cargo.toml`
  `members` list as their skeletons land.
- Add the new crates to `crates/xtask/src/main.rs::layer_map`.
- Scaffold the `companion/rizer_companion/` Erlang library.
- Wave 1: atom cache + SPAWN family on `rizer-erldist`;
  acceptor / lifecycle / backpressure / clock / health / stats /
  send_blocking on `rizer-erldist-blocking`; `erpc_call` +
  `server_call` + `gen_server_call` + cancel on `rizer-rpc`;
  `ets::first_keys` + Session-level codec delegation on
  `rizer-cluster`.
- Differential oracle probes for each new wire-format addition.
- `MockAdapter` feature additions in `rizer-otp-harness` for
  shapes new wrappers need.
- `OtpFixture` extensions where new boot / shutdown races emerge.
- Multi-OTP CI matrix when the second drift incident or
  contributor-onboarding need lands.

Per-crate scope docs are the design contract for each crate;
read the relevant scope doc before touching the crate. The
roadmap "First steps" section is the canonical home for the
sequence above; plan.md and this doc cross-reference it.

Subsequent waves (orchestration, multi-node + TLS, node
participation, live-coverage capstone) sequence in `plan.md` *Up
next*.

## Project disciplines

Pointers; the details live in `CLAUDE.md` and `docs/stewardship/`.

- Layered architecture; `cargo xtask check-layers` enforces
  (ADR 0001 + 0009).
- Sans-io for foundation and protocol crates (ADR 0002).
- Salsa opt-in via `<base>-salsa` adapter crates (ADR 0003).
- Identity types live once in `rizer-symbols` (ADR 0004 + 0011
  + 0012 + 0019).
- Per-crate scope doc required before dependents (ADR 0005).
- All crates use the `rizer-` prefix (ADR 0006).
- Differential testing against OTP for format / protocol crates
  (ADR 0008 + 0010 + 0016).
- ADR 0017 sans-io / `-live` split for phase-9.5 BIF wrappers
  whose seam is load-bearing.
- ADR 0014 optional-`serde` feature with `try_from`-validating
  deserialize for identity types.
- ADR 0018 probe convention for OTP behaviour verification.
- Real fixtures, round-trip property tests, OTP citations; no
  fabrication.
- ASCII only; no em-dashes, no exotic UTF-8 without reason.
- No SHAs in durable docs (rebase + signing rot them).
- No version-bump framing pre-1.0; in-place edits, no shipped
  releases, no backcompat to maintain.
- Run `just gate` pre-commit (~3s); `just preflight` pre-push or
  when public surface moves.

## Common pitfalls

The full pitfall list lives in `CLAUDE.md` under "Common
pitfalls." Read it. The recurring categories: putting salsa /
tokio into a foundation crate; redefining identity types; making
a phase-9.5 BIF codec live; coercing malformed input at a format
boundary; treating a self-flag as a reviewer's problem; bumping
to ready without walking ADR 0005's release-readiness checklist;
naming SHAs in durable docs; citing ADR 0010 ("view-crate
oracle inheritance") for a source-text scanner.

## Decisions you can make autonomously

Pre-1.0, rename / restructure / delete dead variants freely. Cut
out-of-scope items into the scope doc's *Out of scope* with
either "out-of-domain" (permanent, principled) or "deferred"
(engineering-bounded with reasons) -- not "no consumer yet." New
ADRs land via the standard process when a decision crosses
crates or earns durable shape. Escalate to the maintainer only
when a decision has material consequences beyond the current
crate's scope and cannot be reasonably reversed later.

## Where this doc fits

`bootstrap.md` is the first read after `CLAUDE.md` for a fresh
agent; `loop.md` is the second; then the per-crate scope doc for
whatever task is on the table. Once oriented, the loop runs and
this doc is no longer needed until the next session-restart or
context-fade.
