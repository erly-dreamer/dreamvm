# erly-erldist-tokio

Status: ready
Release: v0.1
Layer: 5
Peer-OTP: 26.0+ (the default supported peer range)

## What this crate is

Tokio implementation of the `AsyncAdapter` trait for the
Erlang distribution protocol. Wraps `tokio::net::TcpStream`
with the same EPMD lookup, handshake, framing, and decode
logic as `erly-erldist-blocking`, but driven by async I/O
throughout. Consumed by `erly-rpc-tokio`, `erly-dist-pool-
tokio`, `erly-node-tokio`, and the `erly-X-tokio`
capability clients.

Sibling of `erly-erldist-blocking`. Both implement
adapters over the same sans-io `erly-erldist` codec; they
differ only in the I/O driver.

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

pub struct DistConnection { /* opaque */ }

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

pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistTokioError>;

// Test helper: bypass EPMD, connect directly to a known address.
pub async fn connect_at(
    addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistTokioError>;

impl AsyncAdapter for DistConnection {
    type Error = DistTokioError;
    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error>;
}

impl DistConnection {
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
    pub async fn accept(&mut self) -> Result<DistConnection, DistTokioError>;
    pub async fn accept_handshake(&mut self)
        -> Result<AcceptedDistHandshake, DistTokioError>;
    pub async fn accept_with_timeout(&mut self, timeout: Duration)
        -> Result<Option<DistConnection>, DistTokioError>;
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
    pub async fn accept(&mut self) -> Result<DistConnection, DistTokioError>;
    pub async fn accept_with_timeout(&mut self, timeout: Duration)
        -> Result<Option<DistConnection>, DistTokioError>;
}

impl AcceptedDistHandshake {
    pub async fn complete(self) -> Result<DistConnection, DistTokioError>;
}

pub enum DistTokioError {
    EpmdLookup(erly_epmd_tokio::EpmdTokioError),
    EpmdRegister(erly_epmd_tokio::EpmdTokioError),
    PeerNotRegistered { name: String },
    Resolve { host: String, port: u16, source: io::Error },
    Connect { addr: SocketAddr, source: io::Error },
    Bind { addr: SocketAddr, source: io::Error },
    Accept(io::Error),
    Write(io::Error),
    Read(io::Error),
    ClosedDuringHandshake { reason: CloseReason },
    AuthFailed { stage: AuthStage },
    PeerVersionTooOld { peer_supports: Option<u16> },
    MissingMandatoryFlags { missing: DFlags },
    EncodeOnSend(DistError),
    DecodeAfterHandshake(DistError),
    WriteBufferFull { pending_bytes: usize },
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
    PeerAbortedAlive,
    BadAliveReply { got: Vec<u8> },
}
```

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
- Acceptor policy parity with the blocking sibling for normal accept,
  `ok_simultaneous`, `not_allowed`, `nok`, and `up_pending`.
- Inbound dynamic-name assignment through `dynamic_name_assigner`;
  assigned names still pass through the accept predicate, and
  unset or rejected assignments return `not_allowed`.
- `health_check` for liveness probing.
- `stats` for per-connection counters (bytes in/out, ticks,
  rpcs, backpressure waterline).

### Out of scope

#### Out-of-domain
- **TLS.** Handled by sibling `erly-erldist-tls-tokio`.
- **Blocking I/O.** Handled by `erly-erldist-blocking`.
- **`LocalAsyncAdapter` (non-`Send`) impl.** This crate
  implements only `AsyncAdapter` (Send-bounded). A future
  `erly-erldist-tokio-local` would slot in for thread-per-
  core / `LocalSet` callers.

#### Deferred
- None at v0.1. The crate ships as a complete I/O adapter for
  the dist protocol over tokio.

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

- Workload: async TCP + dist handshake for connection setup;
  steady-state send/poll message throughput per connected peer.
- Budget: connect latency dominated by TCP round-trips and handshake
  (not by this adapter); the async layer adds negligible overhead
  over the raw socket. Idle: zero CPU (parked at the read future).
- Benchmarks: deferred per ADR 0015. A meaningful budget number
  requires a representative caller workload; the crate ships as a
  foundational async I/O wrapper with no performance-sensitive
  caller workload identified. A synthetic microbenchmark from the
  test harness would not be an honest budget.

## Runtime stance

Tokio multi-thread runtime. `AsyncAdapter` futures are
`Send`-bounded. Callers wanting single-threaded async use a
future `erly-erldist-tokio-local` sibling: the trait machinery
(`LocalAsyncAdapter` in `erly-erldist`) supports an `Rc`-based
impl, which would be a separate crate with a different `Send`
bound and runtime model.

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
