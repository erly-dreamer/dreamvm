# erly-node-tokio

**Status**: in-progress (Wave 6 of the concurrency buildout)

**Layer**: 7 (composes erly-symbols L1, erly-erldist L4,
erly-erldist-tokio L5)

**Tier**: node tier (async)

## Scope

Tokio async BEAM distribution node. The async counterpart to
`erly-node-blocking`, per ADR 0028. Ownership model:
`Arc<tokio::sync::Mutex<NodeCore>>` making `Node` `Send + Sync +
Clone`. Per-peer state machines run in dedicated tokio tasks;
the core mutex is held briefly for routing and registration, never
across `poll().await`.

### v0.1: Mode A/B/C connection substrate

v0.1 ships the async node connection substrate: Mode A outbound,
Mode B inbound without EPMD (test / externally-managed
registration), and Mode C EPMD registration with an inbound accept
loop.

**In scope for v0.1**:

- `Node::new(NodeConfig)` -- builds a Mode-A async node.
- `Node::start(NodeConfig)`: builds a Mode-C node, binds a
  listener, registers with EPMD, and accepts inbound peers in a
  background task.
- `Node::start_no_epmd(NodeConfig)`: hidden test helper for Mode B,
  binds a listener and accepts inbound peers without EPMD.
- `Node::connect_to(peer)` -- EPMD lookup + async dist handshake +
  spawned per-peer drive task. Returns a `NodePeerHandle`.
- `Node::connect_to_addr(peer, addr)` -- direct address variant
  (bypasses EPMD; used in tests).
- `Node::local_pid()` / `Node::local_ref()` -- identity allocation.
- `Node::is_local_pid(pid)` -- creation-aware locality check (node atom
  AND creation must match). `Node::is_process_alive(pid)` -- erly's
  analog of OTP `is_process_alive/1`: local pid alive iff it has a
  subscribed mailbox, remote pid alive by convention.
- `Node::register_name()` / `Node::unregister_name()` /
  `Node::whereis()` / `Node::registered_names()` -- name registry.
- `Node::subscribe(pid)` / `Node::subscribe_with_options(pid, opts)` --
  async mailbox subscribe. Returns `AsyncMailbox` with
  `recv().await` and `try_recv()`.
- `Node::spawn_local(opts)` -- allocate pid + subscribe mailbox
  atomically.
- `Node::spawn_local_named(name, opts)` -- allocate pid + subscribe +
  register name atomically.
- `Node::send(target, msg)` -- fire-and-forget send to local pid,
  local name, remote pid, or remote registered name.
- `Node::reply_gen_call(envelope, reply)` -- reply to a decoded
  `'$gen_call'` message.
- Structured inbound decode: `'$gen_call'` and `{system, ...}` messages
  addressed to a subscribed local pid are decoded at the dist boundary into
  `MailboxEvent::GenCall { envelope }` / `MailboxEvent::SysCall { from_pid,
  tag, message }` before mailbox delivery (mirroring `erly-node-blocking`);
  unsubscribed pids fall through to a raw `MailboxEvent::Message`. The shared
  decode helpers live in `erly-node-substrate`.
- Inbound exit-signal routing: all six Exit and MonitorPExit opcodes are
  routed. `Exit` (op 3), `Exit2` (op 8), `PayloadExit` (op 24),
  `PayloadExit2` (op 26) all dispatch via `deliver_inbound_exit` (the
  OTP uniform exit-signal rule). `MonitorPExit` (op 21) and
  `PayloadMonitorPExit` (op 28) dispatch via `deliver_inbound_monitor_down`.
  `DFLAG_EXIT_PAYLOAD` is set by default, so a default-configured OTP
  peer exclusively uses the Payload variants (ops 24 / 26 / 28); the
  plain variants (ops 3 / 8 / 21) cover non-default or older peers.
- Inbound `LINK` (op 1): if `to` is alive, records to the `LinkRegistry`
  (`record_inbound_link`). If `to` is dead (not subscribed), sends an
  immediate `DOP_EXIT { from: to, to: from, reason: noproc }` back via
  the peer sender and records nothing. Matches `dist.c:2244-2271`. See
  also `docs/by-design.md` "Inbound Link to dead local pid".
