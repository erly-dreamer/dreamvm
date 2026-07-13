# dreamvm-distribution

Status: ready
Milestone: v0.3; v0.4 (P2 bignum wire format; C3 RPC deferred); post-v0.4 audit
  (DFLAG_V4_NC, UNLINK_ID, DOP_EXIT link semantics, MONITOR_P, REG_SEND, oracle);
  v0.5 C1 (inbound acceptor + handshake-as-receiver);
  v0.5 C2 (EPMD registration + visible-node mode);
  v0.5 C3 (per-peer pool primitives: connect_peer / accept_peer +
  PeerConnection drive/send surface for the node coordinator's unified pool);
  v0.5 C4 (split poll into gather/route + per-connection local-origin monitor
  table + NodeDownCause for the coordinator's concurrent drive + nodedown fan-out);
  v0.5 C5 (TLS distribution transport: DistTransport enum wrapping plaintext +
  TLS connections, DistTlsConfig + plaintext-vs-TLS selector on client/server,
  mTLS node auth via erly-erldist-tls-tokio);
  v0.5 C4b (adopt EPMD-assigned creation into the node identity:
  DistListenerHandle::creation accessor; resolves the C2 placeholder boundary
  via an erly bind-adoption fix);
  v0.5 C4c (resolve a local pid/port/ref's node + creation from the registered
  node identity at wire-encode time -- the OTP erts_this_node model: LocalNodeIdentity
  + the Option<&LocalNodeIdentity> param on the PeerConnection send primitives)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`; stays at 8 -- pure wire-format, no execution loop)

## What this crate is

DREAM's Erlang distribution wire layer: it connects a DREAM node to remote
BEAM (or DREAM) nodes using the Erlang Distribution Protocol. v0.3-v0.4 shipped
the initiator half (`DistClient::connect`): DREAM dials a remote node and runs
the initiator-side handshake (the DIST_HDR + control messages). v0.5 C1 adds the
symmetric acceptor half (`DistServer`): DREAM binds a TCP listener and runs the
*receiver* side of the handshake for an incoming connection, producing an
established peer connection that drives the same inbound control-message router
as a dialed peer. Built on the erly distribution crates: `erly-erldist-tokio`
for the distribution channel (initiator `connect`/`connect_at`, acceptor
`bind`/`DistListener`/`accept_handshake`), `erly-epmd-tokio` for EPMD
interaction, and `erly-rpc-tokio` for the RPC call/reply protocol (consumed at C3).

C1 shipped acceptor + receiver-handshake only. v0.5 C2 makes DREAM a *visible,
EPMD-registered* node: `DistServer::bind` now calls erly's public `bind` (which
performs the `ALIVE2_REQ` registration), replacing C1's `bind_without_epmd`
(`#[doc(hidden)]`, "not for production"). The returned `DistListener` *holds* the
`EpmdRegistration` for its lifetime, so a peer doing `port_please` /
`net_adm:ping` resolves DREAM's listen port. Visibility is configurable via
`DistServer::with_visibility`/`with_epmd` (`DFLAG_PUBLISHED` -> listed in
`nodes/0`); hidden is the conservative default but still registers with EPMD.
C2 still stops short of the accept-*loop* / multi-peer pool lifecycle plus the
reverse-exit hook on local process death (the node coordinator's job -- C3 /
`dreamvm-node`): `bind` / `accept_one` / `poll_all` remain the data-only
primitives the coordinator composes, so this layer-8 wire crate owns no
execution loop. The `DistListener` (and its EPMD registration) is held by the
L9 coordinator (`dreamvm-node`) for the node's lifetime.

`accept_peer` runs the full receiver handshake (TLS, if configured, then the
dist acceptor handshake) to completion; `accept_peer_with_timeout` wraps the
*whole* thing in a `time::timeout`, so a short timeout cancels a TLS handshake
mid-flight. Driving an inbound handshake *off* a tight per-tick budget (so a
multi-round-trip TLS handshake completes) is the L9 coordinator's concern, not
this wire crate's: `dreamvm-node`'s C8 `detach_acceptor` /
`InboundAcceptor::accept` moves the listener onto the caller's own task and calls
the untimed `accept_peer` there. This crate stays the data-only primitive.

### Design background

Erlang distribution (`erts/emulator/beam/dist.c`, `erts/emulator/beam/erl_dflags.h`)
is the wire protocol that connects BEAM nodes. The handshake sequence: connect TCP,
exchange `send_name` / `recv_status` / `recv_challenge` / `send_challenge_reply` /
`recv_challenge_ack` (the auth challenge using the shared cookie). After handshake,
distribution messages flow as `DIST_HDR` + ETF-encoded control messages (SEND, REG_SEND,
LINK, MONITOR, EXIT, etc.). EPMD (Erlang Port Mapper Daemon) is the name registry
that maps node names to TCP ports.

The erly crates (`erly-erldist-tokio`, `erly-epmd-tokio`, `erly-rpc-tokio`) encapsulate
the protocol details; DREAM's `dreamvm-distribution` wraps them with DREAM-specific
term encoding/decoding and routes incoming control messages to `dreamvm-mailbox` /
`dreamvm-process` via the `dreamvm-node` coordinator.

## Scope

- EPMD client: resolve a remote node's distribution port via `erly-epmd-tokio`.
- Outbound distribution connection: dial a named remote node, complete the
  authentication handshake.
- Distribution handshake using the DREAM node cookie (BEAM-compatible shared secret).
- Incoming control message decode: SEND, REG_SEND, MONITOR_P (pid + name targets),
  DEMONITOR_P (pid + name targets), EXIT2, LINK, UNLINK, GROUP_LEADER, and the
  op-37 `ALTACT_SIG_SEND` exit signals to pid / name / alias targets (the subset
  required for v0.3-v0.6 OTP distribution). v0.6 Chain D batch adds: GROUP_LEADER
  wired to `Signal::SetGroupLeader`; MONITOR_P name-target resolved via
  `whereis_name`; exit-reason validation substituting `{error, malformed_reason}`
  for undecipherable peer reasons. v0.6 live-path name/alias resolution adds the
  `DistEvent::{RegExit, AliasExit, DemonitorPName}` variants + the name-target
  noproc reply naming the watched name (see the ALTACT_SIG_SEND and MONITOR_P
  entries below).
- Outgoing control message encode: SEND, REG_SEND. The DREAM `Term` handed to
  `dream_to_etf` for an outbound SEND/REG_SEND/EXIT/SPAWN_REQUEST was parked on
  one of `ProcessTable`'s `pending_dist_*` queues during a BEAM slot and encoded
  by the daemon loop only afterward; under the `unsafe-arena` flip that term is
  detached off-heap + GC-rooted by the producer crates (`dreamvm-process` /
  `dreamvm-sched`, backlog §7) so the encode never reads a reclaimed arena cell
  (the dist-churn SIGSEGV). The encode path here is unchanged; the lifetime
  guarantee is upstream of the wire layer.
- `seq_trace` cross-node token propagation (observability O6): when a local
  process with an active `seq_trace` token sends to a remote pid / registered
  name, the token rides the dist wire as the trailing 5-tuple `{Flags, Label,
  Serial, Sender, LastCnt}` on the `_TT` control-message opcodes
  (`DOP_SEND_TT` op 12, `DOP_REG_SEND_TT` op 16, `DOP_SEND_SENDER_TT` op 23,
  `DOP_EXIT_TT` op 13). Encode via `SeqTraceToken::to_token_tuple` in
  `PeerConnection::send_term` / `send_reg`; decode via
  `SeqTraceToken::try_from_dist_term` on the inbound router path
  (`deliver_external_with_token`). Flag bits and field layout are OTP-exact
  (`erl_process.h:1443-1447` + `1811-1823`). The `_TT`-opcode mechanism is the
  BEAM-faithful carrier; OTP's standalone `DOP_SEQ_TRACE_TOKEN` (op 6) is unused
  in the modern protocol. `try_from_dist_term` decodes the wire `Sender` pid
  (index 3) into `SeqTraceToken::sender`, so the cross-node RECEIVE *event* on
  the destination node reports the originating process. The `seq_trace` *event*
  surface itself (`{seq_trace, ...}` messages to a system seq tracer) is out of
  this crate -- it LANDED in the trace BIF layer (`dreamvm-bif-erlang`'s
  `seq_trace.rs` + the `dreamvm-interp` send/receive hooks); the cross-node
  events fall out of this crate's token plumbing with no extra wiring.
- Encode-time local-node resolution (v0.5 C4c): a locally-minted pid/port/ref
  (node `nonode@nohost`, the `PidGenerator` boot sentinel) is rewritten to the
  registered node atom + EPMD-assigned creation before erly serialises an
  outbound frame -- DREAM's `erts_this_node` stand-in (`LocalNodeIdentity`,
  threaded from `dreamvm-node`). A non-registered node leaves local terms at
  `nonode@nohost` / `0`. The rewrite walks nested containers (tuples, lists,
  maps), a closure's creator pid + captured `free_vars` (NEW_FUN_EXT), and
  native-record field values, so a local pid nested anywhere in the payload --
  not just the top-level `From` -- is resolved, matching OTP's per-term
  `erts_this_node` resolution during `enc_term`.
- ETF-encoded term transport via `erly-etf` + `erly-erldist-tokio`.
- RPC support: `rpc:call/4` encoding and reply decode via `erly-rpc-tokio` (C3).
- v0.4 P2: bignum wire format. ETF `SMALL_BIG_EXT` (tag 110) +
  `LARGE_BIG_EXT` (tag 111) encode/decode for `Repr::BigInt(_)`. Sign
  byte + little-endian magnitude bytes per OTP `external.c` enc_big.
  i64 values outside i32 range now promote to `SMALL_BIG_EXT` on
  encode (previously truncated through `INTEGER_EXT`).

## Out of scope

### Out of domain

- (none specific to this layer beyond the items below)

### Deferred (with engineering reason)

- **TLS distribution -- DONE at v0.5 C5.** Erlang TLS-over-distribution
  (`-proto_dist inet_tls`) was a v0.5 concern per the acceptance test; v0.3-v0.4
  used plain TCP. C5 adds the TLS transport variant beside the plaintext path
  (the `DistTransport` enum wraps `erly-erldist-tokio::DistConnection` plaintext
  and `erly-erldist-tls-tokio::TlsDistConnection` TLS; `DistClient::with_tls` /
  `DistServer::with_tls` select it; mutual-TLS node auth comes from erly).
  `check_ip` peer-IP filtering is available in erly's `TlsAcceptOptions` but is
  left default-off in C5 (no DREAM config knob wires it yet, matching OTP's
  default); mTLS is the active gate. See "v0.5 C5: TLS distribution transport"
  below.

- **`ERL_DIST_PORT` no-EPMD distribution (both directions) -- DONE.** The OTP
  `-start_epmd false` + `ERL_DIST_PORT=<fixed port>` container mode
  (`net_kernel::start_protos_no_epmd/1`, OTP 23+): the node binds a fixed dist
  port and both dials and accepts peers with no EPMD registration or lookup.
  OUTBOUND landed first (`DistClient::connect_peer_at` dials
  `peer_host:ERL_DIST_PORT` directly). INBOUND is the acceptor half: `DistServer::
  bind_without_epmd` binds the fixed port and returns a `DistListenerHandle::
  PlainNoEpmd`/`TlsNoEpmd` (holds only the bound socket, never contacts EPMD);
  `accept` / `accept_with_timeout` on those arms drive the same receiver
  handshake as an EPMD-registered listener, so `router::route_message` and the
  per-connection link/monitor tables are transport- and registration-blind. The
  no-EPMD arms report the listen port via `listen_port()` and a fixed creation
  `1` (OTP's static `ERL_DIST_PORT` creation -- a fixed-port container is
  replaced, not restarted in place). The L9 lifecycle owner (`dreamvm-node`
  `listen`) picks `bind_without_epmd` when `erl_dist_port.is_some()`; the daemon
  boot path skips the embedded-EPMD bring-up entirely in that mode. Peer-port
  resolution follows the `ERL_DIST_PORT` convention (every node on the same fixed
  port, distinct hosts) rather than a `port_please`.
  **OTP framing (accuracy):** `ERL_DIST_PORT` is a DREAM fixed-port container
  mode, NOT a native OTP 29 env var -- OTP 29.0 has no `ERL_DIST_PORT` and no
  `net_kernel::start_protos_no_epmd/1` (the pre-existing citations for both
  across this crate, `dreamvm-node`, and `dreamvm-config` are wrong -- flagged
  for a follow-up correction). OTP's sanctioned EPMD-less mechanism is the
  pluggable `-epmd_module Mod` (`net_kernel:epmd_module/0`,
  `lib/kernel/src/net_kernel.erl:2509`) supplying `register_node/3` /
  `port_please/3` so ports resolve from a convention with no `epmd`. The wire
  handshake is byte-identical either way; only name/port resolution differs, so
  DREAM's fixed-port mode is an additive extension, not an OTP divergence.

- **Node-side reverse-signal hook on local process exit.** When a local
  process that a remote peer linked to or monitored exits, the peer must be
  told via `DOP_EXIT` / `DOP_MONITOR_P_EXIT`. The connection-level state to
  drive this lives in `PeerConnection::{dist_links, dist_monitors}` and the
  outbound messages are produced by `DistLinkTable::links_to_notify` /
  `DistMonitorTable::monitors_to_notify`. The *trigger* -- walking those tables
  when a local process exits and flushing the messages over the peer
  connection -- belongs in the node coordinator (`dreamvm-node::DreamNode`),
  which owns both the process exit lifecycle and the `DistClient` pool.
  Engineering reason: `dreamvm-distribution` is a pure layer-8 wire crate with
  no exit-lifecycle visibility; the hook cannot live here without inverting the
  layer dependency. The exact node-side hook: on `exit_process(pid, reason)`,
  for each `DistClient`/`PeerConnection`, call `links_to_notify(pid, reason)`
  and `monitors_to_notify(pid, reason)` and `conn.send(...)` each result, then
  drop the matching entries.
- **Node-side accept-loop + unified pool (C3)** -- the LOOP itself stays
  deferred to `dreamvm-node` (L9) by design; this crate ships the *primitives*
  C3 needs. The acceptor primitives (`DistServer::bind` / `accept_one` /
  `accept_peer[_with_timeout]` / `poll_all`) live here; v0.5 C2 wired EPMD
  registration into `bind`. C3 added `DistServer::accept_peer[_with_timeout]`
  and `DistClient::connect_peer`, which return an established `PeerConnection`
  *without* storing it (so the coordinator owns the single unified pool rather
  than two per-crate maps), plus the per-peer `PeerConnection::{poll, send_term,
  send_reg, notify_local_exit}` drive/send surface and `DistClient::set_visibility`
  (a visible node dials out visible). Engineering reason the loop stays out:
  `dreamvm-distribution` is a pure layer-8 wire crate with no execution loop and
  no upward deps; the accept *loop* lives in `dreamvm-node` (L9), which owns the
  held `DistListener` and iterates these primitives. `check-layers` confirms L8.
- **Distribution group leader -- DONE (v0.6 Chain D batch).** `DOP_GROUP_LEADER`
  (opcode 7) now wires through: `collect_dist_events` pushes
  `DistEvent::SetGroupLeader`; `apply_events_to_table` queues
  `Signal::SetGroupLeader`; `drain_signals` in the interpreter applies
  `process.group_leader = Some(new_leader)`. The full I/O routing machinery (the
  `user` process, remote IO group leader for `rpc:call` output capture) remains
  deferred: that requires the `user` process and `group_leader/2` to be wired to
  an actual IO device. See `dreamvm-node.md` deferred section.
- **Outbound cross-node exit/link/unlink -- DONE (v0.6 Gate-1 batch).** A
  2-daemon differential lane filed the gap that `erlang:exit(RemotePid,Reason)`,
  `erlang:link(RemotePid)` and `erlang:unlink(RemotePid)` only touched the local
  process table and never emitted the outbound dist op. INBOUND decode already
  existed; this closes the OUTBOUND half, mirroring the `DOP_MONITOR_P` wiring.
  The wire-emission surface lives here as
  `PeerConnection::{send_link, send_exit2, send_unlink}` (each calls the shared
  `erly-erldist` codec via `conn.send(DistMessage::{Link, Exit2, UnlinkId})`),
  with `DreamNode::{send_link, send_exit2, send_unlink}` (L9) wrapping them and
  the daemon's `flush_pending_dist_{links,exits,unlinks}` draining the
  `ProcessTable::pending_dist_{links,exits,unlinks}` queues the BIFs park.
  Wire shapes (verified against `erts/emulator/beam/dist.c`):
  `erts_dsig_send_link` -> `{DOP_LINK, Local, Remote}`;
  `erts_dsig_send_exit2` -> `{DOP_EXIT2, From, To, Reason}` (NOT
  link-propagated, no local bookkeeping);
  `erts_dsig_send_unlink` -> `{DOP_UNLINK_ID, Id, Local, Remote}` (OTP-23.1+
  async unlink-id protocol). Local-side bookkeeping mirrors OTP's
  `bif.c::link_opt` (is_external_pid branch): `link/1` records the local link
  half in `Process.links` AND the `(local, remote)` pair in the connection's
  `dist_links` table (so the reverse `DOP_EXIT` fires on the linker's later
  exit, and `noconnection` on nodedown); `unlink/1` keeps the link half until
  the peer's `DOP_UNLINK_ID_ACK` arrives, removing the `dist_links` entry on
  send. The inbound `DOP_UNLINK_ID_ACK` was also wired (it was previously
  dropped on the `collect_dist_events` path): `collect_dist_events` ->
  `DistEvent::UnlinkAck` -> `apply_events_to_table` / scheduler drain ->
  `Signal::UnlinkAck`, which clears the initiator's link half (replay-safe on
  the id; `erl_proc_sig_queue.c:6752`). Proof: `tests/outbound_exit_link.rs`
  round-trips each outbound op through the shared codec and feeds the decoded
  message back through the inbound handler, asserting the correct receiver
  signal + UNLINK_ID_ACK reply.

  **Live 2-daemon differential -- PINNED (the wire-codec residual is closed).**
  `dreamvm-acceptance/tests/dist_exit_link_e2e.rs` boots two real
  `dreamvm-cli daemon` OS processes loading the `dist_exit_link_drv` fixture and
  drives the live round-trips over `rpc:call` (n1 is the actor, acting on a pid
  hosted by n2), asserting each observable against the committed C BEAM oracle
  `fixtures/dist_exit_link/exit_link.oracle`
  (`sources/dist_exit_link_make_oracle.escript`, two real OTP `peer` nodes,
  pinned OTP 29.0.1). The differential surfaced one real DREAM divergence (see
  the residual below). Two outbound paths are pinned green vs C BEAM:
  - **exit2:** n1 `exit(TargetOnN2, kill)` -> the n2 target dies (the outbound
    `DOP_EXIT2` reaches the peer and kills the target).
  - **nodedown link-exit:** n1 holds a dist link to a n2 pid; n2 is `kill -9`'d
    -> n1 receives `{'EXIT', Target, noconnection}` (the outbound `DOP_LINK`
    recorded the link in n1's connection `dist_links`, and `nodedown_fanout` over
    `links_on_nodedown` synthesises the `noconnection` link-exit).

  Residuals:
  - The unreachable-peer path delivers a local `noconnection` link-exit for
    `link/1` (daemon-side) but leaves the inert local link half in place; exit/2
    to an unreachable peer is silently dropped (OTP-equivalent best-effort,
    `exit/2` always returns `true`).
  - **Remote-process-death link-exit back-propagation WIRED.** When a local
    process dies while a remote node holds a dist link to it, the reverse
    `{DOP_EXIT, DeadPid, RemoteLinker, Reason}` (the LINK-death op, NOT
    `DOP_EXIT2`) is now sent back. `dreamvm_process::ProcessTable::exit_process`
    parks a `PendingDistLinkExit { pid, reason }` on death; the daemon's
    `flush_pending_dist_link_exits` drains it through
    `DreamNode::flush_local_link_exit` -> `PeerConnection::notify_local_exit` ->
    `DistLinkTable::links_to_notify`, which fans the `DOP_EXIT` out over each
    peer's `dist_links` (the authoritative remote-linker set -- it holds the
    inbound-recorded link half even when the dying process's `proc.links` does
    not, e.g. a kill while a `Signal::Link` is still unprocessed). The intent is
    parked unconditionally because `exit_process` (scheduler layer) cannot see
    `dist_links`; the daemon flush is a no-op when the dead pid had no remote
    linker. C BEAM's `erts_proc_exit_handle_link` ->
    `erts_proc_sig_send_dist_link_exit` -> `erts_dsig_send_link_exit`
    (`dist.c:1745`) is the OTP counterpart. Proven by the in-process wire test
    `tests/outbound_exit_link.rs::
    local_death_emits_reverse_dop_exit_and_receiver_link_exits` (DOP_EXIT round-
    trips + the receiver delivers a link-propagated `Signal::Exit`) and the
    `dreamvm-process` `exit_process_queues_reverse_dop_exit_*` unit tests.
  - **Live 2-daemon e2e green.** `dist_remote_link_exit_propagation_matching_c_beam`
    is un-`#[ignore]`'d and passes: `kill_target/1` does `Pid ! {self_exit, boom}`
    with the target pid the test holds *over distribution* (its `creation` is the
    EPMD value), and the target dies as C BEAM does. This used to drop because n2's
    local process is keyed `creation=0` in `ProcessTable.processes` while the
    round-tripped pid carried the EPMD creation. Fixed at the DECODE BOUNDARY:
    `normalize_inbound_payload` (via `decode_inbound_payload` on every
    message/payload arm -- REG_SEND/rex here, and SPAWN_REQUEST args) strips a
    this-node pid's stamped creation back to `0` before the scheduler looks it up,
    so the round-tripped pid canonicalizes to the live local process everywhere
    (routing AND bytecode `!`). A genuinely-remote pid keeps its creation (real
    dist identity).

