# dreamvm-node

Status: ready
Milestone: v0.3; post-v0.4 audit (forked registry removed, reverse dist exit hook,
  REG_SEND via shared ProcessTable);
  v0.5 C2 (visible-node mode: EPMD registration + inbound acceptor);
  v0.5 C3 (unified multi-peer cluster pool + accept loop);
  v0.5 C4 (concurrent multi-peer drive loop + peer-disconnect nodedown fan-out);
  v0.5 C5 (TLS distribution: DreamNode::with_tls threads cert/key/CA so listen
  binds a TLS acceptor + connect dials over TLS; the held listener is a
  DistListenerHandle wrapping plaintext or TLS);
  v0.5 C4b (DreamNode::node_creation surfaces the EPMD-assigned creation the
  node adopts at listen time);
  v0.5 C4c (DreamNode::local_identity threads the registered node + creation into
  the L8 send primitives so a local pid/port/ref resolves to the registered
  identity at wire-encode time -- OTP erts_this_node model);
  v0.5 C8 (off-tick inbound accept: detach_acceptor + InboundAcceptor::accept run
  one handshake -- including a multi-round-trip TLS handshake -- to completion on
  the caller's own task, off the daemon tick budget; the registered identity is
  cached so send paths keep working while the listener is detached);
  v0.5 C9 (DreamNode::dial_seeds: dial each unconnected seed + reconnect, the
  cluster-mesh formation primitive the daemon drives on boot + on a timer);
  v0.6 (DreamNode::send_spawn_reply threads monitor_setup: inserts the
  (spawn_ref, child, watcher) triple into the peer's dist_monitors + encodes
  reply bit 1, the daemon mirror of the link_setup -> dist_links wiring)
