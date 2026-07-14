# Bootstrap: orienting a fresh agent

> Agent-operational. Human contributors: start with `CONTRIBUTING.md`.

The entry point for a new agent picking up erly. Read this first
after `CLAUDE.md` / `AGENTS.md`. It points at the rest of the doc
tree; it does not duplicate it.

## Project posture in one paragraph

`erly` is a production-grade Rust toolbox for BEAM tool builders
AND long-running Rust-side BEAM-connected services: small focused
crates, sans-io foundations, identity types defined once, layered
architecture enforced by `cargo xtask check-layers`, real
fixtures plus differential testing against OTP. Pre-1.0; right
design wins, no backcompat, dead variants get deleted. Read
`CLAUDE.md` end-to-end for the full posture, disciplines, and
common pitfalls.

## Current state

Foundation tier is scope-doc-complete and implemented. The
concurrency-direction waves (ADRs 0028-0032) have largely
shipped:

- Naming sweep (`-live` -> `-blocking`, `erly-dist-pool`,
  `erly-node` gain `-blocking` suffix) -- complete.
- Async adapter tier (`erly-erldist-tokio`,
  `erly-erldist-tls-tokio`, `erly-epmd-tokio`,
  `erly-rpc-tokio`) -- Status: ready.
- Blocking pool (`erly-dist-pool-blocking`) -- Status: ready.
- `erly-dist-pool-tokio` -- Status: in progress (the one
  remaining open wave item).
- Async capability clients -- Status: ready across the suite.
- `erly-node-tokio` rewrite (`Arc<Mutex<NodeCore>>`
  model) -- Status: ready (v0.1).
- Host fleet (`erly-genserver-blocking`,
  `erly-supervisor-host-blocking`, `erly-pg-host-core`,
  `erly-file-host-core`, `erly-code-host-core`,
  `erly-global-host-core`, `erly-erpc-host-blocking`) --
  all Status: ready.

The current primary activity is periodic-audit sweeps
(axis-1 through axis-N) and pulling the next item from
`backlog.md`. Check `plan.md` *Now* for the current in-
flight item.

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
  pins the edition. MSRV is 1.88 (per ADR 0033 as amended -- the
  let-chain floor; was 1.85 for edition 2024, 1.75 from ADR 0028
  for `async fn` in traits). No nightly features in use; not yet
  gated in CI.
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
- `docs/process/backlog.md` -- the durable queue behind *Now*
  (cross-cutting work + per-crate survey pointers). Consulted when
  choosing the next item, not needed for orientation.

Design context:

- `docs/design/00-overview.md` -- ecosystem vision, tier sketch,
  the generic-vs-analysis split direction.
- `docs/design/01-architecture.md` -- crate map, layer rules,
  node-shape spectrum (Mode A / B / C).
- `docs/design/02-roadmap.md` -- sequencing, foundation buildout
  at head, scope-doc pointers, status table.
- `docs/design/03-axes-of-growth.md` -- framework for evaluating
  proposed crates.
- `docs/design/04-analysis-substrate.md` -- generic type-
  analysis machinery vs analysis policy.
- `docs/design/05-production-patterns.md` -- shutdown
  coordination, deployment shapes, observability hooks, pool
  sharing, resource limits.
- `docs/design/06-concurrency-direction.md` -- the master
  concurrency strategy. Crosses the existing layer-axis with a
  runtime axis (sans-io / blocking / tokio). Read this if you
  are touching anything at or above the I/O adapter tier.
- `docs/design/07-concurrency-patterns.md` -- 8 consumer-facing
  patterns mapped to use cases.
- `docs/design/08-cluster-member-walkthrough.md` -- worked
  example for the most ambitious pattern (Pattern H, cluster
  member).
- `docs/design/glossary.md` -- concurrency-specific term
  definitions.

Per-task:

- `docs/crates/<name>.md` -- per-crate scope doc; the design
  contract for that crate. Read before touching the crate.
- `docs/crates/erly-companion-beams.md` -- the shipped
  Erlang-side companion library: pre-compiled `.beam` blobs
  delivered to peers at runtime via `code:load_binary/3`
  (peer-side helper for anchor cleanup, ETS key iteration, etc.).

Disciplines and decisions:

- `docs/stewardship/` -- `scope-and-completeness.md`,
  `simplicity.md`, `trust-model.md`, `resilience.md`,
  `test-discipline.md`, `performance-bar.md`,
  `ecosystem-citizenship.md`, `multi-otp-fixtures.md`,
  `triage.md` (routing tool when stewardship answer is not
  self-evident), and others.
- `docs/decisions/` -- ADR repository; see `README.md` for the
  full indexed list.
- `docs/by-design.md` -- intentional asymmetries; "someone might
  ask about this exact thing" callouts.
- `docs/upstream-footguns.md` -- inward-facing ecosystem
  footguns audit checklist.
- `docs/upstream-issues.md` -- outward-facing list of things to
  file (or filed) upstream.

## First implementation steps

Check `plan.md` *Now* first. The literal next action depends on
what is in the queue. If *Now* is empty, pull from `backlog.md`.
See `docs/design/02-roadmap.md` for per-wave sequencing context
when assessing what remains.

## Project disciplines

Pointers; the details live in `CLAUDE.md` and `docs/stewardship/`.

- Layered architecture; `cargo xtask check-layers` enforces
  (ADR 0001 + 0009).
- Sans-io for foundation, protocol, and capability codec
  tiers (ADR 0002 narrowed by ADR 0028). Tokio is first-
  class at the I/O adapter, pool, client, and node tiers.
- Salsa opt-in via `<base>-salsa` adapter crates (ADR 0003).
- Identity types live once in `erly-symbols` (ADR 0004 + 0011
  + 0012 + 0019).
- Per-crate scope doc required before dependents (ADR 0005).
- All crates use the `erly-` prefix (ADR 0006).
- Differential testing against OTP for format / protocol crates
  (ADR 0008 + 0010 + 0016).
- Capability triplet (codec + `-blocking` + `-tokio`) per
  ADR 0029, which broadens ADR 0017's discipline workspace-
  wide.
- Adapter-suffix naming convention (`-blocking`, `-tokio`,
  `-host-{blocking,tokio}`) per ADR 0032.
- Host crates for local protocol participation per ADR 0031
  (layer 8, distinct from capability-client crates).
- Blocking pool uses adapter wakers + thread-per-peer per
  ADR 0030 (closes the audit findings about serial polling).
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
pitfalls." Read it. Recurring categories include: putting
salsa or tokio into a sans-io tier crate (foundation,
protocol, or capability codec); redefining identity types;
treating `erly-node-tokio` as a port instead of a rewrite
of `erly-node-blocking`; mistaking state-safe for promptly-
cancellable in async APIs; mixing `|a| async move` (stable)
with `async |a|` (nightly-only) closure syntax; coercing
malformed input at a format boundary; treating a self-flag as
a reviewer's problem; bumping to ready without walking ADR
0005's release-readiness checklist; naming SHAs in durable
docs; citing ADR 0010 for a source-text scanner; using pre-
rename `-live` crate names in new code.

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