- **Distribution fragmentation send-side + full reassembly (`DOP_*_FRAG`,
  `DFLAG_FRAGMENTS`). DONE (#67).** erly-erldist now advertises
  `DFLAG_FRAGMENTS` in `DFlags::default()`, implements send-side fragmentation
  (bodies >64 KiB split into `DIST_FRAG_HEADER` + `DIST_FRAG_CONT` frames with
  `frag_id` counting down from N to 1), and reassembles inbound fragment
  sequences via a per-connection `HashMap<u64, FragmentBuffer>` keyed by
  `seq_id`. DREAM inherits both directions automatically through the erly path
  dependency. Large Phoenix Presence state (>64 KB) is now delivered correctly
  over the distribution layer. `PeerConnection::route_events` handles the
  (now-unused) `DistEvent::FragmentFrame` variant gracefully for the
  non-fragments-negotiated legacy case.
  OTP wire format: `erts/emulator/beam/external.h` (`DIST_FRAG_HEADER='E'`,
  `DIST_FRAG_CONT='F'`); `erts/emulator/beam/dist.h`
  (`DFLAG_FRAGMENTS=0x800000`, `ERTS_DIST_FRAGMENT_SIZE=64*1024`).

- **`DOP_SPAWN_REQUEST` / `DOP_SPAWN_REPLY` (opcodes 29-32). DONE.** Both
  directions are implemented: `collect_dist_events` maps `DistMessage::SpawnRequest`
  / `SpawnReply` to `DistEvent::SpawnRequest` / `SpawnReply`; `apply_events_to_table`
  applies the request via the shared `ProcessTable::apply_dist_spawn_request`
  (spawn child, record MFA intent + wire group leader, optionally link) and
  parks a `DOP_SPAWN_REPLY` in `ApplyOutcome::replies`; `DistClient::send_spawn_request`
  emits outbound `DOP_SPAWN_REQUEST` frames. The loopback acceptor test
  (`tests/loopback_acceptor.rs`) exercises the request/reply round-trip.
  **Remote-parent link arm (BEAM-compat fix):** the spawn-application no longer
  requires the remote requester in the local process table. The old path called
  `try_spawn_link(remote_parent, ...)`, which returns `Ok(None)` for a remote pid
  and rejected every `spawn_link(Node, M, F, A)` from a peer. The two SPAWN_REQUEST
  adapters (this crate's single-peer `apply_events_to_table` path and the sched
  inbox-drain path) now converge on `apply_dist_spawn_request`, which spawns
  unconditionally and records the remote parent in the child's link set; the reply
  carries `link_setup` (bit 0, `ERTS_DIST_SPAWN_FLAG_LINK`) when established. The
  reverse `DOP_EXIT` on the child's death is driven by the per-connection
  `dist_links` table: this path records the `(child, remote_parent)` pair from
  `ApplyOutcome::spawn_links`; the daemon path records it in `send_spawn_reply`.
  OTP: `erl_process.c:13061-13110` (`erts_link_external_create` /
  `erts_link_dist_insert` on `SPO_LINK`; reply `dsflags |= ERTS_DIST_SPAWN_FLAG_LINK`),
  `dist.h:185`.
  **Remote-watcher monitor arm.** The `monitor` option is the parallel of the
  link arm: the remote requester monitors the new local child.
  `collect_dist_events` extracts `SpawnOption::Monitor` into
  `DistEvent::SpawnRequest.monitor`; `apply_dist_spawn_request` records the
  requester in the child's `monitors_in` keyed on the spawn ref (so the child's
  exit walk emits a DOWN for the remote watcher) and reports `monitor_setup`.
  The reply carries `monitor_setup` (bit 1, `ERTS_DIST_SPAWN_FLAG_MONITOR`). The
  reverse `DOP_MONITOR_P_EXIT` is driven by the per-connection `dist_monitors`
  table -- `notify_local_exit` already drains it -- so the single-peer
  `route_events` path is fully wired end to end: it inserts the
  `(spawn_ref, child, remote_watcher)` triple from `ApplyOutcome::spawn_monitors`
  into `dist_monitors`. `[link, monitor]` together work (both bits set, both
  tables populated). OTP: `erl_process.c:13071-13083` (`erts_monitor_create` /
  `erts_monitor_dist_insert` on `SPO_MONITOR`), `:13099-13103` (reply
  `dsflags |= ERTS_DIST_SPAWN_FLAG_MONITOR`), `dist.h:186`.
  **Daemon-path monitor wiring is DONE.** The live daemon uses the inbox-drain +
  `DreamNode::send_spawn_reply` path (not `route_events`). The scheduler carries
  `monitor_setup` to `PendingDistSpawnReply.monitor_setup`; the daemon path now
  mirrors the link wiring exactly -- `DreamNode::send_spawn_reply` inserts the
  `(spawn_ref, child, remote_watcher)` triple into the peer connection's
  `dist_monitors` when `monitor_setup`, the `dreamvm-cli` flush passes
  `entry.monitor_setup`, and `PeerConnection::send_spawn_reply` encodes the reply
  flags as `u64::from(link_setup) | (u64::from(monitor_setup) << 1)` (the same
  encoding the single-peer `route_events` path uses). Child exit -> inbound
  `DOP_MONITOR_P_EXIT` on the daemon path falls out of the existing
  `notify_local_exit` `dist_monitors` drain. Covered by the `dreamvm-node`
  `daemon_spawn_reply_monitor` loopback test (red-before-green verified). A true
  2-node daemon differential remains the deferred backlog follow-up.
  **Arity-vs-arglist:** OTP does NOT cross-check the spawn-request `arity` against
  the arg-list length at the dist-receive layer (`dist.c:2918-2928` validates the
  MFA shape + that arity is a small only); a mismatch surfaces as a runtime
  `undef`/`badarity` in the spawned child when `apply(M, F, Args)` runs. DREAM
  matches this: `apply_dist_spawn_request` ignores `arity` and spawns with the
  args list. No dist-layer badarg is owed; correct as-is.

