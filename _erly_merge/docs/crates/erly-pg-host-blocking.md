# erly-pg-host-blocking

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.
>
> **Retrofit (already-built crate).** This host already landed bound to a
> concrete Node (first consumer: DREAM v0.5). It is one of the
> already-built hosts ADR 0034 names for re-targeting onto
> `NodeSubstrate` as part of the Wave-5-prerequisite seam work; the
> re-target is mechanical (lift the `&Node` calls onto
> `&mut impl NodeSubstrate`) and must land before the `ready` flip.

**Purpose:** Local pg scope participant hosted by `erly-node-blocking`. A
`PgHost` tracks process-group memberships on the local node, monitors member
pids via `Node::monitor`, and automatically removes a pid from all its groups
when the pid exits without an explicit `leave` call.

**Peer-OTP range:** OTP 23+. The `pg` module shipped in OTP 23 as the
replacement for `pg2`. The multi-node peer-broadcast protocol changed in
OTP 23 (gen_server-backed CRDT-style sync) and again in OTP 29
(`data_publisher`-backed). This crate implements local-node semantics only;
the peer-broadcast path is deferred (see Out of scope below).

---

## Scope

### In scope

- `PgHost::with_node(&mut Node, scope_name: Atom) -> Self`
  -- constructs the host, allocating a local pid and a trap-exit-false
  mailbox for `MonitorDown` delivery.
- `PgHost::scope() -> &Atom` -- returns the scope name.
- `PgHost::mailbox(&mut self) -> &mut Mailbox` -- returns the host's
  mailbox so the consumer can drain pending events manually.
- `join(node, group: Atom, pid: Pid) -> Result<(), PgHostError>`
  -- add one local pid to a group. Enforces `node(Pid) == node()` per
  `pg.erl::ensure_local/1`. Establishes a monitor on first join of a pid.
- `join_many(node, group: Atom, pids: Vec<Pid>) -> Result<(), PgHostError>`
  -- add multiple local pids to a group in one call.
- `leave(node, group: &Atom, pid: &Pid) -> Result<(), PgHostError>`
  -- remove one occurrence of `pid` from `group`. Returns
  `Err(PgHostError::NotJoined)` if the pid is not a member. Removes the
  monitor when the pid has no remaining group memberships.
