# Sweep plan: rename and async buildout

This document is the concrete action plan for landing the
concurrency direction. It assumes the docs in `design/`,
`decisions/`, and `updates/` have been copied into the repo and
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
a sans-io codec sibling (verify via `ls crates/rizer-X` for
each `rizer-X-live` at sweep start). The sweep is pure rename
-- no code logic changes; just package names, import paths,
and scope-doc filenames.

### Pilot crate first

Before the parallel fan-out, do **one pilot rename** to refine
the template against the most-varied transition.

**Pilot: `rizer-cluster-live`.** Reasons:
- It rolls its own client struct (`ClusterLive`) instead of
  wrapping the shared `LiveClient<A, E>`. Most other
  `-live` crates DO use `LiveClient`, so renaming
  cluster-live first exercises the path that doesn't
  inherit the rename-of-shared-base mechanically.
- Its codec sibling (`rizer-cluster`) is the introspection
  toolkit at layer 6, not a phase-9.5 codec at layer 4 --
  another atypical position worth exercising first.
- It has several downstream consumers
  (`rizer-cover-blocking`, `rizer-cluster-fanout`), so the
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

- `rizer-dist-pool` -> `rizer-dist-pool-blocking`
- `rizer-node` -> `rizer-node-blocking`

21 `-live` crates verified at sweep start: `rizer-app-runtime-blocking`,
`rizer-cluster-live`, `rizer-code-blocking`, `rizer-cover-blocking`,
`rizer-cprof-blocking`, `rizer-eprof-blocking`, `rizer-file-blocking`,
`rizer-fprof-blocking`, `rizer-global-blocking`, `rizer-instrument-blocking`,
`rizer-msacc-blocking`, `rizer-net-kernel-blocking`,
`rizer-persistent-term-blocking`, `rizer-pg-blocking`,
`rizer-port-info-blocking`, `rizer-process-info-blocking`,
`rizer-rpc-live`, `rizer-supervisor-live`, `rizer-sys-live`,
`rizer-system-info-live`, `rizer-trace-live`. (Verify
exhaustively at apply time -- new `-live` crates may have
been added since this doc.)

### Rename steps per crate

a. `git mv crates/rizer-X-live crates/rizer-X-blocking` (or
   `rizer-X` -> `rizer-X-blocking`).
b. Update `crates/rizer-X-blocking/Cargo.toml` `name` field.
c. Update workspace `Cargo.toml` member list.
d. Across the workspace, replace `rizer-X-live` references in
   `Cargo.toml`s with `rizer-X-blocking`.
e. Across the workspace, replace `rizer_X_live::` with
   `rizer_X_blocking::` in source.
f. Rename `docs/crates/rizer-X-live.md` to `docs/crates/rizer-X-
   blocking.md`. Update the doc's "Crate" header.
g. Update any cross-references to the old crate name in other
   scope docs.
h. Run `just gate` (must pass).
i. Run `just preflight` (must pass).
j. Commit: `rename(rizer-X-live -> rizer-X-blocking): per ADR 0032`.

### Specific sequencing details

**`rizer-rpc-live` is an absorption, not a rename**. A crate
named `rizer-rpc-blocking` already exists in the workspace
(the synchronous RPC driver). Do NOT `git mv crates/rizer-rpc-
live crates/rizer-rpc-blocking`; that would clobber. Instead,
in one commit: move `LiveClient<A, E>` / `LiveError` and the
shared lifecycle plumbing out of `rizer-rpc-live` and into the
existing `rizer-rpc-blocking`; rename the symbol to
`BlockingClient<A, E>`; update every workspace import; delete
`crates/rizer-rpc-live`. See ADR 0032 caveat.

**`Cargo.toml` `-tokio` stubs in Wave 1**: do NOT create
placeholder `Cargo.toml` entries for the future `-tokio`
crates during Wave 1. Each `-tokio` crate gets created in
its own commit during Wave 2 with its full scope doc + source
stub.

**`crates/xtask/src/main.rs::layer_map` updates during
rename**: required for the renamed crate. Each rename PR
updates the layer map entry from `rizer-X-live` to
`rizer-X-blocking` at the same layer. No new layer-map entries
in Wave 1.

**`-blocking` siblings AND the renamed `dist-pool` /
`node` crates AND scope-doc renames**: do `git mv` first,
then content rewrite, as ONE commit per crate. The
pre-drafted content for `rizer-dist-pool-blocking.md` and
`rizer-dist-pool-tokio.md` in `scope-docs/` is REPLACEMENT
content for the renamed file -- do not create both a
renamed file and a new-content file in parallel; the apply
sequence is `git mv && replace-content && git add` as one
operation.

Parallelisation: each crate rename is independent. Dispatch
multiple agents, one per crate (or small groups), with PM
coordinating.

**Subagent brief notes**:
- Pre-stage check: `git ls-files crates/rizer-X-live` should
  list all source files. Compare to the post-rename file list.
- Verify imports: `rg 'rizer_X_live' crates/` should be empty
  after the rename.
- Verify Cargo.toml refs: `rg 'rizer-X-live' --type toml`
  should be empty.

## Phase 2 -- async adapter tier

Once Phase 1 settles, build out the async adapter tier:

a. `rizer-erldist`: add `AsyncAdapter` trait via
   `trait-variant` (sans-io; the trait machinery does not pull
   in tokio). Add `Adapter::waker()` per ADR 0030 (blocking-
   tier change). Update existing impls.