- **`DOP_ALIAS_SEND` (opcodes 33-34). DONE.** Wire-level alias delivery is
  implemented: `collect_dist_events` converts `DistMessage::AliasSend` to
  `DistEvent::AliasSend`; `apply_events_to_table` and
  `Scheduler::apply_dist_events` resolve the alias ref in
  `ProcessTable::alias_table` and deliver to the owning pid (or silent-drop if
  demonitored/unaliased). Legacy `route_message` updated identically. The alias
  registry itself (`erlang:alias/1`, `monitor/3` alias option) lives in the
  process-model; this crate consumes it read-only via the table lookup.

- **OTP-28+ `DOP_ALTACT_SIG_SEND` (opcode 37). DONE.** DREAM
  advertises `DFLAG_ALTACT_SIG` in `default_dflags()` (asserted by the
  handshake-flag unit tests), and the router decomposes op 37 into the existing
  `DistEvent` paths: message signals to a pid / name / alias map to `Send` /
  `RegSend` / `AliasSend`, and exit signals to a pid / name / alias map to
  `Exit` / `RegExit` / `AliasExit` (all EXIT2 semantics, `link_exit: false`).
  Both the inbox-driven (live node) path (`collect_dist_events` +
  `Scheduler::apply_dist_events`) and the legacy single-peer `route_message` /
  `apply_events_to_table` path resolve and deliver all three exit targets.
  The name/alias resolution for the inbox path is deferred to the scheduler
  drain (it owns the `ProcessTable`): `collect_dist_events` pushes
  `DistEvent::RegExit { name, from, reason }` / `AliasExit { alias, from,
  reason }` carrying the raw reason `Term`; the scheduler resolves `name` via
  `whereis_name` (drops if no live local pid -- OTP drops an ALTACT name-exit,
  NO noproc reply, `dist.c:2658-2666`) or the alias via `alias_table` (no-op
  if deregistered) and pushes a direct `Signal::Exit`. OTP:
  `dist.c:2649-2683` (`ERTS_DOP_ALTACT_SIG_FLG_NAME` -> `erts_whereis_name_to_id`
  then drop-if-not-internal-pid; `ERTS_DOP_ALTACT_SIG_FLG_ALIAS` keeps `to` a
  ref; `ERTS_DOP_ALTACT_SIG_FLG_EXIT` -> `erts_proc_sig_send_dist_exit`).

