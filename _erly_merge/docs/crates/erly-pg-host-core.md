# erly-pg-host-core

Status: ready
Release: v0.1
Layer: 8

The runtime-neutral, substrate-generic core of the `erly-pg-host`
family: a `pg` scope host that tracks local process-group
memberships, monitors member pids, and runs the full OTP
`data_publisher` peer-broadcast protocol over any `NodeSubstrate`.

**Dependencies:** `erly-node-substrate` (the `NodeSubstrate` seam -- this host
is generic over the substrate, never bound to a concrete `erly-node`; ADR
0034), `erly-symbols` (`Atom`, `Pid`, `Ref`, `NodeName`, `MonitorTarget`),
`erly-etf` (`Term`: group key type, mailbox event payloads, peer-broadcast
wire codec). `thiserror` for the error derive.

**Peer-OTP range:** OTP 23+. The wire protocol is version-negotiated: a v1
host (our version, matching OTP 29's `pg:version/0 = 1`) speaks the
`data_publisher` form to v1 peers and the legacy `sync`/`join`/`leave` form to
v0 (OTP 23-28) peers. See the Protocol section for the full state machine.

## What this crate is

`PgHost<M>` registers a local pid, tracks process-group memberships, monitors
member pids for automatic departure detection, and -- after
`enable_peer_broadcast` -- participates in the cross-node pg overlay. It
implements the full OTP `data_publisher` peer-broadcast protocol: discover /
`local_data` / `update` exchange, version negotiation (v0/v1), per-node remote
membership view, and peer-disconnect-driven removal.

A host stays single-node (`get_members == get_local_members`) until
`enable_peer_broadcast` is called. After that, `SubstrateEvent::NodeUp` drives
auto-discovery of newly connected peers; `SubstrateEvent::NodeDown` drives
removal of a departing peer's entire contribution.

## Why a `-core` crate (the family split)

The `erly-pg-host` family ships as **three** crates, not the usual two:

- **`erly-pg-host-core`** (this crate) -- the substrate-generic `PgHost<M>`,
  the full `data_publisher` peer-broadcast state machine, group membership
  tables, monitor strategy, subscriber API, `PgHostError<E>`, and the pure
  peer-broadcast protocol codec (`GroupDelta`, `PeerMessage`, `PeerVersion`,
  `decode_peer_message`). No concrete-Node dependency.
- **`erly-pg-host-blocking`** -- a thin bridge for `erly-node-blocking`'s drive
  loop: `handle_mailbox_event` (protocol terms + member monitor-downs),
  `handle_node_event` (peer lifecycle), and `enable_peer_broadcast`, plus
  blocking-runtime integration tests.
- **`erly-pg-host-tokio`** -- the same bridge for `erly-node-tokio`'s async
  `NodeSubstrateGuard` drive loop, with the same three helpers (async).

Both bridges carry **peer lifecycle on a node-level event stream**, not the
mailbox: each maps `NodeEvent::PeerConnected`/`PeerDisconnected`
(`Node::poll` for blocking, `take_pending_events` for tokio) to
`SubstrateEvent::NodeUp`/`NodeDown` in a `handle_node_event` helper. Neither
node enqueues peer lifecycle on a mailbox -- it has no `From<{Node,Pid,Ref}>`
shape and is not addressed to any specific host pid. The remaining per-runtime
bridge difference is gen_call delivery, which pg does not use.

The split mirrors `erly-file-host-core` and `erly-code-host-core`. ADR 0031
provides for `erly-<capability>-host-core` "if the seam is load-bearing"; for
pg-host it is, for the same two reasons as the earlier `-core` crates:

1. **No runtime-divergent dispatch.** The host logic -- membership tables,
   peer-broadcast state machine, monitor strategy, subscriber notifications --
   is identical across runtimes. Duplicating it in two concrete-node crates is
   copy-paste against the simplicity discipline. The only per-runtime
   differences are how peer lifecycle events arrive and how the substrate is
   acquired transiently (see the tokio bridge doc for details); those are
   handled in the thin bridges, not here.
2. **a BYO-substrate runtime consumes `-core` directly.** The named near-term caller is a BYO
   cooperative scheduler that implements `NodeSubstrate` on its own VM process
   table (ADR 0034). It must consume the host machinery *without* pulling in
   `erly-node-blocking` or `erly-node-tokio`. Only a node-agnostic crate
   satisfies that.

## What the substrate must be authoritative for

`PgHost` requires a substrate that is **authoritative for member liveness**.
`join` monitors each member pid through `NodeSubstrate::monitor` and treats the
resulting `MonitorDown` as proof the member is gone, removing it from every
group it had joined. A substrate that does not own the process table those pids
live in cannot answer that question, and the failure is silent in the worst
way: for a node that owns its table an unknown local pid *is* dead, so the
substrate answers `noproc` immediately, correctly by its own lights, and the
member is reaped the instant it joins.

This is a real requirement rather than a theoretical one. DREAM drove `PgHost`
from a substrate whose process table did not contain the members -- they were
scheduler pids belonging to a different table -- and the mismatch stayed
invisible only while that substrate recorded monitors for unknown local pids
without ever firing them. When it began answering promptly, every DREAM pg join
undid itself.

So the obligation on a BYO-substrate caller (point 2 above) is not merely to
implement the trait: the substrate it implements must own, or authoritatively
observe, the process table the member pids come from. The trait cannot express
that, which is exactly why it is written here. Splitting the parameter into
separate protocol and liveness substrates was considered and rejected -- for a
converged caller one substrate is authoritative for both, so the split would
mean passing the same value twice at every call site.

## Scope

### In scope

- `ScopeSnapshot = Vec<(Term, Vec<Pid>)>` -- global membership snapshot
  returned by `monitor_scope`.
- `PgHost<M>` generic over mailbox type `M`:
  - `PgHost::with_substrate<S: NodeSubstrate<Mailbox = M>>(&mut S, scope_name: Atom) -> Result<Self, PgHostError<S::Error>>`
    -- allocates a local pid via `spawn_local` (trap_exit false) and subscribes
    its mailbox. Returns `PgHostError::Substrate(e)` if `spawn_local` fails.
    Correct only where the substrate's `spawn_local` really spawns; see the
    liveness-authority section below.
  - `PgHost::with_pid(self_pid: Pid, mailbox: M, scope_name: Atom) -> Self`
    -- the counterpart for a caller that already owns the host's process,
    matching `GlobalHost::with_pid` and `SupervisorHost::with_pid`. Infallible:
    nothing is allocated from a substrate. Registers no name, so a caller
    wanting OTP's scope registration binds it itself.
  - `PgHost::scope() -> &Atom` -- scope name accessor.
  - `PgHost::self_pid() -> &Pid` -- the pid embedded as `Peer` in outbound
    `discover` / `local_data` / `update` terms.
  - `PgHost::mailbox() -> &mut M` -- mailbox accessor for the drive loop.
  - `PgHost::handle_event<S: NodeSubstrate<Mailbox = M>>(&mut S, SubstrateEvent) -> Result<(), PgHostError<S::Error>>`
    -- single-event dispatch: routes `Message`, `MonitorDown`, `NodeUp`,
    `NodeDown`; silently ignores all other variants.
  - `PgHost::handle_peer_message<S: NodeSubstrate<Mailbox = M>>(&mut S, &Term) -> Result<bool, PgHostError<S::Error>>`
    -- feed a raw term through the peer-broadcast state machine; returns `true`
    if the term was a recognised protocol message.
  - `PgHost::handle_peer_disconnected<S: NodeSubstrate<Mailbox = M>>(&mut S, &NodeName) -> Result<(), PgHostError<S::Error>>`
    -- drop the named peer and remove its contribution from the remote view.
  - `PgHost::peers() -> Vec<Pid>` -- connected peer scope pids in the overlay.
- Membership API:
  - `join(substrate, group: Term, pid: Pid) -> Result<(), PgHostError<S::Error>>`
    -- add one local pid. Enforces local-pid invariant. Establishes monitor on
    first join. Group key is `erly_etf::Term` per OTP `group() :: term()`
    (`pg.erl:168`).
  - `join_many(substrate, group: Term, pids: Vec<Pid>) -> Result<(), PgHostError<S::Error>>`
    -- add multiple local pids. Validates ALL pids before any mutation (OTP
    atomicity: `pg.erl::join/3` lines 236-241). Issues ONE batched
    `{Ref, join, Group, Pids}` notification + one peer delta, matching OTP's
    single `data_publisher:update` for a list join.
  - `leave(substrate, group: &Term, pid: &Pid) -> Result<(), PgHostError<S::Error>>`
    -- remove one occurrence from the global view. Returns `NotJoined` if the
    pid is absent from the global view. Removes monitor when pid has no
    remaining local memberships.
  - `leave_many(substrate, group: &Term, pids: &[Pid]) -> Result<(), PgHostError<S::Error>>`
    -- remove multiple pids. Validates ALL pids before any mutation (OTP
    atomicity: `pg.erl::leave/3` lines 259-268). Issues ONE batched
    `{Ref, leave, Group, Pids}` notification + one peer delta per OTP's list
    path (`pg.erl:262-267`). Returns `NotJoined` only when none were removed.
  - `get_local_members(group: &Term) -> Vec<Pid>` -- local members; empty for
    unknown group.
  - `get_members(group: &Term) -> Vec<Pid>` -- overlay view: local members plus
    every connected peer's contribution (`pg.erl::get_members/2` lines 357-375).
    Returns the global view per OTP: equals `get_local_members` until
    `enable_peer_broadcast` is called and at least one peer has synced.
  - `which_groups() -> Vec<Term>` -- non-empty groups across the full overlay
    (local union remote).
  - Multi-join: same pid may join same group multiple times.
- Peer-broadcast API:
  - `enable_peer_broadcast(substrate, initial_peers: &[NodeName]) -> Result<(), PgHostError<S::Error>>`
    -- register under the scope atom and broadcast `discover` to each node in
    `initial_peers`. The substrate seam has no `peers()` method; the runtime
    bridge supplies the initial set. After this call, `SubstrateEvent::NodeUp`
    auto-discovers newly connected peers; events before this call are silently
    ignored (a local-only host must not auto-discover).
- Subscriber API (OTP 25.1+):
  - `monitor_scope(substrate, subscriber: Pid) -> Result<(Ref, ScopeSnapshot), PgHostError<S::Error>>`
    -- subscribe to all groups; monitors the subscriber pid and returns that
    monitor `Ref` plus the current **global** membership snapshot (local +
    connected peers), taken atomically with the subscription. OTP
    `pg:monitor_scope/1` reads the global view (`pg.erl:554-555`).
  - `monitor(substrate, group: Term, subscriber: Pid) -> Result<(Ref, Vec<Pid>), PgHostError<S::Error>>`
    -- subscribe to one group; monitors the subscriber pid and returns that
    monitor `Ref` plus the current **global** members for that group. OTP
    `pg:monitor/2` returns `get_members(Scope, Group)` (`pg.erl:556-557`).
  - `demonitor(substrate, ref_: Ref) -> bool` -- unsubscribe and best-effort
    demonitor the subscriber; returns `true` if a subscription was removed,
    `false` for an unknown `Ref`. See demonitor/flush contract in Design notes.
- Protocol codec (re-exported from the crate root):
  - `PeerVersion` (`V0` / `V1`)
  - `GroupDelta { group: Term, add: Vec<Pid>, remove: Vec<Pid> }`
  - `PeerMessage::Discover`, `PeerMessage::LocalData`, `PeerMessage::Update`
  - `decode_peer_message(&Term) -> Option<PeerMessage>`
- `PgHostError<E>`: `Substrate(E)`, `PidNotLocal`, `NotJoined { group: Term }`,
  `PeerPidNotRemote { pid: Pid }` (malformed peer pid; typed error, never
  coerced).

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate trait and event types this crate's public methods are generic
  over.
- `Atom`, `MonitorTarget`, `NodeName`, `Pid`, `Ref` (from `erly-symbols`) --
  the identity types this crate's public signatures take and return, plus
  the target `NodeSubstrate::monitor` names.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.

## Out of scope

### Out of domain

- **`which_local_groups`**: marked `-doc false` / `@private` in `pg.erl` lines
  418-426. OTP treats it as an internal API. `which_groups` covers the public
  surface.
- **pg2 (legacy) protocol**: removed in OTP 24.
- **Task ownership**: callers drive from their own task or thread. `PgHost`
  owns no executor.
- **Cross-node registered-name monitoring (`monitor_named`)**: the
  `NodeSubstrate` seam excludes it; registered-name monitoring is a
  distribution-layer concern, not a host concern. Peer lifecycle in this host
  arrives via `SubstrateEvent::NodeUp` / `NodeDown` instead. When the node
  tier wires outbound `MonitorP`, the host routes the resulting `MonitorDown`
  through `handle_peer_disconnected` unchanged, so this crate has no work to
  do for that capability. See the *Peer lifecycle via NodeUp / NodeDown*
  design note for the full reasoning.

### Deferred (with engineering reason)

- **Live caller<->OTP pg integration test**: the protocol wire form is pinned
  against OTP source via the differential oracle (`tests/oracle.rs`, captured
  from a real two-node OTP run by `xtask/oracles/pg-host/probe.erl`) plus the
  `protocol` module's encode/decode round-trip unit tests. What is not yet
  covered is a live end-to-end test where a real C-BEAM node connects to a
  `PgHost`-driven node and exercises pg membership over the wire. That requires
  a running-OTP-node interop harness; the oracle probe spins up OTP nodes for
  capture but the tests assert against committed bytes, not a live peer.
  Deferred to a future interop-harness milestone. The encode round-trip + the
  OTP-source-derived oracle are sufficient to pin the wire shape in the
  meantime.

- **v0 wire-form oracle differential**: the v1 wire form is differentially
  pinned against OTP source via `tests/oracle.rs`; v0 (`sync`/`join`/`leave`
  per `pg.erl::translate_local_data` / `translate_update` / `translate_message`)
  is covered only by state-machine tests in `tests/peer_broadcast.rs`
  (sync-reply on discover, legacy join+leave split on update broadcast, v0
  sync-inbound snapshot registration -- exercised against fabricated input
  bytes). The mise.toml-pinned OTP toolchain is OTP 29 (post-v1 only), so
  the recorder peer cannot be coerced into emitting v0 wire traffic; a real
  oracle capture requires a parallel OTP-23 toolchain pin. Cross-references
  the workspace-level "Multi-toolchain fixture regeneration" entry in
  `docs/process/backlog.md`. **Trigger:** OTP-23 (or any pre-OTP-24) row
  added to the workspace fixture matrix, *or* an OTP-version-drift finding
  on v0 that state-machine coverage doesn't surface.

### Also out of scope

- **Salsa** (ADR 0003).

## Runtime stance

Sans-io. Substrate-generic via `NodeSubstrate` (ADR 0034).

## Performance budget

- **Workload:** small scope tables (tens of groups, tens of members per group).
- **Budget:** `O(n)` over group or member count for all paths. No benchmark
  required pre-v0.1. "Don't be embarrassing" at cold paths.
- Deferred benchmarks per ADR 0015 (trigger: profiling shows host dispatch on
  a measured-hot path).

## Definition of done

v0.1 ships:

- Full `protocol::*` surface: `PeerVersion`, `GroupDelta`, `PeerMessage`,
  `decode_peer_message`, `encode_*`.
- `PgHost<M>` and `PgHostError<E>` public API as declared in Scope above.
- OTP 29 `data_publisher` peer-broadcast state machine, including
  `enable_peer_broadcast`, `handle_event`, `handle_peer_message`,
  `handle_peer_disconnected`.
- ADR 0008 differential oracle in `tests/oracle.rs`, OTP 29 capture pinned in
  `tests/fixtures/pg_host_oracle.toml`, generated by
  `xtask gen-pg-host-oracle`.
- Cross-substrate suite over `StubSubstrate` (no concrete-Node dependency in
  tests): `tests/membership.rs`, `tests/subscriptions.rs`,
  `tests/peer_broadcast.rs`.
- Inline protocol encode-side tests in `src/protocol.rs`.

## Open questions

- **Benchmarks** (deferred per ADR 0015): trigger is profiling showing host
  dispatch on a measured-hot path. Not a v0.1 blocker.
- **Live caller<->OTP interop harness** (deferred): a real C-BEAM node
  connecting to a `PgHost`-driven node. Trigger is the OTP-as-client interop
  harness landing. The ADR 0008 oracle covers the wire shape in the interim --
  this is explicitly different from file-host and supervisor-host, which do not
  yet have a committed oracle. The pg-host oracle is already built and shipped.

## Design notes

### Generic over `NodeSubstrate` (ADR 0034) -- non-negotiable

`PgHost<M>` must be generic over `S: NodeSubstrate`, never bound to a concrete
`erly-node`. It allocates its pid, routes inbound events, and replies entirely
through the substrate's non-blocking operation surface. A BYO-runtime 
implements `NodeSubstrate` once and gets this host for free. See ADR 0034.

### Parameterized by the mailbox type `M`, not the substrate `S`

`erly-node-tokio` implements `NodeSubstrate` on a transient
`NodeSubstrateGuard<'a>` (a lock guard re-acquired per drive iteration), so
`PgHost<NodeSubstrateGuard<'a>>` would be bound to a single lock acquisition's
lifetime and could never persist. Parameterizing by `M = S::Mailbox` (which
carries no lifetime: `Mailbox` for blocking, `AsyncMailbox` for tokio, `()` for
a foreign stub) keeps the host long-lived while the substrate-touching methods
stay generic over any `S: NodeSubstrate<Mailbox = M>` acquired transiently at
call time. This is the same pattern as `erly-code-host-core`'s `CodeHost<M>`
and `erly-file-host-core`'s `FileHost<M>`; see `by-design.md` for the
canonical explanation.

### Peer lifecycle via `NodeUp` / `NodeDown`, not `monitor_named`

The old tokio-bound host used a remote-named `monitor_named` call to detect
peer-scope-process exit. `monitor_named` is not on the `NodeSubstrate` seam
(cross-node registered-name monitoring is the distribution layer's concern; see
`erly-node-substrate/src/substrate.rs` `monitor` doc). Peer lifecycle is
instead signalled via `SubstrateEvent::NodeUp` (discover new peer) and
`SubstrateEvent::NodeDown` (drop peer). The `peer_node_to_pid` reverse index
maps an incoming `NodeDown { node }` back to the peer scope pid to remove.

### Peer-broadcast protocol state machine

OTP 29 refactored `pg` into a `data_publisher` callback module: the generic
eventually-consistent broadcast gen_server lives in `data_publisher.erl`, and
`pg.erl` supplies the concrete callbacks (`version/0 = 1`, `data_diff/2`,
`update_local_data/2`, and the `translate_*` legacy bridges). `PgHost` folds
both into a single state machine. The transitions (citing
`~/github/erlang/otp/lib/kernel/src/data_publisher.erl` unless noted):

- **Start / `enable_peer_broadcast`.** Register under the scope atom and
  broadcast `{discover, self(), 1}` to `{Scope, Node}` for every node in
  `initial_peers` (`init/1` line 173; `start_link/3` registration line 145).
  The `enabled` flag gates `NodeUp`-driven auto-discover: a local-only host
  that never calls `enable_peer_broadcast` must not auto-discover.
- **Inbound `{discover, Peer, Version}`** (line 208). Reply with our local
  snapshot, version-negotiated: `{local_data, self(), Version, Map}` for a v1
  peer, `{sync, self(), Proplist}` for a v0 peer (`pg.erl::translate_local_data`
  lines 589-591). If the peer is new, send our own `discover` back (mutual
  discovery, lines 214-216).
  **Wire detail (outbound):** OTP sends this reply via `gen_server:cast(Peer, ...)`
  (`data_publisher.erl` line 209), not the bare `erlang:send` it uses for
  `discover` and `update`. `encode_local_data` therefore wraps the reply in
  `{'$gen_cast', ...}` so a real OTP `data_publisher` peer sees it in
  `handle_cast/2` (line 193); a bare reply falls through the receiver's
  `handle_info` catch-all (line 275) and is silently dropped. The v0 `{sync,...}`
  reply is also cast-wrapped. The inbound decoder peels the same envelope, so
  the caller<->caller round-trip is symmetric.
- **Inbound `{local_data, Peer, Version, LocalData}`** (line 218; the v0
  `{sync,...}` form normalises to this via `pg.erl::translate_message` line 622).
  Diff the new snapshot against the peer's last-known one
  (`pg.erl::data_diff/2` lines 529-550), apply the delta to the remote view,
  notify subscribers. Unknown peer: register and diff against empty.
  **Wire detail:** OTP delivers `local_data` via `gen_server:cast` (line 209),
  so it arrives wrapped in `{'$gen_cast', ...}`; the decoder peels that
  envelope.
- **Inbound `{update, Peer, [{Group, Add, Remove}]}`** (line 236; the v0
  `{join,...}` / `{leave,...}` forms normalise to this via
  `pg.erl::translate_message` lines 603-612). Apply to the remote view and to
  the peer's stored local data (`pg.erl::update_local_data/2` lines 454-468).
  An update from an *unknown* peer is dropped -- the disconnect race guard
  (lines 245-252).
- **Local join / leave / member exit.** Broadcast a version-translated `update`
  to every peer: `{update, self(), [{Group, Add, Remove}]}` for v1, or split
  `{leave,...}` + `{join,...}` plain messages for v0 (`do_update` line 333;
  `pg.erl::translate_update/3` lines 563-583). A member exit detected via the
  local monitor broadcasts the resulting leave (`pg.erl` module-doc lines 55-57).
- **Peer disconnect.** Drop the peer via `SubstrateEvent::NodeDown` and diff
  its last-known local data against empty, removing its whole contribution
  (`data_publisher.erl::handle_info({{'DOWN', peer},...})` lines 263-274). The
  `peer_node_to_pid` reverse index resolves the node name to the peer pid.

The `erly-etf::Term` wire codec lives in this crate's `protocol` module
(`PeerVersion`, `GroupDelta`, `PeerMessage`, `decode_peer_message`, `encode_*`),
re-exported from the crate root. Were a second caller to need the same
discover/sync wire shapes sans-io, the obvious refactor is to lift `protocol`
into a layer-4 `erly-pg`-sibling codec; no such caller exists yet, so the
single-user split stays in the host crate per the simplicity discipline.

The peer index is keyed by peer scope pid (matching OTP's
`peers :: #{pid() => ...}`), with a `NodeName -> Pid` reverse index used only
to resolve a `NodeDown` event (which carries the node name, not the pid) back
to the departing peer. That reverse index assumes one scope pid per
`{scope, node}` -- which holds by construction: a scope is a registered name,
unique per node.

### Group key type

OTP defines `group() :: term()` (`pg.erl:168`). Any ETF term is a valid group
key: atoms (the common case), tuples (`{node, Role}` is idiomatic), integers,
pids, etc. The internal `HashMap<Term, GroupEntry>` uses `erly_etf::Term`
directly; `Term` derives `Hash + Eq` in `erly-etf`.

### join_many / leave_many atomicity

OTP's `pg:join/3` and `pg:leave/3` both call `ensure_local(PidOrPids)` over
the full list before any state mutation, then perform a single
`data_publisher:update` (`pg.erl::join/3` lines 236-241, `pg.erl::leave/3`
lines 259-268, `ensure_local/1` lines 660-672). The Rust implementation
mirrors this: locality is validated for all pids before the monitor/membership
mutation loop, so a non-local pid anywhere in the list leaves no partial state.
`leave_many` issues ONE batched notification + one peer delta (OTP's list path:
`pg.erl:262-267`).

### monitor_scope / monitor / demonitor subscriber API

OTP 25.1+ adds a subscription API (`pg:monitor_scope/1`, `pg:monitor/2`,
`pg:demonitor/2`) that delivers `{Ref, join|leave, Group, Pids}` messages to
subscribers (`pg.erl:298-355`, `notify/4`/`notify/5` at lines 631-645).

- **Subscriber table.** `HashMap<Ref, Subscription>` where `Subscription`
  carries `{ kind: Scope | Group(Term), subscriber: Pid }`. Scope subscriptions
  match every group; group subscriptions match only their own key. Mirrors OTP
  `data_publisher`'s `scope` and `{group, Group}` subscription kinds.
- **Snapshot atomicity.** `&mut self` on `monitor_scope` / `monitor` serialises
  the snapshot and subscription insertion against any concurrent membership
  mutation (all mutators take `&mut self`). No join/leave can slip between the
  returned snapshot and the first notification.
- **Global snapshot.** `monitor_scope` returns the global view (local + peers);
  `monitor` returns `get_members` (global). OTP's `pg:new_subscription/2` reads
  the all-members column of the scope ETS table (`pg.erl:554-557`), which
  includes remote peers' members.
- **Notify.** A private `notify(substrate, group, add, remove)` is wired into
  every membership mutation. It sends `{Ref, join, Group, Add}` and/or
  `{Ref, leave, Group, Remove}` to each matching subscriber's mailbox, firing
  only for non-empty sets -- exactly OTP `pg.erl::notify/5` lines 644-645.

#### demonitor / flush contract

OTP's `pg:demonitor/2` unsubscribes and flushes any already-queued
`{Ref, join|leave, Group, Pids}` messages from the *calling process's* mailbox
(`pg.erl::demonitor/2`, `flush/1`). In this host the subscriber owns its own
mailbox, which is a channel the host cannot selectively rewrite. The contract:
`demonitor` stops future notifications; the subscriber drains any in-flight
`{Ref, ...}` messages from its own mailbox (a `try_recv`-and-discard loop over
the demonitored `Ref`). This keeps the host free of the subscriber's mailbox
rather than fabricating a peek-and-requeue mechanism the channel does not
support.

### Monitor strategy

One monitor per unique member pid, reused across multiple joins of the same
pid. On `MonitorDown`, the pid is removed from every group it belongs to and
subscribers are notified per affected group. OTP's pg mirrors this with its
`Monitors` map (`pid -> {ref, [group]}`). Groups that empty are pruned.

### Local-pid enforcement

`join`, `join_many`, `leave`, `leave_many` reject pids whose node component
does not match the substrate's `is_local_pid` check (matching OTP
`pg.erl::ensure_local/1` which checks `node(Pid) =:= node()`).