b. `rizer-erldist-blocking`: implement `Adapter::waker()` via
   `nix`. Add tests for the waker behaviour (call wake, verify
   poll returns promptly).
c. `rizer-epmd-tokio` (new crate): async EPMD client. Scope
   doc pre-drafted in `scope-docs/rizer-epmd-tokio.md`.
d. `rizer-erldist-tokio` (new crate): tokio TCP + async
   handshake + framing + decode. Implements `AsyncAdapter`.
   Uses `rizer-epmd-tokio` for EPMD lookup. Scope doc
   pre-drafted in `scope-docs/rizer-erldist-tokio.md`.
e. `rizer-erldist-tls-tokio` (new crate): rustls-over-tokio.
   Mirrors `rizer-erldist-tls-blocking`'s shape. Scope doc
   pre-drafted in `scope-docs/rizer-erldist-tls-tokio.md`.
f. `rizer-rpc-tokio` (new crate): `AsyncRpcDriver<A>` with
   `step()`-based driver primitives plus `AsyncClient<A, E>`
   standalone wrapper. Scope doc pre-drafted in
   `scope-docs/rizer-rpc-tokio.md`.
g. Add `MockAsyncAdapter` to `rizer-otp-harness` behind a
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
   true`, `publish.workspace = true`, `rust-version =
   "1.75"` per ADR 0028's MSRV bump if not inherited from
   workspace).

5. **`src/lib.rs`**: at minimum, `#![forbid(unsafe_code)]`
   and `#![warn(missing_docs)]` per workspace convention.

6. **Verification**: `just gate` (fast pre-commit) and
   `just preflight` (full) both pass after the new crate
   is added.

This checklist applies to every crate-add in Phases 2-9.
Phase 1 (rename sweep) is rename-only -- no new crates,
no new layer-map entries beyond rename-in-place.

## Phase 3 -- async pool tier

a. `rizer-dist-pool-blocking`: re-architect per ADR 0030.
   Remove `tick`; add `with_peer`/`fan_out`/`poll_events`.
   Thread-per-peer with adapter waker.
b. `rizer-dist-pool-tokio` (new crate): task-per-peer pool with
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
1. `rizer-supervisor-tokio`
2. `rizer-pg-tokio`
3. `rizer-global-tokio`
4. `rizer-net-kernel-tokio`
5. `rizer-app-runtime-tokio`
6. `rizer-cluster-tokio`
7. `rizer-code-tokio`
8. `rizer-process-info-tokio`
9. `rizer-system-info-tokio`
10. Remaining (msacc, trace, statistics, persistent-term,
    cover, cprof, eprof, fprof) as needed.

## Phase 5 -- host tier 1 (blocking)

`rizer-node-blocking` already exists. Add the host crates on
top of it before doing the `rizer-node-tokio` rewrite, so the
API surface stabilises on one runtime before being locked into
two.

Crates to add:
- `rizer-genserver-blocking`
- `rizer-supervisor-host-blocking`

Required `rizer-node-blocking` API extensions surface during
this phase (handler registration, sys-message routing, etc.);
land them in `rizer-node-blocking` as the host crates surface
the need.

## Phase 6 -- `rizer-node-tokio`

The async node. Substantial work -- NOT a mechanical translation
of `rizer-node-blocking`. The blocking node holds state in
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
6. `SendableReply` equivalent of `NodeReplyHandle`.
7. Public API mirror of `rizer-node-blocking` per the API
   surface settled in Phase 5.
8. Tests including differential against the blocking node.

## Phase 7 -- host tier 1 (tokio)

Build `rizer-genserver-tokio` and `rizer-supervisor-host-tokio`
against the async node from Phase 6.

## Phase 8 -- host tier 2

Blocking and tokio variants together (the API surface is now
stable across both Nodes):

- `rizer-pg-host-{blocking,tokio}`
- `rizer-erpc-host-{blocking,tokio}`
- `rizer-code-host-{blocking,tokio}`

## Phase 9 -- host tier 3

- `rizer-global-host-{blocking,tokio}`
- `rizer-io-host-{blocking,tokio}`
- `rizer-net-kernel-host-{blocking,tokio}`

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
- After each crate rename: `git ls-files crates/rizer-X-blocking`
  should match the file list from the pre-rename crate, minus
  any stale references.

## Definition of done for the sweep

The sweep is complete when:

1. Every `-live` crate is renamed to `-blocking` per ADR 0032.
2. `rizer-dist-pool` is renamed and re-architected per ADR 0030.
3. `rizer-node` is renamed per ADR 0032 (the tokio rewrite
   happens in Phase 6).
4. `rizer-erldist-tokio`, `rizer-erldist-tls-tokio`,
   `rizer-rpc-tokio`, `rizer-epmd-tokio`,
   `rizer-dist-pool-tokio` exist and are `ready (v0.1)`.
5. Every capability has a `-tokio` client.
6. `rizer-node-tokio` exists and is `ready (v0.1)`.
7. Host tier 1 crates exist in both blocking and tokio
   variants.
8. The roadmap reflects current status; deferred host tiers
   2 and 3 have entries with rationale.
9. `just preflight` passes from a clean checkout.

This is many months of focused effort. Sequencing per the
phases above; per-phase definition of done is each phase's
crates landing with their scope docs, tests, and oracles.
