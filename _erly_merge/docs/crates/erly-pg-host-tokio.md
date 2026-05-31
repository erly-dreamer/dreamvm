# erly-pg-host-tokio

**Status:** ready candidate. Thin tokio-runtime bridge over `erly-pg-host-core`.
See `docs/crates/erly-pg-host-core.md` for the full behaviour, scope, and
design notes.

Note: the `ready` flip will be made coherently across the host fleet in the
release-readiness pass -- not here.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-pg-host-core` (8), `erly-node-tokio` (7), and `erly-node-substrate` (6).

**Dependencies:** `erly-pg-host-core` (the host machinery), `erly-node-tokio`
(concrete `Node`, `AsyncMailbox`, `NodeSubstrateGuard`, `MailboxEvent`,
`NodeEvent`, `NodeError`, `NodeDownReason`), `erly-node-substrate`
(`SubstrateEvent`), `erly-etf` (`Term` for the `NodeDownReason` lowering),
`erly-symbols` (`Atom`).

## What this crate is

`erly-pg-host-tokio` is a thin convenience layer. It provides:

- A concrete **`PgHost` type alias** over
  `erly_pg_host_core::PgHost<erly_node_tokio::AsyncMailbox>`, hiding the
  mailbox type parameter from consumers.
- An async **`handle_mailbox_event`** function that maps a tokio `MailboxEvent`
  to the corresponding `SubstrateEvent`, acquires the `NodeSubstrateGuard`, and
  dispatches to `PgHost::handle_event`.
- An async **`handle_node_event`** function that maps tokio `NodeEvent`
  peer-lifecycle variants to `SubstrateEvent::NodeUp` / `NodeDown` and
  dispatches. See the delivery asymmetry below.
- An async **`enable_peer_broadcast`** function that collects `node.peers()`
  then calls `PgHost::enable_peer_broadcast` with the acquired substrate guard
  and the collected peer list.
- Re-exports of `PgHostError`, `GroupDelta`, `PeerMessage`, `PeerVersion`, and
  `decode_peer_message` from `erly-pg-host-core`.

## Two delivery channels (mailbox + NodeEvent)

Inbound arrives on two independent streams, so the bridge has two helpers.
This is NOT a per-runtime quirk: both nodes deliver peer lifecycle on a
node-level event stream, not the per-process mailbox. Peer connect/disconnect
is not addressed to any specific host pid and has no `From<{Node,Pid,Ref}>`
shape, so neither `MailboxEvent` carries it.

- **Mailbox** (`host.mailbox().recv().await`) -- delivers `MailboxEvent::Message`
  (inbound protocol terms) and `MailboxEvent::MonitorDown` (local member
  exits). Feed into `handle_mailbox_event`.
- **NodeEvent stream** (`node.take_pending_events().await`) -- delivers
  `NodeEvent::PeerConnected` and `NodeEvent::PeerDisconnected`. Feed into
  `handle_node_event`.

**Drive-loop hazard.** `take_pending_events` is a non-blocking drain and the
node exposes no awaitable "node event ready" signal, so a loop that `await`s
`host.mailbox().recv()` between drains starves `NodeEvent` processing whenever
the mailbox is quiet -- a stable-membership scope exchanges no protocol
traffic, so a `PeerDisconnected` then goes unprocessed indefinitely (stale
overlay members). Bound the mailbox wait with a tick
(`tokio::time::timeout(tick, host.mailbox().recv())`) so the `NodeEvent` drain
runs on every iteration; see the crate-doc drive-loop sketch. The `tick`
workaround disappears once the node grows an awaitable node-event primitive
(backlog).

`erly-node-tokio`'s `MailboxEvent` has **no** peer-lifecycle variants, so a
dedicated `handle_node_event` is required. It maps:

- `NodeEvent::PeerConnected { node: peer, .. }` ->
  `SubstrateEvent::NodeUp(peer)`: the core sends `discover` to the new peer
  (when peer broadcast is enabled).
- `NodeEvent::PeerDisconnected { node: peer, reason }` ->
  `SubstrateEvent::NodeDown { node: peer, reason: <otp_atom_term> }`: the core
  drops that peer and removes its contribution from the overlay. The
  `NodeDownReason` is lowered to its OTP `nodedown_reason` atom term (ADR 0026:
  `ConnectionClosed` -> `connection_closed`, `NetTickTimeout` /
  `PeerNotResponding` -> `net_tick_timeout`, `Error` ->
  `send_net_tick_failed`). The pg core ignores the reason payload, but it is
  lowered faithfully so any consumer forwarding the raw `SubstrateEvent` gets
  the OTP-correct atom.

`MailboxEvent::Exit` / `MailboxEvent::Killed` are silently ignored -- the pg
host does not use exit signals.

## Out of scope

Everything in `erly-pg-host-core`'s Out of scope section applies here.
Design, protocol, and group-membership logic all live in `-core`; this crate
contributes only the tokio-node type wiring and the mailbox/node-event split.

## Test coverage

`tests/bridge.rs` -- 5 async integration tests (`#[tokio::test]`) against a
real `erly-node-tokio` node:

- `handle_mailbox_event_routes_protocol_message_into_host` -- a `discover`
  term delivered as `MailboxEvent::Message` routes through the state machine
  and populates the remote view.
- `handle_mailbox_event_monitor_down_removes_local_member` -- join a local pid,
  send an exit signal, drain mailbox until `MonitorDown` fires; assert
  `get_local_members` is empty.
- `handle_node_event_peer_disconnected_drops_members` -- seed remote members
  via a `local_data` message, fire `PeerDisconnected` via `handle_node_event`;
  assert the overlay contribution is removed.
- `enable_peer_broadcast_registers_and_returns_ok` -- sanity: `enable_peer_broadcast`
  completes without error on a live node.
- `handle_node_event_peer_connected_forwards_to_host` -- `PeerConnected`
  triggers a `NodeUp` path through the host (no error; the discover send is
  a best-effort no-op when no real peer is listening).

Logic-level tests (node-agnostic, via `StubSubstrate`) live in
`erly-pg-host-core/tests/`.
