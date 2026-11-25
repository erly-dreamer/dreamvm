# DREAM - agent bootstrap

## What this project is

DREAM (Daniel's Rusty Erlang Abstract Machine) is a BEAM virtual machine
written in Rust on erly primitives. It runs Erlang and Elixir applications and
lets Rust services join them as first-class BEAM processes. It participates in
Erlang distribution and can also run standalone, giving pure Rust applications
the BEAM process model without needing Erlang at all. It is a ground-up
implementation, not a port of the C BEAM.

DREAM is in pre-0.1 (`0.1.0-dev`) development toward its first public release
series (prior internal milestones are archived in `CHANGELOG.md` and annotated
tags). Current work focuses on Rust and BEAM interoperability alongside
sub-1.0x OTP performance: a coherent public Rust SDK, runtime ownership,
mixed-language application assembly, executable examples, and developer
documentation. Read `docs/process/plan.md` for the current direction and
`docs/process/backlog.md` for durable unfinished work. Release history belongs
in `CHANGELOG.md` and the annotated tags.

This workspace is the implementation home and the authoritative
source for all design and scope decisions. Workspace docs are self-
contained; no external doc-repo cross-references.

## To make progress on DREAM right now

After this file, read `docs/process/bootstrap.md` for current-state
orientation: project posture, the implementation-buildout state,
environment prerequisites, and pointers into the rest of the doc tree.
Then `docs/process/loop.md` for the working loop and
`docs/process/plan.md` for the current direction.

The architecture map lives in `docs/design/architecture.md`. Each crate has
a scope document under `docs/crates/`; read the relevant one before changing
that crate. `dreamvm-application` was retired by ADR 0012.

## Execution and alignment

Work in the task's stated priority order. Take the highest-priority unresolved
outcome even when it requires a large or difficult change. Size, uncertainty,
or an approaching context limit is not a reason to substitute easier work.
Research the design and take substantial, coherent implementation batches
through complete producer/consumer boundaries. Save checkpoints within a large
effort rather than turning it into separately validated microtasks. If it is
blocked, identify and address the blocker. Independent work may proceed
alongside that remediation; do not silently defer the priority or leave its
blocker unowned.

Readability, simplicity, maintainability and efficiency guide every change.
Code, documentation, abstractions and process steps need a current purpose.
Use the existing runtime authorities and finish real consumer boundaries.
Remove what a cut replaces. Keep useful observability and compact measurements;
avoid speculative machinery, repeated activity ledgers and giant generated
proof artifacts. Keep useful session captures in a working directory outside
the repository. Do not commit session captures in any format, including raw or
compressed JSON/JSONL measurement dumps, logs, profiles, host inventories, or
environment captures. Commit concise, sanitized
Markdown findings, replay commands, relevant settings, and small useful tables.
Keep hostnames, personal paths, machine inventories and local provisioning
notes out of repository docs. Describe portable requirements and measurement
controls; keep machine-specific details in external session scratch space.
Measurements do not require permanent raw receipts.

Maintain the post-Wave-6 inside-out qualification baseline in
`docs/perf/runs/post-wave6-inside-out-qualification-2026-11-22.md` and the
per-ring targets in `docs/perf/inside-out-optimization-map.md`. Historical
pre-C1/C3 baseline summaries remain in Git history; improvements over an
intermediate regressed product do not establish OTP parity. The current pinned
OTP remains the semantic oracle.

Reread this file at the start of a new session, after context compaction, and
before selecting the next major batch during a long session. Do this before
editing or dispatching more work, even if a summary seems complete. Reconcile
the current task, plan and repository state as described under Re-grounding.
Give subagents these priorities and the constraints relevant to their work.

One integrator owns the combined candidate and coordinates builds, tests and
benchmarks. Use isolated on-disk pool caches, serialize comparative timing,
and verify that other CPU work has stopped before measuring. Check disk space
periodically and reclaim inactive artifacts before storage pressure disrupts
work. Validate coherent batches together. Use focused checks during
implementation when they answer a concrete question, not to validate every
small edit or checkpoint independently. Workers run affected formatting, lint
and tests for their completed batch; broader validation belongs at integration
milestones. Investigate failures without weakening assertions, and use
fresh-eyes review for substantive changes.

Integrate ready work promptly into one integration branch. Fetch upstream
changes after integrations and incorporate new work before the next batch
grows. When publication is authorized, push reviewed, appropriately checked
batches normally to origin/main while context is fresh; never force push main.
Coordinate compatible changes across `erly-*` and `dreamvm-*` crates within the
monorepo as one design. Remove integrated or rejected task branches and
worktrees, preserving another author's work.
Retain unfinished branches only for concrete work to resume soon; reusable
build caches do not require backup or evidence branches. Integration and
measurement queues take precedence over opening more implementation work.

## Stewardship

Direction, trust model, goals, and explicit non-goals live in
`docs/stewardship/`. That directory is the authority on what work
DREAM takes on and what it declines. The summary below is enough for
routine work; pull the relevant doc when an axis is in play.

Pre-1.0: no backcompat, right design wins, dead variants get deleted.
Post-1.0: stability obligations begin; ADR 0007 specifies the trigger and
coordinated API review. The shipped milestone prerequisites alone do not set a
1.0 date; external use and a sustained period without major API restructuring
are also required. OTP parity is non-negotiable: `.beam` files DREAM loads must
produce the same observable behaviour as the pinned OTP on the same inputs.
DREAM's internals are its own design. Differential testing against the pinned
OTP version (per ADR 0008) is the discipline.

### Disciplines (non-negotiable)

Layered architecture enforced by `cargo xtask check-layers` (same-layer
DAGs allowed per the erly-equivalent rule); identity types live once
in `erly-symbols`: DREAM wraps them in `dreamvm-core-word` for in-VM
packing but does not fork them (ADR 0004); per-crate scope doc
required before dependents (ADR 0005); all crates use the `dreamvm-`
prefix (ADR 0006); the `#[bif]` macro is the canonical BIF surface
from v0.2 onward (ADR 0003); real `.beam` fixtures for bytecode
execution tests (mocks that pass while reality is broken are an
explicit anti-pattern); differential testing against C BEAM for any
crate whose behaviour must match (ADR 0008); safe Rust is the default
and swappable algorithmic `unsafe` is allowed only behind a per-crate Cargo
feature gate with benchmark evidence (ADR 0009). `RawWord` (`dreamvm-core-word`)
and `RegionOwner` (`dreamvm-core-heap`) use safe initialized slices, base-relative
`(SpaceId, word_idx)` coordinates, and typed cold records; the former tagged-word and
coallocated B5 unsafe kernels are retired. ADRs 0013 and 0049 retain their
historical decisions, not reusable unsafe permission. ADR 0052 selects one
allocation-origin provider, which the CLI installs as its global allocator. No raw
representation tournament is currently open;
a future one needs a fresh coordinated ADR, a default-off direct-crate feature
with no facade forwarding or runtime consumer, one narrow audited module,
Miri, property, and fault CI, and mandatory deletion after rejection. ADR 0046
is superseded and grants no reusable exception. ADRs 0053 and 0065 separately
permit the bounded selected native entry and scalar callback seams; that permission grants no general unsafe algorithm.
No fabrication: verify against OTP source.

Runtime convergence is production-first under ADR 0051. Once a safe selected
authority can replace a complete producer and consumer boundary, prefer that
cutover and deletion over another inactive precursor or policy experiment.
Defer reversible layout, packing, growth, placement, batching, attachment, and
engine policy to the continuation plan unless a hard correctness or resource
gate makes the choice part of the current cut. A tournament must change one
named unresolved decision and carry a stop condition. Its result is judged
against the current code, not against a fixed percentage: a change that costs
no readability is worth taking even when its gain is small.
Its source is committed on a coherent experiment branch before measurement,
lives privately in the owning crate behind a direct default-off feature or
test configuration, and is deleted after rejection while Git retains the
evidence. Use an external harness only when the question is inherently
external to the owning crate.
See ADR 0051 and `docs/stewardship/performance.md`.

### Trust model

Per-crate-tier. Format crates trust user-supplied bytes from the user's own
toolchain. Runtime crates (`dreamvm-core-word`, `dreamvm-core-heap`,
`dreamvm-core-actor`, `dreamvm-core-exec`, `dreamvm-core-jit`) trust loaded
bytecode that passed the loader's validation. `ScriptSandbox` and
`SandboxedIsolate` restrict capabilities and cap resources for BEAM bytecode
in-process; neither is an OS security boundary against hostile native code.
Separate-process sandboxing requires an explicit OS boundary rather than being
inferred from VM-owned state. See `docs/stewardship/trust-model.md`.

### Resilience

Errors are values at format and protocol boundaries; the interpreter
stays in defined states across malformed inputs; hard caps as
correctness bounds. Fail fast on framework-level invariant violations
(layer-rule violations, type-system invariants that cannot occur by
construction). DREAM is user-facing infrastructure: a crashing VM is
worse than a typed error, so degrade gracefully on user-supplied
bytecode and configuration. See `docs/stewardship/resilience.md`.

### OTP parity and compatibility

Non-negotiable. DREAM's observable behaviour on a given `.beam` input matches
the pinned OTP's. That covers:

- results and error semantics;
- mailbox and signal ordering;
- link, monitor and exit semantics;
- the term format and the distribution wire format;
- documented BIF contracts.

Deviations from that contract are flagged loud, never silent.

Parity is not a re-implementation of ERTS. DREAM is a ground-up implementation
and owns its internals, which clarity and performance decide:

- data-structure layouts, hashing, atom-table order, and map layout and
  iteration order;
- heap and GC policy;
- reduction costs, BIF slicing and trap mechanics.

Some quantities OTP leaves unspecified or non-deterministic: map iteration
order, exact reduction counts, GC timing and frequency, heap sizes and internal
hash values. DREAM does not copy OTP's mechanism to reproduce OTP's value there.
Differential tests on such quantities compare behaviour (bounds, growth,
ordering, yield) and normalise unspecified order.

Before implementing an OTP detail or fixing a failing differential test, apply
the three-bucket check:

1. **Observable spec and real `.beam` or wire boundaries (must match):**
   documented language and BIF semantics, causal message/signal FIFO, external
   term and distribution wire formats, cross-node `(serial, number, node)` PID
   order (required by `global:sync/0`), and entrypoints or tuple shapes directly
   matched by unmodified OTP `.beam` modules (`code_server`, `erts_code_purger`,
   `erts_literal_area_collector`, `erl_debugger`, `prim_buffer`,
   `ets:repair_continuation/2`). Implement these with DREAM's cleanest, fastest
   safe-Rust state machine rather than C structs.
2. **Convergent natural designs (keep when simplest and fastest):** pointer-free
   61-bit `TAG_SMALL` and `(SpaceId, word_idx)` `RawWord`s, `128 B` `ActorHot`
   with per-scheduler `XRegFile`, `4,000`-reduction slice budgets, pre-work
   resumable continuations for large inputs, 32-way bitmap `HAMT`s, per-function
   Cranelift JIT compilation, and truthful `RegionOwner` / `OriginAlloc` byte
   accounting.
3. **Forbidden ERTS costumes (anti-goals; delete on sight and never write):**
   crash-dump boot atom tables (`otp_atoms.rs`), 60-bit `TAG_SMALL` clamps,
   shadow C word-size ledgers (`OtpExtent`, `place_message_as_otp`, `S_REDZONE`),
   16-way `Eterm`-transcoding map hashes, post-hoc fake trap parking (`PaidWork`,
   `bif_return_trap/2`), second-pass billing walks (`term_to_binary_units`,
   `send_copy_reductions`), simulated C process-dict or AVL static-stack
   structures (`pdict_words`, `ets_tree`), and deleting fast native BIFs
   (`lists:seq`, `counters:add`) to imitate GC or wrapper side effects.

Where DREAM extends BEAM (typed mailboxes, native Rust processes), the
extensions are *additive*: pure-BEAM code observes BEAM semantics unchanged.
See `docs/stewardship/beam-compatibility.md`.

### Test discipline

Real `.beam` fixtures are the spine: bytecode execution tests use
committed `.beam` bytes generated against the `mise.toml`-pinned OTP.
Constructed-input tests are for unit-level invariants the real
fixtures do not exercise. Differential oracle (ADR 0008) for any crate
whose behaviour must match C BEAM. Tests as documentation; slow tests
= slow code; failing test before fix. See
`docs/stewardship/test-discipline.md`.

For mailbox object-identity tests, inspect the original value inside the
receiver. `process_info(Pid, messages)` copies returned messages and cannot
establish the original mailbox value's identity.

### Simplicity

Readability wins when correctness and measured performance are comparable.
Abstractions need a current consumer or a boundary they make clearer; a few
similar lines are often easier to maintain than a helper with one caller.
Identity types live once in `erly-symbols`; DREAM wraps but never forks them.
Prefer pure computation, immutable values, enums over flag combinations, typed
errors, and `panic!` only for implementation invariants. Delete dead variants
and unused fields before 1.0. See
`docs/stewardship/simplicity.md`.

### Documentation

Public docs lead with an outcome and the smallest useful example, then bridge
Rust and BEAM vocabulary before adding mental models, contracts, limitations,
and optional internals. Write for Rust-first and BEAM-first readers without
requiring either to know the project's construction history. Keep rustdoc
self-contained; milestones, lanes, inventory counts, ADR shorthand, and design
accountability belong in maintainer docs. Every task must classify its
documentation effect, and a user-visible change is incomplete until the
relevant guide, example, reference, or rustdoc is current. See
`docs/stewardship/documentation.md`.

**Newcomer / first-time developer lens:** Whenever changing public SDKs, CLI
commands, error diagnostics, guides, or examples, evaluate them cold wearing
two hats: (a) a Rust developer who has never used Erlang or Elixir, and (b) a
BEAM developer who has never written Rust. Verify that each reader can
discover, run, and debug the feature from public documentation and compiler or
CLI messages alone without opening `docs/design/` or reading `crates/`.

### Ecosystem citizenship

File OTP issues upstream when differential testing surfaces
ambiguities or doc gaps. Cite OTP source as authority
(the pinned OTP source tree and published OTP docs); no fabrication from
memory or training data. Stay compatible with what BEAM tools expect.
Track reportable findings in `docs/process/upstream-issues.md` and surprising
ecosystem behavior in `docs/process/upstream-footguns.md`.
No silent OTP-version drift: the supported OTP is named in
`mise.toml` and bumped deliberately with regenerated fixtures. See
`docs/stewardship/ecosystem-citizenship.md`.

### Common decisions

- "Fork an identity type (atom / pid / ref)" -> decline; identity
  lives in `erly-symbols`. DREAM wraps in `dreamvm-core-word` (ADR 0004).
- "Ship a crate without a scope doc" -> decline (ADR 0005).
- "Drop the `dreamvm-` prefix" -> decline (ADR 0006).
- "Mock the BEAM VM in a bytecode-execution test" -> decline; use a
  real `.beam` fixture (ADR 0008).
- "Skip the differential oracle, property tests cover it" -> decline
  for any crate whose behaviour must match C BEAM (ADR 0008).
- "Add tokio to `dreamvm-core-word` / `dreamvm-core-heap` / `dreamvm-core-exec`"
  -> decline at the foundation tier; runtime adapters live in their
  own crates per ADR 0002.
- "Diverge from BEAM semantics on a pure-BEAM input" -> decline;
  OTP parity is non-negotiable. Extensions are additive.
- "Copy an ERTS internal mechanism so an unspecified quantity (map order,
  reduction count, GC count, heap size, internal trap MFA, C struct `sizeof`)
  equals OTP's" -> decline; parity covers observable behaviour, and DREAM's
  internals are its own design. If an existing test fails solely because it
  asserts exact equality on an unspecified ERTS internal, normalize the test to
  assert the behavioural contract (`docs/stewardship/test-discipline.md`) rather
  than transcribing ERTS.
