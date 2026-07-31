# erly-pg-host-blocking

Status: ready
Release: v0.1
Layer: 8

Thin blocking-runtime bridge over `erly-pg-host-core`. See
`docs/crates/erly-pg-host-core.md` for the full behaviour, scope, and design
notes.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-pg-host-core` (8) and `erly-node-blocking` (7); also depends on
`erly-node-substrate` (6) for `SubstrateEvent`.

**Dependencies:** `erly-pg-host-core` (the host machinery), `erly-node-blocking`
(concrete `Node`, `Mailbox`, `MailboxEvent`, `NodeEvent`, `NodeDownCause`,
`NodeError`, `node_down_reason_term` for the `nodedown_reason` term lowering
in `handle_node_event`), `erly-node-substrate` (`SubstrateEvent`).

## What this crate is

`erly-pg-host-blocking` is a thin convenience layer. It provides:

- A concrete **`PgHost` type alias** over
  `erly_pg_host_core::PgHost<erly_node_blocking::Mailbox>`, hiding the mailbox
  type parameter from callers.
- A **`handle_mailbox_event`** free function that converts a blocking
  `MailboxEvent` into a `SubstrateEvent` (via the existing `From<MailboxEvent>`
  impl in `erly-node-blocking`) and dispatches to `PgHost::handle_event`. This
  carries the host's per-process inbound: protocol terms (`Message`) and
  member-departure monitor-downs (`MonitorDown`).
- A **`handle_node_event`** free function that maps a `NodeEvent` from
  `Node::poll` -- `PeerConnected`/`PeerDisconnected` -> `SubstrateEvent::NodeUp`/
  `NodeDown` -- into the host, with the typed `NodeDownCause` lowered to its OTP
  `nodedown_reason` atom term. This carries peer lifecycle (see below).
- An **`enable_peer_broadcast`** free function that collects `node.peers()`
  (an immutable borrow) then calls `PgHost::enable_peer_broadcast` with `node`
  (a mutable borrow) and the collected peer list. The collection step is
  necessary to avoid holding the immutable borrow while passing a mutable
  reference to the same `Node`.
- Re-exports of `PgHostError`, `GroupDelta`, `PeerMessage`, `PeerVersion`, and
  `decode_peer_message` from `erly-pg-host-core`.

## Blocking-node delivery path: two channels

Inbound arrives on **two** channels, so the bridge has two driver helpers.
This is NOT a per-runtime quirk: both the blocking and tokio nodes deliver
peer lifecycle on a node-level event stream, distinct from the per-process
mailbox.

1. **The host's mailbox** (`handle_mailbox_event`, via `From<MailboxEvent>`):
   - `MailboxEvent::Message(t)` -> `SubstrateEvent::Message(t)`: inbound pg
     protocol terms (`discover`, `local_data`, `update` and legacy v0 forms,
     delivered as `REG_SEND` to the registered scope name).
   - `MailboxEvent::MonitorDown { .. }` -> `SubstrateEvent::MonitorDown { .. }`:
     local member pids monitored by the host fire here on exit; the host
     auto-removes them from all groups.

2. **The node's `poll()` `NodeEvent` stream** (`handle_node_event`):
   - `NodeEvent::PeerConnected { node, .. }` -> `SubstrateEvent::NodeUp(node)`:
     the host sends `discover` to the newly connected node (when peer broadcast
     is enabled).
   - `NodeEvent::PeerDisconnected { node, reason }` ->
     `SubstrateEvent::NodeDown { node, reason }`: the host drops the departing
     peer and removes its contribution from the overlay.

Peer lifecycle does **not** ride the mailbox: `erly-node-blocking` surfaces
peer connect/disconnect in the `Vec<NodeEvent>` returned by `Node::poll`
(the same node-level stream the tokio node exposes via
`take_pending_events`). The caller must drive both helpers in its loop --
`for ev in node.poll(..)` -> `handle_node_event`, then drain
`host.mailbox()` -> `handle_mailbox_event`.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Mailbox`, `MailboxEvent`, `Node`, `NodeError`, `NodeEvent` (from
  `erly-node-blocking`) -- the node, mailbox and event types this bridge's
  public functions take and return.

## Out of scope

Everything in `erly-pg-host-core`'s Out of scope section applies here.
Design, protocol, and group-membership logic all live in `-core`; this crate
contributes only the blocking-node type wiring.

### Out of domain

Inherits `erly-pg-host-core`'s out-of-domain entries: `which_local_groups`,
pg2, task ownership, and cross-node registered-name monitoring
(`monitor_named`).

### Deferred (with engineering reason)

Inherits `erly-pg-host-core`'s deferred entries: the live caller<->OTP
interop test and the v0 wire-form oracle differential.

## Runtime stance

Blocking bridge. Pairs with `erly-node-blocking` (and any other `NodeSubstrate`
impl). No async.

## Performance budget

Inherits `erly-pg-host-core`'s budget -- O(n) over the local membership;
cold-path workload; deferred benchmarks per ADR 0015.

## Definition of done

v0.1 ships:

- `PgHost` type alias over `erly_pg_host_core::PgHost<erly_node_blocking::Mailbox>`.
- `handle_mailbox_event`, `handle_node_event`, `enable_peer_broadcast` free
  functions.
- Re-exports of `PgHostError`, `GroupDelta`, `PeerMessage`, `PeerVersion`,
  `decode_peer_message`.
- Bridge integration tests in `tests/membership.rs` against a real
  `erly-node-blocking` node.

## Open questions

None.

## Test strategy

`tests/membership.rs` -- 3 integration tests against a real `erly-node-blocking`
node:

- `join_adds_pid_to_group` -- join a local pid, assert `get_local_members`.
- `monitor_down_auto_removes_member_from_all_groups` -- join to two groups;
  `node.exit` fires `MonitorDown`; assert removal from both groups via
  `handle_mailbox_event`.
- `peer_disconnect_via_node_event_removes_its_members` -- seed a peer's members
  via an inbound `local_data`, then a `NodeEvent::PeerDisconnected` through
  `handle_node_event` removes the peer's contribution (pins the `poll()`
  `NodeEvent` peer-lifecycle channel, not the mailbox).

Logic-level tests (node-agnostic, via `StubSubstrate`) live in
`erly-pg-host-core/tests/`.

The ADR-0008 differential oracle for the cross-node peer-broadcast
protocol lives in `erly-pg-host-core` (`tests/fixtures/pg_host_oracle.toml`
generated by `cargo xtask gen-pg-host-oracle` from a real two-node
OTP 29 run). Per ADR 0036, this bridge crate inherits oracle coverage
from the `-core` sibling.