- **`DEMONITOR_P` name target on the live path. DONE.** `collect_dist_events`
  now pushes `DistEvent::DemonitorPName { name, ref }` for an atom-target
  `DEMONITOR_P` (previously returned `false` and dropped it); the scheduler
  drain resolves the name via `whereis_name` and removes the matching
  `monitors_in` entry on the named process (a no-op if the name does not
  resolve). The legacy `apply_events_to_table` path resolves it identically.
  OTP: `dist.c:2440-2456` (`is_atom(watched)` -> look up the name-keyed
  monitor by ref and delete it).

- **Name-target `MONITOR_P` noproc reply names the watched NAME on the live
  path. DONE (BEAM-compat fix).** A registered-name monitor from a peer to a
  non-existent name must reply `DOP_MONITOR_P_EXIT` whose `Watched` slot is the
  *name atom* (so the watcher's immediate `DOWN` is `{Name, Node}`), not a
  pid. The inbox-driven path previously parked a `NoprocReply` with a null
  sentinel pid and the daemon sent `MonitorTarget::Pid(null)` -- a wire
  divergence. `NoprocReply` now carries `watched_name: Option<String>`; the
  sched `MonitorPName` drain sets it for a name-target monitor, and
  `PeerConnection::send_monitor_p_exit_noproc` emits `MonitorTarget::Name(name)`
  in the `Watched` slot when present (pid for `None`). The legacy single-peer
  `route_message` path already did this; the live path now matches.
  OTP: `dist.c:2407` (`erts_dsig_send_m_exit(ctx, watcher, watched, ref,
  am_noproc)`, `watched` = the name atom from the `is_atom(watched)` branch at
  `dist.c:2367-2371`).

- **Auto-reconnect after `net_tick_timeout`. DONE.** `DreamNode::nodedown_fanout`
  records dropped nodes in `DreamNode::dropped_peers`. The daemon's periodic
  sweep (every 2 s) calls `DreamNode::reconnect_dropped` which re-dials any
  node in that set that is no longer in the pool. Both seed and non-seed peers
  (inbound-only connections) are covered. This approximates OTP `net_kernel`'s
  per-peer reconnect on `nodedown`.

- **Simultaneous-connect arbitration. DONE.** Implemented in `dreamvm-node`
  (`fold_peer` + `incoming_wins_simultaneous`): OTP's `MyNode > Node`
  lexicographic tiebreak -- the greater-named node keeps its outbound, the
  lesser-named node keeps its inbound. Both ends compute the same surviving link
  so no spurious nodedown fires. Tested in `dreamvm-node::node.rs`.

- **`strip_creation` stale-pid detection -- RESOLVED (v0.6).** The honest
  stale check is now wired end-to-end via `normalize_inbound_pid` (v0.6).
  `collect_dist_events` compares inbound creation against `local_creation` for
  all signal-delivery arms (SEND / SEND_SENDER / EXIT / LINK / MONITOR_P /
  UNLINK / SPAWN_REPLY / GROUP_LEADER) and drops stale pids.  The Q2
  connection-level bookkeeping inserts (`LINK`, `MONITOR_P`) in `client.rs`
  also use `normalize_inbound_pid` and skip stale pids.  Removal paths
  (UNLINK_ID, DEMONITOR_P) keep `strip_creation` because a no-op removal is
  harmless.  OTP source: `external.c::dec_is_this_node` -- accepts a pid only
  when `creation == erts_this_node->creation` or `creation == 0` (sentinel for
  pre-EPMD / already-stripped terms).

- **Cross-node demonitor / alias ref-creation round-trip -- RESOLVED (v0.6).**
  The ref analogue of the pid stale-check above. DREAM mints
  monitor / alias / `make_ref` refs creation-0 (via `fresh_ref`), and
  `monitors_in` / `alias_table` key on that `(node, creation = 0, ids)` shape.
  On the wire-send path `LocalNodeIdentity::resolve` stamps the EPMD creation
  onto a local ref; a peer that bounces the ref back in a `DOP_DEMONITOR_P`,
  `DOP_ALIAS_SEND`, or an ALTACT alias-exit hands DREAM a ref carrying the EPMD
  creation, so a lookup keyed on the wire ref *missed* the creation-0 entry
  (a leaked monitor that fires a spurious DOWN, or a silently-dropped alias
  message). `collect_dist_events` now runs every inbound demonitor / alias ref
  through `normalize_inbound_ref(ref, local_creation)` -- the ref sibling of
  `normalize_inbound_pid` -- before pushing the `DistEvent`, so the downstream
  `monitors_in.remove` / `alias_table.get` hits the creation-0 key. A
  stale-incarnation ref (`creation != local_creation`, node registered) is
  left unchanged: it must NOT be force-re-keyed into a live entry, and the
  miss is the correct no-op. The legacy `route_message` path strips
  unconditionally (`strip_ref_creation`), matching its existing unconditional
  pid `strip_creation` (a no-op removal / lookup miss is harmless there).
  OTP source: `external.c::dec_is_this_node` (`external.c:3107`) accepts an
  inbound ref as internal only when `sysname == erts_this_node->sysname &&
  creation == erts_this_node->creation` (or the `INTERNAL_LOCAL_SYSNAME`
  sentinel); the `NEWER_REFERENCE_EXT` decode (`external.c:4769`) then
  `make_internal_ref`s it, *dropping the creation* so the monitor/alias tree
  keys on the id words alone (`dist.c:2444` `erts_monitor_tree_lookup`). A
  foreign creation stays external and never matches a local entry. DREAM
  performs the equivalent normalization at the collect boundary instead of
  decode time. (2-node daemon differential verification routed to backlog.)

## BEAM-compat deviations (known gaps)

- **SEND/SEND_SENDER: no wakeup for Waiting processes -- RESOLVED at C2 fix-pass.**
  The SEND and SEND_SENDER routing paths in `router.rs` now push the target pid
  into `ProcessTable::pending_wakeups` immediately after a successful
  `ProcessTable::send`, matching the wakeup path used by signal delivery.  The
  scheduler drains `pending_wakeups` at slot boundaries and calls
  `pool.wake` for any process still in `Waiting` state.  Regression tests in
  `router.rs` confirm wakeup population for both SEND and SEND_SENDER; the same
  fix is applied to `DreamNode::route_reg_send` in `dreamvm-node`.

## Definition of done

> Note: two generations of chunk labels share the `C1`/`C2`/`C3` names. The
> sections immediately below ("C1 ships" / "C2 wires" / "C3 deferred") are the
> original v0.3-v0.4 distribution chunks. The "v0.5 C1" section that follows is
> the v0.5 inbound-acceptor chunk.

### v0.5 C1: inbound acceptor + handshake-as-receiver (done)

- [x] `DistServer` acceptor surface paralleling `DistClient`: `bind` (wraps
      `erly-erldist-tokio::bind_without_epmd` -> a `DistListenerNoEpmd` bound to a
      TCP port), `accept_one` / `accept_one_with_timeout` (run the receiver-side
      handshake via `DistListener::accept` -> `accept_handshake` ->
      `run_acceptor_handshake`), and `poll_all`.
- [x] Receiver-side handshake (`recv_name` -> `send_status` -> `send_challenge` ->
      validate reply digest against cookie -> `send_challenge_ack`) driven by erly;
      cookie auth performed inside erly's `Handshake::accept`. A bad-cookie peer
      surfaces as `DistTokioError::AuthFailed` and no `PeerConnection` is recorded.
- [x] Accepted peer reuses the existing inbound router: `poll_all` calls the
      shared `client::poll_peer` helper, so an accepted `DistConnection` drives
      `router::route_message` identically to a dialed peer (SEND / REG_SEND /
      LINK / MONITOR_P / EXIT / UNLINK_ID + the connection-level link/monitor
      tables).
- [x] Mandatory OTP-26 dflag set mirrored from the connect path
      (`default_dflags(published)` shared by client and server, incl. `DFLAG_V4_NC`).
- [x] `DFlag::Published` configurable; hidden is the C1 default
      (`DistServer::new`), visible via `DistServer::with_visibility(..., true)` for
      C2 to flip alongside EPMD registration.
- [x] Loopback round-trip integration test (`tests/loopback_acceptor.rs`): an
      initiator (erly `connect_at`) dials DREAM's acceptor over localhost, the
      handshake completes, and an inbound SEND routes into a local mailbox; a
      second test asserts a wrong-cookie peer is rejected. Since v0.5 C2 the
      acceptor's `bind` registers with EPMD, so a private `epmd` (pinned OTP) is
      started in-test; the initiator still dials directly via `connect_at`. The
      test self-skips when `epmd` is absent on PATH (headless CI convention).
- [x] Stays at layer 8: no execution loop, no upward deps; `check-layers` green.
- [x] All workspace gates green.

### v0.5 C2: EPMD registration + visible-node mode (done)

- [x] `DistServer::bind` swaps C1's `bind_without_epmd` (`#[doc(hidden)]`, "not
      for production") for erly's public `bind`, which performs the EPMD
      `ALIVE2_REQ` registration. The doc-hidden API is no longer used -- the
      visible-node release does not ship it.
- [x] The returned `DistListener` holds the `EpmdRegistration` for its lifetime
      (Drop deregisters); the listen port is read via
      `DistListener::epmd_registered_port()`. The handle is *returned* to the
      caller -- it is data, not an execution loop -- and the L9 coordinator
      (`dreamvm-node`) holds it for node lifetime via `DreamNode::listen`. This
      keeps `dreamvm-distribution` at layer 8 (no loop, no upward deps).
- [x] `DFLAG_PUBLISHED` flipped on for visible mode via
      `DistServer::with_visibility(true)`; hidden remains available
      (`DistServer::new`). Visibility + EPMD address are threaded through
      `DistServer::with_epmd(name, cookie, atoms, published, epmd_addr)`.
- [x] Node identity (name `dream@host`, cookie, listen addr, EPMD addr) is wired
      from the caller into both the EPMD registration (`ALIVE2_REQ` uses the
      short name + bound port) and the acceptor handshake.
- [x] A peer doing `port_please` for DREAM's name resolves DREAM's listen port:
      `tests/epmd_visible_node.rs` registers DREAM with a *real* private `epmd`
      (started in-test from the pinned OTP) and asserts `port_please` returns the
      registered port; dropping the listener deregisters it. A second test is the
      full peer-discovers-then-connects loopback: an erly initiator does the EPMD
      lookup -> connects -> DREAM's acceptor handshake completes. Self-skips when
      `epmd` is absent on PATH.
- [x] Stays at layer 8: the registration handle is data; the lifecycle owner is
      `dreamvm-node` (L9). `check-layers` green.
- [x] All workspace gates green.
- C2 boundary -- RESOLVED at v0.5 C4b. C2 left the EPMD-assigned creation
      unthreaded: erly's `bind` cloned the `HandshakeIdentity` verbatim, so the
      handshake advertised the `1` placeholder. C4b is the dual-repo fix -- erly's
      `bind` now adopts the EPMD-assigned creation into the identity after
      registration (`HandshakeIdentity::set_creation`), and exposes it via
      `DistListener::creation()` / `TlsDistListener::creation()`. See "v0.5 C4b"
      below.

### v0.5 C4: gather/route split + nodedown primitives (done)

The node coordinator (L9) owns the concurrent multi-peer drive loop and the
nodedown fan-out; this L8 wire crate ships the primitives those consume:

- [x] `PeerConnection::poll` split into two phases: `poll_events(read_timeout)`
      (the socket-I/O gather, calls erly's `poll_with_timeout` so a quiet peer
      yields promptly instead of blocking a tick interval) and `route_events`
      (records connection-level link/monitor state, routes via
      `router::route_message`, flushes replies, reports a close as a
      `NodeDownCause`). The old single-phase `poll` is retained (it runs the two
      back-to-back via `poll_peer`) for the `DistClient` / `DistServer`
      single-peer callers. Letting the coordinator gather all peers concurrently
      then route sequentially is what unblocks G1's responsive loop without
      touching this crate's layer.
- [x] `PeerConnection::route_events_to_inbox` -- the inbox-only sibling of
      `route_events`. Called by `DreamNode::poll_all` (post-v0.5 #5 3b): instead
      of routing directly into a `&mut ProcessTable`, it collects `DistEvent`
      values and pushes them into a `DistInboxSender`. `route_events` (the
      proc_table variant) is retained for `DistClient`/`DistServer` compatibility
      (the loopback_acceptor and tls_dist integration tests use it); the two
      paths coexist at L8. NodeUp events are pushed to the inbox in
      `DreamNode::poll_all`; the former `drain_pending_nodeups` on `DreamNode` is
      deleted. Wire-level `UNLINK_ID_ACK` is emitted optimistically without
      `ProcessTable`; the `MONITOR_P` noproc reply is deferred (design Q1,
      chunk 4 of #5).
- [x] `NodeDownCause` enum: DREAM's L9-facing projection of erly's wire
      `NodeDownReason` (`DistEvent::Closed { reason }`), so the coordinator maps a
      disconnect to the correct link/monitor-exit reason
      (`exit_reason_atom`: `noconnection` for ConnectionClosed / SendNetTickFailed,
      `net_tick_timeout` for NetTickTimeout) without depending on `erly-erldist`
      itself. `dreamvm-distribution` names `erly_erldist::NodeDownReason` directly
      (a thin base-crate dep) because the `erly-erldist-tokio` facade did not
      re-export it; erly's `nodedown-reason-reexport` branch adds the facade
      re-export, after which the base-crate dep can be dropped.
- [x] `DistLocalMonitorTable` + `PeerConnection::{local_monitors,
      record_local_monitor}`: the directional mirror of `DistMonitorTable`. Where
      that table records monitors a *remote* watcher placed on a *local* process
      (driving the reverse `DOP_MONITOR_P_EXIT`), this records monitors a *local*
      watcher placed on a *remote* process, so the coordinator's nodedown fan-out
      can deliver a local `DOWN { reason: noconnection }` to the watcher when the
      connection drops. `DistLinkTable::links_on_nodedown` exposes the symmetric
      link set the fan-out walks for the link-exit half.
- [x] Stays at layer 8: no execution loop, no upward deps; the loop + fan-out
      live in `dreamvm-node` (L9). `check-layers` green.
- [x] All workspace gates green.

### v0.5 C5: TLS distribution transport (done)

The `-proto_dist inet_tls` equivalent: the inter-node handshake + dist frames
run over a TLS-wrapped socket with mutual-TLS node auth. Built on the erly TLS
sibling `erly-erldist-tls-tokio` (paralleling how C1/C2 consume
`erly-erldist-tokio`); the L8 layer is unchanged (more transport wiring, no exec
loop -- the listener lifecycle owner stays `dreamvm-node` L9).

- [x] `DistTransport` enum (`transport.rs`): wraps either
      `erly-erldist-tokio::DistConnection` (`Plain`) or
      `erly-erldist-tls-tokio::TlsDistConnection` (`Tls`, boxed) and delegates the
      drive surface (`send` / `poll` / `poll_with_timeout` / `negotiated_flags` /
      `peer_creation` / `peer_name` / `close`). `PeerConnection.conn` is now a
      `DistTransport`, so the router, the per-connection link/monitor tables, and
      the node pool drive a TLS peer and a plaintext peer through the identical
      `router::route_message` path -- the only difference is which arm a
      `connect`/`accept` produced. `poll_with_timeout` is honoured by the
      plaintext arm; the TLS arm falls back to the full-tick `poll` (erly's TLS
      adapter has no timeout-bounded poll yet -- correctness preserved, the C4
      short-window optimisation does not apply to a TLS peer; documented in
      `transport.rs`, erly follow-up).
- [x] `DistListenerHandle` enum: the acceptor-side analogue, wrapping
      `DistListener` (plaintext) or `TlsDistListener` (TLS); `accept` /
      `accept_with_timeout` / `epmd_registered_port` delegate, each `accept`
      yielding a transport-blind `DistTransport`.
- [x] `DistClient::with_tls` / `DistServer::with_tls`: the plaintext-vs-TLS
      selector. `None` = plaintext (the C1-C4 default); `Some(DistTlsConfig)` =
      dial / bind over TLS. `connect_peer` branches to erly's TLS `connect`;
      `bind` branches to erly's TLS `bind` (same `PeerConnection` /
      EPMD-registered listener result, so router/pool drive it unchanged).
- [x] `DistTlsConfig` + `PeerVerifyMode` (`tls_config.rs`): the cert/key/CA PEM
      paths + verify posture (`MutualAuth` = both ends present + verify against
      the CA, `verify_peer` + `fail_if_no_peer_cert`; `ServerAuth` = one-way).
      Builds the erly `TlsConfig` (initiator) / `TlsServerConfig` (acceptor) from
      PEM. This is the **B2 seam**: B2 wires `dream.toml`'s `[dist]` TLS section
      into a `DistTlsConfig`; at C5 the material arrives via this node-TLS-config
      API. The ring `CryptoProvider` is installed at config-build time (mirrors
      `dreamvm-bif-ssl`), so DREAM -- not ambient crate-feature resolution --
      owns provider selection.
- [x] mTLS / peer verification: a peer presenting no / a wrong-CA certificate is
      rejected at the TLS handshake (rustls `WebPkiClientVerifier` enforces the
      CA chain before the dist handshake), surfaced as `DistError::Tls`.
      erly's `TlsAcceptOptions` also offers a `check_ip` peer-IP filter, left
      default-off here (no DREAM knob wires it yet; OTP defaults it off too) --
      mTLS is the active gate.
- [x] Integration tests (`tests/tls_dist.rs`, real sockets + live private epmd,
      `rcgen` certs generated in-test, self-skip without epmd): (1)
      `tls_mutual_auth_roundtrip` -- a DREAM TLS acceptor + a DREAM TLS initiator
      (both `MutualAuth`, same CA) complete the handshake and a `DOP_SEND` routes
      into a local mailbox; (2) `tls_wrong_ca_peer_is_rejected` -- an initiator
      with a different-CA cert is rejected at the TLS handshake (no peer
      established). The shared cert harness (`TlsCertFiles`) lives in
      `tests/common`. Multi-thread runtime so the two TLS handshakes progress
      concurrently.
- [x] Stays at layer 8: the TLS variant is transport wiring, no exec loop;
      `check-layers` green. New erly dep `erly-erldist-tls-tokio`.
- [x] All workspace gates green.

### v0.5 C4b: adopt the EPMD-assigned creation into the node identity (done)

The C2-boundary fix. EPMD returns a fresh creation in the `ALIVE2_X_RESP` (or
the legacy 16-bit `ALIVE2_RESP`) on every registration of a node name; BEAM
adopts it as the node's own so a reference minted by a prior incarnation of the
same node (restarted -> new creation) is distinguishable from the current one.
C2 advertised the `1` placeholder because erly's `bind` cloned the identity
verbatim. C4b is a dual-repo fix:

- **erly side** (`erly-erldist-tokio` + `erly-erldist-tls-tokio`): `bind` now
  adopts the EPMD-assigned creation into the local `HandshakeIdentity` after
  registration (new `HandshakeIdentity::set_creation` on the sans-io
  `erly-erldist` base), so every accepted connection advertises it and
  `DistConnection::local_creation` reflects it. New `DistListener::creation()` /
  `TlsDistListener::creation()` accessors expose the adopted value.
- **dreamvm side**: `DistListenerHandle::creation()` delegates to both arms; the
  `DistServer::with_epmd` placeholder comment is updated (the `1` is now
  overwritten inside erly's `bind`, only ever observable on a no-EPMD bind path,
  which the visible-node release does not ship). `DreamNode::node_creation()`
  surfaces the adopted creation to the coordinator (see `dreamvm-node`).
- [x] BEAM-compat: the EPMD-assigned creation is what a peer embeds in pids/refs
      minted for this node (`NEW_PID_EXT` / `NEWER_REFERENCE_EXT` / `NEW_PORT_EXT`
      carry a 32-bit creation -- `erts/emulator/beam/external.c` `enc_pid`). OTP
      adopts it via `net_kernel:set_node(Node, Creation)` ->
      `erlang:setnode(Node, Creation)` (`lib/kernel/src/net_kernel.erl`), then
      `erts_internal:get_creation()` feeds the handshake `send_challenge`
      (`lib/kernel/src/dist_util.erl`).
- [x] Tested in `dreamvm-node` (`tests/epmd_visible_node.rs`
      `listen_adopts_epmd_creation_observed_by_peer`): registers against a real
      private `epmd`, asserts `node_creation()` is non-placeholder after `listen`
      (and `0` before), and that an erly initiator connecting to DREAM observes
      the adopted creation as `peer().creation` on the wire. Self-skips without
      `epmd`. The erly accessor + bind-adoption are covered by erly's own
      `bind_adopts_epmd_assigned_creation` real-epmd test.
- [x] G1-BLOCKING follow-up (chunk C4c) -- **RESOLVED at v0.5 C4c** (see the
      "v0.5 C4c" section below). C4b landed the authoritative
      *handshake-advertised* / `local_creation` correctness and the
      `node_creation()` accessor; C4c consumes that accessor to resolve a local
      pid/port/ref's node + creation at wire-encode time (the OTP
      `erts_this_node` model), closing the wire-incorrect `nonode@nohost` / `0`
      `From` pid on the cross-node PubSub/Presence path.
- [x] Stays at layer 8. `check-layers` green. All workspace gates green.

### v0.5 C4c: resolve a local pid/port/ref's node + creation at encode time (done)

The G1-blocking C4b follow-up. After C4b a DREAM node's *handshake* advertised
the EPMD-assigned creation N, but `dreamvm-process::PidGenerator` mints
locally-created pids with node `nonode@nohost` + creation `0` (it is constructed
at VM boot, before `listen`/EPMD registration), and erly's ETF encoder writes a
pid's stored node + creation **verbatim** (`erly-etf::encode`'s `NEW_PID_EXT` /
`NEW_PORT_EXT` / `NEWER_REFERENCE_EXT` paths -- no global-node substitution). So
a local pid DREAM sent on the wire (the `From` of a cross-node REG_SEND /
SEND_SENDER -- the G1 PubSub/Presence path) still said `nonode@nohost` / `0`. A
real OTP peer keys replies, monitors, and links on the sender pid's node, so the
`From` mis-routed -- wire-incorrect on the *fresh-node* path, not merely the
restart-staleness case, so it blocked the G1 acceptance.

