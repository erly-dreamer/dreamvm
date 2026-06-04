# Sweep plan: rename and async buildout

> **Note: this was the pre-execution plan. All phases (0-9)
> completed 2026-06.** This doc is retained as design history.
> Current concurrency state is in `backlog.md` and the git log;
> the concurrency direction itself is in
> `docs/design/06-concurrency-direction.md`.

This document was the concrete action plan for landing the
concurrency direction. It assumed the docs in `design/`,
`decisions/`, and `updates/` had been copied into the repo and
committed (a docs-only PR for traceability).

## Phase 0 -- docs land first

PR scope: docs only, no crate changes.

Files added:
- `docs/design/06-concurrency-direction.md` (from drafts)
- `docs/design/07-concurrency-patterns.md` (from drafts)
- `docs/decisions/0028-async-runtime-strategy.md`
- `docs/decisions/0029-capability-crate-triplet.md`
- `docs/decisions/0030-blocking-pool-design.md`
- `docs/decisions/0031-host-crates-local-participation.md`
- `docs/decisions/0032-naming-convention.md`

Files updated per `updates/stewardship-and-scope-updates.md`:
- All stewardship docs (scope-and-completeness, simplicity,
  performance-bar, resilience, trust-model, triage)
- by-design.md
- ADRs 0002 and 0017 (status / cross-reference annotations)
- CLAUDE.md
- docs/design/01-architecture.md
- docs/design/02-roadmap.md
- docs/design/03-axes-of-growth.md
- docs/process/bootstrap.md
- Memory file: add the project-direction memory.

`just preflight` runs (no code changes, only doc changes; this
is a sanity check that the doc structure hasn't broken any
xtask checks).

## Phase 1 -- naming sweep (no code changes)

Rename `-live` crates to `-blocking`. Every `-live` crate has
a sans-io codec sibling (verify via `ls crates/erly-X` for
each `erly-X-live` at sweep start). The sweep is pure rename
-- no code logic changes; just package names, import paths,
and scope-doc filenames.

### Pilot crate first

Before the parallel fan-out, do **one pilot rename** to refine
the template against the most-varied transition.

**Pilot: `erly-cluster-live`.** Reasons:
- It rolls its own client struct (`ClusterLive`) instead of
  wrapping the shared `BlockingClient<A, E>`. Most other
  `-live` crates DO use `BlockingClient`, so renaming
  cluster-live first exercises the path that doesn't
  inherit the rename-of-shared-base mechanically.
- Its codec sibling (`erly-cluster`) is the introspection
  toolkit at layer 6, not a phase-9.5 codec at layer 4 --
  another atypical position worth exercising first.
- It has several downstream consumers
  (`erly-cover-blocking`, `erly-cluster-fanout`), so the
  cross-crate update pattern surfaces immediately rather
  than at the tail of the sweep.

Document the pilot's actual edits in the commit message;
subsequent agents reference the pilot commit as the
template.

### Crates to rename

For each `-live` crate, one mechanical PR. Enumerate at
sweep start: `ls crates/ | grep -- '-live$'`. Same
operation also renames the two unsuffixed crates that gain
the `-blocking` suffix:

- `erly-dist-pool` -> `erly-dist-pool-blocking`
- `erly-node` -> `erly-node-blocking`

Remaining `-live` crates after Wave 1 pilot + fan-out: (none from the
original list; `erly-rpc-live` was absorbed into `erly-rpc-blocking`
per ADR 0032 in a separate commit.) (Verify exhaustively at apply time --
new `-live` crates may have been added since this doc.)

### Rename steps per crate

a. `git mv crates/erly-X-live crates/erly-X-blocking` (or
   `erly-X` -> `erly-X-blocking`).
b. Update `crates/erly-X-blocking/Cargo.toml` `name` field.
c. Update workspace `Cargo.toml` member list.
d. Across the workspace, replace `erly-X-live` references in
   `Cargo.toml`s with `erly-X-blocking`.
e. Across the workspace, replace `erly_X_live::` with
   `erly_X_blocking::` in source.
f. Rename `docs/crates/erly-X-live.md` to `docs/crates/erly-X-
   blocking.md`. Update the doc's "Crate" header.
g. Update any cross-references to the old crate name in other
   scope docs.
h. Run `just gate` (must pass).
i. Run `just preflight` (must pass).
j. Commit: `rename(erly-X-live -> erly-X-blocking): per ADR 0032`.

### Specific sequencing details

**`erly-rpc-live` was an absorption, not a rename (done)**. The
existing `erly-rpc-blocking` now holds `BlockingClient<A, E>` and
`BlockingError` (renamed from `LiveClient<A, E>` / `LiveError`).
`crates/erly-rpc-live` has been deleted. See ADR 0032 caveat.

