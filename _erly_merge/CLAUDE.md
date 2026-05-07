# rizer - agent bootstrap

## What this project is

`rizer` is the **production-grade Rust toolbox for BEAM tool
builders.** Primary audience: people writing static analysers,
deployment systems, observability agents, language servers,
forensic tools, custom RPC clients. Secondary audiences
(operators, language implementers, embedders) are served via
the tools the primary audience builds.

The intent is a toolbox: small, focused crates that compose
cleanly, each ready to be reached for in production-like
scenarios. The full identity statement, audience definition, and
"see elsewhere for" pointers live in `docs/stewardship/README.md`.

## To make progress on rizer right now

Start with `docs/process/loop.md`. It tells you the current state
of work, the question-driven reflection step, and how findings
get routed to durable destinations. The rolling plan it operates
on is `docs/process/plan.md`. Both target tight length budgets so
they get read end-to-end.

Crates target distinct concerns:

- BEAM file formats: IFF containers, ETF (external term format),
  chunk readers (`Dbgi`, `AtU8`, `ExpT`, ...).
- Cross-language identity: atoms, module references, terms.
- Project-layout introspection: Mix, rebar3, Gleam.
- Source trees: tree-sitter + rowan per language.
- Erlang distribution protocol and cluster introspection.
- Static analysis: types, callgraphs, dataflow, rules.
- Hot code reload safety analysis.

Sister project: `diarizer` (`~/projects/diarizer`) is an existing
static analyzer for the BEAM languages. Many of the disciplines
this repo carries forward were forged there. The two repos are not
coupled; code may be borrowed in either direction, with the
understanding that they will diverge.

## Definition of "done" for any rizer crate

A crate is ready for use when:

- The public surface has no obvious footguns. A reasonable user
  cannot stumble into incorrect behaviour or broken invariants by
  using the API as advertised.
- Functionality a reasonable user would expect is either present,
  or explicitly out of scope (with reasoning) in the crate's scope
  doc.
- A user can hook the crate up to a production-like scenario with
  reasonable confidence: low risk of crashing, sending malformed
  data on the wire, or surprising performance regressions.
- Performance is bounded by a declared budget against a declared
  workload, with benchmarks. "Don't be embarrassing" is a valid
  budget for cold-path crates.
- The scope doc (`docs/crates/<name>.md`) is up to date.

This is a mindset, not a tooling gate. The only thing
`cargo xtask check-layers` enforces is dependency direction.

## Stewardship

Goals, non-goals, and trust model live in `docs/stewardship/`.
Summary:

- Composable toolbox feel: small crates, clean boundaries,
  identity types flow without conversion noise.
- Production-safe per declared scope.
- Performant per declared budget, measured.
- Sans-io foundations: protocol crates expose state machines,
  not I/O drivers. Runtime choice (sync, threaded, async) lives
  at the application layer.
- Identity types defined once: atoms, modules, terms, file ids
  all live in `rizer-symbols`.
- Pre-1.0: no backcompat, right design wins, dead variants get
  deleted.

Decline-shape asks:

- "Add tokio to a foundation crate" -- decline; sans-io. ADR 0002.
- "Add salsa to a foundation crate" -- decline; opt-in via adapter
  crate. ADR 0003.
- "Define another atom type" -- decline; update `rizer-symbols`.
  ADR 0004.
- "Ship without a scope doc" -- decline. ADR 0005.
- "Drop the `rizer-` prefix on a crate" -- decline. ADR 0006.

## Disciplines

- **Layered architecture, enforced.** `cargo xtask check-layers`
  rejects upward deps; same-layer DAGs are allowed (cargo
  prevents cycles) per ADR 0009 amending ADR 0001. The layer
  map in `crates/xtask/src/main.rs` is authoritative; the
  architecture doc matches.
- **Sans-io for protocol crates.** Distribution, RPC, and trace
  protocols are state machines that take "got bytes" and produce
  "send bytes". Sync and async runners are thin shells.
- **Salsa is opt-in.** Foundation crates are pure data + parsers.
  Salsa wiring lives in `<base>-salsa` adapter crates.
- **Identity types live in one place.** `rizer-symbols` owns
  atoms, module refs, term ids. If yours doesn't fit, update
  `rizer-symbols` rather than forking.
- **Per-crate scope doc.** `docs/crates/<name>.md` declares what
  the crate covers, what it doesn't, what "done v0.1" looks
  like, and the performance budget. Required before dependents.
