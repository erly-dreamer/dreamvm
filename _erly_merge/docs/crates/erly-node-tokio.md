# erly-node-tokio

**Status**: anticipated (Wave 6 of the concurrency buildout)

**Layer**: 7 (composes erly-symbols L1, erly-erldist L4,
erly-erldist-tokio L5)

**Tier**: node tier (async)

## Scope

Tokio async BEAM distribution node. The async counterpart to
`erly-node-blocking`, per ADR 0028. Ownership model:
`Arc<tokio::sync::Mutex<NodeCore>>` making `Node` `Send + Sync +
Clone`. Per-peer state machines run in dedicated tokio tasks;
the core mutex is held briefly for routing and registration, never
across `poll().await`.

### v0.1: Mode A/B/C connection substrate

v0.1 ships the async node connection substrate: Mode A outbound,
Mode B inbound without EPMD (test / externally-managed
registration), and Mode C EPMD registration with an inbound accept
loop.

**In scope for v0.1**:

- `Node::new(NodeConfig)` -- builds a Mode-A async node.
- `Node::start(NodeConfig)`: builds a Mode-C node, binds a
  listener, registers with EPMD, and accepts inbound peers in a
  background task.
- `Node::start_no_epmd(NodeConfig)`: hidden test helper for Mode B,
  binds a listener and accepts inbound peers without EPMD.
- `Node::connect_to(peer)` -- EPMD lookup + async dist handshake +
  spawned per-peer drive task. Returns a `NodePeerHandle`.
- `Node::connect_to_addr(peer, addr)` -- direct address variant
  (bypasses EPMD; used in tests).
- `Node::local_pid()` / `Node::local_ref()` -- identity allocation.
- `Node::is_local_pid(pid)` -- creation-aware locality check (node atom
  AND creation must match). `Node::is_process_alive(pid)` -- erly's
  analog of OTP `is_process_alive/1`: local pid alive iff it has a
  subscribed mailbox, remote pid alive by convention.
- `Node::register_name()` / `Node::unregister_name()` /
  `Node::whereis()` / `Node::registered_names()` -- name registry.
- `Node::subscribe(pid)` / `Node::subscribe_with_options(pid, opts)` --
  async mailbox subscribe. Returns `AsyncMailbox` with
  `recv().await` and `try_recv()`.
- `Node::spawn_local(opts)` -- allocate pid + subscribe mailbox
  atomically.
- `Node::spawn_local_named(name, opts)` -- allocate pid + subscribe +
  register name atomically.
- `Node::send(target, msg)` -- fire-and-forget send to local pid,
  local name, remote pid, or remote registered name.
- `Node::reply_gen_call(envelope, reply)` -- reply to a decoded
  `'$gen_call'` message.
- `Node::monitor(from, target)`: allocates ref; remote wire-send
  remains deferred to the monitor-registry work.
- `Node::take_pending_events()` -- drain consumer-facing lifecycle
  events (`PeerConnected`, `PeerDisconnected`,
  `InboundHandshakeFailed`).
- `Node::peers()` / `Node::peer_count()` -- connected peer info.
- `Node::enable_outbound_capture()` / `Node::drain_captured_outbound()`
  -- the Mode-A consumer-transport seam. With capture enabled, a remote
  `send` that finds no live peer sender is queued as a `CapturedSend`
  (`ToPid` / `ToName`) instead of dropped, so a consumer running its own
  distribution transport underneath a Mode-A node (e.g. DREAM hosting an
  `erly-pg-host-tokio` `PgHost`) can re-emit the host's self-initiated
  `discover` / `local_data` / `update` sends over that transport. Opt-in
  and inert on Mode B/C (it only intercepts the no-peer path). See
  `outbound_capture.rs`.
- `Node::listen_addr()`: bound listener address for Mode B/C
  nodes.
- `Node::reply_handle()`: cloneable side handle for deferred
  `SPAWN_REQUEST` replies.
- `NodePeerHandle` -- handle to a connected peer; `send_raw()`,
  `is_connected()`.
- `AsyncMailbox` -- per-pid async receive handle; `recv().await`,
  `try_recv()`.
- `NodeConfig`, `NodeMode`, `NodeError`, `NodeEvent`, `NodeDownReason`
  (planned rename to `NodeDownCause`; see plan.md NodeDownReason decision),
  `SendTarget`, `MailboxEvent`, `MailboxOptions`, `MailboxOverflowPolicy`,
  `GenCallEnvelope`, `GenCallTag`, `decode_gen_call`, `SpawnHandler`,
  `SpawnRequest`, `SpawnRequestHandle`, `NodeReplyHandle`,
  `SpawnDecision`, `SpawnResponse`, `CapturedSend`, `CapturedMessage`.