- "Clamp 61-bit `TAG_SMALL` to 60 bits, add shadow `OtpExtent` word counters,
  walk a term a second time just to bill reductions, park an already-computed
  result in a fake trap, or delete a fast Rust BIF to match GC cadence" ->
  decline; these are explicit anti-goals that degrade DREAM's core architecture.
- "Add `#[non_exhaustive]` / API hardening pre-1.0" -> decline;
  1.0 sweep (ADR 0007).
- "Land a user-visible behavior or API change with only tests or internal plan
  notes as documentation" -> decline; update the public learning path in the
  same change.
- "Turn a directory under `examples/` into a multi-thousand-line conformance
  oracle or benchmark qualification harness" -> decline; conformance corpora
  and latency gates belong in `acceptance/` or crate integration tests, while
  `examples/` stays concise, progressive teaching projects with a `## File Map`.
- "Leak low-level VM internals (`RawWord`, `CoreBifEnv`, `BifVal`, raw storage
  wire records, or compiler/linker flag catalogs) into user-facing examples or
  entry-point prose" -> decline; encapsulate VM machinery inside `dreamvm`'s
  high-level facade and reserve internals for clearly labeled reference or
  design sections.
- Treat hostile bytecode as safely contained in-process -> decline. Resilience
  against accidental malformed input remains required; hostile workloads need
  a separately designed process and OS sandbox boundary.