- **Real fixtures.** Tests use real BEAM bytes / real ETF
  captures / real distribution recordings. Synthetic data is
  for unit-level invariants.
- **Differential testing.** Format and protocol crates validate
  against canonical OTP implementations: encode in Rust, decode
  with `binary_to_term/1`; read a BEAM with our parser and
  `beam_lib`, verify match.
- **No fabrication.** If a fact is uncertain, say so. Verify
  against OTP source, RFCs, or the actual code rather than
  guessing.

## Naming

All crates use the `rizer-` prefix. See ADR 0006 for the rationale.
Module paths inside a crate do not repeat the prefix.

## Reading order for an agent

For execution (most sessions):

1. This file.
2. `docs/process/loop.md` -> the working loop. Then
   `docs/process/plan.md` for the current *Now* item.
3. The scope doc for the crate you are touching:
   `docs/crates/<name>.md`.

For deeper orientation (when designing or evaluating proposals):

4. `docs/stewardship/README.md` -> goals, non-goals, trust model.
5. `docs/decisions/README.md` -> ADR index, then any ADRs touching
   the area you're working on. ADRs 0001-0009 are the current set;
   0008 is the differential-testing / oracle discipline; 0009
   amends ADR 0001's sibling clause to allow same-layer DAGs.
6. `docs/design/00-overview.md` -> ecosystem vision, planned tiers.
7. `docs/design/01-architecture.md` -> crate map and dataflow.
8. `docs/design/02-roadmap.md` -> per-crate sequence and scope.
9. `docs/design/03-axes-of-growth.md` -> framework for evaluating
   proposed crates.
10. `docs/by-design.md` for specific callouts.
11. `git log --oneline -50` -> recent activity.

## Common pitfalls

- **Adding salsa to a foundation crate.** Salsa is opt-in via
  adapter crates. Foundation crates are pure data + parsers.
- **Adding tokio / async-std to a foundation or protocol crate.**
  Banned in those tiers; runtime choice belongs to the application.
- **Defining a parallel atom / module / term type.** Identity
  types live in `rizer-symbols`. If yours does not fit, update
  `rizer-symbols`.
- **Declaring "complete" without a scope doc.** Without a written
  scope, "complete" is a vibe.
- **Borrowing diarizer code without divergence-honesty.** It is
  fine to copy from diarizer as a starting point. It is not fine
  to assume diarizer and rizer will stay in sync; they will not.
- **Writing a parser without round-trip property tests.** Format
  and protocol crates round-trip or they don't ship.
- **Treating "no obvious footguns" as enforceable by tooling.**
  It is a mindset. The only enforced gate is the layer rule.
- **Treating Erlang / Elixir / Gleam as symmetric peers.** They
  are not. Erlang is the canonical reference; Elixir compiles to
  Erlang abstract format; Gleam compiles to Erlang source plus
  JS. Asymmetric depth in our analyses and types is by design.
  See the asymmetry section in stewardship.
- **Bumping a crate to 1.0 without the contract.** Post-1.0 means
  strict semver and Hyrum's Law. See ADR 0007 for what 1.0
  commits to and the publication trigger.
- **Skipping the chunk-boundary code review on items that feel
  routine.** The discipline doesn't have a routine exception.
  Loop step 5 question 9 forces the question every commit; if
  you skip, the documented reason has to be written down, not
  inferred. The review-skipped-because-routine drift is exactly
  what produced the rizer-etf v0.1 review-finding fixes.
- **Bumping a scope-doc Status to `v0.1 ready` without walking
  the checklist.** ADR 0005 has a v0.1-close checklist; use it.
  DoD bullets quietly missing, scope-doc claims that don't match
  the public API, and stale Performance-budget framing have all
  shipped together at v0.1-close in the past.
- **Adding a format or protocol crate without an oracle.** Property
  tests against our own model cannot catch implementation bias.
  Oracle-backed differential tests are the discipline for any crate
  that touches a format or protocol. ADR 0008 is the pattern; it is
  not optional.

## Build and test

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check --all
cargo xtask check-layers
```

The BEAM-side toolchain (Erlang, Elixir, Gleam) is pinned in
`mise.toml` so differential tests, fixture regeneration, and
oracle generation all run against a known reference. Run
`mise install` once to fetch the pinned versions; `mise current`
verifies what is active.

## Genuine ambiguity

Where docs are silent or contradict, surface the gap rather than
guessing. Design debt at this stage is more expensive than
application debt.
