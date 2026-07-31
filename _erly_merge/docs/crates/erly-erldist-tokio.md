# erly-erldist-tokio

Status: ready
Release: v0.1
Layer: 5
Peer-OTP: 26.0+ (the default supported peer range)

## What this crate is

Tokio implementation of the `AsyncAdapter` trait for the
Erlang distribution protocol. Drives the sans-io `Connection` /
`Handshake` state machines from `erly-erldist` over any stream
implementing `AsyncRead + AsyncWrite + Unpin + Send`. Plain TCP
(`S = tokio::net::TcpStream`) is the default instantiation; a
non-TCP stream (an in-memory duplex pipe, a fault-injecting or
recording wrapper, a future QUIC stream) is interchangeable as
`S`. Consumed by `erly-rpc-tokio`, `erly-dist-pool-tokio`,
`erly-node-tokio`, and the `erly-X-tokio` capability clients.

Sibling of `erly-erldist-blocking`. Both implement adapters over
the same sans-io `erly-erldist` codec; they differ only in the
I/O driver.

## Scope

### Public surface

```rust
// Re-exports from erly-erldist.
pub use erly_erldist::{
    AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection,
    DFlag, DFlags, DistError, DistEvent, DistMessage, HandshakeIdentity,
    HandshakeRole, LocalAsyncAdapter, MonitorTarget, NodeDownReason, PeerInfo,
    TrafficObserver,
};

// Re-exports from erly-epmd-tokio.
pub use erly_epmd_tokio::{EpmdClient, EpmdRegistration};

// Re-exports of tokio io traits + the default stream type, so callers
// can name `DistConnection<S>` bounds without adding tokio as a direct dep.
pub use tokio::io::{AsyncRead, AsyncWrite};
pub use tokio::net::TcpStream;

/// Generic over the stream type. Default `S = TcpStream`; any
/// `S: AsyncRead + AsyncWrite + Unpin + Send` is interchangeable as the
/// transport.
pub struct DistConnection<S = TcpStream>
where S: AsyncRead + AsyncWrite + Unpin + Send
{ /* opaque */ }

/// Plaintext TCP alias: `DistConnection<TcpStream>`.
pub type TcpDistConnection = DistConnection<TcpStream>;

pub struct ConnectOptions {
    pub epmd_address: SocketAddr,
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    pub net_ticktime: Duration,
    pub tick_intensity: u32,
    pub max_pending_writes_bytes: usize,
    pub backpressure_warn_pct: u8,
    pub backpressure_recover_pct: u8,
    pub alive_resolution: AliveResolution,
    pub dynamic_name_admission: Option<DynamicNameAdmission>,
}

pub enum AliveResolution { Decline, Replace }

/// Error returned by an async wait-pending resolver.
pub type WaitPendingError = Box<dyn Error + Send + Sync + 'static>;

pub type WaitPendingResolver = Arc<
    dyn Fn(NodeName) -> Pin<Box<dyn Future<Output = Result<(), WaitPendingError>> + Send>>
    + Send + Sync,
>;

/// Assigns a concrete node identity to an inbound dynamic-name peer.
pub type DynamicNameAssigner = Arc<dyn Fn(&str) -> Option<(NodeName, u32)> + Send + Sync>;

/// Error returned by a dynamic local-name admission callback.
pub type DynamicNameAdmissionError = Box<dyn Error + Send + Sync + 'static>;

/// Admits the exact local identity proposed by a dynamic-name acceptor.
pub type DynamicNameAdmission = Arc<
    dyn Fn(&NodeName, u32) -> Result<(), DynamicNameAdmissionError>
    + Send + Sync + 'static,
>;

pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection<TcpStream>, DistTokioError>;

// Test helper: bypass EPMD, connect directly to a known address.
pub async fn connect_at(
    addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection<TcpStream>, DistTokioError>;

/// Public seam for non-TCP transports: drive the initiator handshake over
/// any `S: AsyncRead + AsyncWrite + Unpin + Send`. `#[doc(hidden)]` (test /
/// advanced use).
pub async fn connect_with_stream<S>(
    stream: S,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection<S>, DistTokioError>
where S: AsyncRead + AsyncWrite + Unpin + Send;

/// Acceptor twin of `connect_with_stream`. `#[doc(hidden)]`.
pub async fn accept_with_stream<S>(
    stream: S,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    accept_predicate: &(dyn Fn(&NodeName) -> AcceptDecision + Send + Sync),
) -> Result<DistConnection<S>, DistTokioError>
where S: AsyncRead + AsyncWrite + Unpin + Send;

impl<S: AsyncRead + AsyncWrite + Unpin + Send> AsyncAdapter for DistConnection<S> {
    type Error = DistTokioError;
    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error>;
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> DistConnection<S> {
    pub fn peer(&self) -> &PeerInfo;
    pub fn negotiated_flags(&self) -> DFlags;
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats>;
    pub fn local_node_name(&self) -> &NodeName;
    pub fn local_creation(&self) -> u32;
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>);
    pub fn clear_traffic_observer(&mut self);
    pub fn pending_write_bytes(&self) -> usize;

    /// Encode and queue a message without flushing (accumulating-producer seam).
    pub fn enqueue(&mut self, msg: DistMessage) -> Result<(), DistTokioError>;

    /// Non-blocking partial flush; returns bytes drained from the write buffer.
    pub fn try_flush(&mut self) -> Result<usize, DistTokioError>;

    // The `AsyncAdapter` impl routes `enqueue` / `try_flush` /
    // `pending_write_bytes` to these, mapping `WriteBufferFull` to
    // `erly_erldist::EnqueueError::BufferFull` (which hands the message
    // back) and every other error to `EnqueueError::Fatal`.

    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent>;
    pub fn stats(&self) -> DistConnectionStats;
    pub async fn health_check(&mut self) -> Result<(), DistTokioError>;
    // Short-timeout poll for multi-peer drivers; the inbound read is clamped
    // to `min(read_timeout, tick_interval)` so a quiet peer returns promptly.
    // Ticks/deadline still run every call, so it must be polled at least once
    // per tick interval to stay net-tick-alive.
    pub async fn poll_with_timeout(&mut self, read_timeout: Duration) -> Result<Vec<DistEvent>, DistTokioError>;
    pub async fn close(self) -> Result<(), DistTokioError>;
}

pub enum DistConnectionEvent {
    HandshakeBegin,
    HandshakeComplete { peer: NodeName, peer_creation: u32 },
    TickSent,
    TickReceived,
    BackpressureWarning { pending_bytes: usize, threshold: usize },
    BackpressureRecovered,
    PeerNotResponding,
    PeerClosed { reason: NodeDownReason },
    Closed,
}

pub struct DistConnectionStats {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub messages_sent: u64,
    pub messages_received: u64,
    pub ticks_sent: u64,
    pub ticks_received: u64,
    pub last_event_at: Option<Instant>,
    pub connected_at: Instant,
    pub current_pending_write_bytes: usize,
    pub negotiated_flags: DFlags,
    pub atom_cache: Option<AtomCacheStats>,
}

pub struct DistListener { /* opaque; EPMD-registered */ }
pub struct DistListenerNoEpmd { /* opaque; no EPMD registration */ }
pub struct AcceptedDistHandshake { /* opaque */ }

pub struct AcceptOptions {
    pub epmd_address: SocketAddr,
    pub handshake_timeout: Duration,
    pub net_ticktime: Duration,
    pub tick_intensity: u32,
    pub max_pending_writes_bytes: usize,
    pub backpressure_warn_pct: u8,
    pub backpressure_recover_pct: u8,
    pub max_simultaneous_handshakes: u32,
    pub wait_pending_resolver: Option<WaitPendingResolver>,
    pub dynamic_name_assigner: Option<DynamicNameAssigner>,
}

pub enum AcceptDecision { Accept, AllowSimultaneous, Refuse, NotAllowed, UpPending }

pub enum TimeoutStage {
    Connect, Write, Read,
    HandshakeWrite, HandshakeRead,
    AcceptHandshakeWrite, AcceptHandshakeRead,
    HealthCheck,
}

pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: AcceptOptions,
) -> Result<DistListener, DistTokioError>;