- "Add `unsafe` to a swappable production algorithm" -> decline unless behind
  a per-crate Cargo feature gate (default off) with a matched benchmark on a
  realistic workload showing a gain that pays for the unsafe code (ADR 0009).
- "Add `unsafe` to a canonical foundation representation" -> decline unless a
  governing ADR proves that no conforming safe physical peer exists and
  selects one private audited representation with Miri, property, fault,
  provenance, allocator, density, and pinned-OTP evidence. The former ADR 0013
  and 0049 Term kernels are retired; they grant no permission to reintroduce
  unsafe code or evidence to later algorithms.
- "Add `unsafe` merely to measure a candidate" -> decline unless an accepted
  fresh coordinated ADR closes one evidence tournament under a default-off
  direct-crate feature, forbids facade forwarding and runtime consumers,
  confines one audited module, requires Miri, property, and fault CI, and
  deletes the kernel after rejection. ADR 0046 is superseded and cannot be
  reused as standing authority.
- "Add sync `Handle::block_on` in a BIF body" -> decline; it blocks
  the scheduler thread, freezing every other BEAM process. For sync
  syscalls wrapped in tokio types (close, peer_addr, bind), use
  `std::net` types directly. For genuine async (recv, send, accept,
  pg query), return `BifReturn::Trap(future)`. See
  `docs/stewardship/resilience.md` + ADR 0011's amendment in 0012.
