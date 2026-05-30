# erly-pg-host-blocking

**Status:** ready candidate. Thin blocking-runtime bridge over
`erly-pg-host-core`. See `docs/crates/erly-pg-host-core.md` for the full
behaviour, scope, and design notes.

Note: the `ready` flip will be made coherently across the host fleet in the
release-readiness pass -- not here.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-pg-host-core` (8) and `erly-node-blocking` (7); also depends on
`erly-node-substrate` (6) for `SubstrateEvent`.

**Dependencies:** `erly-pg-host-core` (the host machinery), `erly-node-blocking`
(concrete `Node`, `Mailbox`, `MailboxEvent`, `NodeError`), `erly-node-substrate`
(`SubstrateEvent`).

## What this crate is

`erly-pg-host-blocking` is a thin convenience layer. It provides:

- A concrete **`PgHost` type alias** over
  `erly_pg_host_core::PgHost<erly_node_blocking::Mailbox>`, hiding the mailbox
  type parameter from consumers.
- A **`handle_mailbox_event`** free function that converts a blocking
  `MailboxEvent` into a `SubstrateEvent` (via the existing `From<MailboxEvent>`
  impl in `erly-node-blocking`) and dispatches to `PgHost::handle_event`.
- An **`enable_peer_broadcast`** free function that collects `node.peers()`
  (an immutable borrow) then calls `PgHost::enable_peer_broadcast` with `node`
  (a mutable borrow) and the collected peer list. The collection step is
  necessary to avoid holding the immutable borrow while passing a mutable
  reference to the same `Node`.
- Re-exports of `PgHostError`, `GroupDelta`, `PeerMessage`, `PeerVersion`, and
  `decode_peer_message` from `erly-pg-host-core`.

## Blocking-node delivery path

`erly-node-blocking` delivers **all** inbound events -- protocol messages,
monitor-down events, and peer lifecycle -- onto the host's mailbox as structured
`MailboxEvent` variants. The `From<MailboxEvent>` impl converts:

- `MailboxEvent::Message(t)` -> `SubstrateEvent::Message(t)`: inbound pg
  protocol terms (`discover`, `local_data`, `update` and legacy v0 forms).
- `MailboxEvent::MonitorDown { ref_, target, reason }` ->
  `SubstrateEvent::MonitorDown { .. }`: local member pids monitored by the host
  fire here on exit; the host auto-removes them from all groups.
- `MailboxEvent::NodeUp(node)` -> `SubstrateEvent::NodeUp(node)`: the host
  sends `discover` to the newly connected node (when peer broadcast is enabled).
- `MailboxEvent::NodeDown { node, reason }` ->
  `SubstrateEvent::NodeDown { node, reason }`: the host drops the departing
  peer and removes its contribution from the overlay.

A single `handle_mailbox_event` call therefore covers member-exit monitor-downs
AND peer discover/disconnect -- no separate node-event pump is required.

## Out of scope

Everything in `erly-pg-host-core`'s Out of scope section applies here.
Design, protocol, and group-membership logic all live in `-core`; this crate
contributes only the blocking-node type wiring.

## Test coverage

`tests/membership.rs` -- 2 integration tests against a real `erly-node-blocking`
node:

- `join_adds_pid_to_group` -- join a local pid, assert `get_local_members`.
- `monitor_down_auto_removes_member_from_all_groups` -- join to two groups;
  `node.exit` fires `MonitorDown`; assert removal from both groups via
  `handle_mailbox_event`.

Logic-level tests (node-agnostic, via `StubSubstrate`) live in
`erly-pg-host-core/tests/`.
