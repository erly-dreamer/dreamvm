# erly-pg-host-tokio

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-tokio` at layer 7; ADR 0031)

**Purpose:** Local pg scope participant hosted by `erly-node-tokio`. Async
sibling of `erly-pg-host-blocking`. A `PgHost` tracks process-group
memberships on the local node, monitors member pids via `Node::monitor`, and
automatically removes a pid from all its groups when the pid exits.

**Local-node surface only:** `erly-node-tokio` now has Mode B/C peer
connections, but `PgHost` still implements local-node membership semantics
only. The peer-broadcast path in this host crate remains deferred.

**Peer-OTP range:** OTP 23+. See `docs/crates/erly-pg-host-blocking.md` for
the protocol history. This crate implements local-node semantics only.

---

## Scope

### In scope

- `PgHost::with_node(&Node, scope_name: Atom) -> Self` (async)
  -- allocates a local pid and subscribes an `AsyncMailbox` for `MonitorDown`
  delivery.
- `PgHost::scope() -> &Atom` -- scope name accessor.
- `join(node, group: Term, pid: Pid) -> Result<(), PgHostError>` (async)
  -- add one local pid. Enforces local-pid invariant. Establishes monitor
  on first join. Group key is `erly_etf::Term` per OTP `group() :: term()`
  (`pg.erl:168`).
- `join_many(node, group: Term, pids: Vec<Pid>) -> Result<(), PgHostError>` (async)
  -- add multiple local pids. Validates ALL pids before any mutation (OTP
  atomicity: `pg.erl::join/3` lines 236-241, `ensure_local/1` lines 660-672).
- `leave(node, group: &Term, pid: &Pid) -> Result<(), PgHostError>` (async)
  -- remove one occurrence. Returns `NotJoined` if absent. Removes monitor
  when pid has no remaining memberships.
- `leave_many(node, group: &Term, pids: &[Pid]) -> Result<(), PgHostError>` (async)
  -- remove multiple pids. Validates ALL pids before any mutation (OTP
  atomicity: `pg.erl::leave/3` lines 259-268, `ensure_local/1` lines 660-672).
  `NotJoined` only when none removed.
- `get_local_members(group: &Term) -> Vec<Pid>` -- local members; empty for
  unknown group.
- `get_members(group: &Term) -> Vec<Pid>` -- local view only (peer-broadcast
  deferred; same as `get_local_members`).
- `which_groups() -> Vec<Term>` -- non-empty groups.
- Multi-join: same pid may join same group multiple times.
- `handle_mailbox_event(MailboxEvent, &Node) -> Result<(), PgHostError>` (async)
  -- handles `MonitorDown` for automatic pid removal. The removal path also
  notifies matching subscribers with a `leave`.
- `monitor_scope(node, subscriber: Pid) -> (Ref, Vec<(Term, Vec<Pid>)>)` (async)
  -- subscribe `subscriber` to membership changes across all groups in the
  scope; returns a fresh `Ref` and the current per-group membership snapshot,
  taken atomically with the subscription. OTP `pg:monitor_scope/1`
  (OTP 25.1+; `pg.erl:298`).
- `monitor(node, group: Term, subscriber: Pid) -> (Ref, Vec<Pid>)` (async)
  -- subscribe to one group; returns a fresh `Ref` and that group's current
  members (empty for an unknown group). OTP `pg:monitor/2` (`pg.erl:347`).
- `demonitor(node, ref_: Ref) -> bool` (async) -- unsubscribe; returns
  `true` if a subscription was removed, `false` for an unknown `Ref`
  (mirrors OTP `pg:demonitor/2` returning `ok | false`). See the flush
  contract below.
- `PgHostError`: `Node`, `PidNotLocal`, `NotJoined { group: Term }`.

### Out of scope

Same axes as `erly-pg-host-blocking`:

- **Peer-broadcast protocol** (deferred; same engineering-bounded reason as
  the blocking sibling): `join`/`leave`/`sync`/`discover` exchange with
  remote pg scope processes; `data_publisher` update envelopes (OTP 29+);
  per-node remote membership view; disconnect handling. Trigger: a consumer
  that needs cross-node pg membership from a Rust-side scope server.
- **`get_members` remote view** (deferred; follows from peer-broadcast).
- **`which_local_groups`** (deferred; equivalent to `which_groups` in
  local-only mode).
- **Scope process registration under the scope atom** (deferred; depends on
  peer-broadcast).
- **Tokio peer-broadcast integration** (deferred): the node substrate can
  accept peers, but this host has not implemented the remote pg exchange
  loop.
- **pg2 (legacy) protocol** (out-of-domain; removed in OTP 24).
- **Task ownership** (out-of-domain; consumers drive from their task).

---

## Design notes

Same monitor strategy and local-pid enforcement as the blocking sibling. See
`docs/crates/erly-pg-host-blocking.md` Design notes.

### Group key type

OTP defines `group() :: term()` (`pg.erl:168`). Any ETF term is a valid
group key: atoms (the common case), tuples (`{node, Role}` is idiomatic),
integers, pids, etc. The internal `HashMap<Term, GroupEntry>` uses
`erly_etf::Term` directly; `Term` derives `Hash + Eq` in `erly-etf`.

The earlier deferral in this scope doc ("Term: Eq + Hash not yet stable
in erly-etf") was stale; `Term` has carried `#[derive(Hash, Eq)]` since
the initial `erly-etf` buildout. Implemented.