- Inbound `UNLINK_ID` (op 35) removes the link and sends back the `UNLINK_ID_ACK`.
- Inbound `MONITOR_P` (op 19) records the entry in the monitor registry
  (`record_inbound_monitor` / `record_inbound_named_monitor`). Pid targets are
  indexed directly; Name targets are resolved via `named_processes.whereis` and
  indexed by the resolved pid in a secondary `inbound_named_by_pid` map so
  `fire_monitor_down_for_pid` fires on that pid's death. `DemonitorP` (op 20)
  removes the entry via `remove_inbound_monitor`. Mirrors blocking node.rs:1988-2016.
- Outbound EXIT on local pid death: `propagate_links_on_death` now sends
  `DistMessage::Exit` (op 3) to the peer for each remote linked pid. Mirrors
  `erly-node-blocking`'s `propagate_exit_from_kill` remote branch.
- `From<MailboxEvent> for SubstrateEvent` (`substrate_event.rs`) -- the
  driver-supplied bridge lifting a drained `MailboxEvent` into the
  substrate-neutral `SubstrateEvent` a generic host consumes. `Killed` maps to
  `Exit` (OTP's kill signal is the same `{'EXIT', From, Reason}` 3-tuple);
  peer lifecycle is delivered on the separate `NodeEvent` stream, not the
  mailbox, so there are no `NodeUp` / `NodeDown` arms.
- `Node::monitor(from, target)`: allocates ref; remote wire-send
  remains deferred to the monitor-registry work.
- `Node::take_pending_events()` -- drain consumer-facing lifecycle
  events (`PeerConnected`, `PeerDisconnected`,
  `InboundHandshakeFailed`).
- `Node::peers()` / `Node::peer_count()` -- connected peer info.
- `Node::enable_outbound_capture()` / `Node::drain_captured_outbound()`
  -- the Mode-A consumer-transport seam. With capture enabled, a remote
  `send` that finds no live peer sender is queued as a `CapturedSend`
  (`ToPid` / `ToName`) instead of dropped, so a consumer running its own
  distribution transport underneath a Mode-A node (e.g. DREAM hosting an
  `erly-pg-host-tokio` `PgHost`) can re-emit the host's self-initiated
  `discover` / `local_data` / `update` sends over that transport. Opt-in
  and inert on Mode B/C (it only intercepts the no-peer path). See
  `outbound_capture.rs`.
- `Node::listen_addr()`: bound listener address for Mode B/C
  nodes.
- `Node::substrate()` (async) -- awaits the `Arc<Mutex<NodeCore>>`
  lock and returns a `NodeSubstrateGuard<'_>`, the `NodeSubstrate`
  entry point. The consumer awaits the lock once in its drive loop,
  then calls the sync trait ops on the guard. All waiting stays in
  the driver; no trait method is async.
- `Node::reply_spawn_request(ref_, response)` -- answer a stashed
  inbound `SPAWN_REQUEST` by ref; async wrapper over the guard method.
- `Node::link(from, target)` / `Node::unlink(from, target)` --
  register / deregister a local link. Async wrappers.
- `Node::terminate_local(pid)` -- unregister name + fire EXIT to
  links + DOWN to monitors + unsubscribe mailbox; async wrapper.
- `NodePeerHandle` -- handle to a connected peer; `send_raw()`,
  `is_connected()`.
- `AsyncMailbox` -- per-pid async receive handle; `recv().await`,
  `try_recv()`.
- `NodeConfig`, `NodeMode`, `NodeError`, `NodeEvent`, `NodeDownCause`,
  `SendTarget`, `MailboxEvent`, `MailboxOptions`, `MailboxOverflowPolicy`,
  `GenCallEnvelope`, `GenCallTag`, `decode_gen_call`,
  `SpawnRequest`, `SpawnResponse`, `SpawnMfa`, `SpawnOpts`,
  `CapturedSend`, `CapturedMessage`,
  `NodeSubstrate` (re-export from `erly-node-substrate`),
  `NodeSubstrateGuard`, `LinkTarget` (re-export).

**Route from sans-io**: uses `erly_erldist_tokio::connect` /
`connect_at` for outbound handshakes and
`erly_erldist_tokio::bind` / `bind_without_epmd` for inbound
listeners. Every established connection is driven by the same
`tokio::select!` loop per peer that interleaves outbound MPSC
intake and `AsyncAdapter::poll().await`.

### Out of scope

**Out-of-domain**:

- TLS distribution (deferred until `erly-erldist-tls-tokio` adds
  a production-grade async acceptor path).
- Node-hosted capability clients (`Node::start_X`, ADR 0025) --
  these land in the genserver-tokio / supervisor-host-tokio
  buildout (Wave 7).

**Deferred**:

- **Link subsystem -- outbound wire-send and nodedown EXIT**: the
  local link subsystem is **built** (`links.rs` `LinkRegistry`,
  `Node::link` / `Node::unlink`, `terminate_local`, EXIT propagation
  for local exits with the OTP `normal`-from-link rule -- a
  non-trapping process linked to one exiting `normal` is NOT killed).
  Inbound `LINK` and `UNLINK_ID` are handled (recording / acking).
  Outbound EXIT on local pid death is now wired (`propagate_links_on_death`
  sends `DistMessage::Exit` to the peer). What remains deferred is the
  **outbound link establishment** half: `Link` / `UnlinkId` wire-sends to
  peers are not emitted (mirroring the outbound `MonitorP` deferral below).
  Nodedown link EXIT (`{'EXIT', Pid, noconnection}` to local pids linked to
  a dropped peer) is also not yet delivered. `erly-node-blocking` has both
  halves complete; the tokio node should mirror the outbound link wire-send
  when the outbound `MonitorP` wire-send lands.
- **Monitor / link wire-send (outbound)**: `Node::monitor` /
  `Node::monitor_named` record the monitor locally but do not emit
  `MonitorP` / `DemonitorP` to the peer (`erly-node-blocking` sends
  `MonitorP` to a connected peer); likewise outbound `Link` / `UnlinkId`
  are not emitted (the `Link` wire-send remains deferred). Monitor
  *disconnect cleanup* IS wired: `on_peer_disconnect` fires pid and
  `{Name, Node}` `DOWN`s with reason `noconnection`, and inbound /
  accepted-spawn monitors emit remote `DOWN` when a local pid exits.
  Inbound `MONITOR_P_EXIT` / `PAYLOAD_MONITOR_P_EXIT` are routed to
  `MailboxEvent::MonitorDown`. Inbound `MONITOR_P` (op 19) and
  `DEMONITOR_P` (op 20) are now recorded / removed (see In scope above).
  **Consequence**: until the outbound `MonitorP` wire-send lands, a remote
  monitor (`Node::monitor` of a remote pid, or
  `Node::monitor_named({Name, Node})`) fires its `DOWN` only when the
  *peer node disconnects* (`on_peer_disconnect` path) -- never when the
  remote *process* exits while the node stays up. The peer is never told we
  are monitoring (no `MonitorP` sent means no `MONITOR_P_EXIT` received).
- **`GroupLeader` inbound (op 7)**: silently dropped. Routing it requires
  a new `NodeEvent::IncomingGroupLeader` variant (public API addition).
  **Trigger**: a consumer that needs cross-node `group_leader/2` setup
  observability. Mirrors `erly-node-blocking`'s `NodeEvent::IncomingGroupLeader`.
- **Local-name monitor DOWN on local exit**: `monitor(from, Name(n))`
  for a *locally* registered name does not fire a `DOWN` when that local
  process exits -- `fire_monitor_down_for_pid` only resolves pid targets
  (no name -> pid resolution at exit time). The nodedown path for
  remote-name monitors (`monitor_named`) is wired.
- **Backpressure-aware mailbox policy** (`MailboxOverflowPolicy::
  DropNewest` is present; TCP-level backpressure analogous to the
  blocking node's `Backpressure` variant requires a per-task
  flow-control signal back to the drive loop).
- **Alias-targeted signal delivery** (alias registry / RPC-reply
  correlation): routing an alias-targeted signal to the local pid
  that minted the alias. node-tokio has no alias-minting API and no
  alias registry, so an inbound signal whose target is an alias
  reference is dropped. This covers both wire shapes:
  - `AliasSend` (op 33), the OTP-24+ alias path.
  - `AltactSigSend` (op 37) with `AltactTarget::Alias`, the
    OTP-28+ path negotiated by default via `DFLAG_ALTACT_SIG`.

  Pid- and registered-name-targeted `AltactSigSend` (message and
  exit) **are** routed (mirroring `Send` / `RegSend` / `Exit2`);
  only the *alias* target is deferred. This deferral is what blocks
  OTP-28+ alias-targeted `rpc:call` / `gen_server:call` reply
  delivery **on the node-hosted mailbox path** -- a reply addressed
  to a local pid's alias arrives as `AltactSigSend(Alias, ..)` and
  is dropped, so a consumer awaiting it on a `Node` mailbox never
  sees it.

  This does **not** affect the `erly-rpc-tokio` client path: that
  client's sans-io driver (`erly_rpc::Rpc::on_event`) correlates
  alias replies for both op 33 and op 37 against its own pending
  table, independently of the node mailbox (see
  `erly-rpc/src/state.rs` `correlate_alias_reply` and the op-37
  arm of `on_event`). The hang applies only when a consumer hosts
  the reply target as a `Node` mailbox pid, not when it issues the
  call through `erly-rpc-tokio`.

  **Trigger**: build the alias registry (alias-minting API +
  alias -> pid index + RPC-reply correlation), mirroring
  `erly-node-blocking`'s alias-correlation (`is_rpc_reply` +
  `alias_outstanding`), then route `AliasSend` / `AltactSigSend`
  alias targets through it.
