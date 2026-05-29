# dreamvm-code-server-cluster

Status: ready
Milestone: v0.5 (D2 -- cross-node hot reload 2PC)
Layer: 9 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The cross-node hot code reload coordinator: a two-phase-commit (2PC) protocol
that turns DREAM's per-node atomic module swap into a cluster-wide *eventual*
one. This is the v0.5 D2 chunk and the substrate the headline acceptance
("deploy new code across 3 nodes without dropping active LiveView sessions")
sits on.

DREAM v0.4 ships single-node hot reload: load a new module version into the
two-version registry (`dreamvm-code-server`, L7) and drive the sys-protocol
`code_change/3` chain on affected gen_servers (the G3 path). This crate
coordinates that same upgrade across every node in the cluster so they all swap
to the new version, rather than one node drifting ahead.

It is `code:load_file`-style reload, NOT relup / `release_handler` (that is off
the v0.5 critical path).

### The 2PC protocol

```text
  Submit -> Validate -> Distribute -> Stage -> 2PC Commit
         -> per-process code_change -> Purge
```

1. **Prepare (distribute + stage).** A *coordinator* (any node, exactly one per
   update, which serialises concurrent updates) gossips
   `{hot_reload_prepare, UpdateId, Module, Bytecode, MigrationFn}` to every node
   via the C3 broadcast fan-out (`DreamNode::broadcast`). Each *participant*
   validates the bytecode locally (decode to IR via D1's loader,
   `dreamvm_loader::parse_beam`), stages it (holds the parsed candidate; it does
   NOT touch the live registry yet), and replies
   `{hot_reload_prepared, UpdateId, FromNode, ok | {error, Reason}}` directed
   back to the coordinator (`DreamNode::send_reg`).
2. **Commit.** Once the coordinator has collected `ok` from every expected
   participant, it gossips `{hot_reload_commit, UpdateId}`. Each participant
   atomically swaps the staged candidate into the live registry (the two-version
   `CodeServer::load_module` swap, after the driver lowers the staged
   `ModuleRepr` to IR) and then drives the sys-protocol
   `{system, From, {change_code, Mod, OldVsn, Extra}}` on affected gen_server /
   supervisor / gen_statem processes -- the G3 `code_change/3` chain, now driven
   cluster-wide.
3. **Abort.** Any participant `{error, _}` on prepare, or a coordinator / peer
   loss (the C4 nodedown signal), gossips `{hot_reload_abort, UpdateId}` and
   every node rolls back its staging.
4. **Bounded-prepare safety net.** A participant that reported `prepared` arms a
   deadline (`ClusterReloadConfig::prepare_timeout`, default 60 s). If neither a
   commit nor an abort arrives before it elapses, the participant *self-aborts*:
   it rolls back its own staging and releases the slot. This prevents a
   partition from leaving a node stuck in `prepared` forever, holding the module
   slot hostage. A node that learns its specific coordinator went down
   (`on_nodedown`) fast-paths the self-abort rather than waiting out the timer;
   the timer is the catch-all for losses it cannot attribute.

### Sans-io: a pure state machine + an action list

`ClusterReload` is a *pure* (sans-io, non-async) state machine. Feeding it
events (`submit`, `on_message`, `on_nodedown`, `tick`) returns a `Vec` of
`ClusterReloadAction`s describing *what the node should do* -- `Broadcast`,
`ReplyToCoordinator`, `Commit`, `DriveCodeChange`, `Rollback`. It performs no
I/O.

The *driver* -- the scheduler that owns the `DreamNode` (L9, gossip transport +
nodedown) and the `CodeServer` (L7, the registry) -- executes those actions:
`Broadcast` -> `DreamNode::broadcast`; `ReplyToCoordinator` ->
`DreamNode::send_reg`; `Commit` -> lower the staged `ModuleRepr` to IR and call
`CodeServer::load_module`; `DriveCodeChange` -> enqueue the sys message on
affected processes. The one concession to "doing work" is prepare-side
*validation*: the state machine decodes the candidate bytecode via the loader so
a malformed module is rejected before it is ever staged. Decoding is pure (bytes
in, `ModuleRepr` out), so the machine stays sans-io.