The fix mirrors OTP `erts_this_node`-faithfully, at the dream->etf encode
boundary:

- **Mechanism** (`src/local_identity.rs`): a new `LocalNodeIdentity { node,
  creation }` carries the registered node-name atom + EPMD-assigned creation. Its
  `resolve` walks an outbound `erly_etf::Term` and rewrites every pid/port/ref
  whose node atom is the boot sentinel `nonode@nohost` (the only node
  `PidGenerator` ever stamps -- a peer pid always carries the peer's real node,
  so the sentinel is an unambiguous "local" discriminator) to carry the
  registered (node, creation). `resolve_pid` does the focused substitution for a
  bare `From` sender pid. All three external identity types that carry a 32-bit
  creation are handled -- pids (`NEW_PID_EXT`), ports (`NEW_PORT_EXT`), refs
  (`NEWER_REFERENCE_EXT`) -- and the walk descends into tuples, lists, and maps
  so a local pid nested in the payload (not just the top-level `From`) resolves
  too, matching OTP's per-term `enc_term` walk.
- **Chokepoint**: the `PeerConnection::{send_term, send_reg, notify_local_exit}`
  primitives gained an `Option<&LocalNodeIdentity>` parameter. They apply the
  substitution to the encoded payload (post-`dream_to_etf`) and to the control
  tuple's local `From` pid before erly serialises the frame. `notify_local_exit`
  resolves the dying process's local `from` in the reverse `DOP_EXIT` /
  `DOP_MONITOR_P_EXIT`.