- **Mailbox-slot cleanup on peer/handle teardown**: `NodeCore::
  unsubscribe_pid` and `MailboxManager::unsubscribe` exist but are
  unwired (`#[allow(dead_code)]`). There is no automatic
  unsubscribe on peer churn today, and none is currently owed: local
  pids are minted through the *consumer-facing* surface (`Node::
  spawn_local`, `spawn_local_named`, `subscribe`) and owned by the
  consumer, not by a peer connection; a peer-driven `SpawnRequest` is
  accepted with a consumer-allocated pid (via `Node::reply_spawn_request`),
  so the node never subscribes a mailbox of its own to leak. `NodePeerHandle`
  holds only a peer name and an mpsc sender -- it does not track which
  pids (if any) a future Mode B/C hosted client would want torn down
  with the connection. Wiring `unsubscribe_pid` into handle `Drop` /
  `deregister_peer` is therefore blocked on that hosted-client design:
  the handle has to first track the pid set a teardown should reclaim.
  The unsubscribe primitives stay so the cleanup path is a wiring
  step, not a new method, once that design lands.
- **`MaxHeapSize` fold truncation**: `SpawnOption::MaxHeapSize(n: u64)`
  folds into `SpawnOpts::other` as `Term::Integer(n as i32)`, which
  truncates heap sizes greater than `i32::MAX`. This mirrors
  `erly-node-blocking`'s handling. No consumer reads `SpawnOpts::other`
  today; revisit when process-options passthrough is wired end-to-end.

