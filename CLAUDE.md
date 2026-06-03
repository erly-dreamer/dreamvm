# DREAM - agent bootstrap

## What this project is

DREAM (**D**aniel's **R**usty **E**rlang **A**bstract **M**achine) is
a Rust BEAM-compatible VM built on top of erly primitives. Not a port
of the C BEAM; a ground-up Rust implementation that loads `.beam`
files, speaks Erlang distribution, and participates as a real BEAM
node in clusters. The v0.5 headline acceptance is a 3-node DREAM
cluster running Phoenix LiveView with Phoenix.PubSub +
Phoenix.Presence, TLS, hot code reload, and the major BEAM strengths
intact.

This workspace is the implementation home. The design exploration
lives at `~/projects/dreamvm-docs/` (~33 topic dirs, ~90 files,
Phase 1-8 complete, smoke-tested across 5 personas). That directory
remains the authoritative design reference; new design questions that
surface during implementation get added back there. The two
directories co-evolve.

## To make progress on DREAM right now

After this file, read `docs/process/bootstrap.md` for current-state
orientation: project posture, the implementation-buildout state,
environment prerequisites, and pointers into the rest of the doc tree.
Then `docs/process/loop.md` for the working loop (question-driven
reflection, routing to durable destinations) and `docs/process/plan.md`
for the current *Now* item.

The v0.1 crate set (per `~/projects/dreamvm-docs/crate-map/`):

- Foundation: `dreamvm-term`, `dreamvm-atom-table`, `dreamvm-error`.
- Loader / IR / interpreter: `dreamvm-loader`, `dreamvm-ir`,
  `dreamvm-interp`.
- BIFs: `dreamvm-bif-erlang` (hand-written at v0.1; rewritten with
  the `#[bif]` macro at v0.2).
- Top-level library: `dreamvm`.
- Binary: `dreamvm-cli`.
- Test infra: `dreamvm-test-harness`, `dreamvm-test-fixtures`.

v0.1 success criterion: `dreamvm-cli run factorial.beam fact 20` prints
`2432902008176640000`, matching C BEAM exactly.

## Stewardship

Direction, trust model, goals, and explicit non-goals live in
`docs/stewardship/`. That directory is the authority on what work
DREAM takes on and what it declines. The summary below is enough for
routine work; pull the relevant doc when an axis is in play.

Pre-1.0: no backcompat, right design wins, dead variants get deleted.
Post-1.0: stability obligations begin; ADR 0007 specifies the contract
and trigger. BEAM-compat is non-negotiable (Principle 4 from
`~/projects/dreamvm-docs/principles/`): `.beam` files DREAM loads must
produce behaviourally-equivalent results to C BEAM on the same inputs.
Differential testing against the pinned OTP version (per ADR 0008) is
the discipline.

### Disciplines (non-negotiable)

Layered architecture enforced by `cargo xtask check-layers` (same-layer
DAGs allowed per the erly-equivalent rule); identity types live once
in `erly-symbols` -- DREAM wraps them in `dreamvm-term` for in-VM
packing but does not fork them (ADR 0004); per-crate scope doc
required before dependents (ADR 0005); all crates use the `dreamvm-`
prefix (ADR 0006); the `#[bif]` macro is the canonical BIF surface
from v0.2 onward (ADR 0003); real `.beam` fixtures for bytecode
execution tests (mocks that pass while reality is broken are an
explicit anti-pattern); differential testing against C BEAM for any
crate whose behaviour must match (ADR 0008); safe Rust is the default
and `unsafe` is only allowed behind a per-crate Cargo feature gate
with benchmark evidence (ADR 0009); no fabrication -- verify against
OTP source.

### Trust model

Per-crate-tier. Format crates trust user-supplied bytes from the
user's own toolchain. Runtime crates (term, interp, sched, gc) trust
loaded bytecode that passed the loader's validation. Multi-tenant
hardening lands v0.5+ per
`~/projects/dreamvm-docs/multi-tenant-security/`; v0.1-v0.4 trust the
single-tenant deployment. See `docs/stewardship/trust-model.md`.

### Resilience

Errors are values at format and protocol boundaries; the interpreter
stays in defined states across malformed inputs; hard caps as
correctness bounds. Fail fast on framework-level invariant violations
(layer-rule violations, type-system invariants that cannot occur by
construction). DREAM is user-facing infrastructure: a crashing VM is
worse than a typed error, so degrade gracefully on user-supplied
bytecode and configuration. See `docs/stewardship/resilience.md`.

### BEAM compatibility

Non-negotiable. DREAM's behaviour on a given `.beam` input must match
C BEAM's behaviour on the same input -- not approximate, not "close
enough." Deviations are flagged loud, never silent. The discipline
spans bytecode execution, error semantics, mailbox ordering,
distribution wire format, and BIF behaviour. Where DREAM extends BEAM
(typed mailboxes, native Rust processes), the extensions are
*additive* -- pure-BEAM code observes BEAM semantics unchanged. See
`docs/stewardship/beam-compatibility.md`.

### Test discipline

Real `.beam` fixtures are the spine: bytecode execution tests use
committed `.beam` bytes generated against the `mise.toml`-pinned OTP.
Constructed-input tests are for unit-level invariants the real
fixtures do not exercise. Differential oracle (ADR 0008) for any crate
whose behaviour must match C BEAM. Tests as documentation; slow tests
= slow code; failing test before fix. See
`docs/stewardship/test-discipline.md`.

### Simplicity

Clarity = constraint, not aspiration. Reader-cost compounds.
Readability wins ties. Abstraction earns its place: 3 similar lines >
premature abstraction; single-user abstraction = costume; "we might
need this someday" = reason not to extract. Identity types live once
in `erly-symbols`; DREAM wraps but never forks. Functional flavor:
pure where possible, immutable preferred, sum types over flag-state
machines, errors-as-values, `panic!` only for invariant violations.
Dead variants and unused fields deleted pre-1.0. See
`docs/stewardship/simplicity.md`.

### Ecosystem citizenship

File OTP issues upstream when differential testing surfaces
ambiguities or doc gaps. Cite OTP source as authority
(`~/github/erlang/otp/` and published OTP docs); no fabrication from
memory or training data. Stay compatible with what BEAM tools expect.
No silent OTP-version drift -- the supported OTP is named in
`mise.toml` and bumped deliberately with regenerated fixtures. See
`docs/stewardship/ecosystem-citizenship.md`.

### Common shapes -> outcomes

- "Fork an identity type (atom / pid / ref)" -> decline; identity
  lives in `erly-symbols`. DREAM wraps in `dreamvm-term` (ADR 0004).
- "Ship a crate without a scope doc" -> decline (ADR 0005).
- "Drop the `dreamvm-` prefix" -> decline (ADR 0006).
- "Mock the BEAM VM in a bytecode-execution test" -> decline; use a
  real `.beam` fixture (ADR 0008).
- "Skip the differential oracle, property tests cover it" -> decline
  for any crate whose behaviour must match C BEAM (ADR 0008).
- "Add tokio to `dreamvm-term` / `dreamvm-ir` / `dreamvm-interp`"
  -> decline at the foundation tier; runtime adapters live in their
  own crates per ADR 0002.
- "Diverge from BEAM semantics on a pure-BEAM input" -> decline;
  BEAM-compat is non-negotiable. Extensions are additive.
- "Add `#[non_exhaustive]` / API hardening pre-1.0" -> decline;
  1.0 sweep (ADR 0007).
- "Harden against malicious bytecode" -> v0.5+ per multi-tenant
  roadmap; not a v0.1-v0.4 concern.
- "Add `unsafe` for a perf win" -> decline unless behind a per-crate
  Cargo feature gate (default off) with criterion benchmark evidence
  showing >=20% on a realistic workload (ADR 0009).
- "Add sync `Handle::block_on` in a BIF body" -> decline; it blocks
  the scheduler thread, freezing every other BEAM process. For sync
  syscalls wrapped in tokio types (close, peer_addr, bind), use
  `std::net` types directly. For genuine async (recv, send, accept,
  pg query), return `BifReturn::Trap(future)`. See
  `docs/stewardship/resilience.md` + ADR 0011's amendment in 0012.
- "Add the Rust-AC back to main" -> decline; superseded by ADR 0012.
  The Rust-AC shape is preserved on the `rust-ac` branch; a revival
  needs a fresh ADR with a real trigger.
- Novel question that does not map -> research, form a judgment, and
  proceed. Document the reasoning in the relevant design doc or plan.
  Only escalate when the question has material consequences beyond
  the current crate's scope and cannot be reasonably reversed later.

## Reading order for an agent

For execution (most sessions):

1. This file end-to-end.
2. `docs/process/bootstrap.md` -- current state, environment prereqs,
   pointers into the doc tree.
3. `docs/process/loop.md` -- the working loop. Then
   `docs/process/plan.md` for the current *Now* item.
4. The scope doc for the crate you are touching:
   `docs/crates/<name>.md`.

For deeper orientation:

5. `docs/stewardship/README.md` -- index, then the relevant axis.
6. `docs/decisions/` -- ADRs. 0001-0008 are the current set.
7. `docs/design/00-overview.md` -- what DREAM is.
8. `docs/design/01-architecture.md` -- crate map, layer tiers.
9. `docs/design/02-roadmap.md` -- milestone arc.
10. `~/projects/dreamvm-docs/` -- original design braindumps; topic-
    by-topic deep dives when implementing the corresponding area.
11. `~/projects/dreamvm-docs/CLAUDE.md` -- the docs-side agent
    bootstrap with the topic inventory and Tier 1-4 reading order.
12. `git log --oneline -50` -- recent activity.

## Re-grounding

Context fades during long sessions or after compaction. When you catch
yourself unsure about a type signature, a convention, or why a
decision was made, re-read the relevant doc rather than guessing. A
few seconds of re-reading prevents expensive mistakes. The original
braindumps at `~/projects/dreamvm-docs/` are the deepest reference
when a stewardship doc or ADR points at an axis but doesn't have the
full reasoning.

## Common pitfalls

- **Forking an identity type.** Atoms, pids, refs, ports, node names
  live in `erly-symbols`. DREAM's `dreamvm-term::AtomIndex` *wraps*
  the canonical `erly_symbols::AtomId` with in-VM packing; it does
  not redefine identity (ADR 0004).
- **Treating `~/projects/dreamvm-docs/` as authoritative for current
  implementation state.** The braindumps record the exploration. The
  workspace (`docs/crates/`, ADRs, scope docs) is authoritative for
  what is *shipping*. When the two conflict, the workspace wins; the
  braindumps get amended.
- **Treating `first-90-days/discussion.md` as the canonical v0.1
  crate list.** It is stale; the canonical list is
  `crate-map/discussion.md`'s post-revisit shape (11 crates: 8 lib +
  2 test infra + 1 binary). See `docs/design/01-architecture.md`.