- **Identity thread (L9 -> L8)**: `DreamNode::local_identity()` builds the
  `LocalNodeIdentity` from `local_name` + `node_creation()` once the node has
  registered (`is_listening()`), `None` otherwise, and passes it down at each
  send call (`send`, `send_reg`, `broadcast`, `send_pg_protocol`,
  `exit_local_process`). A clean downward data flow -- the L9 coordinator owns
  the registered identity, the L8 wire crate applies it. `dreamvm-process` is
  **not** touched (avoids the in-flight B1b merge seam); the substitution is a
  pure encode-time value rewrite, not a `PidGenerator` change.
- **Why not in `dreamvm-etf`**: that shared codec (L5) also backs
  `term_to_binary/1,2`, which must serialise a term faithfully (a local pid on a
  non-distributed node legitimately encodes as `nonode@nohost`). The
  node-substitution is specific to the *distribution* send path, so it lives in
  `dreamvm-distribution` (L8) where the registered identity is known.
- **Pre-registration**: a node that never `listen`s has no registered identity,
  so the primitives receive `None` and local terms encode as `nonode@nohost` /
  `0` -- correct for a non-distributed node (OTP's `erts_this_node` init to
  `am_Noname` / creation `0`, `erl_node_tables.c`).
- [x] BEAM-compat: mirrors `erts/emulator/beam/external.c` `enc_internal_pid`
      writing `internal_pid_node_name(pid)` = `erts_this_node->sysname` with
      `erts_this_node->creation`; `erl_term.h` `_unchecked_internal_pid_node` (and
      the port / ref analogues) resolve to `erts_this_node`. The node is set by
      `net_kernel:set_node(Node, Creation)` -> `erlang:setnode(Node, Creation)`
      after `erl_epmd:register_node/3` (`lib/kernel/src/net_kernel.erl`).
