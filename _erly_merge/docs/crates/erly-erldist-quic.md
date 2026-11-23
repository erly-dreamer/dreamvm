# erly-erldist-quic

Status: ready
Release: v0.1
Layer: 5
Peer-OTP: N/A (QUIC multi-stream distribution transport over `erly-erldist` wire payloads)

## What this crate is

Tokio implementation of `AsyncAdapter` over multi-stream QUIC (`quinn` with
`runtime-tokio` and `rustls-ring`, `#![forbid(unsafe_code)]`, zero C/CMake
dependencies). Eliminates transport-layer TCP head-of-line (HoL) blocking while
preserving strict OTP per-pair causal FIFO signal and message ordering and full
mutual-TLS X.509 CN/SAN node-name pinning (reused from
`erly-erldist-tls-tokio`).

## Scope

### Three-class multi-stream QUIC architecture

- **Stream Class 0 (`StreamClass::Control`)** -- Dedicated bidirectional QUIC
  stream per peer connection. Runs the `Framing::Packet4` Erlang distribution
  handshake, `0x0000_0000` `net_ticktime` keepalive ticks, graceful `GOAWAY`
  notifications, and explicit `QuicDistConnection::sync_epoch` barriers.
- **Stream Class 1 (`StreamClass::CausalLane(0..L)`, default `L = 64`)** --
  Persistent unidirectional QUIC streams opened lazily on demand. Every
  PID-targeted distribution signal (`Send`, `SendSender`, `Exit`, `PayloadExit`,
  `Exit2`, `PayloadExit2`, `MonitorPExit` and `PayloadMonitorPExit` for both
  `Pid` and `Name` origins, `Link`, `UnlinkId`, `UnlinkIdAck`, `GroupLeader`,
  `SpawnReply`, `MonitorP(Pid)`, `DemonitorP(Pid)`, `AltactSigSend(Pid)`)
  hashes `Pid(to)` via `causal_lane_for(&msg, L)` onto the exact same QUIC
  stream (while `RegSend`/`MonitorP(Name)` hash `Name(to_name)`, `AliasSend`
  hashes `Alias(alias)`, and `SpawnRequest` hashes `SpawnFrom(from)`). Each
  causal lane owns its own independent `erly_erldist::Connection` (`AtomCache`
  + `DFLAG_FRAGMENTS` reassembler), so UDP packet reordering across lanes never
  races or corrupts `ATOM_CACHE_REF` slot indices and packet loss on one lane
  causes zero stall on the other `L - 1` lanes.
- **Stream Class 2 (`StreamClass::EphemeralBulk`, default `>= 256 KiB`)** --
  Dedicated short-lived unidirectional QUIC stream opened per large payload
  (`estimated_payload_bytes(&msg, threshold) >= threshold`), encoded as a
  self-contained passthrough distribution frame so zero lane `AtomCache` state
  is mutated. Inbound bulk streams read incrementally in `<= 64 KiB` chunks
  under a connection-wide `max_inflight_bulk_bytes` budget (default `64 MiB`).
  A `22 B` ticket carrying a `16 B` `BulkTransferToken` travels in sequence on
  the originating causal lane; the receiver's lane reader awaits that token in
  `BulkRendezvous` before delivering subsequent frames on that same lane,
  preserving strict same-receiver FIFO while keeping small RPCs on all other
  lanes completely unblocked.
- **Session resumption & NAT/port rebinding** -- `QuicClientEndpoint` partitions
  TLS 1.3 session stores by target `NodeName` (`1-RTT` session ticket
  resumption plus `0-RTT`-safe initiator `send_name` transmission when
  `allow_0rtt_handshake` is enabled, re-verifying `ServerSidePinVerifier`
  against the resumed peer certificate chain) and supports live UDP socket
  migration via `QuicClientEndpoint::rebind` and
  `QuicDistConnection::rebind_local_socket` without dropping distribution links.

### Public surface