**`Cargo.toml` `-tokio` stubs in Wave 1**: do NOT create
placeholder `Cargo.toml` entries for the future `-tokio`
crates during Wave 1. Each `-tokio` crate gets created in
its own commit during Wave 2 with its full scope doc + source
stub.

**`crates/xtask/src/main.rs::layer_map` updates during
rename**: required for the renamed crate. Each rename PR
updates the layer map entry from `erly-X-live` to
`erly-X-blocking` at the same layer. No new layer-map entries
in Wave 1.

**`-blocking` siblings AND the renamed `dist-pool` /
`node` crates AND scope-doc renames**: do `git mv` first,
then content rewrite, as ONE commit per crate. The
pre-drafted content for `erly-dist-pool-blocking.md` and
`erly-dist-pool-tokio.md` in `scope-docs/` is REPLACEMENT
content for the renamed file -- do not create both a
renamed file and a new-content file in parallel; the apply
sequence is `git mv && replace-content && git add` as one
operation.

Parallelisation: each crate rename is independent. Dispatch
multiple agents, one per crate (or small groups), with PM
coordinating.

**Subagent brief notes**:
- Pre-stage check: `git ls-files crates/erly-X-live` should
  list all source files. Compare to the post-rename file list.
- Verify imports: `rg 'erly_X_live' crates/` should be empty
  after the rename.
- Verify Cargo.toml refs: `rg 'erly-X-live' --type toml`
  should be empty.

## Phase 2 -- async adapter tier

Once Phase 1 settles, build out the async adapter tier:

a. `erly-erldist`: add `AsyncAdapter` trait via
   `trait-variant` (sans-io; the trait machinery does not pull
   in tokio). Add `Adapter::waker()` per ADR 0030 (blocking-
   tier change). Update existing impls.
b. `erly-erldist-blocking`: implement `Adapter::waker()` via
   `nix`. Add tests for the waker behaviour (call wake, verify
   poll returns promptly).
c. `erly-epmd-tokio` (new crate): async EPMD client. Scope
   doc pre-drafted in `scope-docs/erly-epmd-tokio.md`.
d. `erly-erldist-tokio` (new crate): tokio TCP + async
   handshake + framing + decode. Implements `AsyncAdapter`.
   Uses `erly-epmd-tokio` for EPMD lookup. Scope doc
   pre-drafted in `scope-docs/erly-erldist-tokio.md`.
e. `erly-erldist-tls-tokio` (new crate): rustls-over-tokio.
   Mirrors `erly-erldist-tls-blocking`'s shape. Scope doc
   pre-drafted in `scope-docs/erly-erldist-tls-tokio.md`.
f. `erly-rpc-tokio` (new crate): `AsyncRpcDriver<A>` with
   `step()`-based driver primitives plus `AsyncClient<A, E>`
   standalone wrapper. Scope doc pre-drafted in
   `scope-docs/erly-rpc-tokio.md`.
g. Add `MockAsyncAdapter` to `erly-otp-harness` behind a
   `mock-tokio` feature for unit tests.

Each is committed independently. `just preflight` after each.

### Per-new-crate boilerplate checklist

For each new crate landing in Phase 2 (and similarly in
Phase 3-9): the following workspace-level bookkeeping is
required in the same commit as the crate skeleton.

1. **Workspace `Cargo.toml`**: add the new crate to the
   `[workspace.members]` list. Maintain alphabetical order
   if the existing list is sorted.

2. **`crates/xtask/src/main.rs::layer_map`**: add the new
   crate to the layer map at the correct layer (codecs
   layer 4, adapter tier layer 3, clients layer 5, pools
   layer 6, nodes layer 7, hosts layer 8). The list groups
   entries by layer with `// Layer N: ...` comment headers;
   add the new entry under the correct header in
   alphabetical-within-layer order.

3. **`docs/crates/<name>.md`**: place the scope doc. For
   Phase 2 crates, the scope docs already exist in
   `scope-docs/` of the draft directory; copy them in.

4. **Crate `Cargo.toml`**: standard workspace-inherited
   fields (`edition.workspace = true`, `license.workspace =
   true`, `publish.workspace = true`,
   `rust-version.workspace = true` per ADR 0033; workspace
   floor is 1.88).

5. **`src/lib.rs`**: at minimum, `#![forbid(unsafe_code)]`
   and `#![warn(missing_docs)]` per workspace convention.

6. **Verification**: `just gate` (fast pre-commit) and
   `just preflight` (full) both pass after the new crate
   is added.

This checklist applies to every crate-add in Phases 2-9.
Phase 1 (rename sweep) is rename-only -- no new crates,
no new layer-map entries beyond rename-in-place.