- [x] Real-epmd wire test in `dreamvm-node`
      (`tests/local_pid_wire_identity.rs`): `registered_local_pid_resolves_on_wire`
      -- DREAM listens (adopts creation N), an erly initiator connects in, DREAM
      sends a REG_SEND whose `From` is a freshly minted local pid, and the erly
      peer observes that `From` ON THE WIRE with node = DREAM's registered name +
      creation = N (NOT `nonode@nohost` / `0`).
      `pre_registration_local_pid_stays_nonode` -- an unregistered DREAM node
      dials an erly acceptor and sends a REG_SEND; the peer observes the `From`
      unchanged at `nonode@nohost` / `0`. Self-skips without `epmd`. Unit tests
      in `local_identity.rs` cover the resolve walk (nested tuple/list, port, ref
      with preserved id-word count) and the remote-pid-untouched invariant.
- [x] Stays at layer 8 (`dreamvm-distribution`); the identity threads from
      `dreamvm-node` L9. `check-layers` green. All workspace gates green.

### Real C-BEAM interop differential (done)

Every other distribution integration test uses the *erly* initiator/acceptor as
the far end -- erly is the same codebase DREAM ships, so those tests prove
DREAM <-> DREAM interop, not DREAM <-> C-BEAM. `tests/cbeam_peer.rs` closes that
gap: it stands up a *real* `erl -name` node (the pinned mise OTP 29.0.1 `erl`,
registered against a real private C `epmd`) and drives the actual Erlang
Distribution Protocol between DREAM and C BEAM in BOTH directions. Self-skips
(prints a notice, returns `Ok`) when the mise OTP toolchain is absent; the
`EpmdProc` / `ErlNode` RAII guards kill the spawned `epmd` + `erl` on drop.