### join_many / leave_many atomicity

OTP's `pg:join/3` and `pg:leave/3` both call `ensure_local(PidOrPids)`
over the full list before any state mutation, then perform a single
`data_publisher:update` (`pg.erl::join/3` lines 236-241,
`pg.erl::leave/3` lines 259-268, `ensure_local/1` lines 660-672).
The Rust implementation mirrors this: locality is validated for all pids
before the monitor/membership mutation loop, so a non-local pid anywhere
in the list leaves no partial state.

### monitor_scope / monitor / demonitor subscriber API

OTP 25.1+ adds a subscription API (`pg:monitor_scope/1`,
`pg:monitor/2`, `pg:demonitor/2`) that delivers
`{Ref, join|leave, Group, Pids}` messages to subscribers
(`pg.erl:298-355`, `notify/4`/`notify/5` at lines 631-645).
Implemented here against the local-node membership state:

- **Subscriber table.** `HashMap<Ref, Subscription>` where `Subscription`
  carries `{ kind: Scope | Group(Term), subscriber: Pid }`. Scope
  subscriptions match every group; group subscriptions match only their
  own key. This mirrors OTP `data_publisher`'s `scope` and
  `{group, Group}` subscription kinds (`pg.erl::notify/4`).
- **Ref allocation.** `monitor_scope` / `monitor` mint the subscription
  handle via the public `Node::local_ref()` -- the same node ref counter
  used for monitors, so handles never collide with monitor refs.
- **Snapshot atomicity.** `&mut self` on `monitor_scope` / `monitor`
  serialises the snapshot and the subscription insertion against any
  concurrent membership mutation (all mutators also take `&mut self`).
  No join/leave can slip between the returned snapshot and the first
  notification.
- **Notify.** A private `notify(node, group, add, remove)` is wired into
  every membership mutation: `join`, `join_many` (single notification
  carrying the full add set, matching OTP's single `data_publisher:update`
  for a list join), `leave` (`leave_many` delegates to it per-pid), and
  the `on_monitor_down` cleanup path (one `leave` per affected group with
  the removed occurrences). It sends `{Ref, join, Group, Add}` and/or
  `{Ref, leave, Group, Remove}` to each matching subscriber's mailbox via
  `Node::send(SendTarget::LocalPid(..), msg)`, firing only for non-empty
  add/remove sets -- exactly OTP `pg.erl::notify/5` lines 644-645.

#### demonitor / flush contract

OTP's `pg:demonitor/2` does two things: it unsubscribes, and it flushes
any already-queued `{Ref, join|leave, Group, Pids}` messages from the
*calling process's* mailbox (`pg.erl::demonitor/2`, `flush/1`).

`PgHost::demonitor(node, ref_)` removes the subscription (returning
`true` / `false` like OTP's `ok | false`) and stops all future
notifications. It does **not** flush the subscriber's mailbox: in this
crate the subscriber owns its own `AsyncMailbox`, which is an MPSC
channel the host neither holds nor can selectively rewrite. The faithful
split given that ownership model is: `demonitor` stops future
notifications; the subscriber drains any in-flight `{Ref, ...}` messages
from its own mailbox (it already drives a `recv`/`handle` loop, so the
drain is a `try_recv`-and-discard for the demonitored `Ref`). This keeps
the host free of the subscriber's mailbox rather than fabricating a
peek-and-requeue mechanism the channel does not support.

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
| `erly-node-tokio` | 7 | Async node substrate: pid allocation, mailbox, monitor, exit |
| `erly-symbols` | 1 | `Atom`, `Pid`, `Ref`, `MonitorTarget` |
| `erly-etf` | 2 | `Term`: group key type (`group() :: term()`) and mailbox event payloads |
| `thiserror` | -- | error derive |
| `tokio` | -- | `sync`, `rt`, `macros` features |

---

## Test coverage

`tests/membership.rs` -- async unit tests:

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
- `join_many_is_atomic_on_non_local_pid` -- non-local pid in list leaves no pids added
- `leave_many_is_atomic_on_non_local_pid` -- non-local pid in list leaves no pids removed
- `tuple_term_as_group_key` -- `{tag, role}` tuple term as group key
- `monitor_down_removes_pid_from_all_groups`
- `stale_monitor_down_ref_is_silently_ignored`
- `join_rejects_non_local_pid`
- `scope_name_accessor`
- `monitor_scope_returns_current_snapshot` -- snapshot reflects current membership
- `monitor_scope_notifies_on_join_and_leave` -- scope sub sees join then leave
- `monitor_group_only_notifies_for_its_group` -- group sub ignores other groups
- `join_many_notifies_with_full_add_set` -- single notification for a batch join
- `monitor_down_notifies_subscribers` -- exit fires a `leave` to subscribers
- `demonitor_stops_notifications` -- unsubscribe halts notifications; `true`/`false` return
