# rizer-pg-host-tokio

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `rizer-node-tokio` at layer 7; ADR 0031)

**Purpose:** Local pg scope participant hosted by `rizer-node-tokio`. Async
sibling of `rizer-pg-host-blocking`. A `PgHost` tracks process-group
memberships on the local node, monitors member pids via `Node::monitor`, and
automatically removes a pid from all its groups when the pid exits.

**Mode A only:** `rizer-node-tokio` at v0.1 ships Mode A (initiator-only
with local mailboxes). `PgHost` composes against the Mode A surface. Mode
B/C extensions (inbound peer connections) are deferred per ADR 0028; the
peer-broadcast path in this host crate is equally deferred.

**Peer-OTP range:** OTP 23+. See `docs/crates/rizer-pg-host-blocking.md` for
the protocol history. This crate implements local-node semantics only.

---

## Scope

### In scope

- `PgHost::with_node(&Node, scope_name: Atom) -> Self` (async)
  -- allocates a local pid and subscribes an `AsyncMailbox` for `MonitorDown`
  delivery.
- `PgHost::scope() -> &Atom` -- scope name accessor.
- `join(node, group: Atom, pid: Pid) -> Result<(), PgHostError>` (async)
  -- add one local pid. Enforces local-pid invariant. Establishes monitor
  on first join.
- `join_many(node, group: Atom, pids: Vec<Pid>) -> Result<(), PgHostError>` (async)
  -- add multiple local pids.
- `leave(node, group: &Atom, pid: &Pid) -> Result<(), PgHostError>` (async)
  -- remove one occurrence. Returns `NotJoined` if absent. Removes monitor
  when pid has no remaining memberships.
- `leave_many(node, group: &Atom, pids: &[Pid]) -> Result<(), PgHostError>` (async)
  -- remove multiple pids; `NotJoined` only when none removed.
- `get_local_members(group: &Atom) -> Vec<Pid>` -- local members; empty for
  unknown group.
- `get_members(group: &Atom) -> Vec<Pid>` -- local view only (peer-broadcast
  deferred; same as `get_local_members`).
- `which_groups() -> Vec<Atom>` -- non-empty groups.
- Multi-join: same pid may join same group multiple times.
- `handle_mailbox_event(MailboxEvent, &Node) -> Result<(), PgHostError>` (async)
  -- handles `MonitorDown` for automatic pid removal.
- `PgHostError`: `Node`, `PidNotLocal`, `NotJoined`.

### Out of scope

Same axes as `rizer-pg-host-blocking`:

- **Peer-broadcast protocol** (deferred; same engineering-bounded reason as
  the blocking sibling): `join`/`leave`/`sync`/`discover` exchange with
  remote pg scope processes; `data_publisher` update envelopes (OTP 29+);
  per-node remote membership view; disconnect handling. Trigger: a consumer
  that needs cross-node pg membership from a Rust-side scope server.
- **`get_members` remote view** (deferred; follows from peer-broadcast).
- **Arbitrary-term group keys** (deferred; `Term: Eq + Hash` not yet stable
  in rizer-etf).
- **`monitor_scope` / `monitor` / `demonitor` subscriber notifications**
  (deferred; OTP 25.1+ feature).
- **`which_local_groups`** (deferred; equivalent to `which_groups` in
  local-only mode).
- **Scope process registration under the scope atom** (deferred; depends on
  peer-broadcast).
- **Mode B/C extensions** (deferred per ADR 0028).
- **pg2 (legacy) protocol** (out-of-domain; removed in OTP 24).
- **Task ownership** (out-of-domain; consumers drive from their task).

---

## Design notes

Same monitor strategy and local-pid enforcement as the blocking sibling. See
`docs/crates/rizer-pg-host-blocking.md` Design notes.

### Drive loop integration

`PgHost` does not own a task. The consumer drives it from their async loop:

```rust
loop {
    let event = pg.mailbox().recv().await.expect("mailbox alive");
    pg.handle_mailbox_event(event, &node).await?;
}
```

---

## Performance budget

Same as the blocking sibling: small scope tables, no benchmark required
pre-v0.1, all paths `O(n)` over group or member count.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `rizer-node-tokio` | 7 | Async node substrate: pid allocation, mailbox, monitor, exit |
| `rizer-symbols` | 1 | `Atom`, `Pid`, `Ref`, `MonitorTarget` |
| `rizer-etf` | 2 | `Term` (exit reasons, future message terms) |
| `thiserror` | -- | error derive |
| `tokio` | -- | `sync`, `rt`, `macros` features |

---

## Test coverage

`tests/membership.rs` -- 15 async unit tests (same coverage as the blocking
sibling, adapted for the `async fn` API):

- `join_adds_pid_to_group`
- `which_groups_lists_non_empty_groups`
- `get_local_members_returns_empty_for_unknown_group`
- `get_members_matches_get_local_members`
- `multi_join_increments_membership`
- `leave_removes_one_occurrence`
- `leave_final_occurrence_removes_group`
- `leave_not_joined_error`
- `join_many_adds_all_pids`
- `leave_many_returns_not_joined_when_all_absent`
- `leave_many_returns_ok_when_at_least_one_removed`
- `monitor_down_removes_pid_from_all_groups`
- `stale_monitor_down_ref_is_silently_ignored`
- `join_rejects_non_local_pid`
- `scope_name_accessor`