### Driver contract: one machine per role, including the coordinator's node

A single `ClusterReload` instance plays exactly ONE role for an update. There is
no in-instance loopback: `submit` only emits a `Broadcast`, and
`DreamNode::broadcast` fans out to peers only -- it never delivers the
coordinator's own `prepare` back to itself. Therefore:

- The coordinating instance never stages its own copy. Its `expected` set is the
  PEER participant nodes only (the connected peers the `prepare` was broadcast
  to), NOT the coordinator's own node.
- If the coordinator NODE also runs the new code (the usual case), its own copy
  is staged + committed by a SEPARATE participant `ClusterReload` instance that
  the G1 driver runs locally on that node, fed the same `prepare`/`commit`/
  `abort` it would have sent over the wire. The integration test models exactly
  this: `coord` (coordinating) + `part_a` (the coordinator node's own
  participant) + `part_b` (the second node).
- `UpdateId` uniqueness is the coordinator/driver's obligation. The machine
  correlates replies by id; reusing an id could let a stale `prepared` count
  toward a new update's tally. A monotonic counter satisfies this (it also stays
  well under `i64::MAX`, the wire encoding's bound -- the id rides as
  `Repr::Int`).

### Layer decision (9) and reasoning

This crate's *own* Cargo dependencies top out at `dreamvm-code-server` (L7) plus
`dreamvm-loader` (L4) -- it has ZERO dependency on `dreamvm-node`. It is a pure
sans-io state machine; it names neither the transport nor the nodedown signal as
a type. The layer-9 placement is about where it *sits in the architecture*, not
a dependency edge: it is the protocol brain for a driver (the G1 cluster-server
loop) that *will* own `dreamvm-node` (L9, the gossip transport + the nodedown
abort signal) and `dreamvm-code-server` (L7, the registry). The crate is pinned
at L9 so it lives alongside that driver, above everything it and the driver
touch downward.

- **No same-layer edge today:** because there is no `dreamvm-node` dependency,
  the same-layer-acyclicity question (ADR 0001) does not even arise for this
  crate at D2. The check-layers Kahn sort places it at L9 with edges only to L7
  and L4. The `dreamvm-node` need belongs to the future G1 driver, not here.
- **New crate vs folding into `dreamvm-node`:** a separate crate keeps the 2PC
  state machine pure and unit-testable without standing up real sockets, gives
  it its own scope doc (ADR 0005), and keeps the already-large node coordinator
  focused on the pool + routing. The transport (`broadcast` / `send_reg`) and
  the abort trigger (`nodedown`) stay in `dreamvm-node`; the G1 driver wires
  them onto this protocol brain.

## Scope

- The `ClusterReload` 2PC state machine: coordinator (submit/tally/commit/abort)
  and participant (validate+stage/commit+code_change/rollback) roles in one
  pure machine, serialising one update at a time.
- The bounded-prepare self-abort (`tick`) + the abort-on-nodedown fast path
  (`on_nodedown`).
- The wire codec (`codec.rs`): encode/decode the 2PC control messages to/from
  DREAM `Term`s (tagged tuples), the REG_SEND broadcast payloads. The well-known
  registered name `dreamvm_code_server_cluster` the gossip targets.
- The `ClusterReloadAction` vocabulary the L9 driver executes against
  `DreamNode` + `CodeServer`.

## Out of scope

### Out of domain

- **The transport.** `DreamNode::broadcast` / `send_reg` (C3) carry the gossip;
  this crate emits the intent, the node executes it.
- **The two-version swap + purge.** `dreamvm-code-server` (D1/G3) owns
  `load_module`, soft/hard purge, and the single-node `code_change/3` chain.
  This crate sequences them cluster-wide; it does not reimplement them.
- **IR lowering.** `dreamvm-ir::lower` lowers the staged `ModuleRepr`; the driver
  threads the atom table + BIF resolver, since those live above this crate.

### Deferred (with engineering reason)