- "Add the Rust-AC back to main" -> decline; superseded by ADR 0012.
  A revival needs a fresh ADR with a concrete consumer.
- "Keep the old runtime authority as a selector or shadow during structural
  convergence" -> decline under ADR 0048. Use inactive precursors and source
  history and cut each complete authority over directly. A temporary adapter
  may only translate calls into the selected owner without retaining state;
  its remaining caller and removal condition belong in the owning plan.
  Delete the adapter with that caller. Permanent semantic compatibility is
  not a temporary runtime adapter.
- Novel question that does not map -> research, form a judgment, and
  proceed. Document the reasoning in the relevant design doc or plan.
  Only escalate when the question has material consequences beyond
  the current crate's scope and cannot be reasonably reversed later.

## Reading order for an agent

For execution (most sessions):

1. This file end-to-end.
2. `docs/process/bootstrap.md`: current state, environment prereqs,
   pointers into the doc tree.
3. `docs/process/loop.md`: the working loop. Then
   `docs/process/plan.md` for the current direction.
4. The scope doc for the crate you are touching:
   `docs/crates/<name>.md`.

For deeper orientation:

5. `docs/stewardship/README.md`: index, then the relevant axis.
6. `docs/decisions/`: ADRs; the README index carries current status and
   supersession information.
