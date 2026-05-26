# dreamvm-distribution

Status: in progress (v0.3 C1 shipped; acceptor + REG_SEND name-table + RPC deferred)
Milestone: v0.3
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's Erlang distribution client: the layer that connects a DREAM node to remote
BEAM (or DREAM) nodes using the Erlang Distribution Protocol. At v0.3 the mode is
initiator-only: DREAM can connect to a remote node (dial out), register with EPMD,
and exchange distribution handshake messages (the DIST_HDR + control messages).
DREAM does not yet accept inbound connections from remote nodes (that is the
acceptor half, deferred to v0.4). Built on the erly distribution crates:
`erly-erldist-tokio` for the distribution channel, `erly-epmd-tokio` for EPMD
interaction, and `erly-rpc-tokio` for the RPC call/reply protocol.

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

- EPMD registration: register DREAM's node name and port with local EPMD via
  `erly-epmd-tokio`.
- Outbound distribution connection: dial a named remote node, complete the
  authentication handshake.
- Distribution handshake using the DREAM node cookie (BEAM-compatible shared secret).
- Incoming control message decode: SEND, REG_SEND, MONITOR_P, DEMONITOR_P, EXIT2,
  LINK, UNLINK (the subset required for v0.3 RPC and PubSub).
- Outgoing control message encode: SEND, REG_SEND.
- ETF-encoded term transport via `erly-etf` + `erly-erldist-tokio`.
- RPC support: `rpc:call/4` encoding and reply decode via `erly-rpc-tokio`.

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

## Definition of done

- [ ] EPMD registration working (DREAM node visible to `erl -name`).
- [ ] Outbound distribution handshake completing against a live OTP node.
- [ ] Incoming SEND and REG_SEND routed to process mailboxes.
- [ ] RPC call/reply working (`rpc:call/4` from DREAM -> OTP node).
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.

## Performance budget

- **Handshake latency**: under 10ms on a local loopback connection (dominated by
  TCP round-trips; DREAM overhead should be under 1ms).
- **Message throughput**: within 2x of OTP on a sustained send loop between nodes
  (1k messages/s baseline; not a gate for v0.3).
- **Benchmarks**: measure handshake latency and per-message roundtrip at B-chunk.

## Test strategy

- **Integration tests**: spin up an OTP node (`erl -name ...`), connect from DREAM,
  exchange messages, verify receipt. Requires a running OTP; gated by `mise` pinned
  OTP.
- **Differential oracle**: control message encoding/decoding against pinned OTP
  (ADR 0008); ETF round-trip fidelity.
- **Unit tests**: handshake state machine transitions with mock TCP streams.

## Runtime stance

Async (tokio); built on `erly-erldist-tokio`. Layer-8 crate -- depends on
`dreamvm-sched` (layer 7) for tokio runtime integration and on `dreamvm-mailbox`
(layer 5) for message delivery. Per ADR 0002.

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
- Which distribution capability flags (`DFLAG_*`) does DREAM advertise in the
  handshake? Start with a conservative set matching OTP 26; add flags as features
  land.