## Design notes

### Ownership model (ADR 0028)

`Arc<tokio::sync::Mutex<NodeCore>>` was chosen over the actor
pattern. Rationale: simpler to reason about, lock contention is
acceptable for the drive-loop pattern (the mutex is released before
every `adapter.poll().await`), and it can be swapped for a more
sophisticated shape later without changing the public API surface.

### Rewrite, not a port

`erly-node-blocking` holds state in `Rc<RefCell<NodeCore>>` making
it `!Send` by design. `erly-node-tokio` is a rewrite per ADR 0028
with `Arc<tokio::sync::Mutex<NodeCore>>`, making `Node` `Send +
Sync + Clone`. The public API mirrors `erly-node-blocking` where
feasible (same type names, same method names) but every method is
`async`.

### Drive loop

Each peer has a dedicated tokio task running `run_peer_task`. The
task owns the `DistConnection` (the live `AsyncAdapter` impl) and
`tokio::select!`s between:

1. The outbound MPSC channel (`cmd_rx`): messages enqueued by
   `NodeCore::send_to_peer_tx`.
2. `adapter.poll().await`: inbound events from the peer.

On `DistEvent::Closed` or adapter error, the task calls
`core.deregister_peer()` (under the mutex), emits a
`PeerDisconnected` event, and exits.