- **Mocking the VM in tests.** A test that mocks the interpreter to
  assert on its output is asserting on the mock, not the VM. Use a
  real `.beam` fixture compiled from `.erl` source against the
  `mise.toml`-pinned OTP. See `docs/stewardship/test-discipline.md`.
- **Silent BEAM divergence.** If DREAM's behaviour on a `.beam`
  input differs from C BEAM's, that is a bug unless explicitly
  documented as an additive extension. The differential oracle
  exists to catch this; do not work around a failing oracle by
  changing the oracle. See ADR 0008.
- **Treating "out of scope" as code for "we'll get to it later."**
  Out-of-domain entries are permanent and principled; deferred
  entries need a real engineering reason. "No internal consumer
  yet" and "we will get to it later" are not valid for either. See
  `docs/stewardship/scope-and-completeness.md`.
- **Naming commit SHAs in durable docs.** Pre-public rebase, commit
  signing, and rebase merges all rewrite history; SHAs in scope
  docs, ADRs, plan.md, and stewardship docs rot the moment a rebase
  lands. Reference work by what it did, not by SHA. Commit message
  bodies are exempt.

## Build and test

The justfile recipes are the canonical entry points:

```bash
just gate        # fmt-check + clippy + check-layers -- run before every commit
just preflight   # full local CI sweep -- run before push or when in doubt
```

`just preflight` delegates to `cargo xtask preflight`, which runs:

```bash
cargo fmt --check --all
cargo build --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask check-layers
```

The BEAM-side toolchain (Erlang, Elixir, Gleam) is pinned in
`mise.toml` so differential tests, fixture regeneration, and oracle
generation all run against a known reference. Run `mise install` once
to fetch the pinned versions; `mise current` verifies what is active.

## Genuine ambiguity

Where docs are silent or contradict, research the gap (check OTP
source, read existing erly patterns, trace the code) and form a
judgment. Document the reasoning in the relevant design doc or plan.
Design debt at this stage is more expensive than application debt, so
do not guess lightly, but also do not stop to ask permission. The
project expects autonomous decisions backed by evidence. Escalate only
when a decision has material consequences beyond the current crate's
scope and cannot be reasonably reversed later.
