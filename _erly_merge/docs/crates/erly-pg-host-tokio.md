# erly-pg-host-tokio

**Status:** in progress -- local membership + cross-node peer-broadcast
landed (Wave 8; first consumer: DREAM v0.5 pg host). The ADR-0005
release-readiness walk is pending the OTP-29 validation pass.

**Layer:** 8 (depends on `erly-node-tokio` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-tokio` `Node`. The same host logic then serves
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

**Purpose:** pg scope participant hosted by `erly-node-tokio`. Async sibling
of `erly-pg-host-blocking`. A `PgHost` tracks process-group memberships on the
local node, monitors member pids via `Node::monitor`, automatically removes a
pid from all its groups when the pid exits, and -- after
`enable_peer_broadcast` -- participates in the cross-node pg overlay: it
discovers peer scopes, exchanges full snapshots, broadcasts join/leave deltas,
maintains a per-node remote membership view, and removes a departed peer's
members on disconnect.

**Cross-node peer broadcast (landed):** `PgHost` implements the full OTP `pg`
scope peer-broadcast protocol -- the discover / local_data / update exchange
between scope processes on different nodes. Both the OTP-29 `data_publisher`
wire form (version 1) and the OTP 23-28 legacy `sync` / `join` / `leave` form
(version 0) are supported, negotiated per peer. A host stays single-node
(`get_members` == `get_local_members`) until `enable_peer_broadcast` is
called.

**Peer-OTP range:** OTP 23+. The wire protocol is version-negotiated: a v1
host (our version, matching OTP 29's `pg:version/0`) speaks the
`data_publisher` form to v1 peers and the legacy `sync`/`join`/`leave` form to
v0 (OTP 23-28) peers. The protocol state machine mirrors OTP's
`data_publisher.erl` + `pg.erl` callbacks; see the Protocol section below.

---

## Scope

### In scope

- `PgHost::with_node(&Node, scope_name: Atom) -> Self` (async)
  -- allocates a local pid and subscribes an `AsyncMailbox` for `MonitorDown`
  delivery.
- `PgHost::scope() -> &Atom` -- scope name accessor.
- `PgHost::self_pid() -> &Pid` -- the host's own local pid (the `Peer`
  embedded in outbound `discover` / `local_data` / `update` terms). A
  consumer re-emitting captured outbound sends over its own transport uses
  it as the `DOP_REG_SEND` sender.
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
- `get_members(group: &Term) -> Vec<Pid>` -- the overlay view: local members
  plus every connected peer's contribution (`pg.erl::get_members/2` lines
  357-375). Equals `get_local_members` until `enable_peer_broadcast` is called
  and a peer has synced.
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
- `enable_peer_broadcast(node) -> Result<(), PgHostError>` (async) -- register
  this scope under the scope atom (so peers' `{Scope, Node}` sends reach it)
  and broadcast `discover` to every currently-connected peer. OTP
  `data_publisher:start_link` registration + `init/1` broadcast
  (`data_publisher.erl` lines 145, 173).
- `handle_peer_connected(node, peer_node: &NodeName) -> Result<(), PgHostError>`
  (async) -- send a `discover` probe to a peer that connected after startup.
  OTP `{nodeup, Node}` handler (`data_publisher.erl` line 257). Drive from
  `NodeEvent::PeerConnected`.
- `handle_peer_disconnected(node, peer_node: &NodeName)` (async) -- drop a
  departed peer and remove its whole contribution from the remote view. OTP
  `{'DOWN', peer}` handler (`data_publisher.erl` lines 263-274). Also driven
  implicitly by the peer-node `MonitorDown` routed through
  `handle_mailbox_event`.
- `handle_peer_message(term: &Term, node) -> Result<bool, PgHostError>` (async)
  -- feed an inbound protocol term (`discover` / `local_data` / `update` and
  their v0 legacy forms) through the state machine; returns `true` if it was a
  recognised protocol message. `handle_mailbox_event` routes
  `MailboxEvent::Message` here automatically.
- `peers() -> Vec<Pid>` -- the connected peer scope pids in the overlay.
- `PgHostError`: `Node`, `PidNotLocal`, `NotJoined { group: Term }`,
  `PeerPidNotRemote { pid: Pid }` (a peer scope pid whose node component is
  not a valid node name -- a typed error on malformed peer input, never a
  coerced value).

### Out of scope

- **`which_local_groups`** (out-of-domain; marked `-doc false` / `@private`
  in `pg.erl` lines 416-426 -- OTP treats it as an internal API. `which_groups`
  covers the public surface.)
- **pg2 (legacy) protocol** (out-of-domain; removed in OTP 24).
- **Task ownership** (out-of-domain; consumers drive from their task).
- **Outbound remote `MonitorP` / `DemonitorP` wire-send** (deferred at the
  node tier, not this crate): `erly-node-tokio` Mode A records remote monitors
  locally and fires `DOWN` on nodedown rather than sending `MonitorP` to the
  peer (per `Node::monitor_named`). Peer removal is therefore driven by
  nodedown, which is when the peer scope process dies -- the same trigger OTP
  uses via its peer-pid monitor. When the node tier wires outbound `MonitorP`,
  peer-scope-process exit *without* nodedown would also remove the peer; the
  host already routes the resulting `MonitorDown` through
  `handle_peer_disconnected`, so no host change is needed.
- **Live DREAM<->OTP pg integration test** (deferred; needs an OTP-interop
  harness that does not exist yet): the protocol wire form is pinned against
  OTP *source* via the differential oracle (`tests/oracle.rs`, captured from a
  real two-node OTP run by `xtask/oracles/pg-host/probe.erl`) plus the
  `protocol` module's encode/decode round-trip unit tests. What is *not* yet
  covered is a live end-to-end test where a real C-BEAM node connects to a
  `PgHost`-driven node and exercises pg membership over the wire (the path that
  would catch the `$gen_cast` discover-reply wrap regression at the transport
  level). That requires a running-OTP-node interop harness; the oracle probe
  spins up OTP nodes for *capture* but the test asserts against committed
  bytes, not a live peer. Deferred to a future interop-harness milestone. The
  encode round-trip + the OTP-source-derived oracle are sufficient to pin the
  wire shape in the meantime.

---

## Design notes

Same monitor strategy and local-pid enforcement as the blocking sibling. See
`docs/crates/erly-pg-host-blocking.md` Design notes.

### Peer-broadcast protocol state machine

OTP 29 refactored `pg` into a `data_publisher` callback module: the generic
eventually-consistent broadcast gen_server lives in `data_publisher.erl`, and
`pg.erl` supplies the concrete callbacks (`version/0` = 1, `data_diff/2`,
`update_local_data/2`, the `translate_*` legacy bridges). `PgHost` folds both
into a single state machine. The transitions (all citing
`~/github/erlang/otp/lib/kernel/src/data_publisher.erl` unless noted):

- **Start / `enable_peer_broadcast`.** Register under the scope atom and
  broadcast `{discover, self(), 1}` to `{Scope, Node}` for every connected
  peer (`init/1` line 173; `start_link/3` registration line 145).
- **Inbound `{discover, Peer, Version}`** (line 208). Reply with our local
  snapshot, version-negotiated: `{local_data, self(), Version, Map}` for a v1
  peer, `{sync, self(), Proplist}` for a v0 peer (`pg.erl::translate_local_data`
  lines 589-591). If the peer is new, monitor it and send our own `discover`
  back (mutual discovery, lines 214-216).
  **Wire detail (outbound):** OTP sends this reply via
  `gen_server:cast(Peer, ...)` (`data_publisher.erl` line 209), not the bare
  `erlang:send` it uses for `discover` and `update`. `encode_local_data`
  therefore wraps the reply in `{'$gen_cast', ...}` so a real OTP
  `data_publisher` peer sees it in `handle_cast/2` (line 193); a bare reply
  falls through the receiver's unrecognised-`handle_info` catch-all (line 275)
  and is silently dropped. This holds for the v0 `{sync, ...}` reply too: it is
  the `{'$plain_message', Message}` that `translate_local_data/3` (line 315)
  returns bare and `handle_info` then casts. The inbound decoder peels the same
  envelope (below), so the DREAM<->DREAM round-trip is symmetric -- wrap on
  encode, peel on decode.
- **Inbound `{local_data, Peer, Version, LocalData}`** (line 218; the v0
  `{sync, ...}` form is normalised to this by `pg.erl::translate_message`
  line 622). Diff the new snapshot against the peer's last-known one
  (`pg.erl::data_diff/2` lines 529-550), apply the delta to the remote view,
  notify subscribers. Unknown peer: monitor and diff against empty.
  **Wire detail:** OTP delivers `local_data` via `gen_server:cast` (line 209),
  so it arrives wrapped in `{'$gen_cast', ...}`; the decoder peels that
  envelope (a real `data_publisher` peer unwraps it in `handle_cast/2`,
  line 193).
- **Inbound `{update, Peer, [{Group, Add, Remove}]}`** (line 236; the v0
  `{join, ...}` / `{leave, ...}` forms normalise to this,
  `pg.erl::translate_message` lines 603-612). Apply to the remote view and to
  the peer's stored local data (`pg.erl::update_local_data/2` lines 454-468).
  An update from an *unknown* peer is dropped -- the disconnect race guard at
  lines 245-252.
- **Local join / leave / member exit.** Broadcast a version-translated
  `update` to every peer: `{update, self(), [{Group, Add, Remove}]}` for v1,
  or split `{leave, ...}` + `{join, ...}` plain messages for v0
  (`do_update` line 333; `pg.erl::translate_update/3` lines 563-583). A member
  exit detected via the local monitor broadcasts the resulting leave
  (`pg.erl` module-doc lines 55-57).
- **Peer disconnect.** Drop the peer and diff its last-known local data
  against empty, removing its whole contribution (`{{'DOWN', peer}, ...}`
  handler lines 263-274). Driven by a node-name monitor that fires on nodedown
  (see the Out-of-scope `MonitorP` note).

The `erly-etf::Term` wire codec lives in this crate's `protocol` module
(`PeerVersion`, `GroupDelta`, `PeerMessage`, `decode_peer_message`,
`encode_*`), re-exported from the crate root. It consumes `erly-etf` `Term`
directly; the upstream `erly-pg` codec is the *query*-only RPC surface
(`which_groups` / `get_members`) and does not cover the discover/sync wire,
so this protocol codec is local to the host crate. (Were a second consumer to
need the same discover/sync wire shapes sans-io, the obvious refactor is to
lift `protocol` into a layer-4 `erly-pg`-sibling codec; no such consumer
exists yet, so the single-user split stays in the host crate per the
simplicity discipline.)

The peer index is keyed by peer scope pid (matching OTP's
`peers :: #{pid() => ...}`), with a `NodeName -> Pid` reverse index used only
to resolve a nodedown `MonitorDown` (which carries the node, not the pid) back
to the departing peer. That reverse index assumes one scope pid per
`{scope, node}` -- which holds by construction: a scope is a registered name,
unique per node (`pg.erl` module-doc note on scope registration). Disconnect
removal therefore drops exactly the one peer on the downed node.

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
pg.enable_peer_broadcast(&node).await?; // join the cross-node overlay
loop {
    // Discover peers that connect after startup.
    for ev in node.take_pending_events().await {
        if let NodeEvent::PeerConnected { node: peer, .. } = ev {
            pg.handle_peer_connected(&node, &peer).await?;
        }
    }
    let event = pg.mailbox().recv().await.expect("mailbox alive");
    pg.handle_mailbox_event(event, &node).await?;
}
```

`handle_mailbox_event` routes inbound protocol messages
(`MailboxEvent::Message`) and peer-node disconnects
(`MailboxEvent::MonitorDown` on a peer-node monitor) into the state machine,
so a consumer that only drives the mailbox loop still gets peer-message
handling and nodedown-driven removal; the explicit `NodeEvent` pump above is
needed only to discover peers that connect *after* `enable_peer_broadcast`.

---

## Performance budget

Same as the blocking sibling: small scope tables, no benchmark required
pre-v0.1, all paths `O(n)` over group or member count.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-node-tokio` | 7 | Async node substrate: pid allocation, mailbox, monitor, named-monitor, register_name, peers, remote send, exit |
| `erly-symbols` | 1 | `Atom`, `Pid`, `Ref`, `NodeName`, `MonitorTarget` |
| `erly-etf` | 2 | `Term`: group key type (`group() :: term()`), mailbox event payloads, and the peer-broadcast wire codec |
| `thiserror` | -- | error derive |
| `tokio` | -- | `sync`, `rt`, `macros` features |

Test-only: `serde` + `toml` (oracle TOML parsing).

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

`get_members_matches_get_local_members` covers the single-node case (no peers
enabled), where the overlay view degenerates to the local view.

`tests/peer_broadcast.rs` -- peer-broadcast state-machine + codec unit tests:

- `discover_decodes_with_version` -- v1 and v0 discover decode
- `legacy_sync_decodes_as_v0_local_data` -- OTP 23-28 `{sync,...}` normalises
- `legacy_join_and_leave_decode_as_update` -- OTP 23-28 `{join,...}`/`{leave,...}`
- `non_protocol_term_decodes_to_none` -- unrecognised terms are ignored
- `local_data_populates_remote_view` -- discover + snapshot builds the remote view
- `update_applies_incremental_delta` -- join then leave delta math
- `update_from_unknown_peer_is_dropped` -- the disconnect-race guard
- `two_peers_merge_into_overlay_view` -- per-peer partition merges
- `peer_disconnect_removes_its_members_only` -- one peer's removal leaves others
- `mailbox_message_routes_through_state_machine` -- `MailboxEvent::Message` routing

`src/protocol.rs` `#[cfg(test)] mod tests` -- encode-side wire-form unit tests
(`encode_local_data` is crate-private; these exercise it in-module rather than
widen the public API for a test):

- `encode_local_data_v1_wraps_in_gen_cast` -- the v1 `local_data` reply is
  wrapped in `{'$gen_cast', ...}`, matching OTP's `gen_server:cast`
  (`data_publisher.erl` line 209). This is the bug guard.
- `encode_local_data_v0_sync_wraps_in_gen_cast` -- the v0 `{sync,...}` reply is
  also cast-wrapped.
- `discover_and_update_stay_bare` -- `discover` / `update` are NOT wrapped
  (OTP sends them bare via `erlang:send`); guards against over-eager wrapping.
- `local_data_round_trips_through_decode_v1` / `..._v0` -- DREAM<->DREAM
  convergence: encode wraps, `decode_peer_message` peels, the logical message
  is recovered identically.
- `bare_local_data_still_decodes` -- the decoder still accepts a bare
  `local_data` (the OTP recorder peels `$gen_cast` before capture, so the
  committed oracle fixture stores the post-peel bare form).

`tests/oracle.rs` -- differential oracle against real OTP 29 `pg`
(`tests/fixtures/pg_host_oracle.toml`, regenerated by
`cargo xtask gen-pg-host-oracle`):

- `pg_host_matches_otp_protocol` -- feeds the captured discover/local_data/
  update terms a real OTP A scope emitted through `PgHost` and asserts the
  overlay-membership cardinality matches a real OTP B scope's `get_members`
  (and `get_local_members` is empty for the remote pids).
- `pg_host_reproduces_captured_member_pids` -- asserts `PgHost`'s members are
  exactly the pid set carried in the captured wire bytes.