## Phase 3 -- async pool tier

a. `erly-dist-pool-blocking`: re-architect per ADR 0030.
   Remove `tick`; add `with_peer`/`fan_out`/`poll_events`.
   Thread-per-peer with adapter waker.
b. `erly-dist-pool-tokio` (new crate): task-per-peer pool with
   `PoolLayout::TaskPerPeer` default. `Multiplexed` deferred.
c. Add lifecycle tests (panic isolation, shutdown ordering,
   reconnect).
d. Add cancellation-safety tests for the tokio pool.

## Phase 4 -- async capability clients

For each capability codec (Phase 1b extracted + the existing
phase-9.5 codecs), add the `-tokio` client. Mechanical per
crate (~200-400 LOC). Parallelisable.

Priority order (capabilities the orchestration-controller use
case most needs first):
1. `erly-supervisor-tokio`
2. `erly-pg-tokio`
3. `erly-global-tokio`
4. `erly-net-kernel-tokio`
5. `erly-app-runtime-tokio`
6. `erly-cluster-tokio`
7. `erly-code-tokio`
8. `erly-process-info-tokio`
9. `erly-system-info-tokio`
10. Remaining (msacc, trace, statistics, persistent-term,
    cover, cprof, eprof, fprof) as needed.

## Phase 4.7 -- NodeSubstrate seam (Wave-5 prerequisite, ADR 0034)

**Lands before Phase 5.** ADR 0034 amends ADR 0031: the OTP-service
host crates become generic over a `NodeSubstrate` trait, not bound to a
concrete `&mut Node`. Sans-io applied to the process substrate -- the
trait exposes only non-blocking operations; all *waiting* is
driver-supplied (the consumer polls / awaits / yields on its own
substrate and feeds `MailboxEvent`s in). One sync trait serves
`erly-node-blocking` (driver blocks), `erly-node-tokio` (driver awaits),
and a bring-your-own cooperative scheduler such as DREAM (driver yields).

Crates / work:
- **`erly-node-substrate`** (new, sans-io trait crate; layer 6, below
  Node so both Node siblings and the layer-8 hosts depend on it without
  an upward edge). Holds the `NodeSubstrate` trait + associated-type
  bounds + the `SendTarget` / `GenCallEnvelope` value types. Scope doc:
  `docs/crates/erly-node-substrate.md`.
- **`impl NodeSubstrate for Node`** in `erly-node-blocking` (thin -- it
  already has every operation).
- **De-risking spike**: define the trait, impl for `erly-node-blocking`,
  write one trivial gen_server host against the trait, and drive that
  *same, unmodified* host loop from (a) `erly-node-blocking` and (b) a
  minimal foreign-scheduler stub (in-memory process table + fed-in event
  queue -- the DREAM shape in miniature). One host loop on both
  substrates = abstraction proven. If the spike surfaces an op that
  resists the non-blocking shape, revisit the seam **before** the host
  fleet commits to it.

**Anti-relapse (ADR 0034, pre-1.0 / no-backcompat):** every host crate
in Phases 5 / 7 / 8 / 9 below MUST be generic over `NodeSubstrate`,
never bound to a concrete `erly-node`. There is no compat cost to doing
this now and the failure mode is a silent relapse-to-concrete-Node that
re-creates the situation ADR 0034 fixes. The already-built hosts
(`erly-genserver-blocking`, `erly-supervisor-host-blocking`,
`erly-pg-host-{blocking,tokio}`, `erly-global-host-*`,
`erly-erpc-host-*`) are *retrofit* onto the trait as part of this phase
-- the lift of `&Node` calls onto `&mut impl NodeSubstrate` is
mechanical. Each host scope doc carries the obligation inline.

## Phase 5 -- host tier 1 (blocking)

`erly-node-blocking` already exists. Add the host crates on
top of it before doing the `erly-node-tokio` rewrite, so the
API surface stabilises on one runtime before being locked into
two.

Crates to add:
- `erly-genserver-blocking`
- `erly-supervisor-host-blocking`

Both crates are **generic over `NodeSubstrate`** (ADR 0034), not bound
to concrete `erly-node-blocking`; `erly-node-blocking` is one
`impl NodeSubstrate` they target. Required Node API extensions surface
during this phase (handler registration, sys-message routing,
`spawn_local_named`, timers); land them in `erly-node-blocking` *and* on
the `NodeSubstrate` trait as the host crates surface the need.

## Phase 6 -- `erly-node-tokio`

