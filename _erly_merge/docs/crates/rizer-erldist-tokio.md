# rizer-erldist-tokio

Status: anticipated (lands in Wave 2 of the concurrency
buildout, after ADR 0028)
Release: v0.1
Layer: 3
Peer-OTP: tracks `rizer-erldist`'s pinned range

## What this crate is

Tokio implementation of the `AsyncAdapter` trait for the
Erlang distribution protocol. Wraps `tokio::net::TcpStream`
with the same EPMD lookup, handshake, framing, and decode
logic as `rizer-erldist-blocking`, but driven by async I/O
throughout. Consumed by `rizer-rpc-tokio`, `rizer-dist-pool-
tokio`, `rizer-node-tokio`, and the `rizer-X-tokio`
capability clients.

Sibling of `rizer-erldist-blocking`. Both implement
adapters over the same sans-io `rizer-erldist` codec; they
differ only in the I/O driver.

## Scope

### Public surface

```rust
pub use rizer_erldist::{
    DistMessage, DistEvent, AsyncAdapter, LocalAsyncAdapter,
    HandshakeIdentity, PeerInfo, ...,
};

pub struct DistConnection { /* opaque */ }

pub struct ConnectOptions {
    pub epmd_address: Option<SocketAddr>,
    pub connect_timeout: Option<Duration>,
    pub handshake_timeout: Option<Duration>,
    pub net_ticktime: Duration,
    // ... mirrors rizer-erldist-blocking::ConnectOptions ...
}

pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistAsyncError>;

impl AsyncAdapter for DistConnection {
    type Error = DistAsyncError;

    async fn send(&mut self, msg: DistMessage)
        -> Result<(), Self::Error>;

    /// Poll waits for at least one event or until the
    /// optional timeout elapses. Unlike the blocking
    /// `Adapter::poll(timeout)` which always takes a Duration,
    /// the async variant takes `Option<Duration>`:
    /// - `None`: wait indefinitely (until cancellation via
    ///   `select!` / `abort` / drop).
    /// - `Some(d)`: return Ok(vec![]) if no event within d.
    ///
    /// The blocking trait carries a required Duration because
    /// `select(2)` semantics; the async trait makes the
    /// timeout optional because tokio's cancellation
    /// primitives are the canonical interrupt mechanism (no
    /// waker() on the async trait per ADR 0028).
    async fn poll(&mut self, timeout: Option<Duration>)
        -> Result<Vec<DistEvent>, Self::Error>;
}

impl DistConnection {
    pub fn peer(&self) -> &PeerInfo;
    pub fn stats(&self) -> DistConnectionStats;
    pub async fn health_check(&mut self) -> Result<(), DistAsyncError>;
    pub async fn close(self) -> Result<(), DistAsyncError>;
}

pub struct DistListener { /* opaque */ }

pub struct AcceptOptions {
    pub listen_addr: SocketAddr,
    pub epmd: bool,
    pub net_ticktime: Duration,
    pub handshake_timeout: Option<Duration>,
    pub accept_predicate: Option<Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>>,
    pub check_ip: Option<IpVerifier>,
    // ... mirrors rizer-erldist-blocking::AcceptOptions ...
}

pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
) -> Result<DistListener, DistAsyncError>;

impl DistListener {
    pub async fn accept(&mut self) -> Result<DistConnection, DistAsyncError>;
    pub async fn accept_with_timeout(&mut self, timeout: Duration)
        -> Result<Option<DistConnection>, DistAsyncError>;
    pub fn local_addr(&self) -> SocketAddr;
    pub fn epmd_registered_port(&self) -> u16;
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    );
}

/// Adapter trait note: `AsyncAdapter` has NO `Waker` associated
/// type (unlike sync `Adapter`). Tokio futures are inherently
/// interruptible via `select!` / `abort` / drop; the blocking-
/// only waker primitive is not needed. Consumers wanting to
/// interrupt an in-progress `poll().await` do so via standard
/// tokio cancellation patterns.

#[derive(Debug, thiserror::Error)]
pub enum DistAsyncError {
    #[error("connect failed: {0}")]
    Connect(#[source] std::io::Error),
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("epmd lookup failed: {0}")]
    Epmd(#[source] rizer_epmd_tokio::EpmdError),
    #[error("dist decode error: {0}")]
    Decode(#[source] rizer_erldist::DecodeError),
    #[error("dist encode error: {0}")]
    Encode(#[source] rizer_erldist::EncodeError),
    #[error("io error: {0}")]
    Io(#[source] std::io::Error),
    #[error("peer closed connection")]
    Closed,
}
```