- [x] **DREAM as initiator** (`dream_connects_to_real_cbeam_and_round_trips`):
      `DistClient::connect_peer` dials the real node (EPMD `port_please` against
      the private C epmd + the full initiator handshake; the C BEAM emitter
      validates DREAM's reply digest with the real `gen_digest`,
      `dist_util.erl:546`). Asserts the negotiated DFLAGS include
      `DistHdrAtomCache` + `Fragments` and the peer's EPMD creation is non-zero
      on the wire. Then exercises, on the one connection (a C node accepts only
      one connection per remote node name): a small REG_SEND echo round-trip
      (DREAM's `NEW_PID_EXT` pid decoded + routed back by C BEAM); a
      whoami/deliver round-trip that decodes the echo proc's *C-BEAM-minted* pid
      (asserting its node atom + non-zero EPMD creation) and re-encodes a pid in
      a nested payload position C BEAM routes to; three atom-cache-reuse rounds
      (`DFLAG_DIST_HDR_ATOM_CACHE`); and a 256 KiB binary round-trip exceeding
      the 64 KiB fragment threshold (`DFLAG_FRAGMENTS`, both directions).
- [x] **DREAM as acceptor** (`real_cbeam_initiates_to_dream_acceptor`): a real
      `erl` node runs *its* initiator handshake against `DistServer::accept_one`
      (DREAM validates the C node's reply digest), then `{Name, Node} ! Msg`
      drives a `DOP_REG_SEND` DREAM decodes into a local mailbox -- asserting the
      payload `{ping, Node}` carries the C node's `node()` atom (proves DREAM
      decodes C BEAM's REG_SEND ETF + the sender pid the C node minted).
- [x] Result: DREAM's distribution wire format interops with a real OTP-29 node
      across handshake / DFLAGS negotiation / ETF-over-dist / pid encoding (both
      directions, with creation) / atom cache / fragmentation. No divergence
      found; the surfaces flagged as the likeliest real divergences are pinned
      against a real C BEAM oracle, not just erly. Stays at layer 8;
      `check-layers` green; all workspace gates green.

### C1 ships (done)

- [x] Outbound EPMD client: resolve remote node port via `erly-epmd-tokio`.
- [x] Outbound distribution handshake completing against a live OTP node.
- [x] Incoming SEND and SEND_SENDER routed to process mailboxes.
- [x] Incoming EXIT / EXIT2 / PAYLOAD_EXIT routed as `Signal::Exit`.
- [x] Incoming LINK routed as `Signal::Link`; the `(local, remote)` pair is
      recorded in the per-connection `DistLinkTable` for the reverse exit.
- [x] Incoming MONITOR_P (pid target) routed as `Signal::Monitor`; the
      `(ref, local, watcher)` triple is recorded in the per-connection
      `DistMonitorTable` for the reverse DOWN.
- [x] Incoming MONITOR_P_EXIT / PAYLOAD_MONITOR_P_EXIT routed as `Signal::Down`.
- [x] DOP_EXIT vs DOP_EXIT2 set `link_exit` correctly; the interp drain removes
      the link on a link-propagated exit (matches `erl_proc_sig_queue.c:4714`).
- [x] Incoming UNLINK_ID routed as `Signal::Unlink` + UNLINK_ID_ACK reply.
- [x] Incoming REG_SEND resolved via the registered-name table and delivered.
- [x] ETF <-> DREAM term conversion for the common term shapes.
- [x] All workspace gates green.

### C2 wires (fix-pass complete)

- [x] EPMD registration: DREAM node visible to `erl -name` (visible-node mode).
      Done at v0.5 C2 -- see the "v0.5 C2: EPMD registration + visible-node mode"
      section above. `DistServer::bind` performs the `ALIVE2_REQ` via erly's
      public `bind`, `DistServer::with_visibility(true)` advertises
      `DFlag::Published`, and `DreamNode::listen` holds the registration for node
      lifetime. Visible-node mode is the Phoenix LiveView clustered target.
- [x] REG_SEND name lookup via registered-name table (introduced by `dreamvm-node`
      C2; `DreamNode::route_reg_send` resolves names and delivers to mailboxes).
- [x] Wakeup propagation for remote SEND to Waiting processes: SEND, SEND_SENDER,
      and REG_SEND now push to `pending_wakeups` after delivery.  See
      BEAM-compat deviations section (resolved at C2 fix-pass).
- [x] Live-node integration test: `tests/live_node.rs` connects DREAM to an
      `erl -sname` node and asserts the handshake completes. Gated on
      `TEST_ERL_SNAME` so it self-skips on headless CI hosts. The mandatory-dflag set
      (incl. `DFLAG_V4_NC`) is also asserted directly in the `client` unit
      tests, which run everywhere.

### C3 RPC (v0.6-IN)

- [ ] RPC call/reply working (`rpc:call/4` from DREAM -> OTP node) via `erly-rpc-tokio`.
  v0.6-IN (BEAM parity). Engineering reason: `rpc:call/4` requires a registered-name
  receiver on the remote node and a blocking wait for the reply term; implementing
  this safely requires the code-server BIF surface (wired at v0.5 D1b) plus a
  scheduler-level blocking-call primitive. Build when a concrete RPC consumer
  surfaces.
- [x] Scope doc at `Status: ready` with release-readiness checklist clean (Z3 walk).

## VM-owned wire accounting

`DistClient` and `DistServer` retain an explicit `Arc<IoAccounting>` and install
it in every plaintext or TLS transport observer. The observer counts complete
length-prefixed distribution frames on the runtime thread that performs the
wire I/O. `DreamNode` receives the same handle from its owning scheduler before
listen or connect, so distribution traffic contributes to that VM's
`statistics(io)` totals without ambient thread context.

## Performance budget

- **Handshake latency**: under 10ms on a local loopback connection (dominated by
  TCP round-trips; DREAM overhead should be under 1ms).
- **Message throughput**: within 2x of OTP on a sustained send loop between nodes
  (1k messages/s baseline; not a gate for v0.3).
- **Benchmarks**: measure handshake latency and per-message roundtrip at B-chunk.

### Small-message throughput: where the hot path actually lives (2026-06-14)

The Class-3 small-msg rig (`scripts/perf-dist-throughput.sh`) measures the
DREAM dist *client* against a C-BEAM responder. The hot path it exercises is
**entirely in the erly crates** -- `erly-rpc-tokio::AsyncClient` ->
`erly-erldist-tokio::DistConnection` send/poll -> `erly-erldist` ETF
encode/frame. `dreamvm-distribution`'s `DistTransport` is a thin
transport-selecting pass-through (`send`/`poll` delegate one line into the
erly connection), so **this crate has no leverage on small-msg RTT**; any real
lever is an erly change routed through the erly agent-pool.

The result is a **bar straddle, not a stable miss**: C/D ranges 1.18x-1.77x,
median ~1.45-1.47x, host-noise-dominated on a shared box (the prior
"consistently ~1.6x" was a 3-pass artifact). The obvious per-message
encode/copy lever (erly `Connection::send` allocating a fresh `Vec` the
adapter copies again into `write_buf`, plus a fresh 4 KiB `BytesMut` per reply
poll) was implemented on the erly branch `perf-dist-small-msg-zerocopy`
(`send_into` + a reused inbound read buffer, wire bytes byte-identical) and
**measured via an interleaved A/B: base vs modified DREAM throughput is
statistically identical (C/D mean 1.47x both)**. The 8-byte RTT is dominated
by the async round-trip machinery (oneshot channel-hop + `select!` driver loop
+ read/write syscalls, p50 ~16 us), not the few-hundred-ns of encode
allocations. Closing this bar needs the async RTT path itself (an erly-side
deeper change), not a per-message allocation tweak. See
`docs/perf/status.md` Section 4.

## Test strategy

- **Differential oracle**: two complementary halves, no static wire-byte TOML.
  1. *Reproducible half* -- the `gen-distribution-oracle` xtask subcommand runs
     the committed ETF round-trip suite
     (`tests/etf_cross_version_roundtrip.rs`, 41 tests). ETF term encoding is
     deterministic, so this is a real committed oracle: every supported term
     shape encodes to the exact OTP wire tag and round-trips losslessly.
  2. *Non-reproducible half* -- the transport handshake. EPMD port assignment
     and the handshake challenge nonces differ on every connection, so a
     committed byte-for-byte wire oracle would assert on noise. A static
     wire-level oracle is intentionally NOT generated (a valid engineering
     carve-out from ADR 0008's "captured byte streams" text for the transport
     layer). Conformance is instead the live-node integration test.
- **Oracle gap**: the static wire-byte gap is principled (non-reproducible
  nonces) and covered by the live-node round-trip; the ETF half is a real
  committed oracle exercised by `cargo xtask gen-distribution-oracle`.
- **Integration tests**: `tests/live_node.rs` -- connect from DREAM to an
  `erl -sname` node and assert the handshake completes (the test that catches a
  missing mandatory dflag such as `DFLAG_V4_NC`). Gated behind the
  `TEST_ERL_SNAME` environment variable; self-skips when unset so headless CI
  never fails on it. Requires a running OTP + EPMD; run against the `mise`
  pinned OTP. The mandatory-flag set itself is also asserted directly in the
  `client` unit tests (reproducible, runs everywhere).
- **Unit tests**: router (link_exit threading, REG_SEND name resolution,
  UNLINK_ID ack, MONITOR_P pid routing), `dist_link_table` / `dist_monitor_table`
  (reverse DOP_EXIT / DOP_MONITOR_P_EXIT construction), `client` (mandatory
  dflags), and `term_conv` + 1 doc-test.

## Runtime stance

Async (tokio); built on `erly-erldist-tokio`. Layer-8 crate (post-mortem #7
restructure: stays at 8 as a pure wire-format crate so layer-7 crates can
depend on it without upward violations). Depends on `dreamvm-mailbox` (layer 5)
for message delivery. Does not depend on `dreamvm-sched`; the caller supplies
the tokio runtime context. Per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term`, `AtomIndex`, `Pid` for routing.
- `dreamvm-mailbox` (path dep) -- deposit incoming messages.
- `dreamvm-process` (path dep) -- process lookup by registered name / Pid.
- `erly-erldist-tokio` (workspace dep) -- plaintext distribution channel.
- `erly-erldist-tls-tokio` (workspace dep, v0.5 C5) -- TLS distribution channel
  (the TLS sibling of `erly-erldist-tokio`): `TlsDistConnection`,
  `TlsDistListener`, `connect`/`bind`, the `TlsConfig`/`TlsServerConfig` +
  `TlsClientMode`/`TlsServerMode` enums, mTLS + `check_ip` peer auth.
- `erly-erldist` (workspace dep, v0.5 C4) -- base dist crate, for the public
  `NodeDownReason` carried by `DistEvent::Closed` (the tokio facade re-exports
  `DistEvent` but, pre-`nodedown-reason-reexport`, not its reason type). Drop
  once the facade re-export merges to erly main.
- `erly-epmd-tokio` (workspace dep) -- EPMD registration.
- `erly-rpc-tokio` (workspace dep) -- RPC call/reply.
- `rustls` + `rustls-pemfile` (workspace dep, v0.5 C5) -- build the mTLS rustls
  config from PEM (the server-side `MutualAuth` shape erly has no PEM helper
  for); install the `ring` `CryptoProvider`.
- `rcgen` (dev-dep, v0.5 C5) -- in-test self-signed cert/CA generation for the
  TLS dist round-trip + bad-cert rejection tests.

## Open questions

- **Tokio runtime sharing** -- v0.6 architectural item. `dreamvm-distribution`
  currently receives a handle from the caller; sharing the sched's tokio runtime
  vs. a separate executor is a v0.6 architectural decision. No divergence in
  current behaviour; resolve during v0.6 scheduler hardening.

### Post-v0.4 deferrals (v0.5 pickup)

- **Dist exit-reason validation** (post-mortem W; assessed at post-v0.4 audit).
  `Signal::Down { reason }` is built from an ETF-decoded term;
  `term_conv` doesn't validate the shape. A malformed peer could
  ship junk that propagates through DOWN messages to the local
  process. Engineering reason for deferral: a peer is
  cookie-authenticated (partially trusted); full validation is a
  resilience hardening item. The fix shape (validate against atom /
  `{atom, [stack entries]}` / binary; substitute `{error, malformed_reason}`)
  is documented here for the v0.6 implementor.

### v0.5 G1 de-risk audit deferrals

- **Distribution message fragmentation (`DOP_*_FRAG`, `DFLAG_FRAGMENTS`).
  DONE (#67).** erly now advertises `DFLAG_FRAGMENTS` and implements both
  send-side fragmentation (>64 KiB bodies split) and inbound reassembly.
  DREAM inherits this through the erly path dependency; no DREAM-side code
  changes were required beyond this scope-doc update.
- **C5 TLS `poll_with_timeout` full-tick fallback -- RESOLVED (G1b blocker 2).**
  The TLS arm of `DistTransport::poll_with_timeout` originally ignored the
  caller's `read_timeout` and fell back to the full-tick `AsyncAdapter::poll`,
  whose inbound read blocks up to one tick interval (~15s) on a quiet peer. This
  was logged as a benign latency characteristic, but it was not: `DreamNode::
  poll_all`'s concurrent gather drives every pooled peer through
  `poll_events(POLL_READ_WINDOW=50ms)` -> `poll_with_timeout`, so a quiet TLS
  link pinned *every* `poll_all` for a full tick. Post-handshake convergence over
  a TLS mesh (settle polls, broadcast delivery, nodedown detection, daemon
  off-tick-accept completion) therefore crawled at ~15s per step -- the 3-node
  mesh took ~75s and the simultaneous-connect drain effectively hung. The fix
  bounds the TLS arm by racing the full-tick `poll` against the caller's
  `read_timeout` (`tokio::time::timeout`, cancel-safe: erly's TLS `poll` runs its
  tick-send + dead-peer check before the blocking read, and a cancelled `read_buf`
  consumes no bytes), returning an empty event slice on the deadline -- the same
  contract as the plaintext arm. The net-tick still fires on every call, so the
  idle-cluster keepalive invariant holds. After the fix the in-process 3-node TLS
  mesh forms + converges in well under a second (a single link in ~2.5ms, three
  settle polls in ~150ms total) and the acceptance `tls_dist_handshake_into_daemon`
  passes. Threading a native `poll_with_timeout` onto the erly TLS adapter remains
  a possible upstream follow-up, but the DREAM-side bound is sufficient. Guarded
  by a wall-clock assertion in the in-process `tls_mesh` oracle.
- **C4c `resolve()` fun-over-dist gap.** `NewFun.free_vars` and
  `NativeRecord.fields` are not walked by the local-identity pid-rewrite, so a
  fun or resource shipped over dist with a captured `nonode@nohost` pid in a free
  variable would not be rewritten. Engineering reason: the Phoenix/Tracker
  cross-node path ships plain terms (tuples, pids, maps) over PubSub, not funs
  with captured pids; telemetry handler funs stay node-local. Promote only if a
  captured-pid-in-fun crosses a node boundary on the acceptance path.
