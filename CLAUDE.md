# DREAM - agent bootstrap

## What this project is

DREAM (**D**aniel's **R**usty **E**rlang **A**bstract **M**achine) is
a Rust BEAM-compatible VM built on top of erly primitives. Not a port
of the C BEAM; a ground-up Rust implementation that loads `.beam`
files, speaks Erlang distribution, and participates as a real BEAM
node in clusters.

v0.1-v0.6 shipped. **v0.6.0 is tagged** (2026-06-30, an internal
milestone gate -- not a public release): a production-grade drop-in
BEAM replacement with full OTP parity (no known incompatibilities),
multi-node Phoenix LiveView with cross-node presence, and an empty
BEAM-shaped parity backlog. Perf was a REPORT for v0.6, not a gate.

**v0.7 is the current target: full OTP parity.** The bar is NO SURPRISES
-- anything a standard OTP 29 build does, DREAM does too: no
`notsup`/`badarg`/stub where the reference succeeds. That spans (a)
BEHAVIORAL parity across the whole BIF / observability / distribution / NIF
surface -- complete NIF coverage, the exotic-crypto / socket-net / ssh /
native-record / jiffy / re / mnesia_frag gaps closed, tested against
real-world NIF-using packages -- AND (b) PERFORMANCE parity (parity-or-better:
as fast as C BEAM, or as fast as safe Rust gets, unsafe wins behind
feature-gated variants per ADR 0023, dropping the v0.6 1.5x ceiling), via the
type-specializing JIT + the R6 scheduler-scaling work. **The v0.7 perf program
lives in `docs/perf/`**; the full OTP-parity gap list is version-organized in
`docs/process/backlog.md`. The feature arc past v0.7 is **v0.8** (Rust<->BEAM
interop quality-of-life -- the ergonomic layer over v0.7's native-call
boundary, plus the test-suite expansion it brings: test performance, fuzzing)
then **v0.9** (DREAM-only high-value beyond the BEAM + pre-1.0 polish /
refactoring / crate-splitting). 1.0 is the API-stability gate that follows the
v0.6 soak per ADR 0007, orthogonal to the feature arc. See
`docs/design/02-roadmap.md`; `docs/process/backlog.md` buckets every item by
milestone (v0.7 / v0.8 / v0.9 / CONTINGENT / NORTHSTAR / OUT).

This workspace is the implementation home and the authoritative
source for all design + scope decisions. Workspace docs are self-
contained; no external doc-repo cross-references.

## To make progress on DREAM right now

After this file, read `docs/process/bootstrap.md` for current-state
orientation: project posture, the implementation-buildout state,
environment prerequisites, and pointers into the rest of the doc tree.
Then `docs/process/loop.md` for the working loop and
`docs/process/plan.md` for the current direction.

The crate map (per-crate scope docs at `docs/crates/`) covers the
shipped tree across v0.1-v0.5: foundation (`dreamvm-term`,
`dreamvm-atom-table`, `dreamvm-error`), loader / IR / interp,
process / sched / GC / resources, distribution / node / port / code-
server / ets / persistent-term, the BIF surface (`dreamvm-bif-erlang`,
`-lists`, `-maps`, `-ssl`, `-inet`, `-crypto`, `-pg`, `-file`,
`-jiffy`, `-asn1`, `-macro`, `-traits`), JIT (`dreamvm-jit-cranelift`,
`-types`), the v0.5 boot-substrate set (`-config`, `-logging`,
`-host-runtime`, `-acceptance`, `-bench`, `-timer`), and the top-level
crates (`dreamvm`, `dreamvm-cli`). The post-v0.5 north-star seam is
`dreamvm-node-substrate`. `dreamvm-application` was retired by ADR
0012 (rust-ac branch preserves the shape).

## Stewardship

Direction, trust model, goals, and explicit non-goals live in
`docs/stewardship/`. That directory is the authority on what work
DREAM takes on and what it declines. The summary below is enough for
routine work; pull the relevant doc when an axis is in play.

Pre-1.0: no backcompat, right design wins, dead variants get deleted.
Post-1.0: stability obligations begin; ADR 0007 specifies the contract
and trigger (v0.6 production-grade ships, then ~3 months API soak, then
1.0). BEAM-compat is non-negotiable: `.beam` files DREAM loads must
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
loaded bytecode that passed the loader's validation. DREAM is single-
tenant; multi-tenant primitives are out of v0.6 scope (re-pulled from
external sources if a multi-tenant deployment ever becomes a target).
See `docs/stewardship/trust-model.md`.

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
- "Harden against malicious bytecode" -> v0.6-OUT; multi-tenant is
  not a v0.6 scope item. Bytecode hardening for single-tenant
  resilience stays in resilience.md.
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
   `docs/process/plan.md` for the current direction.
4. The scope doc for the crate you are touching:
   `docs/crates/<name>.md`.

For deeper orientation:

5. `docs/stewardship/README.md` -- index, then the relevant axis.
6. `docs/decisions/` -- ADRs (0001-0033 are the current set; 0011 is
   superseded by 0012; the README index carries per-ADR status).
7. `docs/design/00-overview.md` -- what DREAM is.
8. `docs/design/01-architecture.md` -- crate map, layer tiers.
9. `docs/design/02-roadmap.md` -- milestone arc.
10. `git log --oneline -50` -- recent activity.

## Re-grounding

Context fades during long sessions or after compaction. When you catch
yourself unsure about a type signature, a convention, or why a
decision was made, re-read the relevant scope doc, ADR, or design
doc rather than guessing. A few seconds of re-reading prevents
expensive mistakes.

## Common pitfalls

- **Forking an identity type.** Atoms, pids, refs, ports, node names
  live in `erly-symbols`. DREAM's `dreamvm-term::AtomIndex` *wraps*
  the canonical `erly_symbols::AtomId` with in-VM packing; it does
  not redefine identity (ADR 0004).
- **Treating the design braindumps (`~/projects/dreamvm-docs/`) as
  authoritative for current implementation state.** The workspace
  (`docs/crates/`, ADRs, stewardship docs, plan/backlog) is the only
  authoritative source. Braindumps may exist on disk but are
  archaeology; do not cross-reference them from workspace files.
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
- **Committing the worktree-local `.cargo/config.toml`.** The
  committed `.cargo/config.toml` has only `[alias]`; the
  init-worktree script adds `target-dir` locally and marks the file
  `--assume-unchanged`. If it shows up in `git status`, something
  undid the assume-unchanged flag. Do not commit a `target-dir`
  entry to main. See `## Per-worktree build isolation` above.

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
cargo nextest run --workspace
cargo test --workspace --doc
cargo xtask check-layers
```

The test stage is `cargo-nextest`, not `cargo test`: nextest runs the
workspace's many test binaries in parallel across cores and bounds hangs
via the `.config/nextest.toml` slow-timeout, where `cargo test` runs them
one at a time. Doctests stay on `cargo test --doc` (nextest's doctest
support is gated behind an unbuilt experimental feature). cargo-nextest is
a prerequisite: `cargo install cargo-nextest` (or `cargo binstall
cargo-nextest`).

The BEAM-side toolchain (Erlang, Elixir, Gleam) is pinned in
`mise.toml` so differential tests, fixture regeneration, and oracle
generation all run against a known reference. Run `mise install` once
to fetch the pinned versions; `mise current` verifies what is active.

## Per-worktree build isolation

Each agent worktree gets an isolated Cargo `target/` directory so that
parallel agents never share build artifacts or clobber each other's
incremental cache.

**Mechanism:** `scripts/init-worktree-cargo.sh` overwrites
`.cargo/config.toml` in the worktree with `[build] target-dir =
"$HOME/dream-<worktree-name>-disk"`. The target lives on the
on-disk home filesystem, NOT `/tmp`: `/tmp` is a RAM-backed tmpfs
and a full workspace target is ~40-60G, so building there eats
active memory and parallel agents can exhaust it. This runs
automatically via the `SessionStart` hook in
`.claude/settings.json`. The resulting
`.cargo/config.toml` is marked `--assume-unchanged` in git so it
does not appear in `git status` or get committed accidentally.

**Invariant to maintain:** never commit a `.cargo/config.toml` that
contains a `target-dir` entry back to `main`. The committed
`.cargo/config.toml` carries only `[alias]`; `target-dir` is
per-worktree only.

**Pre-build guard:** every top-level `just` recipe that compiles Rust runs
`scripts/check-worktree-cargo-target.sh` first. In an agent-pool slot it rejects
a missing target, an in-worktree target, a RAM-backed target, or any path other
than `$HOME/dream-slot-N-disk`. This catches the important failure mode where
`git rebase` replaces the assume-unchanged local config with the committed
alias-only file. Repair it before building:

```bash
bash scripts/init-worktree-cargo.sh
```

Direct `cargo ...` commands cannot be intercepted by the repository. After a
rebase/reset, either use the guarded `just` entrypoints or run the repair/guard
scripts explicitly before invoking Cargo.

**Manual invocation** (if the hook did not fire):

```bash
bash scripts/init-worktree-cargo.sh
```

**Verification:**

```bash
cargo metadata --no-deps --format-version 1 | python3 -c \
  "import json,sys; print(json.load(sys.stdin)['target_directory'])"
# should print: /home/<user>/dream-<worktree-name>-disk
```

## Genuine ambiguity

Where docs are silent or contradict, research the gap (check OTP
source, read existing erly patterns, trace the code) and form a
judgment. Document the reasoning in the relevant design doc or plan.
Design debt at this stage is more expensive than application debt, so
do not guess lightly, but also do not stop to ask permission. The
project expects autonomous decisions backed by evidence. Escalate only
when a decision has material consequences beyond the current crate's
scope and cannot be reasonably reversed later.