### Accept loop

Mode B/C nodes own a background accept task. The task holds the
`DistListener`, so the EPMD registration owned by
`erly-erldist-tokio::DistListener` stays alive for the node
lifetime. Each accepted TCP socket is split into an
`AcceptedDistHandshake` and completed in its own task; successful
handshakes register the peer as `PeerDirection::Inbound` and reuse
the same per-peer drive loop as outbound connections.

Dropping the last `Node` clone aborts the accept loop and drops the
core registry, which aborts established peer tasks. Replacing a peer
entry aborts the displaced task and stale tasks verify their
connection token before sending or routing messages.

### Inbound spawn-request model (ADR 0035)

Every inbound `SPAWN_REQUEST` auto-defers: the node stashes a reply
slot keyed by `request.ref_` and surfaces
`NodeEvent::SpawnRequest { request: Box<SpawnRequest> }`. The consumer
decides accept / refuse / dispatch and replies via
`Node::reply_spawn_request(&request.ref_, response)` (or the equivalent
guard method from a `Node::substrate().await` drive loop). The public
`SpawnHandler` trait, `SpawnDecision` enum, `NodeReplyHandle` struct,
and `NodeConfig::spawn_handler` field are deleted (ADR 0035 completed;
`erly-erpc-host-tokio` drives the event loop). This matches
`erly-node-blocking`'s model exactly.

Accepted spawn replies with the monitor flag set record the requesting
remote pid as a monitor of the accepted local pid. `Node::exit` on that pid
emits `MONITOR_P_EXIT` / `PAYLOAD_MONITOR_P_EXIT`, which is the result path
used by OTP `erpc:call/4`.

### `NodeSubstrate` implementation

`NodeSubstrate` is implemented on `NodeSubstrateGuard<'a>`, which wraps
`tokio::sync::MutexGuard<'a, NodeCore>`. The consumer's drive loop awaits
`Node::substrate()` once to acquire the guard, then calls the sync trait ops
on it directly. All waiting (the `await`) lives in `Node::substrate()`, never
behind a trait method -- so the sync `NodeSubstrate` trait serves the
`Arc<Mutex<NodeCore>>` async node unchanged, exactly as ADR 0034 predicted.

Key validation: the `erly-node-tokio` retrofit forced **no new trait method
or `SubstrateEvent` variant** on `erly-node-substrate`. The sync trait
served the async node without modification. This is the strongest seam
validation to date (the blocking node + the spike stub were the prior
evidence; a real async node under the same trait is the definitive test).

Contract test: `crates/erly-node-tokio/tests/substrate.rs` drives the
guard through the full `NodeSubstrate` surface, parallel to the blocking
node's contract test at `crates/erly-node-blocking/tests/substrate.rs`.

## Definition of done for v0.1

- The full public surface implemented per the *Scope* section.
  `#![forbid(unsafe_code)]` in `lib.rs`; no `panic!` on user
  input; no `unwrap` on user-supplied terms in non-test code.
- `Node::new(NodeConfig)` builds a Mode-A node; `Node::start`
  binds a listener, registers with EPMD, and spawns the accept
  loop; `Node::start_no_epmd` is the Mode-B test helper.
- `Node::connect_to` / `Node::connect_to_addr` complete the async
  dist handshake and spawn a per-peer drive task; the returned
  `NodePeerHandle` is live. Covered by `mode_bc.rs` and
  `realotp_exit_signals.rs`.