### Drive loop integration

`PgHost` owns no task. The caller drives it by feeding `SubstrateEvent`s into
`handle_event` from their loop. Runtime bridges provide thin helpers
(`handle_mailbox_event`, `handle_node_event`, `enable_peer_broadcast`) that map
their concrete event types to `SubstrateEvent` and dispatch. See the bridge
crate docs for the full drive-loop sketches.

## Test strategy

- **`erly-pg-host-core/tests/membership.rs`** (22 tests): drive `PgHost`
  through `StubSubstrate` (node-agnostic, keeping the core free of any
  concrete-Node dependency even in tests). Covers join, leave, join_many
  (including the empty-batch no-op), leave_many (atomicity + batched
  notification), multi-join, interleaved leaves across two groups,
  monitor-down removal (including duplicate-join cleanup and a DOWN after a
  partial leave), local-pid enforcement, scope accessor, group pruning, and
  `leave`'s global-view `NotJoined` check. Every membership mutation
  re-checks the `pid_to_groups` reverse index against `groups` under
  `debug_assert!`, so these tests double as the index's drift guard.

- **`erly-pg-host-core/tests/subscriptions.rs`** (10 tests): subscriber API --
  `monitor_scope` / `monitor` snapshot atomicity (including global view with
  remote members), `join_many` batched notification, `leave_many` batched
  notification, monitor-down notification, subscriber-down cleanup, and
  `demonitor` halt.

