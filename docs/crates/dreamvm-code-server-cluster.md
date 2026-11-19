# dreamvm-code-server-cluster

Layer: 9 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The cross-node hot code reload coordinator: a two-phase-commit (2PC) protocol
that turns DREAM's per-node atomic module swap into a cluster-wide *eventual*
one. This is the v0.5 cluster code-reload chunk and the substrate the headline
acceptance ("deploy new code across 3 nodes without dropping active LiveView
sessions") sits on.

DREAM v0.4 ships single-node hot reload: load a new module version into the
two-version registry (`dreamvm-code-server`, L7) and drive the sys-protocol
`code_change/3` chain on affected gen_servers (the `code_change/3` path). This
crate coordinates that same upgrade across every node in the cluster so they
all swap to the new version, rather than one node drifting ahead.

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
   via the broadcast fan-out (`DreamNode::broadcast`). Each *participant*
   validates the bytecode locally (decode to IR via the loader,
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
   supervisor / gen_statem processes (the `code_change/3` chain, now driven
   cluster-wide).
   The coordinator accepts a vote only when its node name is in the submitted
   `expected` set and the name carried by the message agrees with the transport
   sender. This applies equally to successful and error votes: an unrelated
   peer can neither satisfy the commit tally nor force an abort.
3. **Abort.** A participant that cannot prepare sends an `{error, _}` vote to
   the coordinator. The coordinator then gossips
   `{hot_reload_abort, UpdateId}`; losing an expected participant can trigger
   the same broadcast. Every participant rolls back its staging. A participant
   that loses its coordinator self-aborts locally rather than broadcasting as a
   coordinator. DREAM emits short atom reasons, while decoding accepts any
   Erlang reason term and normalizes non-atoms to `remote_error`; a structured
   negative vote therefore cannot be mistaken for unrelated traffic and leave
   the coordinator waiting forever.
4. **Bounded-prepare safety net.** A participant that reported `prepared` arms a
   deadline (`ClusterReloadConfig::prepare_timeout`, default 60 s). If neither a
   commit nor an abort arrives before it elapses, the participant *self-aborts*:
   it rolls back its own staging and releases the slot. This prevents a
   partition from leaving a node stuck in `prepared` forever, holding the module
   slot hostage. A node that learns its specific coordinator went down
   (`on_nodedown`) fast-paths the self-abort rather than waiting out the timer;
   the timer is the catch-all for losses it cannot attribute.
   Because a participant that reported `prepared` is in doubt (the coordinator
   may already have decided commit and broadcast it to other peers), the
   participant records its self-aborted update in a bounded history. If a
   delayed commit subsequently arrives for that update, the machine emits
   `ClusterReloadAction::Divergence { update_id }` rather than silently
   ignoring it, alerting the driver to the version split. If an abort arrives,
   the in-doubt history entry is cleared.

### Sans-io: a pure state machine + an action list

`ClusterReload` is a *pure* (sans-io, non-async) state machine. Feeding it
events (`submit`, `on_message`, `on_nodedown`, `tick`) returns a `Vec` of
`ClusterReloadAction`s describing *what the node should do*: `Broadcast`,
`ReplyToCoordinator`, `Commit`, `DriveCodeChange`, `Rollback`, `Divergence`. It
performs no I/O.

The *driver*, the scheduler that owns the `DreamNode` (L9, gossip transport +
nodedown) and the `CodeServer` (L7, the registry), executes those actions:
`Broadcast` -> `DreamNode::broadcast`; `ReplyToCoordinator` ->
`DreamNode::send_reg`; `Commit` -> lower the staged `ModuleRepr` to IR and call
`CodeServer::load_module`; `DriveCodeChange` -> enqueue the sys message on
affected processes. The one concession to "doing work" is prepare-side
*validation*: the state machine decodes the candidate bytecode via the loader so
a malformed module is rejected before it is ever staged. Decoding is pure (bytes
in, `ModuleRepr` out), so the machine stays sans-io.

### Driver contract: one machine per role, including the coordinator's node

A single `ClusterReload` instance plays exactly ONE role for an update. There is
no in-instance loopback: `submit` only emits a `Broadcast`, and the coordinating
instance itself never self-stages: it only tallies replies. Therefore:

- `expected` is the set of participant NODES the coordinator collects a
  `prepared` from. When the coordinator node also runs the new code (the usual
  case), it IS in `expected`: its own copy is staged + committed by a SEPARATE
  participant `ClusterReload` instance that the cluster-server driver runs
  locally on that
  node, fed the same `prepare`/`commit`/`abort` it sends peers over the wire, and
  that local instance replies `prepared` just like a remote one. The integration
  test models exactly this: `coord` (coordinating) + `part_a` (the coordinator
  node's own participant, whose node name is in `expected`) + `part_b` (the
  second node).
- A participant records the coordinator named by the accepted prepare. Only
  that transport sender may commit or abort the staged transaction. When the
  coordinator node also runs a local participant, its broadcast loopback
  carries the same node identity and follows the same rule. The coordinating
  state-machine instance accepts an abort loopback only from its own local node.
- A repeated prepare is idempotent only when the update ID, coordinator, forward
  or rollback kind, module, migration metadata, and (for a forward update)
  bytecode all match the staged transaction. A foreign or conflicting same-ID
  message is ignored without replacing the staging, resetting its deadline, or
  sending a reply.
- An EMPTY `expected` (a degenerate update with no participants at all) has no
  reply to wait on, so `submit` / `submit_rollback` complete the 2PC immediately:
  they emit the commit alongside the prepare rather than parking in
  `Coordinating` forever (a zero-participant update has no reply-driven
  completion trigger).
- `expected` is an invitation *set*. The caller passes a `Vec`, and the machine
  de-duplicates it on entry; a node invited twice is still one participant that
  replies once. The coordinator therefore reaches all-prepared when its
  accepted-vote set matches the invitation set in size, since a vote from a
  node outside the set is dropped before it is counted.
- `UpdateId` uniqueness is the coordinator/driver's obligation. The machine
  correlates replies by id; reusing an id could let a stale `prepared` count
  toward a new update's tally. A monotonic counter satisfies this. The wire
  codec preserves the complete `u64` domain, using the ordinary
  ETF scalar integer tags for small values and a BEAM bignum when necessary.

### Layer decision (9) and reasoning

This crate's *own* Cargo dependencies top out at `dreamvm-code-server` (L7) plus
`dreamvm-loader` (L4): it has ZERO dependency on `dreamvm-node`. It is a pure
sans-io state machine; it names neither the transport nor the nodedown signal as
a type. The layer-9 placement is about where it *sits in the architecture*, not
a dependency edge: it is the protocol brain for a driver (the cluster-server
loop) that *will* own `dreamvm-node` (L9, the gossip transport + the nodedown
abort signal) and `dreamvm-code-server` (L7, the registry). The crate is pinned
at L9 so it lives alongside that driver, above everything it and the driver
touch downward.

- **No same-layer edge today:** because there is no `dreamvm-node` dependency,
  the same-layer-acyclicity question (ADR 0001) does not even arise for this
  crate today. The check-layers Kahn sort places it at L9 with edges only to L7
  and L4. The `dreamvm-node` need belongs to the future cluster-server driver,
  not here.
- **New crate vs folding into `dreamvm-node`:** a separate crate keeps the 2PC
  state machine pure and unit-testable without standing up real sockets, gives
  it its own scope doc (ADR 0005), and keeps the already-large node coordinator
  focused on the pool + routing. The transport (`broadcast` / `send_reg`) and
  the abort trigger (`nodedown`) stay in `dreamvm-node`; the cluster-server
  driver wires them onto this protocol brain.

## Scope

- The `ClusterReload` 2PC state machine: coordinator (submit/tally/commit/abort)
  and participant (validate+stage/commit+code_change/rollback) roles in one
  pure machine, serialising one update at a time.
- The bounded-prepare self-abort (`tick`) + the abort-on-nodedown fast path
  (`on_nodedown`).
- The wire codec (`codec.rs`): encode/decode the 2PC control messages to/from
  source-erased `erly_etf::Term` values (tagged tuples), the REG_SEND payloads. The well-known
  registered name `dreamvm_code_server_cluster` the gossip targets.
  `encode_message` is fallible: every name on the wire becomes an atom and the
  module and node names in an inbound `Prepare` or `Prepared` come from a peer,
  so a name past the 255-character cap or a full atom table returns
  `MsgEncodeError { name, source: AtomTableError }` rather than taking the
  encoding thread down. The codec needs no process heap, owner, or scheduler
  lease. A driver decodes selected resident payloads through their ordinary
  immutable ownership boundary before passing the source-erased ETF value;
  this crate does not install a transport driver.
- The `ClusterReloadAction` vocabulary the L9 driver executes against
  `DreamNode` + `CodeServer`.

### Canary, rollback, and reverse-migration enforcement

- **Purge-state gate at prepare (`SlotStatus`).** `on_message` takes a
  `SlotStatus` the driver derives from its `CodeServer`. A forward prepare on a
  `Blocked` slot votes `{error, not_purged}` before staging; this is what makes a
  `prepared` vote imply can-commit (closes the prior commit-time `NotPurged`
  partial-commit hole; see the resolved entry below).
- **Canary routing / per-process version pin.** Expressed through the existing
  two-version generation model: the registry retains the `old` generation across a
  commit, so a process mid-execution that the driver pins to the old generation
  keeps resolving against it until its next fully-qualified call: exactly BEAM's
  "a process keeps running old code until a fully-qualified call" rule. The pin
  itself is the additive `dreamvm_process::Process::pinned_code_gen:
  Option<CodePin>` field (L6); `CodePin` names only the module (the pin is always
  onto OLD: a reload never pins forward), so L6 takes no upward dependency on the
  L7 `ModuleGeneration`. The machine never force-migrates an in-flight process.
- **Rollback (reverse 2PC).** `ClusterReload::submit_rollback` runs a second 2PC
  whose commit (`ClusterReloadAction::RollbackCommit`) re-promotes the prior
  generation via `CodeServer::rollback_to_old` (`old` -> `curr`), paired with a
  `DriveCodeChange` in the `CodeChangeDirection::Down` direction (OTP's
  `code_change({down, Vsn}, State, Extra)` downgrade convention). It is a separate
  2PC update (a fresh `UpdateId`), not a re-use of the forward update: chosen over
  a new monolithic phase so the existing prepare/tally/commit/abort plumbing and
  the bounded-prepare self-abort net carry over unchanged.
- **Reverse-migration enforcement (fail loud).** A `rollback_prepare` on a node
  with no `old` generation to revert to (so a down-migration is structurally
  impossible) emits `ClusterReloadAction::ReverseMigrationFailed` AND votes
  `{error, no_reverse_migration}`, aborting the whole rollback. Per the resilience
  doc a non-reverse-migratable downgrade fails loud rather than silently leaving a
  half-rolled-back cluster. The `code_change/3` rejection itself (the callback
  returning anything other than `{ok, NewState}`) is driven + surfaced by the
  driver during `DriveCodeChange(Down)`; the machine itself enforces the
  structural precondition.
- **Registry support (`dreamvm-code-server`, L7).** `CodeServer::can_load` (the
  prepare purge-state probe) and `CodeServer::rollback_to_old` (the reverse swap,
  returning `RollbackResult::{RolledBack, NoPriorGeneration}`).

## Out of scope

### Out of domain

- **The transport.** `DreamNode::broadcast` / `send_reg` carry the gossip;
  this crate emits the intent, the node executes it.
- **The two-version swap + purge.** `dreamvm-code-server` owns
  `load_module`, soft/hard purge, and the single-node `code_change/3` chain.
  This crate sequences them cluster-wide; it does not reimplement them.
- **IR lowering.** `dreamvm-ir::lower` lowers the staged `ModuleRepr`; the driver
  threads the atom table + BIF resolver, since those live above this crate.

### Resolved (canary and rollback)

- **Commit-time `NotPurged` -> partial commit (the 2PC "prepared implies
  can-commit" gap). CLOSED.** The initial implementation deferred this:
  prepare-side validation only decoded the candidate, so a node whose `old` slot
  was still occupied would `NotPurged` at COMMIT time and silently stay on v1
  (a partial commit). The canary work closes it by threading the driver's
  per-node code-slot status into `on_message` as `SlotStatus` (`Ready` /
  `Blocked`). On a forward prepare, a `Blocked` slot (`CodeServer::can_load`
  false (both `curr` and `old` occupied) votes `{error, not_purged}` BEFORE
  staging, so a `prepared` vote now genuinely implies the per-node commit can
  install. The driver computes `SlotStatus` from its `CodeServer` (`can_load`
  for forward, the presence of an `old` generation for a rollback). The sans-io
  purity is preserved: the machine still holds no `CodeServer` reference; the
  status is an injected input, not a dependency edge. Tested in
  `machine::tests::prepare_on_blocked_slot_votes_not_purged_without_staging`.

- **Canary routing + reverse-migration rollback. SHIPPED.** See the canary
  and rollback surface in [Scope](#scope) below. Canary routing is expressed
  through the existing two-version generation model (the registry retains `old`
  across a commit so an in-flight process pinned to it keeps running old code)
  plus the additive `dreamvm_process::Process::pinned_code_gen` field; rollback
  is a reverse 2PC (`submit_rollback` -> `RollbackCommit` re-promotes `old` ->
  `curr` via `CodeServer::rollback_to_old`); reverse-migration enforcement fails
  loud (`ReverseMigrationFailed` + an error vote) when a node has no prior
  generation to revert to. The remaining LiveView-sessions-survive live
  assertion (an active session across a real rolling reload) belongs to the
  cluster-server driver, since it needs 3 real OS processes + a real LiveView
  WebSocket.

### Deferred (with engineering reason)

- **Coordinator-side prepare timeout.** The bounded-prepare net is on the
  *participant* side, which is where a stuck `prepared` is dangerous (it holds a
  module slot). A coordinator that never reaches all-prepared simply never
  commits; a future revision can add a coordinator-side deadline if a real
  need surfaces.
- **Driver wiring onto a live multi-process cluster.** The initial
  implementation ships the state machine, the codec, and the per-node commit
  semantics, plus tests that drive the protocol with a constructed second
  participant. The live `DreamNode` transport itself (`broadcast` / `send_reg`)
  and the inbound REG_SEND -> `on_message` routing live in `dreamvm-node` / the
  driver, NOT in this sans-io crate (which has no `dreamvm-node` dependency);
  wiring the driver loop (a registered cluster-server process that pumps
  `on_message` from its mailbox and executes actions) onto a live 3-node cluster
  is the cluster-server driver's acceptance-harness job.
  See the test strategy.

## Definition of done

- [x] `ClusterReload` 2PC state machine: submit/prepare/prepared/commit/abort
      across coordinator + participant roles, one update at a time.
- [x] Prepare-side validation: decode the candidate via `dreamvm_loader::parse_beam`;
      reject a decode failure or a module-name mismatch with `{error, Reason}`.
- [x] Per-node atomic commit: `Commit` action carries the validated `ModuleRepr`
      for the driver to lower + `CodeServer::load_module` (the two-version swap).
- [x] Cluster-wide `code_change` drive: `DriveCodeChange` emitted after commit,
      carrying the module + migration tag (the `code_change/3` chain fanned
      out).
- [x] Bounded-prepare self-abort (`tick`) with a configurable deadline.
- [x] Abort path: prepare error (`on_prepared`), coordinator/peer loss
      (`on_nodedown`), and explicit `{hot_reload_abort, _}` all roll back.
- [x] Wire codec: encode/decode all four message shapes to/from DREAM `Term`,
      round-trip-tested. Encoding reports `MsgEncodeError` for a name the atom
      table refuses instead of panicking.
- [x] `ReplyToCoordinator` action for the participant's `prepared` reply (the
      directed-reply intent). The driver maps it onto `DreamNode::send_reg` (a
      directed REG_SEND to the coordinator's registered cluster-server name); the
  `send_reg` transport itself lives in `dreamvm-node`, not in this sans-io
  crate, and is exercised by the live driver path, not here.
- [x] Tests: unit tests (codec round-trips incl. rollback shapes + structured
      error reasons retained as negative votes + coordinator state machine + empty-`expected`
      immediate commit + same-id prepare-replay idempotency + the purge-state
      gate + rollback/reverse-migration paths)
      + 10 integration tests (9 active + 1 ignored live-cluster walk): 7 in
      `tests/two_pc.rs` drive the full two-participant 2PC with a constructed
      second participant, a REAL `.beam` fixture as the candidate, and a REAL
      `CodeServer` two-version registry (forward commit as an Upgrade; rollback
      re-promotes the prior generation; reverse-migration rejection); 3 in
      `tests/rolling_upgrade_2pc.rs` extend the same machinery to a three-node
      rolling upgrade (happy-path atomic commit, prepare-failure abort-all, and
      the `#[ignore]`d live-cluster walk).
- [x] **Purge-state gate (`SlotStatus`):** a `Blocked` forward prepare votes
      `{error, not_purged}` before staging; `prepared` implies can-commit. Closes
      the prior commit-time `NotPurged` partial-commit hole.
- [x] **Canary / per-process pin:** the two-version registry retains `old`
      across a commit; the additive `Process::pinned_code_gen` field records the
      pin onto the old generation. Proven here: after a forward commit the prior
      generation is still resolvable (`in_flight_process_stays_on_old_generation_across_a_reload`).
- [x] **Rollback (reverse 2PC):** `submit_rollback` -> `RollbackCommit`
      re-promotes `old` -> `curr` via `CodeServer::rollback_to_old`, paired with a
      `DriveCodeChange(Down)`. Proven against a REAL `CodeServer`
      (`full_rollback_re_promotes_the_prior_generation`).
- [x] **Reverse-migration enforcement (fail loud):** a rollback with no prior
      generation emits `ReverseMigrationFailed` + votes error
      (`rollback_with_no_prior_generation_fails_loud`).
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Live driver wiring + the 3-node rolling-reload-no-dropped-session
      assertion (the LiveView-sessions-survive bar with an ACTIVE session across a
      real rolling reload), deferred to the cluster-server driver (the
      acceptance harness). Engineering reason: requires 3 real DREAM OS processes
      + EPMD + a LiveView WebSocket, which is the cluster-server driver's
      deliverable. This crate proves the forward protocol and the canary work
      proves the canary/rollback/reverse-migration mechanics against a constructed
      participant + a real registry; the cluster-server driver wires the loop
      (computing `SlotStatus` from its `CodeServer`, setting/clearing
      `pinned_code_gen` on affected processes, and driving the `code_change(Down)`
      callbacks) onto the live cluster.

## Test strategy

- **Constructed second participant (the protocol proof).** `tests/two_pc.rs`
  drives the coordinator and a constructed second participant through prepare ->
  commit, asserting the commit installs the new module version into a REAL
  `CodeServer` (not a mock), using the REAL `code_change/3` `.beam` fixture as
  the candidate bytecode. The message hops are the term-encoded 2PC control
  messages the broadcast / `send_reg` path would carry, each round-tripped
  through the codec (`encode_message` -> `decode_message`) so the proof covers
  protocol + serialisation. It does NOT exercise the live `DreamNode` send/route
  path: this crate has no `dreamvm-node` dependency, so the messages are handed
  directly between state machines. The live `DreamNode` send/route +
  inbound-routing assertion is left to the cluster-server driver (see the
  `#[ignore]`d `rolling_upgrade_live_cluster`, which documents the four missing
  driver-wiring pieces).
- **Abort + self-abort.** The prepare-error abort path and the bounded-prepare
  self-abort are exercised end to end (a prepared participant with no commit/abort
  rolls back on `tick` past its deadline; a late commit after self-abort is a
  no-op).
- **Coordinator state machine units.** Submit, all-prepared->commit, duplicate
  prepared, stale-update replies, symmetric rejection of successful and error
  votes from unexpected nodes, rejection of a claimed participant name that
  disagrees with the transport sender, coordinator-only participant decisions,
  exact replay authentication, nodedown-of-expected-node abort, and
  nodedown-of-unrelated-node ignore.
- **Canary / pin (the registry mechanic).**
  `in_flight_process_stays_on_old_generation_across_a_reload` drives a forward
  commit and asserts the prior generation is STILL present (`old`) afterward, so
  a process pinned to it is not purged out from under, the per-node half of the
  LiveView-sessions-survive bar. The live active-session assertion is the
  cluster-server driver's.
- **Rollback (reverse 2PC).** `full_rollback_re_promotes_the_prior_generation`
  drives forward commit then a rollback through the codec + a real `CodeServer`,
  asserting `RollbackCommit` + `DriveCodeChange(Down)` and that
  `rollback_to_old` restores v1 as `curr`.
- **Reverse-migration enforcement.**
  `rollback_with_no_prior_generation_fails_loud` proves a rollback with no `old`
  generation emits `ReverseMigrationFailed`, votes error, and leaves the registry
  untouched (no silent corruption).
- **Purge-state gate.** `prepare_on_blocked_slot_votes_not_purged_without_staging`
  proves a `Blocked` slot is rejected before staging.
- **Real fixtures, not mocks.** The candidate bytecode is the committed
  `code_change/3` fixture (`g3_code_change_test.beam`); the registry is a real
  `CodeServer`.

## Runtime stance

Pure sans-io state machine: no async, no I/O, no sockets. The driver (which owns
`DreamNode` + `CodeServer`) is the async/I/O boundary. Layer-9 crate.

## Dependencies (v0.5)

- `dreamvm-term` (path dep): `Term` / `Repr` for the 2PC message codec.
- `dreamvm-atom-table` (path dep): intern the tag + name atoms.
- `dreamvm-loader` (path dep): `parse_beam` for prepare-side validation.
- `dreamvm-code-server` (path dep): the two-version `CodeServer` the driver
  commits into (the action type carries `ModuleRepr`; the driver calls
  `load_module`).
- `erly-symbols` (workspace dep): atom identity.
- `thiserror` (workspace dep): `ClusterReloadError`.
- dev: `dreamvm-test-fixtures` (the candidate), `dreamvm-ir` +
  `dreamvm-bif-erlang` (the commit-leg IR lowerer in the integration test).

## Open questions

- **Inbound remote code-server gen_calls (`erly-node-tokio` `MailboxEvent::GenCall`,
  ERLY-3), NOT needed for the initial protocol.** The 2PC control messages
  travel as plain REG_SEND casts (`DreamNode::broadcast` / `send_reg` ->
  `DistMessage::RegSend`), delivered to the cluster-server's mailbox and decoded
  by the driver. They are fire-and-forget gossip with explicit reply messages
  (`prepared`), not synchronous `gen_server:call`s. So the initial protocol does
  not require a `GenCall` mailbox event; the existing REG_SEND inbound path
  (the retained distribution collect/apply path) suffices. If a future chunk wants the cluster-server
  reachable by synchronous `gen_server:call` from BEAM code (e.g. a
  `code:load_file_cluster/1` BIF that blocks for the cluster result), THAT would
  motivate ERLY-3, but the protocol and the cluster-server driver's acceptance
  path use the async gossip shape.
- **Presumed-abort on nodedown of an already-prepared node.** A coordinator aborts
  the whole update if ANY expected node goes down, even one that already prepared
  (presumed abort, the safe default). The canary work deliberately KEEPS
  presumed-abort: its
  canary work is the per-process pin onto the old generation (a process is not
  force-migrated), not partial-cluster commit. "Commit the survivors" (letting a
  subset of nodes run the new version while a partitioned node stays behind) is a
  distinct partition-tolerance feature with its own divergence hazards; it remains
  deferred (no forcing consumer on the v0.5 acceptance path, which reloads a fully
  connected 3-node cluster).

## Core-code re-hosted surface (`core_cluster_reload`)

`dreamvm_code_server_cluster::core_cluster_reload` provides the zero-legacy-spine
2PC hot-code-reload state machine, zero-AST `etf_wire` codec, canary/epoch
tracker, and `dreamvm_core_code::CodeServer` driver without depending on
`dreamvm-loader` or `dreamvm-code-server`:

- `CoreClusterReload` implements `Prepare` -> `VoteYes`/`VoteNo` ->
  `Commit`/`Abort`, reverse-2PC `RollbackPrepare`/`RollbackCommit`,
  `on_nodedown` coordinator and participant rollback, and bounded-prepare
  timeout self-abort (`tick`), validating candidate `.beam` payloads with
  `dreamvm_core_code::beam_loader::load_beam_module`.
- `encode_core_reload_msg`, `decode_core_reload_msg`, and
  `decode_core_reload_msg_safe` (`intern_core_reload_protocol_atoms`) serialize
  and validate control messages directly through `dreamvm_core_heap::etf_wire`
  (`DetachedEtfSlab`, `encode_etf_v131`, and `decode_etf_v131_to_detached`) with
  zero `erly_etf::Term` AST allocations, OTP `[safe]` atom-table protection, and
  bounded `MAX_CORE_RELOAD_WIRE_BYTES` caps.
- `load_beam_bytes`, `load_beam_bytes_with_on_load`, `probe_core_slot_status`,
  and `CoreClusterNode` drive `dreamvm_core_code::CodeServer` (`stage_on_load`,
  `commit_on_load`, `abort_on_load` via `DropGuard`, `soft_purge`, and
  2-generation `curr`/`old` rollback discarding the retired candidate) with
  canary epoch pinning.
- `core_cluster_reload_wire_probe` exports a register-returned ETF v131 tuple
  header probe with zero `sret` spills and zero bounds panics.
