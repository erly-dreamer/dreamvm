# erly-erldist-tokio

Status: anticipated (Wave 2 of the concurrency buildout)
Release: v0.1
Layer: 5
Peer-OTP: tracks `erly-erldist`'s pinned range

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
pub use erly_erldist::{
    DistMessage, DistEvent, AsyncAdapter, LocalAsyncAdapter,
    HandshakeIdentity, PeerInfo, ...,
};

pub struct DistConnection { /* opaque */ }

pub struct ConnectOptions {
    pub epmd_address: SocketAddr,
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    pub net_ticktime: Duration,
    pub tick_intensity: u32,
    // ... mirrors erly-erldist-blocking::ConnectOptions ...
}

pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistTokioError>;

impl AsyncAdapter for DistConnection {
    type Error = DistTokioError;

    async fn send(&mut self, msg: DistMessage)
        -> Result<(), Self::Error>;

    /// Poll waits until events arrive, the transport closes, or
    /// one local tick slice elapses. A quiet slice returns
    /// `Ok(vec![])`. The slice is `net_ticktime / tick_intensity`.
    ///
    /// Consumers that need external interruption use standard
    /// tokio cancellation patterns, but should drive `poll()`
    /// from a dedicated task because dropping the future mid-read
    /// can lose bytes already received from the OS.
    async fn poll(&mut self)
        -> Result<Vec<DistEvent>, Self::Error>;
}

impl DistConnection {
    pub fn peer(&self) -> &PeerInfo;
    pub fn stats(&self) -> DistConnectionStats;
    pub async fn health_check(&mut self) -> Result<(), DistTokioError>;
    pub async fn close(self) -> Result<(), DistTokioError>;
}

pub struct DistListener { /* opaque */ }

pub struct AcceptedDistHandshake { /* opaque */ }

pub struct AcceptOptions {
    pub epmd_address: SocketAddr,
    pub net_ticktime: Duration,
    pub tick_intensity: u32,
    pub handshake_timeout: Duration,
    pub max_simultaneous_handshakes: u32,
    pub wait_pending_resolver: Option<WaitPendingResolver>,
    pub dynamic_name_assigner: Option<DynamicNameAssigner>,
    // ... async form of erly-erldist-blocking::AcceptOptions ...
}

pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: AcceptOptions,
) -> Result<DistListener, DistTokioError>;

impl DistListener {
    pub async fn accept(&mut self) -> Result<DistConnection, DistTokioError>;
    pub async fn accept_handshake(&mut self)
        -> Result<AcceptedDistHandshake, DistTokioError>;
    pub async fn accept_with_timeout(&mut self, timeout: Duration)
        -> Result<Option<DistConnection>, DistTokioError>;
    pub fn local_addr(&self) -> SocketAddr;
    pub fn epmd_registered_port(&self) -> u16;
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    );
}

impl AcceptedDistHandshake {
    pub async fn complete(self) -> Result<DistConnection, DistTokioError>;
}

/// Adapter trait note: `AsyncAdapter` has NO `Waker` associated
/// type (unlike sync `Adapter`). Tokio futures are inherently
/// interruptible via `select!` / `abort` / drop; the blocking-
/// only waker primitive is not needed. Consumers wanting to
/// interrupt an in-progress `poll().await` do so via standard
/// tokio cancellation patterns.