7. `docs/design/archive/overview.md`: what DREAM is.
8. `docs/design/architecture.md`: crate map, layer tiers.
9. `docs/design/roadmap.md`: milestone arc.
10. `git log --oneline -50`: recent activity.

## Re-grounding

After rereading this file, revisit the current task constraints,
`docs/process/bootstrap.md`, `docs/process/plan.md`, and the active design and
crate scopes. Inspect worktrees, diffs, recent commits, and upstream state
across the workspace (including `erly-*` crates when touched). Check active agents and running
builds or measurements before starting competing work. Establish the highest
unfinished priority, its blocker if any, and the next useful step from that
actual state. A compaction summary points to the work; it does not replace
reading its current authorities.

Also reread the relevant scope, ADR or design whenever a signature, invariant
or prior decision becomes uncertain. Search for moved code before declaring
an old finding resolved. Correct stale plans in their existing owner instead
of creating another progress ledger.

## Common pitfalls

- **Forking an identity type.** Atoms, pids, refs, ports, node names
  live in `erly-symbols`. DREAM's `dreamvm-core-word` wraps
  the canonical `erly_symbols` identities with in-VM packing; it does
  not redefine identity (ADR 0004).
- **Treating external design braindumps as
  authoritative for current implementation state.** The workspace
  (`docs/crates/`, ADRs, stewardship docs, plan/backlog) is the only
  authoritative source. Braindumps may exist on disk but are
  archaeology; do not cross-reference them from workspace files.
