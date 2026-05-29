# dreamvm-distribution

Status: ready
Milestone: v0.3; v0.4 (P2 bignum wire format; C3 RPC deferred); post-v0.4 audit
  (DFLAG_V4_NC, UNLINK_ID, DOP_EXIT link semantics, MONITOR_P, REG_SEND, oracle);
  v0.5 C1 (inbound acceptor + handshake-as-receiver);
  v0.5 C2 (EPMD registration + visible-node mode);
  v0.5 C3 (per-peer pool primitives: connect_peer / accept_peer +
  PeerConnection drive/send surface for the node coordinator's unified pool);
  v0.5 C4 (split poll into gather/route + per-connection local-origin monitor
  table + NodeDownCause for the coordinator's concurrent drive + nodedown fan-out)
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
- Incoming control message decode: SEND, REG_SEND, MONITOR_P, DEMONITOR_P, EXIT2,
  LINK, UNLINK (the subset required for v0.3 RPC and PubSub).
- Outgoing control message encode: SEND, REG_SEND.
- ETF-encoded term transport via `erly-etf` + `erly-erldist-tokio`.
- RPC support: `rpc:call/4` encoding and reply decode via `erly-rpc-tokio` (C3).
- v0.4 P2: bignum wire format. ETF `SMALL_BIG_EXT` (tag 110) +
  `LARGE_BIG_EXT` (tag 111) encode/decode for `Repr::BigInt(_)`. Sign
  byte + little-endian magnitude bytes per OTP `external.c` enc_big.
  i64 values outside i32 range now promote to `SMALL_BIG_EXT` on
  encode (previously truncated through `INTEGER_EXT`).

## Out of scope

### Out of domain

- **TLS distribution.** Erlang TLS-over-distribution (`-proto_dist inet_tls`) is
  a v0.5 concern per the acceptance test; v0.3 uses plain TCP.

### Deferred (with engineering reason)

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
- **Distribution group leader and I/O routing.** The `user` process and remote
  I/O group leader are OTP infrastructure; required for Phoenix.PubSub's
  cross-node subscription routing, but the full I/O routing machinery defers to
  v0.4.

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
- Known boundary (C3 / erly follow-up): the EPMD-assigned creation in the
      `ALIVE2_RESP` is not threaded back into the acceptor's `HandshakeIdentity`
      (erly's public `bind` clones the identity verbatim and exposes no creation
      accessor on `DistListener`), so the handshake-advertised creation stays the
      `1` placeholder. This does not affect discovery (`port_please` / `nodes/0`);
      it only affects the creation word a peer embeds in pids/refs minted for
      this node. Threading the assigned creation needs an erly `DistListener`
      accessor; tracked for C3.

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
      `TEST_ERL_SNAME` so it self-skips headless. The mandatory-dflag set
      (incl. `DFLAG_V4_NC`) is also asserted directly in the `client` unit
      tests, which run everywhere.

### C3 deferred to v0.4

- [ ] RPC call/reply working (`rpc:call/4` from DREAM -> OTP node) via `erly-rpc-tokio`.
  Engineering reason: `rpc:call/4` requires a registered-name receiver on the
  remote node and a blocking wait for the reply term; implementing this safely
  requires the full code-server BIF surface (G1) so the remote module is
  locatable, plus a scheduler-level blocking-call primitive (v0.4 dirty-scheduler
  or async-blocking path). Building it without those consumers produces dead code.
  Deferred to v0.4 when G1 lands and `dreamvm-bif-ssl` drives a concrete RPC
  consumer.
- [x] Scope doc at `Status: ready` with release-readiness checklist clean (Z3 walk).

## Performance budget

- **Handshake latency**: under 10ms on a local loopback connection (dominated by
  TCP round-trips; DREAM overhead should be under 1ms).
- **Message throughput**: within 2x of OTP on a sustained send loop between nodes
  (1k messages/s baseline; not a gate for v0.3).
- **Benchmarks**: measure handshake latency and per-message roundtrip at B-chunk.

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
- `erly-erldist-tokio` (workspace dep) -- distribution channel.
- `erly-erldist` (workspace dep, v0.5 C4) -- base dist crate, for the public
  `NodeDownReason` carried by `DistEvent::Closed` (the tokio facade re-exports
  `DistEvent` but, pre-`nodedown-reason-reexport`, not its reason type). Drop
  once the facade re-export merges to erly main.
- `erly-epmd-tokio` (workspace dep) -- EPMD registration.
- `erly-rpc-tokio` (workspace dep) -- RPC call/reply.

## Open questions

- Does `dreamvm-distribution` hold the tokio runtime, or does it receive a handle
  from `dreamvm-sched`? Coordinate with `dreamvm-sched` at B-chunk start; sharing
  the sched's tokio runtime is preferred over a separate executor.

### Post-v0.4 deferrals (v0.5 pickup)

- **Dist exit-reason validation** (post-mortem W; assessed at post-v0.4 audit).
  `Signal::Down { reason }` is built from an ETF-decoded term;
  `term_conv` doesn't validate the shape. A malformed peer could
  ship junk that propagates through DOWN messages to the local
  process. Engineering reason for deferral: a peer is
  cookie-authenticated (partially trusted) at v0.3-v0.4; full
  validation is a trust/resilience hardening item for v0.5 multi-tenant
  scope. The fix shape (validate against atom / `{atom, [stack entries]}`
  / binary; substitute `{error, malformed_reason}`) is documented here
  for the v0.5 implementor.
