# erly-pg-host-tokio

Status: ready
Release: v0.1
Layer: 8

Thin tokio-runtime bridge over `erly-pg-host-core`. See
`docs/crates/erly-pg-host-core.md` for the full behaviour, scope, and design
notes.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-pg-host-core` (8), `erly-node-tokio` (7), and `erly-node-substrate` (6).

**Dependencies:** `erly-pg-host-core` (the host machinery), `erly-node-tokio`
(concrete `Node`, `AsyncMailbox`, `NodeSubstrateGuard`, `MailboxEvent`,
`NodeEvent`, `NodeError`, `NodeDownCause`), `erly-node-substrate`
(`SubstrateEvent`; also provides the `node_down_reason_term` lowering for
`NodeDownCause` per ADR 0026, re-exported through `erly-node-tokio`).
`Term` and `Atom` reach the crate transitively through `erly-node-tokio` and
`erly-node-substrate`; `erly-etf` and `erly-symbols` are test-only deps.

## What this crate is

`erly-pg-host-tokio` is a thin convenience layer. It provides:

- A concrete **`PgHost` type alias** over
  `erly_pg_host_core::PgHost<erly_node_tokio::AsyncMailbox>`, hiding the
  mailbox type parameter from callers.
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

`erly-node-tokio`'s `MailboxEvent` has **no** peer-lifecycle variants, so a
dedicated `handle_node_event` is required. It maps:

- `NodeEvent::PeerConnected { node: peer, .. }` ->
  `SubstrateEvent::NodeUp(peer)`: the core sends `discover` to the new peer
  (when peer broadcast is enabled).
- `NodeEvent::PeerDisconnected { node: peer, reason }` ->
  `SubstrateEvent::NodeDown { node: peer, reason: <otp_atom_term> }`: the core
  drops that peer and removes its contribution from the overlay. The
  `NodeDownCause` is lowered to its OTP `nodedown_reason` atom term via
  `node_down_reason_term` (ADR 0026: `Closed` -> `connection_closed`,
  `TickTimeout` / `PeerNotResponding` -> `net_tick_timeout`, `Error` ->
  `send_net_tick_failed`). The lowering lives in `erly-node-substrate`
  (`events.rs`) and is re-exported through `erly-node-tokio`. The pg core
  ignores the reason payload, but it is lowered faithfully so any caller
  forwarding the raw `SubstrateEvent` gets the OTP-correct atom.

`MailboxEvent::Exit`, `MailboxEvent::Killed`, `MailboxEvent::GenCall`, and
`MailboxEvent::SysCall` are silently ignored -- the pg host does not use exit
signals, gen_call, or the sys protocol.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `AsyncMailbox`, `MailboxEvent`, `Node`, `NodeEvent` (from
  `erly-node-tokio`) -- the node, mailbox and event types this bridge's
  public functions take and return.

## Out of scope

Everything in `erly-pg-host-core`'s Out of scope section applies here.
Design, protocol, and group-membership logic all live in `-core`; this crate
contributes only the tokio-node type wiring and the mailbox/node-event split.

### Out of domain

Inherits `erly-pg-host-core`'s out-of-domain entries: `which_local_groups`,
pg2, task ownership, and cross-node registered-name monitoring
(`monitor_named`).

### Deferred (with engineering reason)

Inherits `erly-pg-host-core`'s deferred entries: the live caller<->OTP
interop test and the v0 wire-form oracle differential.

## Runtime stance

Tokio-runtime bridge. Per-call `Node::substrate().await` acquires the substrate
guard for dispatch.

## Performance budget

Inherits `erly-pg-host-core`'s budget -- O(n) over the local membership;
cold-path workload; deferred benchmarks per ADR 0015.

## Definition of done

v0.1 ships:

- `PgHost` type alias over `erly_pg_host_core::PgHost<erly_node_tokio::AsyncMailbox>`.
- Async `handle_mailbox_event`, `handle_node_event`, `enable_peer_broadcast`.
- Re-exports of `PgHostError`, `GroupDelta`, `PeerMessage`, `PeerVersion`,
  `decode_peer_message`.
- Bridge integration tests in `tests/bridge.rs` against a real
  `erly-node-tokio` node.

## Open questions

None. The drive-loop tick workaround noted in earlier drafts of this doc --
bounding `mailbox().recv().await` with a tick to ensure `NodeEvent` draining
when the mailbox is quiet -- was resolved by the `pending_events_notified()`
work landed for the tokio node. The awaitable node-event signal is available;
callers select on `mailbox().recv()` and `node.pending_events_notified()`
without a polling tick.

## Test strategy

`tests/bridge.rs` -- 6 async integration tests (`#[tokio::test]`) against a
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
- `handle_node_event_peer_connected_is_robust_against_fabricated_peer` --
  `PeerConnected` with a fabricated peer does not panic; the bridge handles
  the best-effort discover-send gracefully (ok or `Substrate` error only).
- `handle_node_event_peer_connected_without_broadcast_is_noop` -- without
  `enable_peer_broadcast`, `NodeUp` is silently ignored; `host.peers()` is
  empty after the event, confirming the bridge reaches the host's state
  machine and that no phantom peer entry is fabricated.

Logic-level tests (node-agnostic, via `StubSubstrate`) live in
`erly-pg-host-core/tests/`.

The ADR-0008 differential oracle for the cross-node peer-broadcast
protocol lives in `erly-pg-host-core` (`tests/fixtures/pg_host_oracle.toml`
generated by `cargo xtask gen-pg-host-oracle` from a real two-node
OTP 29 run). Per ADR 0036, this bridge crate inherits oracle coverage
from the `-core` sibling.