Layer: 9 (see `crates/xtask/src/main.rs::layer_map`; moved from 8 -- post-mortem #7 restructure)

## What this crate is

The per-DREAM-node coordinator: the top-level object that owns the node
identity (name, cookie) and the per-peer `DistClient` pool. Routes incoming
distribution signals to the correct `dreamvm-process::Process` signal queue and
incoming distribution messages to the correct mailbox. Wraps
`dreamvm-distribution::DistClient` for the per-peer transport layer and
`erly-node-tokio::Node` (peer-connection lifecycle) as an encapsulated
implementation detail.

### Design background

OTP's node identity is managed by `erts/emulator/beam/erl_node_tables.c` and
the `net_kernel` process. DREAM does not run `net_kernel` as an Erlang process
at v0.3; instead `dreamvm-node` provides the equivalent functionality in Rust.

The registered-name table lives in `dreamvm-process::ProcessTable`, shared with
the `erlang:register/2` / `whereis/1` / `unregister/1` / `registered/0` BIF
surface. Inbound REG_SEND is resolved against that table directly by
`dreamvm_distribution::router::route_message` (the `DistMessage::RegSend` arm
calls `ProcessTable::whereis_name`). A second name table in `dreamvm-node`
would fork the authoritative one and the wire path would never consult it, so
`DreamNode` carries no name table of its own.

The routing responsibility -- "incoming SEND for pid X goes to that process's
mailbox" -- delegates entirely to `dreamvm_distribution::router::route_message`
via `DistClient::poll_all`. `DreamNode` adds the coordinator layer on top: the
`push_signal` primitive for synthesised signals (the C4 peer-disconnect
nodedown fan-out drives it), and the local-process-exit hook
(`exit_local_process`) that drives the reverse `DOP_EXIT` / `DOP_MONITOR_P_EXIT`
to remote peers that linked to or monitored the dying process. Layer-8
distribution has no exit visibility, so that hook belongs here, where the exit
lifecycle (`ProcessTable`) and the `DistClient` pool meet. The symmetric
peer-disconnect direction (`nodedown_fanout`) lives here for the same reason.

## Scope

### Shipped at v0.3 (C2)

- `DreamNode` struct: node name, cookie, per-peer connection pool. (Originally a
  `HashMap<String, DistClient>`, one entry at v0.3; C3 replaced this with the
  unified `HashMap<String, PooledPeer>` pool -- see "Added at v0.5 C3".)
- `DreamNode::start(local_name, cookie, atom_table)` -- construct the
  coordinator (no network I/O at construction time).
- `DreamNode::with_epmd(local_name, cookie, atom_table, epmd_addr)` -- as
  above, with a custom EPMD address (test helper).
- `DreamNode::connect(peer_node, proc_table)` -- connect to a peer (delegates
  to `DistClient::connect`).
- `DreamNode::disconnect(peer_node)` -- close the connection to a peer.
- `DreamNode::send(to, msg, from)` -- outbound SEND to a remote PID via the
  pool. Returns `NoConnection` for an unreachable peer; the `!` BIF adapter
  absorbs that and returns the message (OTP fire-and-forget), while RPC-style
  callers can observe it. The `msg` it ETF-encodes here was parked on
  `ProcessTable::pending_dist_sends` during a BEAM slot and drained by the
  daemon loop only after that slot returned; under the `unsafe-arena` flip that
  parked term is detached off-heap at the park site + rooted across the
  slot-boundary GC (`dreamvm-process` `detach_remote_msg` +
  `dreamvm-sched` `pending_dist_term_roots_mut`), so by the time `send` reads it
  here it is never a reclaimed arena cell. Without that discipline a GC or the
  sending process's exit between park and this encode was a use-after-free that
  SIGSEGV'd the daemon under inbound dist-RPC churn (backlog §7).
- `DreamNode::poll_all(dist_inbox)` -- drive the receive loop on all peer
  connections; pushes dist events into the `DistInboxSender` rather than
  directly routing into a `&mut ProcessTable`. The scheduler drains the inbox
  at each slot entry via `drain_dist_inbox`. (Signature changed post-v0.5
  chunk #5 3b; the old `proc_table` parameter is gone.)
  `drain_pending_nodeups` is deleted -- NodeUp events are pushed to the inbox
  in `poll_all` and delivered by the scheduler's drain path.
- `DreamNode::push_signal(to, signal, proc_table)` -- push a typed signal onto
  a local PID's `SignalQueue` and record a wakeup in `pending_wakeups`.
- `DreamNode::exit_local_process(pid, reason, proc_table)` -- run the local exit
  sequence (`ProcessTable::exit_process`) then drive the reverse `DOP_EXIT` /
  `DOP_MONITOR_P_EXIT` to every peer that linked to or monitored the process,
  dropping the per-connection link/monitor entries.
- `NodeCoordError` error type (in `error` module).

Registered names (`register/2`, `whereis/1`, `unregister/1`, `registered/0`)
are NOT a `dreamvm-node` surface: they live on `dreamvm-process::ProcessTable`,
shared with the BIF surface, and REG_SEND resolves against that table in the
distribution router. See "Design background".

### Added at v0.5 C2 (visible-node mode)

The coordinator becomes a *discoverable* node by owning the EPMD registration
and the inbound acceptor lifecycle (`dreamvm-distribution` stays a pure L8 wire
crate; the L9 coordinator owns the lifecycle):

- `DreamNode::with_visibility(published) -> Self` -- builder toggle for
  `DFLAG_PUBLISHED` (visible vs hidden). Visible nodes appear in `nodes/0`.
- `DreamNode::listen(listen_addr) -> u16` -- build a `DistServer` acceptor for
  the local identity, bind a TCP listener, and register the node name with EPMD
  (`ALIVE2_REQ`). Returns the registered port. The returned `DistListener` --
  which *holds* the live `EpmdRegistration` -- is stored in the coordinator for
  the node's lifetime; `DreamNode` is the L9 lifecycle owner of that handle.
- `DreamNode::accept_one() -> String` -- complete one inbound acceptor handshake
  (the receiver side, cookie-authenticated), folding the accepted peer into the
  pool (C3; at C2 it recorded into the acceptor's own map).
  (C2 also shipped `poll_accepted`; C3 removed it -- `poll_all` now drives the
  whole unified pool, inbound and outbound alike.)
- `DreamNode::listen_port() / is_listening() / is_published()` -- accessors.
- `DreamNode::stop_listening()` -- drop the held listener (and its EPMD
  registration); the node deregisters from EPMD.
- `DreamNode::dial_seeds(seeds, proc_table) -> SeedDialOutcome` (C9) -- dial each
  seed not already in the pool (skipping self + live connections), returning the
  newly-connected names + per-seed dial errors. The cluster-mesh formation +
  reconnect primitive: the daemon calls it on boot and on a timer. Failed dials
  are not fatal (a still-booting seed is the normal bring-up case; the next sweep
  retries). OTP `net_kernel:connect_node/1` per peer; the seed-list loop is
  `kernel`'s `sync_nodes_optional` handling.
- `DreamNode::detach_acceptor() -> Option<InboundAcceptor>` /
  `reattach_acceptor(acceptor)` / `register_inbound_peer(node, conn)` (C8) -- the
  off-tick inbound-accept seam. The daemon detaches the acceptor + listener into
  an owned, `'static` `InboundAcceptor`, spawns `InboundAcceptor::accept` (which
  runs the FULL handshake -- TLS included -- to completion, bounded by the
  transport's own `handshake_timeout`, not the loop tick), then reattaches +
  folds the peer in. This is the single-scheduler-friendly take on
  `erly-node-tokio`'s `accept_handshake`/`complete` split: the handshake I/O runs
  on a task while the loop keeps driving reductions + the net-tick. The fix for
  the G1 finding that a multi-round-trip TLS handshake could not complete inside
  the prior 1ms-per-tick `accept_loop` budget. The node's registered identity is
  cached (set at `listen`, cleared at `stop_listening`) so `local_identity`'s
  send-path resolution keeps working while the listener is detached.

The continuous accept *loop* (`accept_loop`, folding `accept_one` results into a
unified multi-peer pool alongside outbound `DistClient` connections) is C3; C2
ships the single-accept primitive and the held registration. `accept_loop` bounds
the whole handshake with its per-call timeout, so it is unsuitable for a TLS
handshake under a tight per-tick budget -- the daemon uses the C8 off-tick
`detach_acceptor`/`InboundAcceptor::accept` path instead.

### pg-scope wiring (C7 + ERLY-4 cross-node convergence)

The coordinator optionally owns a `dreamvm-host-runtime` pg host and drives its
cross-node lifecycle and protocol I/O (downward L9 -> L8):

- `DreamNode::attach_pg_host(handle, outbound)` -- attach a supervised pg host's
  `PgHostHandle` plus its `PgOutboundEvents` receiver. After this, a peer joining
  the pool fires `peer_connected` (the host probes it with `discover`) and a
  peer's nodedown fires `peer_disconnected` (the host drops that peer's overlay
  contribution).
- `DreamNode::send_pg_protocol(peer, scope, term, from)` -- directed REG_SEND to
  the scope name on one peer; `broadcast` fans out to all. The transport the
  host's protocol messages ride.
- **Outbound capture re-emission (ERLY-4).** The host's *self-initiated*
  `discover` / `local_data` / `update` sends are produced inside its Mode-A erly
  node (no peer transport) and would otherwise be dropped. The host task
  captures them (erly `Node::enable_outbound_capture`) and surfaces them as
  `PgOutbound`s; the coordinator drains the `PgOutboundEvents` receiver in its
  drive paths (`connect` / `accept_one` / `accept_loop` / `poll_all`,
  `flush_pg_outbound`) and re-emits each as a REG_SEND to the scope name on the
  peer. This is the leg that closes the two-live-node convergence loop
  (`tests/pg_cross_node_convergence.rs`).

### Added at v0.5 C3 (unified multi-peer cluster pool + accept loop)

The coordinator now holds ONE pool keyed by node name that merges
inbound-accepted and outbound-dialed peers; C2's separate `accepted` (server)
and `connections` (client) maps collapse into it. Direction is a per-peer
attribute, not a routing distinction:

- The pool is `HashMap<String, PooledPeer>` where `PooledPeer` wraps the
  established `dreamvm-distribution::PeerConnection` plus a `PeerDirection`
  (`Inbound` / `Outbound`). Routing is direction-blind (both drive the same
  `router::route_message` path via `PeerConnection::poll`).
- `DreamNode::accept_loop(max, idle_timeout)` -- the continuous accept loop:
  repeatedly drives the L8 single-accept primitive
  (`DistServer::accept_peer[_with_timeout]`) and folds each peer into the pool
  tagged `Inbound`. Bounded by `max` accepts and/or an `idle_timeout` per accept.
  The loop lives at L9 (the coordinator owns execution); `dreamvm-distribution`
  (L8) stays a pure wire crate with no loop.
- `DreamNode::connect` now folds the outbound peer into the same pool tagged
  `Outbound` (via the coordinator's `DistClient` dialer's `connect_peer`).
- `DreamNode::poll_all` drives EVERY pool peer in one step (collapsing C2's
  `poll_all` + `poll_accepted`).
- `DreamNode::nodes()` (visible: peers that negotiated `DFLAG_PUBLISHED`) /
  `nodes_connected()` (visible + hidden) enumerate the pool;
  `nodes_with_ids()` / `nodes_hidden_with_ids()` return `(name, connection_id)`
  pairs for use by the BIF layer's `erlang:nodes/2` `connection_id` key;
  `peer_direction(name)` exposes a peer's `PeerDirection`.
- Each `PooledPeer` carries a `connection_id: u64` field assigned from a
  VM-global atomic counter (`NEXT_CONNECTION_ID`) on every `fold_peer` call,
  matching OTP's `erts_find_or_insert_dist_entry` counter semantics (#cc-2).
- `DreamNode::broadcast(to_name, msg, from)` -- fan a term out to a registered
  name on every pool peer (the thin "for each peer, route" surface D2's
  cross-node hot-reload 2PC consumes; C3 ships the fan-out only, not the 2PC).
- C4 nodedown seam: `poll_all` detects a closed/bad-frame peer (a `None` from
  `PeerConnection::poll`) and collects it for removal -- the hook point where C4
  will run per-peer link/monitor `DOWN`/exit fan-out before the entry leaves
  the pool.
- `with_visibility(true)` now also flips the dialer's `DFLAG_PUBLISHED` so an
  outbound peer negotiates visible when both sides are visible (a visible node
  advertises Published on initiator and acceptor handshakes alike).

### Added at v0.5 C4 (concurrent multi-peer drive + nodedown fan-out)

Two cohesive reworks of the drive loop, both centred on `poll_all`:

- **Concurrent multi-peer drive (G1 blocker).** C3's `poll_all` awaited peers
  SEQUENTIALLY. erly's `DistConnection::poll` blocks the inbound read for up to
  one tick interval (`net_ticktime / tick_intensity`, ~15 s by default) on a
  *quiet* peer, so one idle peer stalled the whole cycle and hid traffic on the
  others for up to a tick -- fatal for a live 3-node cluster. C4 splits the loop
  into two phases: a **concurrent gather** (`futures_util::future::join_all` over
  every peer's `PeerConnection::poll_events(POLL_READ_WINDOW)`, disjoint `&mut`
  borrows, no task spawning -- so no `'static`/`Send` requirement and the
  single-scheduler model is preserved) followed by a **sequential route** of the
  gathered events against the single `&mut ProcessTable`. Each peer's gather uses
  the new erly short-timeout `poll_with_timeout` (50 ms `POLL_READ_WINDOW`), so a
  quiet peer yields an empty slice quickly instead of blocking the join for a
  tick; an active peer's traffic surfaces within one window. Ticks and the
  dead-peer deadline are still serviced on every poll (erly clamps the window to
  the tick interval), so peers stay net-tick-alive as long as `poll_all` runs at
  least once per tick interval.
- **Peer-disconnect (nodedown) fan-out (crash-handling criterion).** The
  symmetric twin of `exit_local_process`'s reverse-exit hook. When a peer drops
  (`PeerConnection::route_events` reports a `NodeDownCause` from a
  `DistEvent::Closed` / fatal `BadFrame`, or the gather returns a transport
  `DistError::Connection`), `poll_all` runs `nodedown_fanout` before removing the
  pool entry: (1) walk the per-connection link table and deliver `Signal::Exit {
  reason: noconnection }` (link-propagated) to every local process linked across
  the dead peer; (2) walk the new per-connection *local-origin* monitor table
  (`PeerConnection::local_monitors`, recorded via `record_local_monitor`) and
  deliver `Signal::Down { reason: noconnection }` to every local process
  monitoring a remote pid on it; (3) deliver `{nodedown, Node}` (or `{nodedown,
  Node, Info}` with `{nodedown_reason, Reason}` for option-based subscriptions)
  to every `net_kernel:monitor_nodes` subscriber. Reason mapping mirrors OTP's
  nodedown taxonomy: `ConnectionClosed` / `SendNetTickFailed` -> `noconnection`,
  `NetTickTimeout` -> `net_tick_timeout`.
- **`net_kernel:monitor_nodes` subscriber set.** DREAM has no `net_kernel`
  process, so the coordinator (the L9 object that observes peer lifecycle) owns
  the subscriber set: `monitor_nodes(pid, with_info, want_reason)` /
  `demonitor_nodes(pid)`. C4 ships the `nodedown` delivery; the `nodeup` half is
  wired alongside the cluster-join path.
- **`record_local_monitor(target_node, ref, watcher, target)`** records that a
  local process monitors a remote pid over the connection to its node -- the
  connection-level state the cross-node `monitor/2` BIF surface populates and the
  nodedown fan-out consumes. The directional mirror of the inbound `MONITOR_P`
  recording (which feeds `dist_monitors`, the remote-watches-local table that
  drives the reverse `DOP_MONITOR_P_EXIT`).

### Added at v0.5 C5 (TLS distribution)

The node becomes a TLS-distribution node (`-proto_dist inet_tls` equivalent)
when configured with TLS material; routing, the pool, and the drive loop are
unchanged (the transport is selected one layer down in `dreamvm-distribution`):

- `DreamNode::with_tls(DistTlsConfig) -> Self` -- the plaintext-vs-TLS selector.
  Threads the cert/key/CA + verify posture in: `listen` then binds a TLS
  acceptor (`DistServer::with_tls`) and `connect` dials over TLS (it rebuilds the
  dialer onto the TLS path via `DistClient::with_tls`, preserving visibility). A
  peer presenting no / a wrong-CA certificate is rejected at the TLS handshake
  (mutual-TLS node auth), before the dist handshake. This is the seam B2 wires
  from `dream.toml`'s `[dist]` TLS section: B2 parses the paths + mode into a
  `DistTlsConfig` and calls `with_tls`.
- The held `listener` field is now a `DistListenerHandle` (the
  `dreamvm-distribution` enum wrapping a plaintext `DistListener` or a
  `TlsDistListener`), so `listen` / `listen_port` / `stop_listening` are
  transport-blind. The L9 lifecycle ownership of the listener (+ its EPMD
  registration) is unchanged from C2.
- Routing is fully transport-blind: `poll_all`, `broadcast`, `accept_loop`,
  `nodedown_fanout`, and `exit_local_process` drive a TLS peer and a plaintext
  peer through the identical `PeerConnection` surface. C5 adds no new routing
  code at L9 -- only the config + listener-handle threading.

### Added at v0.5 C4b (adopt the EPMD-assigned creation)

- `DreamNode::node_creation() -> u32` -- the creation EPMD assigned at `listen`
  time. erly's `bind` adopts the `ALIVE2_X_RESP` creation into the acceptor's
  handshake identity (so accepted connections advertise it and a peer embeds it
  in pids/refs minted for this node); this accessor reads it from the held
  `DistListenerHandle` (`DistListenerHandle::creation()`). Returns `0` before
  `listen` / on a non-distributed node, matching OTP's `nonode@nohost` creation.
  OTP analogue: `net_kernel:set_node(Node, Creation)` ->
  `erlang:setnode(Node, Creation)` after `erl_epmd:register_node/3`
  (`lib/kernel/src/net_kernel.erl`).

### Added at v0.5 C4c (resolve local pid/port/ref node + creation at encode time)

The G1-blocking C4b follow-up, now **resolved**. After C4b the handshake
advertised the EPMD-assigned creation N, but the `dreamvm-process` `PidGenerator`
mints local pids with node `nonode@nohost` + creation `0`, and erly's ETF encoder
writes a pid's stored node + creation verbatim -- so a local pid DREAM sent on the
wire (the `From` of a cross-node REG_SEND -- the G1 PubSub/Presence path) still
said `nonode@nohost` / `0` and a real OTP peer mis-routed replies/monitors/links.

- `DreamNode::local_identity() -> Option<LocalNodeIdentity>` (private) -- DREAM's
  `erts_this_node` stand-in. Builds a `dreamvm_distribution::LocalNodeIdentity`
  from `local_name` + `node_creation()` once `is_listening()`, `None` otherwise.
  The coordinator passes it down to the L8 send primitives
  (`PeerConnection::{send_term, send_reg, notify_local_exit}` gained an
  `Option<&LocalNodeIdentity>` parameter) at every send call (`send`, `send_reg`,
  `broadcast`, `send_pg_protocol`, `exit_local_process`). The L8 crate rewrites
  any pid/port/ref whose node is the boot sentinel `nonode@nohost` to the
  registered (node, creation) before erly serialises the frame. A clean L9 -> L8
  downward data flow; `dreamvm-process` is **not** touched (the resolution is a
  pure encode-time value rewrite, avoiding the in-flight B1b seam).
- Pre-registration (no `listen`): `local_identity()` is `None`, so local terms
  encode as `nonode@nohost` / `0` -- correct for a non-distributed node.
- OTP analogue: `external.c` `enc_internal_pid` writes `erts_this_node->sysname`
  / `->creation`; `erl_term.h` `_unchecked_internal_pid_node` -> `erts_this_node`.
  See `docs/crates/dreamvm-distribution.md` "v0.5 C4c" for the mechanism.

## BEAM-compat

- **Duplicate live connection to the same node.** When `connect` (or
  `accept_one`) folds a peer whose node name already has a live pool entry, DREAM
  *silently supersedes* the existing connection (the old `PooledPeer` is dropped,
  closing its socket). OTP's `net_kernel` instead *rejects* a second live
  connection to an already-connected node: the simultaneous-connect arbitration
  in `dist_util`/`net_kernel` (`setup`/`accept` with the
  `am_node`/nodeup bookkeeping) keeps the first established connection and tears
  down the loser, so a node never has two live connections to the same peer at
  once. DREAM's last-writer-wins is benign for the single-tenant C-chunk target
  (a duplicate connect is a caller bug, not adversarial) but is a known
  divergence; faithful simultaneous-connect arbitration is a later cluster-
  hardening item. OTP citation:
  `lib/kernel/src/net_kernel.erl` `up_pending`/`up_pending_nodedown` and
  `lib/kernel/src/dist_util.erl` simultaneous-connect resolution.

## Out of scope

### Out of domain

- **`net_kernel` Erlang process.** OTP's `net_kernel` is an Erlang-level
  process that manages the distribution. DREAM's `dreamvm-node` replaces it at
  the Rust level; running the actual OTP `net_kernel` module requires the code
  server and full OTP boot sequence to be robust enough to start it. v0.6-IN.
- **Cluster topology management.** Which nodes are connected, how the mesh
  forms, whether the cluster is fully connected. This is OTP-level logic in
  `net_kernel` and `global`; not a v0.3 concern.

### Deferred (with engineering reason)

- **Multi-peer connection pool** -- DONE at v0.5 C3. The coordinator owns a
  unified `HashMap<String, PooledPeer>` merging inbound-accepted and
  outbound-dialed peers (direction is a per-peer attribute); `accept_loop`
  folds inbound peers in, `connect` folds outbound peers in, `poll_all` drives
  them all, and `nodes` / `nodes_connected` / `broadcast` operate over the pool.
  See "Added at v0.5 C3" above.
- **Visible-node mode (EPMD-server registration + inbound acceptor)** -- DONE at
  v0.5 C2. `DreamNode::listen` binds an acceptor and registers with EPMD
  (`ALIVE2_REQ`); the held `DistListener` keeps the registration alive for node
  lifetime; `with_visibility(true)` advertises `DFLAG_PUBLISHED`; `accept_one`
  completes one inbound handshake. See "Added at v0.5 C2" above. The continuous
  accept loop + unified multi-peer pool remains C3.
- **Node-down signal fan-out (peer disconnect)** -- DONE at v0.5 C4. On peer
  disconnect, `poll_all` runs `nodedown_fanout` before dropping the pool entry:
  `Signal::Exit { reason: noconnection }` to every local process linked across
  the dead peer (link table), `Signal::Down { reason: noconnection }` to every
  local process monitoring a remote pid on it (the new `local_monitors` table),
  and `{nodedown, Node}` to `monitor_nodes` subscribers. The symmetric twin of
  the `exit_local_process` reverse-exit hook. See "Added at v0.5 C4" above.
- **Cross-node monitor `{alias, demonitor}` semantics.** Engineering reason:
  needs the alias table from F1's deferred `monitor/3 alias` work. v0.6-IN.
- **`erlang:node/0`, `erlang:nodes/0-1` BIFs.** Still gaps. These require
  the BIF surface to be wired to `DreamNode`. v0.6-IN (BEAM-compat).
- **`erlang:set_cookie/1-2`, `erlang:get_cookie/0-1` BIFs.** Still gaps.
  Same wiring requirement. v0.6-IN (BEAM-compat).
- **`erlang:disconnect_node/1` real implementation.** Returns `ignored` today
  because the BIF layer (layer 6) cannot reach the connection pool. Requires a
  VM-wide connection handle threaded from the CLI boot path to the BIF table.
  Design: `Arc<Mutex<Option<DreamNodeHandle>>>` registered at boot; BIF acquires
  lock and calls `DreamNode::disconnect(peer).await` via an async BIF trap. See
  `dreamvm-bif-erlang/src/lifecycle.rs` for the current stub and the full
  engineering reason. v0.6-IN.
- **Full IO group-leader routing.** `DOP_GROUP_LEADER` is now wired (v0.6 Chain D
  batch): a remote peer can update a local process's `group_leader` field. The
  full IO routing machinery -- forwarding IO requests to the group leader pid, the
  `user` process, distributed `io:format` output capture -- requires the `user`
  process to be built and the BIF surface for `io:put_chars` / `io:request` to be
  wired. Deferred to the Chain F / `user`-process work.

## Differential oracle (ADR 0008)

Distribution coordination has no separate xtask-generated oracle file (oracle
count = 0 static TOML entries). The OTP distribution protocol is the oracle
by construction: conformance is tested via actual round-trips against a pinned
OTP node and live private-EPMD peers. The `live_node` integration test covers
the coordinator + name-resolution round-trip; the broader suite
(`epmd_visible_node`, `multi_peer_pool`, `concurrent_drive`, `nodedown_fanout`,
`local_pid_wire_identity`, `pg_host_wiring`, `pg_cross_node_convergence`)
exercises EPMD-visible registration, the unified pool, concurrent drive,
nodedown fan-out, wire-identity resolution, and pg host wiring. This matches the
policy established in `dreamvm-distribution` and is documented in the
crate-level `lib.rs` doc. No oracle gap: these live round-trip tests are the
correct coverage instrument for a transport-level crate whose observable
protocol consists of non-reproducible nonces and port assignments.

## Definition of done

- [x] `DreamNode::start` constructs the coordinator (no live peers at start).
- [x] `DreamNode::connect` delegates to `DistClient` (EPMD lookup + handshake).
- [x] `DreamNode::poll_all` drives the receive loop and routes incoming events.
- [x] REG_SEND resolves against `ProcessTable`'s name table in the dist router.
- [x] `DreamNode::push_signal` pushes typed signals and populates wakeups.
- [x] `DreamNode::send` encodes and sends outbound messages.
- [x] `DreamNode::exit_local_process` drives the reverse `DOP_EXIT` /
      `DOP_MONITOR_P_EXIT` on local process exit.
- [x] (v0.5 C2) `DreamNode::listen` registers with EPMD (`ALIVE2_REQ`) and holds
      the `DistListener` (and its `EpmdRegistration`) for node lifetime; the L9
      coordinator owns the lifecycle, `dreamvm-distribution` stays a data-only L8
      wire crate.
- [x] (v0.5 C2) `with_visibility(true)` advertises `DFLAG_PUBLISHED`;
      `accept_one` completes one inbound acceptor handshake; `stop_listening`
      deregisters.
- [x] (v0.5 C2) Real-EPMD round-trip test (`tests/epmd_visible_node.rs`):
      `listen` registers DREAM with a live private `epmd`, `port_please` resolves
      the registered port, `stop_listening` deregisters; a full
      peer-discovers-via-EPMD-then-connects round-trip drives the acceptor
      handshake to completion. Self-skips when `epmd` is absent.
- [x] (v0.5 C3) Unified multi-peer pool: inbound-accepted + outbound-dialed
      peers fold into one `HashMap<String, PooledPeer>` keyed by node name, each
      tagged with `PeerDirection`; C2's separate `accepted`/`connections` maps
      collapse into it.
- [x] (v0.5 C3) `accept_loop(max, idle_timeout)` continuously accepts inbound
      peers into the pool over the L8 single-accept primitive; the loop lives at
      L9, `dreamvm-distribution` stays a loop-free L8 wire crate.
- [x] (v0.5 C3) `poll_all` drives every pool peer in one step (collapsing C2's
      `poll_all` + `poll_accepted`); `nodes()` / `nodes_connected()` enumerate
      visible vs all; `peer_direction(name)` exposes direction.
- [x] (v0.5 C3) `broadcast(to_name, msg, from)` fan-out over the pool (the D2
      cross-node hot-reload seam; fan-out only, no 2PC).
- [x] (v0.5 C3) C4 nodedown seam: `poll_all` collects closed/errored peers for
      removal -- the hook point C4 extends with per-peer link/monitor fan-out.
- [x] (v0.5 C3) Real-EPMD multi-peer test (`tests/multi_peer_pool.rs`): DREAM
      accepts 2 inbound erly initiators AND dials 1 outbound erly peer, holds all
      three in the unified pool simultaneously, asserts `nodes()` /
      `nodes_connected()` membership + per-peer direction, and routes a message
      to/from each via one `poll_all`. Self-skips when `epmd` is absent.
- [x] (v0.5 C4) Concurrent drive: `poll_all` gathers every peer's events
      concurrently (`join_all` over `poll_events(POLL_READ_WINDOW)`), then routes
      sequentially; a quiet peer no longer stalls delivery on an active one.
- [x] (v0.5 C4) Nodedown fan-out: `poll_all` delivers `Signal::Exit { reason:
      noconnection }` to local linkers, `Signal::Down { reason: noconnection }`
      to local origin monitors (`local_monitors` table + `record_local_monitor`),
      and `{nodedown, Node[, Info]}` to `monitor_nodes` subscribers, before the
      dead peer leaves the pool. Reason mapping: ConnectionClosed /
      SendNetTickFailed -> noconnection; NetTickTimeout -> net_tick_timeout.
- [x] (v0.5 C4) `monitor_nodes` / `demonitor_nodes` subscriber surface on the
      coordinator (DREAM has no `net_kernel` process).
- [x] (v0.5 C4) Real-socket concurrent-drive test
      (`tests/concurrent_drive.rs`): a quiet + an active inbound peer; the active
      peer's SEND is delivered well under the ~15 s tick interval (would catch
      the C3 sequential stall). Self-skips when `epmd` is absent.
- [x] (v0.5 C4) Real-socket nodedown test (`tests/nodedown_fanout.rs`): a local
      process linked to / monitoring a remote pid + a `monitor_nodes` subscriber;
      drop the peer (socket close); assert the link exit / DOWN carry
      `noconnection` and the subscriber gets `{nodedown, Node}`. Self-skips when
      `epmd` is absent.
- [x] (v0.5 C5) `DreamNode::with_tls(DistTlsConfig)` threads the cert/key/CA +
      verify mode so `listen` binds a TLS acceptor and `connect` dials over TLS
      (mutual-TLS node auth); the held listener is a `DistListenerHandle`
      (plaintext or TLS); routing/pool/drive are transport-blind. The TLS dist
      round-trip + bad-cert rejection are covered by
      `dreamvm-distribution`'s `tests/tls_dist.rs` (the transport-level tests);
      the node-level threading is exercised by the build + the existing
      coordinator tests (transport-blind, unchanged).
- [x] (v0.5 C4b) `DreamNode::node_creation()` returns the EPMD-assigned creation
      after `listen` (`0` before). Real-epmd test
      (`tests/epmd_visible_node.rs` `listen_adopts_epmd_creation_observed_by_peer`):
      `node_creation()` is non-placeholder after `listen`, and an erly initiator
      connecting to DREAM observes it as `peer().creation` on the wire. Self-skips
      without `epmd`.
- [x] (v0.5 C4c) `DreamNode::local_identity()` threads the registered node +
      EPMD-assigned creation into the L8 send primitives so a locally-minted pid
      (node `nonode@nohost` / creation 0 from the `PidGenerator`) is resolved to
      the registered identity at wire-encode time. Real-epmd wire test
      (`tests/local_pid_wire_identity.rs`): `registered_local_pid_resolves_on_wire`
      -- an erly peer observes DREAM's REG_SEND `From` with the registered node +
      creation N on the wire; `pre_registration_local_pid_stays_nonode` -- an
      unregistered DREAM node leaves the `From` at `nonode@nohost` / 0. Self-skips
      without `epmd`. `dreamvm-process` is NOT touched (encode-time value rewrite;
      see "Added at v0.5 C4c").
- [x] `ERL_DIST_PORT` no-EPMD mode, both directions: `with_erl_dist_port(Some(p))`
      makes `listen` pick `DistServer::bind_without_epmd` (fixed-port bind, no EPMD
      registration) and `connect` dial `peer_host:ERL_DIST_PORT` directly (no
      `port_please`). The daemon boot path skips the embedded-EPMD bring-up in
      this mode. Tested in `tests/erl_dist_port_bypass.rs`:
      `two_dream_nodes_connect_without_epmd` (two nodes handshake with no EPMD
      anywhere), `daemon_serve_loop_accepts_epmd_less_inbound_on_fixed_port`
      (the daemon serve-loop accept primitive -- `detach_acceptor` ->
      `InboundAcceptor::accept` -> `register_inbound_peer` -- accepts an
      epmd-less inbound handshake on a caller-chosen FIXED port and routes an
      inbound `DOP_SEND` into a local mailbox), and
      `epmd_path_not_regressed_without_erl_dist_port` (the standard EPMD path is
      unchanged). NB: `ERL_DIST_PORT` is a DREAM fixed-port container mode, not a
      native OTP 29 env var; OTP's own EPMD-less path is the pluggable
      `-epmd_module` (see `dreamvm-distribution.md`). The wire handshake is
      identical to the EPMD path, so this is an additive extension.
- [x] Scope doc at `Status: ready` with release-readiness checklist clean.
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).

## Runtime accounting ownership

The embedding composition root supplies `DreamNode::with_io_accounting` with
the scheduler VM's handle before the node listens or connects. The node passes
that handle to its distribution client and server; established transports keep
explicit clones for off-thread traffic observation.

## Performance budget

- **Signal routing**: O(1) per signal (name table lookup + mailbox push);
  negligible vs. network latency.
- **Benchmarks**: routing throughput as part of the distribution integration
  test (v0.4).

## Test strategy

- **Unit tests (in lib)**: `DreamNode::start` validity, signal push (live pid
  returns true + wakeup, dead pid returns false), signal drainability (Exit,
  Down), `exit_local_process` (process removed; local link receives the exit
  signal), `send` to an unconnected peer returns `NoConnection`, `disconnect`
  of an unknown peer is a no-op, connection state queries, `poll_all` with no
  peers; (C3) empty-pool `nodes()`/`nodes_connected()`, `peer_direction` is
  `None` when unconnected, `accept_one`/`accept_loop` before `listen` is
  `NotListening`, `broadcast` over an empty pool sends to zero peers.
- **Integration test**: `tests/live_node.rs` (gated behind `TEST_ERL_SNAME`
  env-var; self-skips on headless CI hosts). Exercises the coordinator wiring against a
  real OTP peer: connect through the pool, register a local `echo` name in the
  shared `ProcessTable`, drive `poll_all`, and confirm an inbound REG_SEND
  resolves and delivers. The distribution-crate `live_node` covers the
  handshake half; this covers the coordinator + name-resolution half.
- **Visible-node EPMD round-trip (v0.5 C2)**: `tests/epmd_visible_node.rs` runs a
  real private `epmd` (from the pinned OTP) and asserts `DreamNode::listen`
  registers a discoverable node (`port_please` resolves the port),
  `stop_listening` deregisters, and a peer discovers DREAM via EPMD then connects
  with `accept_one` completing the handshake. Self-skips when `epmd` is absent on
  PATH (headless CI never fails on it).
- **Multi-peer pool (v0.5 C3)**: `tests/multi_peer_pool.rs` runs a real private
  `epmd` and has DREAM accept 2 inbound erly initiators via `accept_loop` AND
  dial 1 outbound erly peer, holding all three in the unified pool at once. It
  asserts pool membership (`connection_count` == 3), `nodes_connected()` lists
  all three, `nodes()` lists exactly the peers that negotiated `DFLAG_PUBLISHED`,
  per-peer `PeerDirection` is correct, and a message routes from each inbound
  peer (one `poll_all` drives them all) plus out to the outbound peer. Self-skips
  when `epmd` is absent.
- **Concurrent drive (v0.5 C4)**: `tests/concurrent_drive.rs` runs a real
  private `epmd` and has DREAM accept a *quiet* inbound peer (connects, never
  sends) and an *active* one (sends a SEND). It asserts a single `poll_all`
  (wrapped in an outer timeout far below the ~15 s tick interval) delivers the
  active peer's message while the quiet peer is idle. Under the C3 sequential
  drive, polling the quiet peer first would block ~15 s and the timeout would
  fire -- so this both proves the concurrent fix and would have caught the C3
  stall. Self-skips when `epmd` is absent.
- **Nodedown fan-out (v0.5 C4)**: `tests/nodedown_fanout.rs` runs a real private
  `epmd`; a local process is linked to a remote pid (inbound `DOP_LINK`) and
  another monitors a remote pid (`record_local_monitor`), with a third
  subscribed via `monitor_nodes`. Dropping the peer (closing the erly
  initiator's socket -> EOF) and draining `poll_all` asserts the link exit and
  the DOWN both carry `noconnection` and the subscriber receives `{nodedown,
  Node}`. Self-skips when `epmd` is absent. Unit tests in `node.rs` cover the
  `monitor_nodes` subscriber bookkeeping (idempotent subscribe, demonitor) and
  the `{nodedown, Node}` / `{nodedown, Node, Info}` message shapes + reason
  mapping independently of a live socket.
- **Daemon-path spawn-reply monitor wiring (v0.6 dist follow-up)**:
  `tests/daemon_spawn_reply_monitor.rs` runs a real private `epmd`; DREAM
  accepts one inbound erly initiator into the pool, then drives the
  daemon's `DreamNode::send_spawn_reply(.., monitor_setup = true)` path
  directly (the call `flush_pending_dist_spawn_req_replies` makes). It
  asserts (1) the initiator observes the SPAWN_REPLY with flag bit 1
  (`ERTS_DIST_SPAWN_FLAG_MONITOR`) set + bit 0 clear, and (2) the
  locally-spawned child's exit (`exit_local_process`) fires a
  `DOP_MONITOR_P_EXIT` to the remote watcher -- proving `send_spawn_reply`
  recorded the `(spawn_ref, child, watcher)` triple in the connection's
  `dist_monitors` (which `notify_local_exit` drains). A `[link, monitor]`
  variant asserts both reply flag bits ride one reply. This is the daemon
  mirror of the single-peer `route_events` monitor wiring; the
  `dist_links` daemon path was already covered. Self-skips when `epmd` is
  absent.
- **Shared EPMD harness**: the private-`epmd` daemon harness (`EpmdGuard`,
  `free_port`, `otp_command`, `epmd_available`, `initiator_identity`) lives in
  the dedicated `dreamvm-test-epmd` dev-dependency, shared by `epmd_visible_node`,
  `multi_peer_pool`, `concurrent_drive`, `nodedown_fanout`,
  `daemon_spawn_reply_monitor`, and the pg-wiring tests. This replaced the earlier per-crate `tests/common/mod.rs` duplicate (the
  C2 review flagged the per-file duplication; the follow-up extracted the harness
  into a shared crate so `dreamvm-node` and `dreamvm-distribution` consume one
  copy).
- **Differential oracle**: N/A (protocol conformance tested via live round-trips
  against OTP peers + private EPMD; documented in `lib.rs`).

## Runtime stance

Async (tokio); built on `dreamvm-distribution` which wraps `erly-erldist-tokio`.
Layer-9 crate (post-mortem #7 restructure; moved from 8); depends on
`dreamvm-distribution` (layer 8, downward), `dreamvm-process` (layer 6),
`dreamvm-mailbox` (layer 5). Per ADR 0002.

## Dependencies

- `dreamvm-term` (path dep) -- `Term`, `Pid`, `AtomIndex` for routing.
- `dreamvm-mailbox` (path dep) -- message delivery to process mailboxes.
- `dreamvm-process` (path dep) -- process registry; signal queue push.
- `dreamvm-distribution` (path dep, same-layer DAG) -- per-peer dist client +
  server, the `DistTransport` / `DistListenerHandle` transport enums, and the
  `DistTlsConfig` the node threads in for TLS dist (v0.5 C5).
- `dreamvm-atom-table` (path dep) -- shared atom table.
- `dreamvm-error` (path dep) -- workspace error utilities.
- `dreamvm-resources` (path dep) -- term/resource types used on the routing path.
- `dreamvm-host-runtime` (path dep, downward 9 -> 8) -- the L9 -> L8 peer-lifecycle
  wiring into the pg host (peer_connected -> discover; nodedown -> remote-view
  removal). Optional: a node with no pg host leaves the handle `None` (v0.5 C7).
- `erly-node-tokio` (workspace dep) -- peer-connection lifecycle types.
- `erly-erldist-tokio` (workspace dep) -- the `DFlag` set the coordinator reads
  for `nodes/0` visibility. (The held listener moved to
  `dreamvm-distribution::DistListenerHandle` at v0.5 C5, so the coordinator no
  longer names `DistListener` directly.)
- `erly-symbols` (workspace dep) -- `NodeName`, `Atom`, `Pid`, `Ref`.
- `tokio` (workspace dep) -- async runtime.
- `thiserror` (workspace dep) -- `NodeCoordError` derive.
- `tracing` (workspace dep) -- routing-path diagnostics.
- `futures-util` (workspace dep) -- `join_all` for the concurrent multi-peer
  drive in `poll_all` (v0.5 C4).

Dev-dependencies:

- `dreamvm-test-epmd` (dev-dep) -- shared private-EPMD harness (`EpmdGuard` +
  initiator helpers); replaced the per-crate `tests/common/mod.rs` duplicate.
- `dreamvm-distribution` (dev-dep) -- `apply_events_to_table` for tests that
  drain the dist inbox after `poll_all` (inbox-based routing).
- `erly-epmd-tokio` (dev-dep, v0.5 C2) -- EPMD client for the visible-node
  round-trip test (`port_please` assertions).
- `erly-etf` (dev-dep) -- the erly initiators dialing DREAM build inbound SEND
  payloads as `erly_etf::Term`.
- `dreamvm-bif-pg`, `dreamvm-rust-process` (dev-deps, v0.5 C7) -- the pg host
  <-> node wiring test: host-side BIF dispatch + the supervised host process
  driven through the scheduler's `RustProcessHost`.
- `dreamvm-test` (dev-dep) -- hosts the OTP compiler used to build the small
  custom `epmd_module` callback in its integration test. The compiler output
  is test setup; distribution callback behavior is the subject.

## Open questions

Resolved at C2:
- **tokio runtime ownership**: `DreamNode` does not own a tokio runtime; it
  delegates to `DistClient::poll_all` which is async. The caller must provide
  the runtime context. This matches the pattern established in
  `dreamvm-distribution` (no internal runtime; the scheduler provides the
  runtime at v0.3).
- **Process registry for REG_SEND**: lives in `dreamvm-process::ProcessTable`,
  shared with the `erlang:register/2` BIF surface. The distribution router
  resolves inbound REG_SEND against it directly. An earlier C2 iteration kept a
  separate `RegisteredNames` table in `dreamvm-node`; once the distribution
  crate wired REG_SEND to `ProcessTable::whereis_name` that node-local table
  became a disconnected fork that the wire path never consulted, so it was
  removed (pre-1.0 dead-variant deletion; never fork the authoritative table).