### What's in v0.1

- Async TCP connect with optional timeout.
- EPMD lookup via `rizer-epmd-tokio` (Wave 2 sibling).
- Full dist handshake including DFLAG negotiation, atom cache
  setup, optional spawn / alias features.
- `AsyncAdapter` impl with `Vec<DistEvent>` return on `poll`
  (preserves the codec's `Closed`-exactly-once contract;
  see ADR 0028).
- `DistListener` for accepting inbound dist connections
  (consumed by `rizer-node-tokio`).
- `health_check` for liveness probing.
- `stats` for per-connection counters (bytes in/out, ticks,
  rpcs, backpressure waterline).
- Tracing instrumentation per ADR 0028.

### Out of scope

#### Out-of-domain
- **TLS.** Handled by sibling `rizer-erldist-tls-tokio`.
- **Blocking I/O.** Handled by `rizer-erldist-blocking`.
- **`LocalAsyncAdapter` (non-`Send`) impl.** This crate
  implements only `AsyncAdapter` (Send-bounded). A future
  `rizer-erldist-tokio-local` would slot in for thread-per-
  core / `LocalSet` consumers.

#### Deferred
- None at v0.1. The crate ships as a complete I/O adapter for
  the dist protocol over tokio.

## Definition of done for v0.1

- [ ] `cargo build --workspace` clean.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- [ ] `cargo test --workspace` passes.
- [ ] `cargo xtask check-layers` passes; this crate at layer 3.
- [ ] `just preflight` passes.
- [ ] Differential oracle inherited from `rizer-erldist` per
  ADR 0016; envelope-by-envelope test against
  `rizer-erldist-blocking` confirming byte-identical output.
- [ ] OtpFixture integration tests (connect, send, recv,
  close, reconnect; full handshake including spawn / alias
  feature flags).
- [ ] Cancellation-safety tests on all async methods.
- [ ] Health-check test against a real OTP node.
- [ ] Listener accept test against a real OTP peer connecting in.

## Trust model

Same as `rizer-erldist-blocking`: trust the bytes from the
configured cookie-authenticated peer. Decode errors surface as
typed errors. No defence against a hostile peer beyond what
the dist handshake provides.

## Test strategy

- Differential against `rizer-erldist-blocking` on every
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
the future `rizer-erldist-tokio-local` sibling (deferred --
no consumer yet, but trait machinery supports it).

MSRV per the workspace pin (1.75+ per ADR 0028).

## Dependencies

- `rizer-erldist` (sans-io codec + trait definitions)
- `rizer-epmd-tokio` (EPMD lookup)
- `rizer-symbols` (NodeName, identity types)
- `rizer-etf` (Term encoding)
- `tokio` (1.40+, `net`, `time`, `sync`, `task` features)
- `bytes` (buffer management)
- `tracing` (lifecycle events)
- `thiserror`

## Open questions

1. **`rizer-erldist-tokio-local` for `LocalAsyncAdapter`**:
   serves Pattern G / per-core consumers. Same crate shape
   with `Rc` instead of `Arc`. Trigger: a consumer surfaces
   the need. Currently shipped is `LocalAsyncAdapter`-as-
   trait in `rizer-erldist`; a concrete impl lands when
   needed.

## Notes on shape

Direct sibling of `rizer-erldist-blocking`. Public API
mirrors as closely as the sync/async distinction allows.
Consumers switching between blocking and async typically
need only `use` path changes plus `.await` insertion.