- **`erly-pg-host-core/tests/peer_broadcast.rs`** (18 tests): peer-broadcast
  state machine and codec. Covers v1/v0 decode, legacy `sync`/`join`/`leave`
  normalisation, `local_data` populating the remote view, `update` incremental
  delta, disconnect-race guard (unknown peer), multi-peer overlay merge,
  peer-disconnect-via-`NodeDown` removal, `which_groups` remote-only groups,
  `handle_event` routing, `enable_peer_broadcast` discover fan-out,
  `NodeUp`-gated auto-discover, local-`NodeUp` filtering,
  `NodeUp`-ignored-when-not-enabled, and v0 state-machine paths (sync-reply on
  discover, legacy join/leave split on update broadcast, sync-inbound snapshot
  registration).

- **`erly-pg-host-core/src/protocol.rs` inline tests** (9 tests): encode-side
  wire-form guards -- `encode_local_data_v1_wraps_in_gen_cast`,
  `encode_local_data_v0_sync_wraps_in_gen_cast`, `discover_and_update_stay_bare`,
  `local_data_round_trips_through_decode_v1`, `local_data_round_trips_through_decode_v0`,
  `discover_round_trips_through_decode`, update v1/v0 round trips, and
  `bare_local_data_still_decodes`. In-module because `encode_local_data` is
  crate-private; these guard the `$gen_cast` wrapping invariant that caused a
  regression in the prior concrete-node build.

- **`erly-pg-host-core/tests/oracle.rs`** (2 tests, **ADR 0008 differential
  oracle**): driven over `StubSubstrate`. The fixture
  `tests/fixtures/pg_host_oracle.toml` is captured from a real two-node OTP 29
  run (`xtask gen-pg-host-oracle`). `pg_host_matches_otp_protocol` feeds the
  captured discover/local_data/update terms a real OTP A scope emitted and
  asserts overlay-membership cardinality matches a real OTP B scope's
  `get_members`. `pg_host_reproduces_captured_member_pids` asserts the exact
  pid set carried in the captured wire bytes. The runtime bridges inherit this
  oracle (ADR 0016 adapter-crate oracle carve-out).

- **Integration tests** in `erly-pg-host-blocking/tests/` and
  `erly-pg-host-tokio/tests/`: drive against real `erly-node-blocking` and
  `erly-node-tokio` nodes.