The async node. Substantial work -- NOT a mechanical translation
of `erly-node-blocking`. The blocking node holds state in
`Rc<RefCell<NodeCore>>` (it's `!Send`); the tokio variant
requires either `Arc<Mutex<NodeCore>>` or the actor pattern.
The choice surfaces during the buildout against the API the
host tier 1 crates have stabilised.

Subphases:
1. Choose the ownership model (Arc<Mutex<>> vs actor pattern).
2. Async listener + accept loop.
3. Async outbound connection.
4. Async mailbox primitive (tokio MPSC).
5. Async drive loop (task-per-peer).
6. Implement `NodeSubstrate` for the tokio node, adopting the
   event model (inbound `SPAWN_REQUEST`s surface as
   `SubstrateEvent::SpawnRequest`, answered by `reply_spawn_request`);
   drop the legacy `SpawnHandler` / `NodeReplyHandle` the tokio node
   still carries. (The blocking node already cut these; ADR 0035.)
7. Public API mirror of `erly-node-blocking` per the API
   surface settled in Phase 5.
8. Tests including differential against the blocking node.

## Phase 7 -- host tier 1 (tokio)

Build `erly-genserver-tokio` and `erly-supervisor-host-tokio`
against the async node from Phase 6. Both **generic over
`NodeSubstrate`** (ADR 0034); `erly-node-tokio` is one
`impl NodeSubstrate`.

## Phase 4.8 -- erly-file-host (near-term DREAM unblocker)

Sequenced right after the seam (Phase 4.7), ahead of the broader host
tiers, because it is on the critical path for booting a real OTP
application: `application:load/1` reads the `.app` via `file:consult`,
which needs a local file-server host that does not exist yet (`erly-file`
is codec + `-blocking` *client* only). `erly-file-host-{blocking,tokio}`
pairs `erly-file`'s codec with a local `prim_file` / `file_server_2`
host backed by `std::fs`, generic over `NodeSubstrate`. Depends only on
the shipped `erly-file` codec + the Phase-4.7 seam, so it can land as
soon as the seam does. Scope doc: `docs/crates/erly-file-host.md`. The
related `erly-app-control` (the `application:load/start/stop` lifecycle
host, mutating sibling of the `erly-app-runtime` query codec) is sequenced
later in the host tier; scope doc `docs/crates/erly-app-control.md`.

## Phase 8 -- host tier 2

Blocking and tokio variants together (the API surface is now
stable across both Nodes). **All generic over `NodeSubstrate`**
(ADR 0034):

- `erly-pg-host-{blocking,tokio}`
- `erly-erpc-host-{blocking,tokio}`
- `erly-code-host-{blocking,tokio}`

## Phase 9 -- host tier 3

**All generic over `NodeSubstrate`** (ADR 0034):

- `erly-global-host-{blocking,tokio}`
- `erly-io-host-{blocking,tokio}`

(An `erly-net-kernel-host` was originally planned here; it was deleted
as shapeless. See `docs/by-design.md` "Why isn't there an
`erly-net-kernel-host` crate?".)

## Phase 10 -- opportunistic improvements

Deferred-with-trigger items:
- Pool multiplexing layout.
- `tokio-console` integration.
- Single-threaded async pool variant.

## Subagent dispatch notes

Per the memory feedback discipline:
- Brief subagents to `just gate` before each commit (style
  catches).
- Brief subagents NOT to use `git add -A` / `git stash` /
  `git reset --hard` on a shared tree.
- Use `isolation: "worktree"` for parallel concurrent dispatch.
- Workspace tests (`cargo test --workspace`) required when
  touching workspace-public surfaces.
- Verify subagent commit-message claims at review time
  (especially "all tests passing"; grep the diff yourself).
- After each crate rename: `git ls-files crates/erly-X-blocking`
  should match the file list from the pre-rename crate, minus
  any stale references.

## Definition of done for the sweep

The sweep is complete when:

1. Every `-live` crate is renamed to `-blocking` per ADR 0032.
2. `erly-dist-pool` is renamed and re-architected per ADR 0030.
3. `erly-node` is renamed per ADR 0032 (the tokio rewrite
   happens in Phase 6).
4. `erly-erldist-tokio`, `erly-erldist-tls-tokio`,
   `erly-rpc-tokio`, `erly-epmd-tokio`,
   `erly-dist-pool-tokio` exist and are `ready (v0.1)`.
5. Every capability has a `-tokio` client.
6. `erly-node-tokio` exists and is `ready (v0.1)`.
7. Host tier 1 crates exist in both blocking and tokio
   variants.
8. The roadmap reflects current status; deferred host tiers
   2 and 3 have entries with rationale.
9. `just preflight` passes from a clean checkout.

This is many months of focused effort. Sequencing per the
phases above; per-phase definition of done is each phase's
crates landing with their scope docs, tests, and oracles.
