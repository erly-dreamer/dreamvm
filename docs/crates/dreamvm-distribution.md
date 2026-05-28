# dreamvm-distribution

Status: ready (C1+C2 shipped; C3 RPC deferred to v0.4 with engineering reason)
Milestone: v0.3; v0.4 (P2 bignum wire format SMALL_BIG_EXT/LARGE_BIG_EXT; term_conv NativeRecord follow-ups)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`; stays at 8 -- pure wire-format, no execution loop)

## What this crate is

DREAM's Erlang distribution client: the layer that connects a DREAM node to remote
BEAM (or DREAM) nodes using the Erlang Distribution Protocol. At v0.3 the mode is
initiator-only: DREAM can connect to a remote node (dial out) and exchange
distribution handshake messages (the DIST_HDR + control messages).
DREAM does not yet accept inbound connections from remote nodes (that is the
acceptor half, deferred to v0.4). Built on the erly distribution crates:
`erly-erldist-tokio` for the distribution channel, `erly-epmd-tokio` for EPMD
interaction, and `erly-rpc-tokio` for the RPC call/reply protocol (consumed at C3).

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

- **Inbound connection acceptor.** Accepting incoming distribution connections from
  remote nodes is the symmetric half of this crate's work and defers to v0.4 (the
  initiator-only model is sufficient for the v0.3 Phoenix readiness target).
- **TLS distribution.** Erlang TLS-over-distribution (`-proto_dist inet_tls`) is
  a v0.5 concern per the acceptance test; v0.3 uses plain TCP.

### Deferred (with engineering reason)

- **Acceptor (inbound connection handling).** v0.4. Engineering reason: v0.3
  requires DREAM to initiate connections for distributed tests and RPC; fully
  symmetric distribution (both ends initiating) is v0.4 when the cluster topology
  model is established.
- **Distribution group leader and I/O routing.** The `user` process and remote
  I/O group leader are OTP infrastructure; required for Phoenix.PubSub's
  cross-node subscription routing, but the full I/O routing machinery defers to
  v0.4.

## BEAM-compat deviations (known gaps)

- **SEND/SEND_SENDER: no wakeup for Waiting processes -- RESOLVED at C2 fix-pass.**
  The SEND and SEND_SENDER routing paths in `router.rs` now push the target pid
  into `ProcessTable::pending_signal_wakeups` immediately after a successful
  `ProcessTable::send`, matching the wakeup path used by signal delivery.  The
  scheduler drains `pending_signal_wakeups` at slot boundaries and calls
  `pool.wake` for any process still in `Waiting` state.  Regression tests in
  `router.rs` confirm wakeup population for both SEND and SEND_SENDER; the same
  fix is applied to `DreamNode::route_reg_send` in `dreamvm-node`.

## Definition of done

### C1 ships (done)

- [x] Outbound EPMD client: resolve remote node port via `erly-epmd-tokio`.
- [x] Outbound distribution handshake completing against a live OTP node.
- [x] Incoming SEND and SEND_SENDER routed to process mailboxes.
- [x] Incoming EXIT / EXIT2 / PAYLOAD_EXIT routed as `Signal::Exit`.
- [x] Incoming LINK routed as `Signal::Link`.
- [x] Incoming MONITOR_P_EXIT / PAYLOAD_MONITOR_P_EXIT routed as `Signal::Down`.
- [x] ETF <-> DREAM term conversion for the common term shapes.
- [x] All workspace gates green.

### C2 wires (fix-pass complete)

- [ ] EPMD registration: DREAM node visible to `erl -name` (visible-node mode).
      Deferred to v0.5. Engineering reason: EPMD registration requires the
      inbound-connection acceptor half of the dist handshake; erly v0.1 has
      an open bug in the acceptor path. Visible-node mode is a v0.5 concern
      per the Phoenix LiveView clustered acceptance target.
- [x] REG_SEND name lookup via registered-name table (introduced by `dreamvm-node`
      C2; `DreamNode::route_reg_send` resolves names and delivers to mailboxes).
- [x] Wakeup propagation for remote SEND to Waiting processes: SEND, SEND_SENDER,
      and REG_SEND now push to `pending_signal_wakeups` after delivery.  See
      BEAM-compat deviations section (resolved at C2 fix-pass).
- [ ] Live-node integration test: deferred to v0.4 with engineering reason --
      requires a sibling-`erl`-spawn test harness (spawn an OTP node in the test
      process, run the handshake, verify receipt).  The test structure lands at v0.4
      with G1 OTP-acceptance integration.  `dreamvm-node.md` matches this deferral.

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

- **Differential oracle**: no static TOML oracle file. The OTP distribution
  protocol is the oracle by construction; conformance is tested via live-node
  round-trips against the pinned OTP node. A static oracle file would capture
  snapshot byte sequences from a single handshake session, but the EPMD port
  assignment and challenge nonces are not reproducible, so the committed-TOML
  pattern from ADR 0008 does not apply to the transport layer. The live-node
  integration test ("DREAM connects to a C BEAM node") is the acceptance gate;
  it is gated behind the `TEST_ERL_SNAME` environment variable and runs against
  the pinned OTP. Oracle entries (26 oracle count = 0 static; full conformance
  via round-trip).
- **Oracle gap**: no static oracle gap to document; the protocol is the oracle.
  The live-node integration test at C2 is the functional replacement.
- **Integration tests**: spin up an OTP node (`erl -name ...`), connect from DREAM,
  exchange messages, verify receipt. Requires a running OTP; gated by `mise` pinned
  OTP. The live-node integration test lands at C2 as the "DREAM connects to a C
  BEAM node" acceptance criterion; no `tests/` directory exists yet at C1.
- **Unit tests**: 19 unit tests at C1 (10 router, 9 term_conv) + 1 doc-test.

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
- `erly-epmd-tokio` (workspace dep) -- EPMD registration.
- `erly-rpc-tokio` (workspace dep) -- RPC call/reply.

## Open questions

- Does `dreamvm-distribution` hold the tokio runtime, or does it receive a handle
  from `dreamvm-sched`? Coordinate with `dreamvm-sched` at B-chunk start; sharing
  the sched's tokio runtime is preferred over a separate executor.

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **Dist exit-reason validation missing** (post-mortem W).
  `Signal::Down { reason }` is built from an ETF-decoded term;
  `term_conv` doesn't validate the shape. A malformed peer could
  ship junk that propagates through DOWN messages to the local
  process. Security concern -- a peer is partially trusted (cookie-
  authenticated) but not validated for term-shape correctness. v0.4
  fix: when converting incoming EXIT / DOWN / EXIT2 reasons, validate
  the shape against a small accept-list (atom; `{atom, [stacktrace
  entries]}`; binary) and substitute `{error, malformed_reason}` on
  divergence. Adds a `BEAM-compat deviations` entry below.
