# rizer-node-tokio

**Status**: anticipated (Wave 6 of the concurrency buildout)

**Layer**: 7 (composes rizer-symbols L1, rizer-erldist L4,
rizer-erldist-tokio L5)

**Tier**: node tier (async)

## Scope

Tokio async BEAM distribution node. The async counterpart to
`rizer-node-blocking`, per ADR 0028. Ownership model:
`Arc<tokio::sync::Mutex<NodeCore>>` making `Node` `Send + Sync +
Clone`. Per-peer state machines run in dedicated tokio tasks;
the core mutex is held briefly for routing and registration, never
across `poll().await`.

### v0.1: Mode A (initiator-only)

v0.1 ships Mode A only: no TCP listener, no EPMD registration.

**In scope for v0.1**:

- `Node::new(NodeConfig)` -- builds a Mode-A async node.
- `Node::connect_to(peer)` -- EPMD lookup + async dist handshake +
  spawned per-peer drive task. Returns a `NodePeerHandle`.
- `Node::connect_to_addr(peer, addr)` -- direct address variant
  (bypasses EPMD; used in tests).
- `Node::local_pid()` / `Node::local_ref()` -- identity allocation.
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
- `Node::monitor(from, target)` -- allocates ref; wire-send deferred
  to Mode B/C.
- `Node::take_pending_events()` -- drain consumer-facing lifecycle
  events (`PeerConnected`, `PeerDisconnected`).
- `Node::peers()` / `Node::peer_count()` -- connected peer info.
- `NodePeerHandle` -- handle to a connected peer; `send_raw()`,
  `is_connected()`.
- `AsyncMailbox` -- per-pid async receive handle; `recv().await`,
  `try_recv()`.
- `NodeConfig`, `NodeMode`, `NodeError`, `NodeEvent`, `NodeDownReason`,
  `SendTarget`, `MailboxEvent`, `MailboxOptions`, `MailboxOverflowPolicy`,
  `GenCallEnvelope`, `GenCallTag`, `decode_gen_call`, `SpawnHandler`,
  `SpawnRequest`, `SpawnDecision`, `SpawnResponse`.

**Route from sans-io**: uses `rizer_erldist_tokio::connect` /
`connect_at` for handshakes; drives connections with a
`tokio::select!` loop per peer that interleaves outbound MPSC
intake and `AsyncAdapter::poll().await`.

### Out of scope

**Out-of-domain**:

- TLS distribution (deferred until Mode B/C acceptor is unblocked
  and `rizer-erldist-tls-tokio` adds a production-grade async
  acceptor path).
- Node-hosted capability clients (`Node::start_X`, ADR 0025) --
  these land in the genserver-tokio / supervisor-host-tokio
  buildout (Wave 7).

**Deferred**:

- **Mode B (inbound acceptor)**: blocked on the async acceptor-path
  handshake bug in `rizer-erldist-tokio` (tracked under
  `#[ignore]`'d test `listener_accept_no_epmd` in that crate). Once
  fixed: bind a `tokio::net::TcpListener`, run an accept loop, spawn
  a drive task per accepted connection exactly as the outbound path
  does.
- **Mode C (EPMD registration + visible cluster member)**: requires
  Mode B plus `rizer_epmd_tokio::register()` after the listener
  binds. Unblocked at the same time as Mode B.
- **Link / monitor registries** (full OTP semantics): wire-level
  `MonitorP`, `DemonitorP`, `Link`, `UnlinkId` handling. The
  `Node::monitor` stub allocates a ref; the registry and `DOWN`
  delivery land with Mode B/C.
- **Backpressure-aware mailbox policy** (`MailboxOverflowPolicy::
  DropNewest` is present; TCP-level backpressure analogous to the
  blocking node's `Backpressure` variant requires a per-task
  flow-control signal back to the drive loop).
- **Alias registry**: `AliasSend` routing to local pids when the
  alias was minted by this node. At v0.1 (no alias-minting API),
  inbound `AliasSend` is silently dropped.

## Design notes

### Ownership model (ADR 0028)

`Arc<tokio::sync::Mutex<NodeCore>>` was chosen over the actor
pattern. Rationale: simpler to reason about, lock contention is
acceptable for the drive-loop pattern (the mutex is released before
every `adapter.poll().await`), and it can be swapped for a more
sophisticated shape later without changing the public API surface.

### Rewrite, not a port

`rizer-node-blocking` holds state in `Rc<RefCell<NodeCore>>` making
it `!Send` by design. `rizer-node-tokio` is a rewrite per ADR 0028
with `Arc<tokio::sync::Mutex<NodeCore>>`, making `Node` `Send +
Sync + Clone`. The public API mirrors `rizer-node-blocking` where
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

### `SpawnHandler` at v0.1

The `SpawnHandler` trait is present for API symmetry with
`rizer-node-blocking` so future host-tier consumers can use the
same shape. At v0.1 (Mode A, no inbound connections) spawn requests
never arrive; the handler is never called.

## Performance

**Workload**: long-running initiator-only node with N outbound peers,
continuous RPC traffic.

**Budget** (informal, not yet benchmarked):

- `Node::send` / `Node::local_pid`: sub-microsecond; one mutex
  acquire, one channel send.
- Per-peer drive task: idle CPU proportional to tick rate only
  (tokio's scheduler parks the task between ticks).

Benchmarks deferred to v0.1 release prep per ADR 0015.

## References

- ADR 0028 (async runtime strategy + ownership model choice)
- ADR 0022 (standalone vs Node-bound constructors)
- ADR 0025 (Node-owned Node-bound constructors)
- `docs/crates/rizer-node-blocking.md` -- blocking counterpart
- `docs/design/06-concurrency-direction.md`