**Route from sans-io**: uses `erly_erldist_tokio::connect` /
`connect_at` for outbound handshakes and
`erly_erldist_tokio::bind` / `bind_without_epmd` for inbound
listeners. Every established connection is driven by the same
`tokio::select!` loop per peer that interleaves outbound MPSC
intake and `AsyncAdapter::poll().await`.

### Out of scope

**Out-of-domain**:

- TLS distribution (deferred until `erly-erldist-tls-tokio` adds
  a production-grade async acceptor path).
- Node-hosted capability clients (`Node::start_X`, ADR 0025) --
  these land in the genserver-tokio / supervisor-host-tokio
  buildout (Wave 7).

**Deferred**:

- **Link subsystem** (full OTP semantics): the async node has no
  `LinkRegistry`, no `link` / `unlink` API, no EXIT propagation to
  linked processes on a local exit, and no `{'EXIT', Pid, noconnection}`
  delivery to local pids linked to a dropped peer. `erly-node-blocking`
  has the complete subsystem (`links.rs` + `link` / `unlink` + EXIT
  propagation + nodedown EXIT); the tokio port should mirror it. This is
  the direct twin of the monitor nodedown work that is already wired.
- **Monitor / link wire-send (outbound)**: `Node::monitor` /
  `Node::monitor_named` record the monitor locally but do not emit
  `MonitorP` / `DemonitorP` to the peer (`erly-node-blocking` sends
  `MonitorP` to a connected peer); likewise `Link` / `UnlinkId` are not
  emitted. Monitor *disconnect cleanup* IS wired: `on_peer_disconnect`
  fires pid and `{Name, Node}` `DOWN`s with reason `noconnection`, and
  inbound / accepted-spawn monitors emit remote `DOWN` when a local pid
  exits. **Consequence**: until the outbound `MonitorP` wire-send lands,
  a remote monitor (`Node::monitor` of a remote pid, or
  `Node::monitor_named({Name, Node})`) fires its `DOWN` only when the
  *peer node disconnects* (the `on_peer_disconnect` path) -- never when
  the remote *process* exits while the node stays up. The peer is never
  told we are monitoring (no `MonitorP` sent means no `MONITOR_P_EXIT`
  received), so the only `DOWN` a remote monitor can produce today is the
  `noconnection` one on nodedown.
- **Local-name monitor DOWN on local exit**: `monitor(from, Name(n))`
  for a *locally* registered name does not fire a `DOWN` when that local
  process exits -- `fire_monitor_down_for_pid` only resolves pid targets
  (no name -> pid resolution at exit time). The nodedown path for
  remote-name monitors (`monitor_named`) is wired.
- **Backpressure-aware mailbox policy** (`MailboxOverflowPolicy::
  DropNewest` is present; TCP-level backpressure analogous to the
  blocking node's `Backpressure` variant requires a per-task
  flow-control signal back to the drive loop).
- **Alias-targeted signal delivery** (alias registry / RPC-reply
  correlation): routing an alias-targeted signal to the local pid
  that minted the alias. node-tokio has no alias-minting API and no
  alias registry, so an inbound signal whose target is an alias
  reference is dropped. This covers both wire shapes:
  - `AliasSend` (op 33), the OTP-24+ alias path.
  - `AltactSigSend` (op 37) with `AltactTarget::Alias`, the
    OTP-28+ path negotiated by default via `DFLAG_ALTACT_SIG`.

  Pid- and registered-name-targeted `AltactSigSend` (message and
  exit) **are** routed (mirroring `Send` / `RegSend` / `Exit2`);
  only the *alias* target is deferred. This deferral is what blocks
  OTP-28+ alias-targeted `rpc:call` / `gen_server:call` reply
  delivery **on the node-hosted mailbox path** -- a reply addressed
  to a local pid's alias arrives as `AltactSigSend(Alias, ..)` and
  is dropped, so a consumer awaiting it on a `Node` mailbox never
  sees it.

  This does **not** affect the `erly-rpc-tokio` client path: that
  client's sans-io driver (`erly_rpc::Rpc::on_event`) correlates
  alias replies for both op 33 and op 37 against its own pending
  table, independently of the node mailbox (see
  `erly-rpc/src/state.rs` `correlate_alias_reply` and the op-37
  arm of `on_event`). The hang applies only when a consumer hosts
  the reply target as a `Node` mailbox pid, not when it issues the
  call through `erly-rpc-tokio`.

  **Trigger**: build the alias registry (alias-minting API +
  alias -> pid index + RPC-reply correlation), mirroring
  `erly-node-blocking`'s alias-correlation (`is_rpc_reply` +
  `alias_outstanding`), then route `AliasSend` / `AltactSigSend`
  alias targets through it.