- **Commit-time `NotPurged` -> partial commit (the 2PC "prepared implies
  can-commit" gap).** 2PC's safety property is that a `prepared` vote guarantees
  the participant can commit. At D2 that does NOT fully hold. Prepare-side
  validation only checks `dreamvm_loader::parse_beam` (the candidate decodes).
  But the real per-node install, `CodeServer::load_module`, can still return
  `LoadResult::NotPurged` at COMMIT time when the target slot already holds BOTH
  a `curr` and an `old` generation (the `old` was never purged). The machine
  emits `Commit` unconditionally and never observes the `LoadResult`, so a commit
  broadcast can leave the cluster split: some nodes install v2, a node whose
  `old` slot is occupied silently stays on v1, with no abort. The exact hazard:
  **commit-time `NotPurged` produces a silent partial commit.**

  Why it is deferred rather than fixed at D2: closing it means the participant
  must validate purge-state during `prepare` (a node whose target slot cannot be
  purged votes `{error, _}`, aborting cleanly before any commit). But purge-state
  lives in the driver's `CodeServer` (L7), and `ClusterReload` is a deliberately
  sans-io state machine that holds NO `CodeServer` reference -- prepare-side
  validation is pure (bytes in, `ModuleRepr` out). Wiring purge-state into
  `prepare` requires the G1 driver to inject the per-node slot status into the
  machine (a new `on_prepare` input + a driver contract that does not exist until
  G1 stands up the live cluster-server loop). That is a real API + driver-contract
  change, not a low-risk in-place fix, so it rides with the live-driver wiring.

  Resolution route: G1 (the live driver) feeds per-node purge-state into the
  prepare check so a not-purgeable slot votes error; D3's canary/partial-commit
  refinement can then build on a `prepare` that actually proves can-commit. Until
  then this is a known, written-down hole in the safety story, not a silent one.

- **Canary routing + reverse-migration rollback (D3).** D2 ships the 2PC base +
  the rolling per-node commit. The seam is present: `ClusterReloadAction::Commit`
  and `DriveCodeChange` carry the `migration_fn`, and the protocol records the
  coordinator per staged update. D3 adds canary routing (commit to a subset,
  route a fraction of traffic to the new version) and reverse migration (a
  `code_change/3` Extra that downgrades). Engineering reason: D3's
  LiveView-sessions-survive bar depends on G1's live cluster harness existing.
- **Coordinator-side prepare timeout.** The bounded-prepare net is on the
  *participant* side, which is where a stuck `prepared` is dangerous (it holds a
  module slot). A coordinator that never reaches all-prepared simply never
  commits; D3 can add a coordinator-side deadline if a real need surfaces.
- **Driver wiring onto a live multi-process cluster.** D2 ships the state
  machine, the codec, the per-node commit semantics, and the `DreamNode::send_reg`
  transport leg, plus tests that drive the protocol with a constructed second
  participant. Wiring the driver loop (a registered cluster-server process that
  pumps `on_message` from its mailbox and executes actions) onto a live 3-node
  cluster is G1's acceptance-harness job. See the test strategy.

## Definition of done

- [x] `ClusterReload` 2PC state machine: submit/prepare/prepared/commit/abort
      across coordinator + participant roles, one update at a time.
- [x] Prepare-side validation: decode the candidate via `dreamvm_loader::parse_beam`;
      reject a decode failure or a module-name mismatch with `{error, Reason}`.
- [x] Per-node atomic commit: `Commit` action carries the validated `ModuleRepr`
      for the driver to lower + `CodeServer::load_module` (the two-version swap).
- [x] Cluster-wide `code_change` drive: `DriveCodeChange` emitted after commit,
      carrying the module + migration tag (the G3 chain fanned out).
- [x] Bounded-prepare self-abort (`tick`) with a configurable deadline.
- [x] Abort path: prepare error (`on_prepared`), coordinator/peer loss
      (`on_nodedown`), and explicit `{hot_reload_abort, _}` all roll back.
- [x] Wire codec: encode/decode all four message shapes to/from DREAM `Term`,
      round-trip-tested.
- [x] `DreamNode::send_reg` transport leg (directed reg-send to one peer) for the
      participant's `prepared` reply.
- [x] Tests: 18 unit tests (codec round-trips + coordinator state machine) + 4
      integration tests that drive the full 2PC with a constructed second
      participant, a REAL `.beam` fixture as the candidate, and a REAL
      `CodeServer` two-version registry (commit installs as an Upgrade).
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Live driver wiring + the 3-node rolling-reload-no-dropped-session
      assertion -- deferred to G1 (the acceptance harness). Engineering reason:
      requires 3 real DREAM OS processes + EPMD + a LiveView fixture, which is
      G1's deliverable; D2 proves the protocol against a constructed participant.

## Test strategy

- **Constructed second participant (the D2 proof).** `tests/two_pc.rs` drives
  the coordinator and a constructed second participant through prepare -> commit,
  asserting the commit installs the new module version into a REAL `CodeServer`
  (not a mock), using the REAL G3 `code_change/3` `.beam` fixture as the
  candidate bytecode. The message hops are the term-encoded 2PC control messages
  the C3 broadcast / send path would carry (each round-tripped through the codec
  to prove serialisation survives). This is the "drive the 2PC state machine with
  a constructed second participant over the node send/route path" strategy from
  the chunk brief; the full live 3-node assertion is left to G1.
- **Abort + self-abort.** The prepare-error abort path and the bounded-prepare
  self-abort are exercised end to end (a prepared participant with no commit/abort
  rolls back on `tick` past its deadline; a late commit after self-abort is a
  no-op).
- **Coordinator state machine units.** Submit, all-prepared->commit, duplicate
  prepared, stale-update replies, nodedown-of-expected-node abort, and
  nodedown-of-unrelated-node ignore.
- **Real fixtures, not mocks.** The candidate bytecode is the committed G3
  fixture (`g3_code_change_test.beam`); the registry is a real `CodeServer`.

## Runtime stance

Pure sans-io state machine: no async, no I/O, no sockets. The driver (which owns
`DreamNode` + `CodeServer`) is the async/I/O boundary. Layer-9 crate.

## Dependencies (v0.5)

- `dreamvm-term` (path dep) -- `Term` / `Repr` for the 2PC message codec.
- `dreamvm-atom-table` (path dep) -- intern the tag + name atoms.
- `dreamvm-loader` (path dep) -- `parse_beam` for prepare-side validation.
- `dreamvm-code-server` (path dep) -- the two-version `CodeServer` the driver
  commits into (the action type carries `ModuleRepr`; the driver calls
  `load_module`).
- `erly-symbols` (workspace dep) -- atom identity.
- `thiserror` (workspace dep) -- `ClusterReloadError`.
- dev: `dreamvm-test-fixtures` (the G3 candidate), `dreamvm-ir` +
  `dreamvm-bif-erlang` (the commit-leg IR lowerer in the integration test).

## Open questions

- **Inbound remote code-server gen_calls (`erly-node-tokio` `MailboxEvent::GenCall`,
  ERLY-3) -- NOT needed for D2.** The 2PC control messages travel as plain
  REG_SEND casts (`DreamNode::broadcast` / `send_reg` -> `DistMessage::RegSend`),
  delivered to the cluster-server's mailbox and decoded by the driver. They are
  fire-and-forget gossip with explicit reply messages (`prepared`), not
  synchronous `gen_server:call`s. So D2 does not require a `GenCall` mailbox
  event; the existing REG_SEND inbound path (`router::route_message`) suffices.
  If a future chunk wants the cluster-server reachable by synchronous
  `gen_server:call` from BEAM code (e.g. a `code:load_file_cluster/1` BIF that
  blocks for the cluster result), THAT would motivate ERLY-3 -- but D2 and the
  G1 acceptance path use the async gossip shape.
- **Presumed-abort on nodedown of an already-prepared node.** At D2 a coordinator
  aborts the whole update if ANY expected node goes down, even one that already
  prepared (presumed abort, the safe default). D3's canary routing can refine
  this to "commit the survivors" once partial-cluster commit is a deliberate
  feature rather than a partition hazard.