- **Putting maintainer tracking in public docs.** Rustdoc, guides, examples,
  and public reference pages explain current behavior for users. Move audit
  history, task status, dated inventory counts, and ADR shorthand to process,
  scope, design, or performance documents. See
  `docs/stewardship/documentation.md`.
- **Mocking the VM in tests.** A test that mocks the interpreter to
  assert on its output is asserting on the mock, not the VM. Use a
  real `.beam` fixture compiled from `.erl` source against the
  `mise.toml`-pinned OTP. See `docs/stewardship/test-discipline.md`.
- **Silent BEAM divergence.** If DREAM's observable behaviour on a
  `.beam` input differs from C BEAM's, that is a bug unless explicitly
  documented as an additive extension. A difference in a quantity OTP
  leaves unspecified is not, by itself, a divergence. The differential oracle
  exists to catch this; do not work around a failing oracle by
  changing the oracle. See ADR 0008.
- **Treating "out of scope" as code for "we'll get to it later."**
  Out-of-domain entries are durable ownership boundaries; deferred entries
  need a concrete engineering reason. "No internal consumer yet" and "we will
  get to it later" are not valid for either. See
  `docs/stewardship/scope-and-completeness.md`.
- **Naming commit SHAs in durable docs.** Pre-public rebase, commit
  signing, and rebase merges all rewrite history; SHAs in scope
  docs, ADRs, plan.md, and stewardship docs rot the moment a rebase
  lands. Reference work by what it did, not by SHA. Commit message
  bodies are exempt.
- **Committing the worktree-local `.cargo/config.toml`.** The
  committed `.cargo/config.toml` has only `[alias]`; the
  init-worktree script adds `target-dir` locally and marks the file
  `--skip-worktree`. If it shows up in `git status`, something
  undid the skip-worktree flag. Do not commit a `target-dir`
  entry to main. See `## Per-worktree build isolation` below.

## Build and test

The justfile recipes are the canonical entry points:

```bash
just gate        # integrated candidate check: fmt, clippy, and integrity
just check       # optional gate plus workspace lib and integration tests
just preflight   # full local CI sweep before final acceptance
```

`just gate`, `just check`, `just integrity`, `just compat-cli`, `just
preflight`, and the acceptance suite run EVERY step even after one fails, then
list the failures together and exit non-zero (`scripts/sweep.sh` for the shell
recipes; `Sweep` in `crates/xtask/src/main.rs` for preflight). A sweep is a
diagnosis, not a tripwire: stopping at the first red used to hide the steps
below it, so fixing one failure only revealed the next.

On an active development branch, save frequent recoverable checkpoint commits.
A checkpoint may be incomplete or known-red. If it is known-red, briefly name
what is red and the next step in the commit body; otherwise use an ordinary
commit message. No exact command transcript or complete diagnosis is required
before saving the checkpoint. Use the existing Conventional Commit types, with
`chore(<scope>): checkpoint ...` available when no more specific type fits.
Checkpoint commits do not need to be squashed or rewritten before integration.
Use focused checks to resolve concrete implementation questions, then validate
the coherent batch together. Checkpoints do not each require validation. Do
not use routine stashes as the progress record; commits provide the recoverable
history.

Three steps stay abort-first, and only three. `_guard-cargo-target`: a wrong
Cargo target dir must stop everything before the next command writes tens of
gigabytes into the worktree. Preflight's prerequisite pair
(`prepare_release_dependencies`, `check_release_prerequisites`): with a pinned
toolchain missing, every downstream failure restates that one fact. And
preflight's `build` stage: everything below it needs a workspace that compiles,
so continuing produces ~40 cascading failures that say nothing the compiler
error did not. Preflight's `fmt` collects, because nothing depends on it.