- **Mailbox-slot cleanup on peer/handle teardown**: `NodeCore::
  unsubscribe_pid` and `MailboxManager::unsubscribe` exist but are
  unwired (`#[allow(dead_code)]`). There is no automatic
  unsubscribe on peer churn today, and none is currently owed: local
  pids are minted through the *consumer-facing* surface (`Node::
  spawn_local`, `spawn_local_named`, `subscribe`) and owned by the
  consumer, not by a peer connection; a peer-driven `SpawnRequest` is
  answered with a pid the consumer's `SpawnHandler` supplies, so the
  node never subscribes a mailbox of its own to leak. `NodePeerHandle`
  holds only a peer name and an mpsc sender -- it does not track which
  pids (if any) a future Mode B/C hosted client would want torn down
  with the connection. Wiring `unsubscribe_pid` into handle `Drop` /
  `deregister_peer` is therefore blocked on that hosted-client design:
  the handle has to first track the pid set a teardown should reclaim.
  The unsubscribe primitives stay so the cleanup path is a wiring
  step, not a new method, once that design lands.

## Design notes

### Ownership model (ADR 0028)

`Arc<tokio::sync::Mutex<NodeCore>>` was chosen over the actor
pattern. Rationale: simpler to reason about, lock contention is
acceptable for the drive-loop pattern (the mutex is released before
every `adapter.poll().await`), and it can be swapped for a more
sophisticated shape later without changing the public API surface.

### Rewrite, not a port

`erly-node-blocking` holds state in `Rc<RefCell<NodeCore>>` making
it `!Send` by design. `erly-node-tokio` is a rewrite per ADR 0028
with `Arc<tokio::sync::Mutex<NodeCore>>`, making `Node` `Send +
Sync + Clone`. The public API mirrors `erly-node-blocking` where
feasible (same type names, same method names) but every method is
`async`.

### Drive loop

Each peer has a dedicated tokio task running `run_peer_task`. The
task owns the `DistConnection` (the live `AsyncAdapter` impl) and
`tokio::select!`s between:

1. The outbound MPSC channel (`cmd_rx`): messages enqueued by
   `NodeCore::send_to_peer_tx`.
2. `adapter.poll().await`: inbound events from the peer.

On `DistEvent::Closed` or adapter error, the task calls
`core.deregister_peer()` (under the mutex), emits a
`PeerDisconnected` event, and exits.

### Accept loop

Mode B/C nodes own a background accept task. The task holds the
`DistListener`, so the EPMD registration owned by
`erly-erldist-tokio::DistListener` stays alive for the node
lifetime. Each accepted TCP socket is split into an
`AcceptedDistHandshake` and completed in its own task; successful
handshakes register the peer as `PeerDirection::Inbound` and reuse
the same per-peer drive loop as outbound connections.

Dropping the last `Node` clone aborts the accept loop and drops the
core registry, which aborts established peer tasks. Replacing a peer
entry aborts the displaced task and stale tasks verify their
connection token before sending or routing messages.

### `SpawnHandler` at v0.1

The `SpawnHandler` trait is present for API symmetry with
`erly-node-blocking` so host-tier consumers can use the same shape.
Mode B/C nodes route inbound `SPAWN_REQUEST` messages to the
configured handler. `SpawnDecision::Reply` sends `SPAWN_REPLY`
immediately. `SpawnDecision::Defer` emits
`NodeEvent::SpawnRequestDeferred`; the consumer replies later with
`NodeReplyHandle::reply_spawn_request`.

Accepted spawn replies with the monitor flag set record the requesting
remote pid as a monitor of the accepted local pid. `Node::exit` on that pid
emits `MONITOR_P_EXIT` / `PAYLOAD_MONITOR_P_EXIT`, which is the result path
used by OTP `erpc:call/4`.

## Performance

**Workload**: long-running async node with N outbound and inbound
peers, continuous RPC traffic.

**Budget** (informal, not yet benchmarked):

- `Node::send` / `Node::local_pid`: sub-microsecond; one mutex
  acquire, one channel send.
- Per-peer drive task: idle CPU proportional to tick rate only
  (tokio's scheduler parks the task between ticks).
- Accept loop: idle CPU near zero; each accepted socket gets a
  handshake-completion task so slow handshakes do not block TCP
  accept.

Benchmarks deferred to v0.1 release prep per ADR 0015.

## References

- ADR 0028 (async runtime strategy + ownership model choice)
- ADR 0022 (standalone vs Node-bound constructors)
- ADR 0025 (Node-owned Node-bound constructors)
- `docs/crates/erly-node-blocking.md` -- blocking counterpart
- `docs/design/06-concurrency-direction.md`