pub async fn bind_without_epmd(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: AcceptOptions,
) -> Result<DistListenerNoEpmd, DistTokioError>;

impl DistListener {
    pub fn set_creation(&mut self, creation: u32);
    pub async fn accept(&mut self) -> Result<DistConnection<TcpStream>, DistTokioError>;
    pub async fn accept_handshake(&mut self)
        -> Result<AcceptedDistHandshake, DistTokioError>;
    pub async fn accept_with_timeout(&mut self, timeout: Duration)
        -> Result<Option<DistConnection<TcpStream>>, DistTokioError>;
    pub fn local_addr(&self) -> SocketAddr;
    pub fn epmd_registered_port(&self) -> u16;
    pub fn creation(&self) -> u32; // EPMD-assigned creation adopted by `bind`
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    );
}

impl DistListenerNoEpmd {
    pub fn local_addr(&self) -> SocketAddr;
    pub fn listen_port(&self) -> u16;
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    );
    pub async fn accept(&mut self) -> Result<DistConnection<TcpStream>, DistTokioError>;
    pub async fn accept_with_timeout(&mut self, timeout: Duration)
        -> Result<Option<DistConnection<TcpStream>>, DistTokioError>;
}

impl AcceptedDistHandshake {
    pub async fn complete(self) -> Result<DistConnection<TcpStream>, DistTokioError>;
}