The ADR 0048 direct-cutover arc runs focused checks plus `just gate` when a set
of checkpoints forms an integrated production candidate. A production
authority candidate also runs workspace nextest. Run one serialized `just
preflight` after the integrated switch and deletion series, before accepting
the result. There is no per-commit gate or preflight-capable requirement.
Acceptance still requires a green tip with OTP parity, one runtime
authority, and the required ownership, resource, failure, and deletion proof.

`just preflight` delegates to `cargo xtask preflight`, which runs many stages
after its prerequisite check. `cmd_preflight` in `crates/xtask/src/main.rs` is
the authoritative list; the groups are:

```text
build and lint      fmt, build, clippy, strict rustdoc (bins),
                    strict rustdoc, acceptance-cfg clippy
Rustler surface     serde clippy, serde strict rustdoc, default-feature UI,
                    serde tests
tests               test (nextest), doctest, native boundary benchmark smoke
SDK consumers       default, native-only, and feature-unified Rust
                    consumers; native SDK lints
Rustler oracle      stock BEAM NIF differential; ported-nif assembled
                    with `dreamvm build --locked` and compared with it
stack regression    scheduled sieve stack regression (release)
integrity           corpus-status, check-corpus-classification,
                    check-ecosystem-anchors,
                    check-layers, check-version-stamps,
                    check-bif-duplicates, check-test-deadlines,
                    check-toolchain-resolution, check-build-locks,
                    check-compat-matrix,
                    check-doc-links, check-doc-style, surface-inventory,
                    check-fixture-provenance, check-trace-oracle,
                    corpus-coverage
Unix-only           pinned launcher compatibility differential, interactive
                    IEx Ctrl+C differential (both ignored tests,
                    single-threaded; skipped with a notice off Unix)
```

The C1 composition is the ordinary product default. Its behavioral and root
tests run in workspace nextest; the temporary selector matrix is retired.
When a stage fails, run that stage directly rather than re-running the sweep.

`check-corpus-classification` runs in `integrity-core` (and therefore in both
`just gate` and `just preflight`) so any newly recorded `UNCLASSIFIED` corpus
divergence or incomplete run must be classified before integration.

The prerequisite stage checks the `mise.toml`-pinned Erlang, Elixir, Gleam,
and cargo-nextest installs, Hex and rebar3, all packages pinned by CLI fixture
locks, and Unix PTY support. `just preflight` seeds missing Hex and rebar3
archives and lock-pinned fixture packages before enforcing the checks, so a
fresh checkout needs only `mise install`. Required release coverage fails when
a prerequisite is missing; it does not silently skip. The SDK stage covers the
default, native-only, and feature-unified consumer modes. The launcher
differential is Unix-only and reports that exclusion precisely elsewhere.

The test stage is `cargo-nextest`, not `cargo test`: nextest runs the
workspace's many test binaries in parallel across cores and bounds hangs
via the `.config/nextest.toml` slow-timeout, where `cargo test` runs them
one at a time. Doctests stay on `cargo test --doc` (nextest's doctest
support is gated behind an unbuilt experimental feature). cargo-nextest is
pinned in `mise.toml` and installed by `mise install` with the other release
tools.

`cargo xtask check-test-deadlines` guards the other half of that config: a
test whose own wall-clock budgets sum to at least the nextest cap that applies
to it can never have its own deadline fire, so a wedge reports "test timed out"
instead of which leg stopped and what the child printed. It is in the integrity
tier (~0.5s). One known offender is waived in the check with a pointer to
`docs/process/backlog.md`; `#[ignore]`d tests are exempt because the acceptance
recipes run them through `cargo test -- --ignored`, under no cap at all.

A test that drives a child VM bounds it with `support::run_bounded` or
`output_bounded`, which run the child in its own process group and kill the
whole group when the child exits or at the bound, so no VM it started outlives
the leg. That bound is usually written in a helper or a closure below the test
body, so the check charges it once per call to the function or closure that
runs it. What the check still does NOT judge is how tight a bound is: telling a
leg killed at its bound apart from a real divergence needs a measurement rather
than an ordering rule.

An interrupted `cargo xtask` reaps its children rather than orphaning them:
process groups for bounded children, a signal handler, a parent-death watchdog
(killing a `just` recipe leaves the `cargo xtask` under it running), and
`cargo xtask corpus reap` to find leftovers by their work directory after a
`SIGKILL`. See `docs/crates/xtask.md`.