- Mode B and Mode C both functional:
  - Mode B advertises `DFLAG_PUBLISHED = 0`; handshake completes
    with a peer tokio node; covered by
    `mode_b_accepts_inbound_peer_without_epmd`.
  - Mode C registers with EPMD and accepts a lookup-connect from
    a second peer; covered by
    `mode_c_registers_with_epmd_and_accepts_lookup_connect`.
- `NodeSubstrate` conformance battery
  (`erly-node-substrate-conformance::run_all`) passes against a
  real `NodeSubstrateGuard`. Covered by `conformance.rs`.
- All six Exit and MonitorPExit opcodes routed:
  `PayloadMonitorPExit` (op 28), `PayloadExit` (op 24),
  `PayloadExit2` (op 26) routed to local mailboxes; plain
  `Exit` (op 3) and `Exit2` (op 8) inherited via shared
  `deliver_inbound_exit`. Regression-tested in
  `realotp_exit_signals.rs` (ops 28/24 via injected frames;
  op 26 via a real OTP `erlang:exit/2`).
- Inbound `MONITOR_P` (op 19) / `DEMONITOR_P` (op 20) recorded /
  removed. Outbound link EXIT on local pid death wired
  (`propagate_links_on_death`). Both covered by
  `realotp_inbound_monitor.rs` against a real OTP fixture.
- `NodeEvent::SpawnRequest` surfaces on inbound `SPAWN_REQUEST`;
  `reply_spawn_request` dispatches the matching `SPAWN_REPLY`.
  Covered by `mode_b_surfaces_spawn_request_without_handler` and
  `mode_b_spawn_request_consumer_replies_via_reply_spawn_request`.
- `substrate.rs` drives the full `NodeSubstrate` surface
  (identity allocation, `spawn_local_named`, `send`, `reply_gen_call`,
  `reply_spawn_request` for unknown ref) against a guard.
- `MailboxOverflowPolicy::Unbounded` and
  `MailboxOverflowPolicy::DropNewest` both exercised in
  `mode_a.rs` (subscribe / send round-trips).
  TCP-backpressure-aware policy is deferred (see *Deferred*).
- `AltactSigSend` (op 37) Pid-targeted message and exit routed;
  covered by `mode_b_routes_altact_sig_send_message_to_local_pid`
  and `mode_b_routes_altact_sig_send_exit_to_local_pid`.
- `NodeError` variants reachable from the public API exercised:
  `InvalidConfig` (creation=0), `AlreadySubscribed`,
  `NameAlreadyRegistered` / `NameNotRegistered`,
  `PidNotLocal`, `ProcessNotAlive`, `PidAlreadyRegistered`
  all covered in `mode_a.rs`. Variants tied to live I/O
  (`BindFailed`, `ConnectFailed`, `HandshakeFailed`) surface
  naturally through the realotp paths and are not
  individually constructed in unit tests.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map` --
  confirmed at line 2410.
- All five `just gate` gates green: `cargo fmt --check --all`,
  `cargo build --workspace`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo xtask check-layers`,
  `cargo test -p erly-node-tokio`.

**Remaining gap before Status flip to `ready (v0.1)`:**

- `LinkTarget` (from `erly-node-substrate`) is used in the public
  signatures of `Node::link` / `Node::unlink` but is not
  re-exported from `erly-node-tokio::lib.rs`. The scope doc
  claims `LinkTarget (re-export)`. Consumers calling these
  methods must currently add `erly-node-substrate` as a
  direct dependency to name the type. One-line fix:
  add `pub use erly_node_substrate::LinkTarget;` to `lib.rs`.
  Status stays `in-progress` until this lands.

## Performance budget

- **Workload.** Long-running async node with steady-state
  inbound + outbound peers and continuous dist-protocol traffic.
  Tool-builder profile: a hosted BEAM cluster service, a
  substrate under `erly-erpc-host-tokio`, or a DREAM VM node
  driving many peer tasks concurrently. Not a high-throughput
  message bus.
- **Cold path.** `Node::start` involves a tokio-async EPMD
  registration round trip plus TCP bind; `Node::new` (Mode A)
  is allocation-only. Both are one-per-process. Budget is
  dominated by network round-trip latency. "Don't be
  embarrassing" -- sub-second on a healthy host.