pub enum DistTokioError {
    EpmdLookup(erly_epmd_tokio::EpmdTokioError),
    EpmdRegister(erly_epmd_tokio::EpmdTokioError),
    PeerNotRegistered { name: String },
    Resolve { host: String, port: u16, source: io::Error },
    ResolveTimeout { host: String, port: u16 },
    Connect { addr: SocketAddr, source: io::Error },
    Bind { addr: SocketAddr, source: io::Error },
    Accept(io::Error),
    Write(io::Error),
    Read(io::Error),
    Timeout { stage: TimeoutStage },
    ClosedDuringHandshake { reason: CloseReason },
    AuthFailed { stage: AuthStage },
    PeerVersionTooOld { peer_supports: Option<u16> },
    MissingMandatoryFlags { missing: DFlags },
    EncodeOnSend(DistError),
    DecodeAfterHandshake(DistError),
    WriteBufferFull { pending_bytes: usize },  // queued >= max_pending_writes_bytes
    PeerNotResponding,
    InvalidConfig { reason: &'static str },
    TooManyPendingHandshakes { limit: u32 },
    Closed,
    AcceptRefused { peer: Option<NodeName>, decision: AcceptDecision },
    WaitPendingRejected { source: WaitPendingError },
    PeerStatusNok,
    PeerStatusNotAllowed,
    HandshakeFrameTooLarge { len: usize, max: usize },
    ConnectionAliveDeclined,
    DynamicNameRejected {
        name: NodeName,
        creation: u32,
        source: DynamicNameAdmissionError,
    },
    PeerAbortedAlive,
    BadAliveReply { got: Vec<u8> },
}
```

`TimeoutStage` mirrors `erly_erldist_blocking::TimeoutStage`
variant-for-variant: `Connect`, `Write`, `Read`, `HandshakeWrite`,
`HandshakeRead`, `AcceptHandshakeWrite`, `AcceptHandshakeRead`,
`HealthCheck`. The two enums live in separate crates
(`erly-erldist-tokio` has no runtime dep on the blocking sibling),
so the type is defined locally rather than re-exported.

### What's in v0.1

- Async TCP connect with optional timeout.
- EPMD lookup via `erly-epmd-tokio` (Wave 2 sibling).
- Full dist handshake including DFLAG negotiation, atom cache
  setup, optional spawn / alias features.
- `AsyncAdapter` impl with `Vec<DistEvent>` return on `poll`
  (preserves the codec's `Closed`-exactly-once contract;
  see ADR 0028).
- `DistListener` for accepting inbound dist connections
  (consumed by `erly-node-tokio`), including split
  socket-accept / handshake completion for spawned handshake tasks.
- `bind` adopts the EPMD-assigned creation: after the `ALIVE2_REQ`
  registration succeeds it overwrites the caller's placeholder
  `HandshakeIdentity::creation` with the value EPMD returned, so every
  accepted connection advertises the current incarnation's creation
  (`DistConnection::local_creation` reflects it) and `DistListener::creation()`
  exposes it for a caller minting local pids/ports/refs. Mirrors OTP's
  `net_kernel:set_node(Node, Creation)` -> `erlang:setnode(Node, Creation)`
  (`lib/kernel/src/net_kernel.erl`), where the `erl_epmd:register_node/3`
  creation becomes the node's own.
- Registered and externally managed listeners expose `set_creation` so a
  node coordinator can finalize the local incarnation after registration and
  before any accept clones the handshake identity.
- Acceptor policy parity with the blocking sibling for normal accept,
  `ok_simultaneous`, `not_allowed`, `nok`, and `up_pending`.
- Inbound dynamic-name assignment through `dynamic_name_assigner`;
  assigned names still pass through the accept predicate, and
  unset or rejected assignments return `not_allowed`.
- Outbound dynamic-name admission through the synchronous,
  nonblocking `dynamic_name_admission` callback. It runs after
  `named:` validation and before a challenge reply. `None`
  auto-accepts for compatibility; callback errors retain their
  typed source in `DistTokioError::DynamicNameRejected`.
- `health_check` for liveness probing.
- `stats` for per-connection counters (bytes in/out, ticks,
  rpcs, backpressure waterline).

### What's in v0.1 (additions, unreleased): pluggable transport (dreamvm ADR 0035)

(The "ADR 0035" here is the *dreamvm* workspace's
`0035-pluggable-distribution-transport.md`, not this repo's ADR
0035, which covers the inbound spawn-request seam.)

`DistConnection` becomes generic over `S: AsyncRead + AsyncWrite +
Unpin + Send` with a default of `TcpStream`. Plain TCP remains the
default instantiation (`DistConnection<TcpStream>` alias
`TcpDistConnection`); any stream implementing the bounds is now
interchangeable as the transport. The I/O driver is written once
in this crate (transport.rs's `flush_write_buf` and
`try_flush_write_buf`), parameterised over `S`.

- `pub struct DistConnection<S = TcpStream>` with the bounds on `S`.
  Default type parameter keeps every downstream consumer
  (`erly-cluster-tokio`, `erly-rpc-tokio`, `erly-dist-pool-tokio`,
  `erly-node-tokio`, the `erly-X-tokio` clients) source-compatible:
  no turbofish required at existing call sites that referenced
  `erly_erldist_tokio::DistConnection` as a default-tp agent
  parameter.
- `pub type TcpDistConnection = DistConnection<TcpStream>;` for
  callers that prefer an explicit name.
- Two `#[doc(hidden)] pub` seams for non-TCP transports:
  `connect_with_stream<S>(stream, local, peer, cookie, options)` and
  `accept_with_stream<S>(stream, local, cookie, options, predicate)`.
  They drive the full dist handshake over any `S` and return a
  `DistConnection<S>`. `connect` / `connect_at` and the listener
  accept path remain TCP-specific (`S = TcpStream`).
- TCP-specific setup (`set_nodelay`) moved from the generic
  handshake driver into the TCP-specific call sites (the listener
  accept path and the `connect` / `connect_at` TCP setup), since
  `set_nodelay` is `TcpStream`-specific and does not belong in a
  generic-over-`S` driver.
- `try_flush_write_buf` switched from `TcpStream::try_write`
  (TCP-specific) to `Pin::poll_write` with a noop waker (generic
  over `S: AsyncWrite + Unpin`), treating `Pending` as `WouldBlock`.
  Same non-blocking semantics, same backpressure properties; works
  for any `AsyncWrite` stream. The TLS sibling already used this
  pattern for its non-blocking flush.
- New test `tests/in_memory_transport.rs`: drives a
  `DistConnection<tokio::io::DuplexStream>` pair end-to-end through
  an in-process byte pipe (no TCP, no EPMD, no listener). Both sides
  complete the dist handshake over the pipe via the new seams and
  exchange a real `RegSend` message in both directions. A second
  case verifies the `Closed`-exactly-once contract on peer drop.
  This is the proof that dreamvm's in-memory transport use case
  (dreamvm ADR 0035 Option B's load-bearing claim) is realisable
  on top of the generic driver.

  The default type parameter makes the change source-compatible at
  the call site: existing `use erly_erldist_tokio::DistConnection`
  references continue to resolve to `DistConnection<TcpStream>`. The
  crate version stays at 0.1.0 (unreleased); the generic surface
  ships as part of the first v0.1 cut.

### Out of scope

#### Out-of-domain
- **TLS.** Handled by sibling `erly-erldist-tls-tokio`.
- **Blocking I/O.** Handled by `erly-erldist-blocking`.
- **`LocalAsyncAdapter` (non-`Send`) impl.** This crate
  implements only `AsyncAdapter` (Send-bounded). A future
  `erly-erldist-tokio-local` would slot in for thread-per-
  core / `LocalSet` callers.

#### Measured and declined

Neither out-of-domain nor engineering-deferred: in-domain work
that a measurement decided against. A future release does not
pick it up unless the evidence changes.

- **io_uring socket backend.** Measured and declined; see ADR
  0037. The proposal was a Linux-only, default-off Cargo feature
  collapsing the per-round-trip read+write syscall pair via
  `io_uring` submission queues, gated by the >=20% improvement
  criterion in dreamvm's ADR 0009. `benches/dist_rtt.rs`
  decomposes the small-message round trip and finds the residual
  is not syscalls: ~1.6 us is codec and state machine, ~1.9 us is
  the kernel moving the bytes, and ~58% of the total is the two
  tokio multi-thread scheduler parks that the same code does not
  pay on a current-thread runtime (~1.95 voluntary context
  switches per round trip versus zero). A socket backend cannot
  reach the scheduler share -- an `io_uring` completion wakes a
  parked tokio task through the same path an epoll readiness
  event does -- so the addressable share is under 10% and the
  criterion is unreachable. Inline ring busy-polling, the one
  mode that would bypass the wake path, is independently
  foreclosed by the pool-tier idle-CPU budget in
  `docs/stewardship/performance-bar.md`. Both implementation
  routes also break the `AsyncRead + AsyncWrite` transport seam:
  `tokio-uring`'s stream is ownership-passing (`BufResult`) by
  necessity and needs its own runtime, and the low-level
  `io-uring` bindings put the unsafe here, where a mid-read drop
  of `poll` would leave the kernel writing into freed memory.
  Reopening needs a workload whose codec and scheduler shares are
  small and whose syscall share is large; bulk large-frame
  transfer is the plausible candidate, and it is not this
  workload.

## Definition of done for v0.1

- [x] `cargo build --workspace` clean.
- [x] `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- [x] `cargo test --workspace` passes.
- [x] `cargo xtask check-layers` passes; this crate at layer 5.
- [x] `just preflight` passes.
- [x] Differential oracle inherited from `erly-erldist` per
  ADR 0016; `sibling_equivalence_oracle` in `tests/realotp.rs`
  connects both the blocking and tokio adapters to the same
  OTP peer and asserts identical peer name and mandatory
  flag bits post-handshake.
- [x] OtpFixture integration tests: `connect_poll_close`,
  `sibling_equivalence_oracle`, `bind_adopts_epmd_assigned_creation`
  (plus loopback-only variants for listener, simultaneous,
  up_pending, dynamic-name, predicate, and handshake-limit
  paths -- all in `tests/realotp.rs`).
- [x] Cancellation-safety documented at each async entry point
  (see doc comments on `AsyncAdapter::poll` and
  `poll_with_timeout`; `poll_with_timeout` tests verify the
  bounded read-window contract at `tests/unit.rs`).
- [x] Health-check test: `health_check_does_not_lose_application_messages`
  and `health_check_failed_tick_send_records_send_net_tick_failed`
  in `tests/unit.rs`.
- [x] Listener accept test: `listener_accept_no_epmd` and
  `bind_adopts_epmd_assigned_creation` in `tests/realotp.rs`;
  acceptor error propagation tests
  `acceptor_rejects_dynamic_name_without_assigner` and
  `acceptor_eof_after_send_name_returns_closed_during_handshake`
  in `tests/unit.rs`.

## Trust model

Same as `erly-erldist-blocking`: trust the bytes from the
configured cookie-authenticated peer. Decode errors surface as
typed errors. No defence against a hostile peer beyond what
the dist handshake provides.

## Test strategy

- Differential against `erly-erldist-blocking` on every
  encode/decode operation (sibling-equivalence).
- OtpFixture integration tests with the `mise.toml`-pinned
  toolchain.
- Cancellation-safety tests at each `.await` point.

Note: framing round-trip property tests live at the `erly-erldist`
sans-io layer (which already carries them). This crate wraps the
sans-io codec without adding framing logic of its own, so there is
nothing to cover here that isn't already covered there.

## Performance budget

- Workload: small-message round trip on an established
  connection -- `send` a `DistMessage::Send` carrying one atom
  (35 bytes on the wire steady-state), `poll` the reply. This is
  dreamvm's latency-sensitive path and the workload the ADR 0015
  deferral was waiting for. Connection setup is a separate,
  cold-path concern: connect latency is dominated by the TCP
  round-trips and the handshake, not by this adapter.
- Budget: under 15 us per small-message round trip over loopback
  on a multi-thread tokio runtime, and under 7 us on a
  current-thread runtime; under 2.5 us with the socket removed
  (the codec and state-machine floor). Partial writes advance
  through the reusable write buffer without shifting the queued
  suffix. Idle: zero CPU (parked at the read future).
- Benchmarks: `crates/erly-erldist-tokio/benches/dist_rtt.rs`
  (Criterion, `cargo bench -p erly-erldist-tokio`). It does not
  just time the round trip -- it decomposes it against a codec
  floor (`tokio::io::duplex`, no socket), a kernel floor
  (blocking `std::net`), and the same async bytes with and
  without a real park per direction.
- Measured, 8 repetitions in fresh processes on an idle 24-core
  x86_64 Linux 7.1 host: `dist_rtt/duplex` 1.65 us,
  `transport_floor/blocking_tcp` 1.93 us,
  `transport_floor/tokio_tcp` 2.94 us,
  `transport_floor/tokio_tcp_tasked` 8.61 us,
  `dist_rtt/tcp_current_thread` 5.17 us, `dist_rtt/tcp` 12.52 us.
  Absolute point estimates move 12-49% run to run on this host,
  so read the paired comparisons, not the absolute deltas.
- What that decomposition says: of a 12.5 us multi-thread round
  trip, ~1.6 us is codec and state machine, ~1.9 us is the kernel
  moving the bytes, and ~58% is the two tokio multi-thread
  scheduler parks (~1.95 voluntary context switches per round
  trip; zero on a current-thread runtime, for byte-identical
  work). The runtime flavour is the lever, not the socket
  backend. ADR 0037 carries the full evidence and closes the
  io_uring proposal on it.

## Runtime stance

Tokio multi-thread runtime. `AsyncAdapter` futures are
`Send`-bounded. Callers wanting single-threaded async use a
future `erly-erldist-tokio-local` sibling: the trait machinery
(`LocalAsyncAdapter` in `erly-erldist`) supports an `Rc`-based
impl, which would be a separate crate with a different `Send`
bound and runtime model.

That sibling now has a measured payoff rather than an
ergonomic one. `benches/dist_rtt.rs` runs the same
`DistConnection<TcpStream>` on both runtime flavours: the
current-thread runtime completes a small-message round trip
54-63% faster across paired repetitions (median ~58%), because
the multi-thread scheduler parks the worker thread twice per
round trip and the current-thread runtime parks it not at all.
Varying `worker_threads` across 1, 2 and 24 does not move the
number, so this is the multi-thread park path itself, not
cross-core handoff. Callers driving latency-sensitive dist
traffic today can already get most of this by running the
connection's driver task on a dedicated current-thread runtime.
See ADR 0037.

MSRV per the workspace pin (1.75+ per ADR 0028).

## Dependencies

Runtime:
- `erly-erldist` (sans-io codec + trait definitions)
- `erly-epmd-tokio` (EPMD lookup)
- `erly-symbols` (NodeName, identity types)
- `tokio` (`net`, `io-util`, `time`, `rt`, `sync`, `macros` features)
- `bytes` (buffer management)
- `thiserror`

Dev-only:
- `erly-etf` (Term encoding; used in unit test message construction)
- `erly-otp-harness`, `erly-erldist-blocking`, `erly-rpc` (integration test helpers)
- `tokio` (`rt-multi-thread`, `test-util` features)

## Open questions

1. **`erly-erldist-tokio-local` for `LocalAsyncAdapter`**:
   serves Pattern G / per-core callers. Same crate shape
   with `Rc` instead of `Arc`. The trait exists in
   `erly-erldist`; a concrete `Rc`-based impl is speculative
   ergonomics whose shape depends on the thread-per-core
   caller's ownership model.

## Notes on shape

Direct sibling of `erly-erldist-blocking`. Public API
mirrors as closely as the sync/async distinction allows.
Callers switching between blocking and async typically
need only `use` path changes plus `.await` insertion.