#[derive(Debug, thiserror::Error)]
pub enum DistTokioError {
    #[error("connect failed: {0}")]
    Connect(#[source] std::io::Error),
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("epmd lookup failed: {0}")]
    Epmd(#[source] erly_epmd_tokio::EpmdError),
    #[error("dist decode error: {0}")]
    Decode(#[source] erly_erldist::DecodeError),
    #[error("dist encode error: {0}")]
    Encode(#[source] erly_erldist::EncodeError),
    #[error("io error: {0}")]
    Io(#[source] std::io::Error),
    #[error("peer closed connection")]
    Closed,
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
- Acceptor policy parity with the blocking sibling for normal accept,
  `ok_simultaneous`, `not_allowed`, `nok`, and `up_pending`.
- Inbound dynamic-name assignment through `dynamic_name_assigner`;
  assigned names still pass through the accept predicate, and
  unset or rejected assignments return `not_allowed`.
- `health_check` for liveness probing.
- `stats` for per-connection counters (bytes in/out, ticks,
  rpcs, backpressure waterline).
- Tracing instrumentation per ADR 0028.

### Out of scope

#### Out-of-domain
- **TLS.** Handled by sibling `erly-erldist-tls-tokio`.
- **Blocking I/O.** Handled by `erly-erldist-blocking`.
- **`LocalAsyncAdapter` (non-`Send`) impl.** This crate
  implements only `AsyncAdapter` (Send-bounded). A future
  `erly-erldist-tokio-local` would slot in for thread-per-
  core / `LocalSet` consumers.

#### Deferred
- None at v0.1. The crate ships as a complete I/O adapter for
  the dist protocol over tokio.

## Definition of done for v0.1

- [ ] `cargo build --workspace` clean.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- [ ] `cargo test --workspace` passes.
- [ ] `cargo xtask check-layers` passes; this crate at layer 5.
- [ ] `just preflight` passes.
- [ ] Differential oracle inherited from `erly-erldist` per
  ADR 0016; envelope-by-envelope test against
  `erly-erldist-blocking` confirming byte-identical output.
- [ ] OtpFixture integration tests (connect, send, recv,
  close, reconnect; full handshake including spawn / alias
  feature flags).
- [ ] Cancellation-safety tests on all async methods.
- [ ] Health-check test against a real OTP node.
- [ ] Listener accept test against a real OTP peer connecting in.

## Trust model

Same as `erly-erldist-blocking`: trust the bytes from the
configured cookie-authenticated peer. Decode errors surface as
typed errors. No defence against a hostile peer beyond what
the dist handshake provides.

## Test strategy

- Differential against `erly-erldist-blocking` on every
  encode/decode operation (sibling-equivalence).
- Property-based tests for round-trip framing.
- OtpFixture integration tests with the `mise.toml`-pinned
  toolchain.
- Cancellation-safety tests at each `.await` point.

## Performance budget

- Connect latency dominated by TCP + handshake; <100ms on
  loopback typical.
- Per-`send` latency: tokio-write-vectored + small framing
  overhead.
- Per-`poll` event throughput: limited by codec decode speed,
  not by the async layer.
- Idle: zero CPU (parked at `tcp_stream.readable().await`).

## Runtime stance

Tokio multi-thread runtime. `AsyncAdapter` futures are
`Send`-bounded. Consumers wanting single-threaded async use
the future `erly-erldist-tokio-local` sibling (deferred --
no consumer yet, but trait machinery supports it).

MSRV per the workspace pin (1.75+ per ADR 0028).

## Dependencies

- `erly-erldist` (sans-io codec + trait definitions)
- `erly-epmd-tokio` (EPMD lookup)
- `erly-symbols` (NodeName, identity types)
- `erly-etf` (Term encoding)
- `tokio` (1.40+, `net`, `time`, `sync`, `task` features)
- `bytes` (buffer management)
- `tracing` (lifecycle events)
- `thiserror`

## Open questions

1. **`erly-erldist-tokio-local` for `LocalAsyncAdapter`**:
   serves Pattern G / per-core consumers. Same crate shape
   with `Rc` instead of `Arc`. Trigger: a consumer surfaces
   the need. Currently shipped is `LocalAsyncAdapter`-as-
   trait in `erly-erldist`; a concrete impl lands when
   needed.

## Notes on shape

Direct sibling of `erly-erldist-blocking`. Public API
mirrors as closely as the sync/async distinction allows.
Consumers switching between blocking and async typically
need only `use` path changes plus `.await` insertion.