`.config/nextest.toml` sets `fail-fast = false`, so a bare
`cargo nextest run -p <crate>` reports every failure rather than cancelling at
the first. That is the flag most worth not having to remember: the runs that
need it most are the ad-hoc ones typed while chasing a bug, and this workspace
has enough load-sensitive tests that the first red on a busy host is often the
least interesting one. Direct `cargo test` invocations get no such default and
still need an explicit `--no-fail-fast`; the justfile recipes carry it.

The BEAM-side toolchain (Erlang, Elixir, Gleam) is pinned in
`mise.toml` so differential tests, fixture regeneration, and oracle
generation all run against a known reference. Run `mise install` once
to fetch the pinned versions; `mise current` verifies what is active.

## Per-worktree build isolation

Each agent worktree gets an isolated Cargo `target/` directory so that
parallel agents never share build artifacts or clobber each other's
incremental cache. Build and test scratch space lives under that target too;
use an on-disk filesystem for assembled runtimes and copied test binaries,
and check whether `/tmp` is RAM-backed before using it.

These automatic rules apply to linked worktrees. The main checkout is an
intentional exception: its `.git` is a directory, so both
`scripts/init-worktree-cargo.sh` and `scripts/check-worktree-cargo-target.sh`
exit successfully without changing or guarding anything. Its committed
`.cargo/config.toml` is alias-only, so unqualified Cargo commands otherwise
recreate an in-tree `target/`. Before building from the main checkout, check
that no concurrent Cargo, rustc, or nextest process is using the warm on-disk
cache, then set its target and scratch paths for the session:

```bash
pgrep -ax 'cargo|rustc|cargo-nextest|nextest'
export CARGO_TARGET_DIR="$HOME/dream-main-disk"
export TMPDIR="$CARGO_TARGET_DIR/tmp"
```

If the process check finds another user of that cache, coordinate or wait
instead of sharing it concurrently.

**Mechanism:** `scripts/init-worktree-cargo.sh` overwrites
`.cargo/config.toml` in the worktree with `[build] target-dir =
"$HOME/dream-<worktree-name>-disk"` and `[env] TMPDIR =
"$HOME/dream-<worktree-name>-disk/tmp"`. Both directories must live on an
on-disk filesystem. A workspace target can
occupy tens of gigabytes; placing it on a RAM-backed `/tmp` consumes active
memory and can exhaust it during parallel builds. This runs
automatically via the `SessionStart` hook in
`.claude/settings.json`. The resulting
`.cargo/config.toml` is marked `--skip-worktree` in git so it
does not appear in `git status`, cannot be committed accidentally, and
survives `git stash`, `reset --hard`, merges, and rebases. (The former
`--assume-unchanged` flag is only a performance hint; those commands silently
restored the committed alias-only file and sent builds into the worktree.)

**Invariant to maintain:** never commit a `.cargo/config.toml` that
contains a `target-dir` entry back to `main`. The committed
`.cargo/config.toml` carries only `[alias]`; `target-dir` is
per-worktree only.

**Pre-build guard:** every top-level `just` recipe that compiles Rust runs
`scripts/check-worktree-cargo-target.sh` first. In an agent-pool slot it rejects
a missing target or scratch directory, an in-worktree or RAM-backed target, or
paths other than `$HOME/dream-slot-N-disk` and its `tmp` child. This catches a
local config that was lost anyway (for example a worktree initialized before
the skip-worktree flag, or a manual `git update-index` change). Repair it
before building:

```bash
bash scripts/init-worktree-cargo.sh
```

Direct `cargo ...` commands cannot be guarded by the task runner. After a
rebase/reset, either use the guarded `just` entrypoints or run the repair/guard
scripts before invoking Cargo. The generated Cargo config still supplies the
on-disk `TMPDIR` to direct Cargo commands once repaired.

**Manual invocation** (if the hook did not fire):

```bash
bash scripts/init-worktree-cargo.sh
```

**Verification:**

```bash
cargo metadata --no-deps --format-version 1 | python3 -c \
  "import json,sys; print(json.load(sys.stdin)['target_directory'])"
# should identify the isolated on-disk target selected for this worktree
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
