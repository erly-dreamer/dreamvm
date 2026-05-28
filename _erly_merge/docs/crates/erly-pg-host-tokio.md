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
  -- handles `MonitorDown` for automatic pid removal.
- `PgHostError`: `Node`, `PidNotLocal`, `NotJoined { group: Term }`.

### Out of scope

Same axes as `erly-pg-host-blocking`:

- **Peer-broadcast protocol** (deferred; same engineering-bounded reason as
  the blocking sibling): `join`/`leave`/`sync`/`discover` exchange with
  remote pg scope processes; `data_publisher` update envelopes (OTP 29+);
  per-node remote membership view; disconnect handling. Trigger: a consumer
  that needs cross-node pg membership from a Rust-side scope server.
- **`get_members` remote view** (deferred; follows from peer-broadcast).
- **`monitor_scope` / `monitor` / `demonitor` subscriber notifications**
  (deferred; OTP 25.1+; see Design notes below for the engineering
  assessment).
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

### monitor_scope / monitor / demonitor subscriber API (F-0003 assessment)

OTP 25.1+ adds a subscription API (`pg:monitor_scope/1`,
`pg:monitor/2`, `pg:demonitor/2`) that delivers
`{Ref, join|leave, Group, Pids}` messages to subscribers
(`pg.erl:272-352`, `notify/4` at lines 631-645). The deferral here
rests on a concrete engineering blocker:

The OTP implementation routes notifications through `data_publisher`
(an OTP 29-era gen_server process) or directly via `gen_server:cast` to
the scope server on OTP 25-28. Either way, the delivery vehicle is a
message-send to a subscriber pid. In our local-only `PgHost` there is no
subscriber table (no `data_publisher` equivalent, no `notify` call on
join/leave) and no message-delivery path to external pids. Building the
subscription API requires:

1. A subscriber table: `HashMap<Ref, (Term /* scope or group key */, Pid)>`
   keyed on a locally-allocated `Ref`.
2. `Ref` allocation for subscription handles -- requires a call into
   `node.local_ref()` (already available on `Node`).
3. A notify step wired into every `join`, `leave`, and the
   `on_monitor_down` cleanup path, sending
   `{Ref, join|leave, Group, Pids}` messages to each matching
   subscriber's pid mailbox.
4. A `flush` step on `demonitor` to drain in-flight messages, which
   requires access to the subscriber's mailbox from the host (or
   cooperative draining by the subscriber).

The subscriber table and Ref allocation are straightforward additions.
The notify step is also mechanical. The flush step for `demonitor` is
the non-trivial piece: OTP's `pg:demonitor/2` calls `flush(Ref)` which
drains the *calling process's* message queue, not the scope server's
state. In the Rust model, that means the subscriber owns the drain loop;
we can omit flush-on-demonitor from the host and document that the
caller must drain its own mailbox after demonitor (or we expose a
`flush` helper that takes the subscriber's mailbox).

Net: the blocker is "no notify call on join/leave and no subscriber
table" -- missing plumbing, not a fundamental obstacle. The work is
substantial (subscriber table, Ref allocation, notify on every mutation,
flush semantics) but well-defined. Deferred pending a decision from the
maintainer on whether to include it in this crate's v0.1 scope or track
it as a do-before-ready item.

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

`tests/membership.rs` -- 18 async unit tests:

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