```rust
pub const QUIC_DIST_ALPN: &[u8];
pub const DEFAULT_CAUSAL_LANES: usize = 64;
pub const MAX_CAUSAL_LANES: usize = 256;
pub const DEFAULT_BULK_THRESHOLD_BYTES: usize = 256 * 1024;
pub const DEFAULT_MAX_INFLIGHT_BULK_BYTES: usize = 64 * 1024 * 1024;
pub const BULK_TICKET_FRAME_LEN: usize = 22;

pub enum StreamClass {
    Control,
    CausalLane(u8),
    EphemeralBulk { lane: u8 },
}

pub struct BulkTransferToken(pub [u8; 16]);

pub struct QuicTransportTuning { /* causal_lanes, bulk_threshold_bytes, windows, allow_0rtt_handshake */ }
pub struct QuicConnectOptions { /* timings, backpressure, TlsConfig, QuicTransportTuning */ }
pub struct QuicAcceptOptions { /* timings, backpressure, TlsServerConfig, QuicTransportTuning */ }

pub struct QuicClientEndpoint { /* reusable quinn::Endpoint + TLS 1.3 session store */ }
pub struct QuicDistListener { /* EPMD-registered QUIC listener */ }
pub struct QuicDistListenerNoEpmd { /* direct-UDP QUIC listener */ }
pub struct QuicDistConnection { /* implements AsyncAdapter + LocalAsyncAdapter */ }
pub struct QuicDistStats { /* DistConnectionStats + lane, bulk, epoch, resumption counters */ }
pub enum QuicDistError { /* 32 typed variants */ }

pub fn causal_lane_for(msg: &DistMessage, lane_count: usize) -> usize;
pub fn estimated_payload_bytes(msg: &DistMessage, cap: usize) -> usize;
pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &QuicConnectOptions,
) -> Result<QuicDistConnection, QuicDistError>;
pub async fn connect_at(
    peer_addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &QuicConnectOptions,
) -> Result<QuicDistConnection, QuicDistError>;
pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: QuicAcceptOptions,
) -> Result<QuicDistListener, QuicDistError>;
pub async fn bind_without_epmd(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: QuicAcceptOptions,
) -> Result<QuicDistListenerNoEpmd, QuicDistError>;
```

## Out of scope

### Out of domain

- **Unreliable QUIC `DATAGRAM` actor sends.** OTP requires reliable per-pair
  causal FIFO delivery while a distribution link is alive; all distribution
  signals and messages use reliable QUIC streams.
- **Stock C BEAM wire interoperability without a QUIC distribution module.**
  Stock OTP ships `inet_tcp_dist` and `inet_tls_dist`; mixed clusters talking
  to stock OTP nodes use `erly-erldist-tokio` or `erly-erldist-tls-tokio`.
- **Multi-hop overlay routing (`hub_tier` / `hyparview`).** Cluster topology
  routing sits above the point-to-point `AsyncAdapter` transport tier.

### Deferred (with engineering reason)

- **Pluggable non-UDP virtual packet fabric on `QuicClientEndpoint`.**
  *Engineering reason:* `quinn::Endpoint::new_with_abstract_socket` exposes an
  `AsyncUdpSocket` trait suitable for deterministic in-memory simulation
  fabrics, but coupling to a simulator socket trait belongs in the simulation
  harness once its packet-scheduler interface is finalized rather than in the
  foundational transport crate.

## Definition of done for v0.1

- [x] `#![forbid(unsafe_code)]` and `#![warn(missing_docs)]` with `quinn` on
  `rustls-ring` (zero `aws-lc-sys`).
- [x] Full `LocalAsyncAdapter` / `AsyncAdapter` implementation compatible with
  `erly-rpc-tokio` and `erly-dist-pool-tokio`.
- [x] Mutual-TLS + X.509 CN/SAN node-name pinning acceptance and rejection
  tests (both initiator `ServerSidePinVerifier` and post-handshake acceptor
  `ClientSidePinVerifier`, including IPv6 `[::1]` SAN matching).
- [x] 64-lane concurrent RPC and signal causal FIFO preservation + per-lane
  `AtomCache` isolation under packet delay/loss.
- [x] Stream Class 2 ephemeral bulk (`> 256 KiB`) transfer interleaved with
  sub-millisecond small RPCs without HoL blocking while preserving same-lane
  causal order via `BulkTransferToken`.
- [x] `1-RTT` / `0-RTT`-safe TLS 1.3 session resumption and live UDP socket
  NAT/port rebinding survival tests.