- `leave_many(node, group: &Atom, pids: &[Pid]) -> Result<(), PgHostError>`
  -- remove multiple pids; returns `NotJoined` only when none were removed
  (mirrors OTP's `leave/3` list-path semantics in `pg.erl` lines 258-267).
  Two-pass: all pids are validated via `ensure_local` before any state
  mutation. OTP's `ensure_local/1` (`pg.erl:657-669`) iterates the whole
  list and throws at the first non-local pid before any ETS write.
- `get_local_members(group: &Atom) -> Vec<Pid>` -- local members of
  `group`; empty list for unknown group (mirrors OTP `get_local_members/2`
  catching ETS `badarg`).
- `get_members(group: &Atom) -> Vec<Pid>` -- all members (local view
  only because peer-broadcast is deferred; returns same as
  `get_local_members`).
- `which_groups() -> Vec<Atom>` -- non-empty groups in this scope.
  Empty groups are pruned (mirrors OTP's ETS row deletion when member
  list drops to zero).
- Multi-join: a pid may join the same group multiple times; `leave` removes
  one occurrence per call. This matches both OTP 23-28 (`lists:delete`
  removes the first occurrence) and OTP 29 (`Pids -- [Pid]` via Erlang's
  `--` operator, which removes one occurrence per element in the right
  operand, so `[p,p,p] -- [p] = [p,p]`). OTP `pg.erl` multi-join
  semantics are consistent across the supported range.
- `handle_mailbox_event(MailboxEvent, &mut Node) -> Result<(), PgHostError>`
  -- consumer drives the host from their poll loop; handles `MonitorDown`
  events (automatic pid removal on exit).
- `handle_node_events(&[NodeEvent], &mut Node) -> Result<(), PgHostError>`
  -- no-op convenience wrapper; pg signals flow through the mailbox.
- `PgHostError`: `Node`, `PidNotLocal`, `NotJoined`.

### Out of scope

- **Peer-broadcast protocol** (deferred; engineering-bounded): the full OTP
  pg protocol exchanges `join`, `leave`, `sync`, `discover` messages
  (OTP 23-28) or `data_publisher` update envelopes (OTP 29+) between
  scope server processes on each node. Implementing this requires: (a) a
  registered pid under the scope atom that peers can send to, (b) `nodeup`
  handling to initiate discovery, (c) version negotiation (OTP 23-28 gen_server
  vs OTP 29+ `data_publisher`), (d) per-node remote membership view, and
  (e) correct disconnect handling. The engineering cost is non-trivial.
  Trigger: a consumer that needs cross-node pg membership from a Rust-side
  scope server. Until then, `get_members` and `get_local_members` return
  the same list (local view only).
- **`get_members` remote view** (deferred; follows from peer-broadcast
  deferral): once peer-broadcast lands, `get_members` will include remote
  node memberships; `get_local_members` will remain local-only. Until then,
  both return the local list.
- **Arbitrary-term group keys** (deferred): OTP `group() :: term()` allows
  any Erlang term as a group key. This crate uses `Atom` keys at the API
  level. Supporting arbitrary `Term` keys requires `Term` to be `Eq + Hash`,
  which is deferred until a consumer needs it.
- **`monitor_scope` / `monitor` / `demonitor`** (deferred): OTP 25.1 added
  subscriber notifications (`pg:monitor_scope/1`, `pg:monitor/2`) that send
  `{Ref, join, Group, Pids}` and `{Ref, leave, Group, Pids}` messages to
  subscribers. Deferred; the local-only surface does not need notification
  subscribers yet.
- **`which_local_groups`** (deferred): OTP's private `which_local_groups/1`
  returns only groups with at least one local pid. For this local-only host,
  it is equivalent to `which_groups` and is not separately exposed; a future
  peer-broadcast implementation would add it.
- **Scope process registration under the scope atom** (deferred; depends on
  peer-broadcast): a real OTP pg scope process registers its pid under the
  scope atom so peer scope servers can send to it. This registration step is
  part of the peer-broadcast path.
- **pg2 (legacy) protocol** (out-of-domain): `pg2` was removed in OTP 24.
  This crate targets OTP 23+ `pg` only.
- **Thread ownership** (out-of-domain): the host does not own or spawn
  threads; consumers drive it from their poll loop.

---

## Design notes

### Monitor strategy

One monitor per unique member pid, reused across multiple joins of the same
pid (whether to one group multiple times, or to multiple groups). When a
`MonitorDown` fires, the pid is removed from all groups it belongs to.
Groups that become empty are pruned from the group map.

OTP's pg does the same: `pg.erl::update_global_view_and_notify/4` uses a
`Monitors` map (`pid -> {ref, [group]}`) to avoid duplicate monitors across
groups.

### Local-pid enforcement

`join` and `join_many` reject pids whose node atom does not match this
node's name (compare `.as_str()` of each). This mirrors OTP
`pg.erl::ensure_local/1` which checks `node(Pid) =:= node()`.

### Drive loop integration

`PgHost` is `!Send` (it holds a `Node`-issued `Mailbox`). The consumer
drives the host in the same thread as the `Node`:

```rust
loop {
    let _events = node.poll(timeout);
    while let Ok(Some(event)) = pg.mailbox().try_recv() {
        pg.handle_mailbox_event(event, &mut node)?;
    }
}
```

---

## Performance budget

**Workload:** small scope tables (tens of groups, tens of members per group).
No benchmark required pre-v0.1; all hot paths are `O(n)` over group or
member count, which is acceptable at this scale.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-node-blocking` | 7 | Node substrate: pid allocation, mailbox, monitor, exit |
| `erly-symbols` | 1 | `Atom`, `Pid`, `Ref`, `MonitorTarget` |
| `erly-etf` | 2 | `Term` (exit reasons, future message terms) |
| `thiserror` | -- | error derive |

Dev: `erly-epmd-blocking` (test `NodeConfig` construction),
`erly-otp-harness` (available for future live tests).

---

## Test coverage

`tests/membership.rs` -- 16 unit tests:

- `join_adds_pid_to_group` -- basic join, get_local_members.
- `which_groups_lists_non_empty_groups` -- two groups, sorted assertion.
- `get_local_members_returns_empty_for_unknown_group` -- unknown group.
- `get_members_matches_get_local_members` -- local-only equivalence.
- `multi_join_increments_membership` -- same pid joined twice, two occurrences.
- `leave_removes_one_occurrence` -- multi-join, leave removes one (OTP 23-29
  consistent: one occurrence per call regardless of `data_publisher` backend).
- `leave_final_occurrence_removes_group` -- group pruned on empty.
- `leave_not_joined_error` -- `NotJoined` for non-member.
- `join_many_adds_all_pids` -- three pids in one join_many.
- `leave_many_returns_not_joined_when_all_absent` -- all absent.
- `leave_many_returns_ok_when_at_least_one_removed` -- partial success.
- `leave_many_mixed_local_remote_is_atomic` -- mixed local/remote list:
  `PidNotLocal` returned, state unchanged (two-pass validation).
- `monitor_down_removes_pid_from_all_groups` -- real `node.exit()` fires
  `MonitorDown`; pid removed from two groups.
- `stale_monitor_down_ref_is_silently_ignored` -- unknown ref ignored.
- `join_rejects_non_local_pid` -- remote pid rejected with `PidNotLocal`.
- `scope_name_accessor` -- `scope()` returns the configured atom.