- **Warm path -- mutex.** `Node::send` and identity ops
  (`local_pid`, `local_ref`) acquire the `Arc<tokio::sync::
  Mutex<NodeCore>>` for one operation then release it. No I/O
  behind the lock. Target: sub-microsecond per call on a
  lightly-contended node.
- **Warm path -- per-peer task.** Each peer drive task parks in
  `tokio::select!` between the outbound MPSC channel and
  `AsyncAdapter::poll().await`. Idle CPU is proportional to
  tick rate only; the scheduler parks the task between ticks.
  Target: idle CPU near zero (matching the blocking pool's
  stewardship-level Pi-class constraint, per
  `docs/stewardship/performance-bar.md`).
- **Accept loop.** Each accepted TCP socket gets a
  handshake-completion task; slow handshakes do not block TCP
  accept. Idle CPU near zero.
- **Cancellation safety.** Every async public API is
  cancellation-state-safe: dropping a future leaves
  `NodeCore` state consistent (the mutex is either not held
  or released cleanly by the `Drop` of the guard). This is a
  correctness property, not a throughput claim.
- **Benchmarks.** Deferred-with-trigger per ADR 0015.
  Trigger: a consumer workload where per-message dispatch
  latency or per-peer task scheduling overhead becomes
  visible (e.g. a DREAM node driving tens of peers with
  thousands of messages per second, or a
  `erly-erpc-host-tokio` deployment where latency measurements
  under load surface a bottleneck in the tokio drive path).
  The blocking node's same-trigger benchmark (if it
  lands first) provides a cross-runtime baseline.

## Runtime stance

Async only. Tokio runtime required (tasks spawned by
`Node::start` / `connect_to`). `Node` is `Send + Sync +
Clone` (`Arc<tokio::sync::Mutex<NodeCore>>`); consumer
can share the handle freely across tasks. `!Send` is
deliberately rejected: the ownership model is the
rewrite-vs-port distinction from ADR 0028.

No salsa. `tracing` events emitted at lifecycle transitions
(peer connect / disconnect, accept-loop events) per ADR 0028's
"pool tier and above may log" allowance. No `mio`; all I/O via
tokio.

## Test strategy

- **Unit tests.** `mode_a.rs`: `NodeConfig` validation
  (creation=0 -> `InvalidConfig`); identity allocation
  (monotonic Pid + Reference); peer registry add / remove;
  name registry insert / collision / unregister / whereis;
  mailbox enqueue / drain; `spawn_local` / `spawn_local_named`
  atomic allocation; outbound-capture enable / drain; exit
  semantics (`trap_exit`, `kill`, `normal` filter).
- **Mock-driven / inter-node tests (no OTP).** `mode_bc.rs`:
  two tokio nodes talking to each other over loopback without
  a real OTP fixture. Covers inbound accept, reg-send delivery,
  spawn-request surface, monitor disconnect DOWN, AltactSigSend
  routing, gen_call decode.
- **NodeSubstrate conformance.** `conformance.rs` runs
  `erly-node-substrate-conformance::run_all` against a real
  `NodeSubstrateGuard`, proving the async node satisfies the
  cross-substrate executable spec.
- **Real-OTP integration tests (live by default).**
  `realotp_exit_signals.rs` and `realotp_inbound_monitor.rs`:
  injected dist frames (ops 28/24) plus live OTP fixture paths
  (op 26 via `erlang:exit/2`; inbound `MonitorP` + outbound
  link EXIT via dedicated per-test OTP helpers). Tests
  self-skip when `epmd` / `erl` are absent; no `#[ignore]`
  gates -- self-skip is the project discipline.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), wire-format oracles live one layer down in
  `erly-erldist`. The integration tests are the live
  differential for this crate's lifecycle and dispatch
  contracts.

## References

- ADR 0028 (async runtime strategy + ownership model choice)
- ADR 0022 (standalone vs Node-bound constructors)
- ADR 0025 (Node-owned Node-bound constructors)
- `docs/crates/erly-node-blocking.md` -- blocking counterpart
- `docs/design/06-concurrency-direction.md`
