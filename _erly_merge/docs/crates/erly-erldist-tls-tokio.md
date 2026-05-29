# erly-erldist-tls-tokio

Status: anticipated (Wave 2 of the concurrency buildout)
Release: v0.1
Layer: 5
Peer-OTP: tracks `erly-erldist`'s pinned range

## What this crate is

Tokio implementation of `AsyncAdapter` over TLS-protected
distribution sockets. Wraps `tokio-rustls` over
`tokio::net::TcpStream`. Mirrors `erly-erldist-tls-blocking`
in handshake, verifier, and config shape; differs only in
the I/O driver.

Sibling of `erly-erldist-tls-blocking`. Both implement
adapters over the same sans-io `erly-erldist` codec plus
the same TLS handshake semantics; they differ only in the
async vs sync I/O.

## Scope

### Public surface

```rust
pub use erly_erldist::{DistMessage, DistEvent, AsyncAdapter};

pub struct TlsDistConnection { /* opaque */ }

/// Options for `connect`.
pub struct TlsConnectOptions {
    pub epmd_address: SocketAddr,      // not Option; connect_at bypasses EPMD
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    pub net_ticktime: Duration,
    pub tick_intensity: u32,
    pub max_pending_writes_bytes: usize,
    pub backpressure_warn_pct: u8,
    pub backpressure_recover_pct: u8,
    pub tls: TlsConfig,               // layered mode enum + per-mode fields
}

/// TLS config for the initiator side (TlsClientMode enum).
pub struct TlsConfig {
    pub mode: TlsClientMode,          // ServerAuth | MutualAuth | Insecure
    pub server_name_override: Option<ServerName<'static>>,
    pub allowed_versions: Vec<&'static SupportedProtocolVersion>,
    pub require_ocsp_staple: bool,
}

pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistTokioError>;

impl AsyncAdapter for TlsDistConnection {
    type Error = TlsDistTokioError;

    async fn send(&mut self, msg: DistMessage)
        -> Result<(), Self::Error>;

    /// Drive the connection loop: pending writes, optional tick, read,
    /// decode. Returns when at least one event is ready or the read
    /// window expires. NOT cancellation-safe in the strong sense:
    /// a future dropped mid-read loses the partial read. Drive from a
    /// dedicated task.
    async fn poll(&mut self)
        -> Result<Vec<DistEvent>, Self::Error>;
}

impl TlsDistConnection {
    pub fn peer(&self) -> &PeerInfo;
    pub fn negotiated_flags(&self) -> DFlags;
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats>;
    pub fn local_node_name(&self) -> &NodeName;
    pub fn local_creation(&self) -> u32;
    pub fn negotiated_tls_version(&self) -> rustls::ProtocolVersion;
    pub fn negotiated_cipher_suite(&self) -> rustls::SupportedCipherSuite;
    /// Leaf cert from the peer's TLS certificate chain. None if the peer
    /// sent no cert (e.g. Insecure-mode acceptor side) or after close.
    /// OTP equivalent: ssl:peercert/1. rustls retains the chain for the
    /// connection's lifetime via CommonState::peer_certificates().
    pub fn peer_certificate(&self)
        -> Option<&rustls::pki_types::CertificateDer<'static>>;
    pub fn pending_write_bytes(&self) -> usize;
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent>;
    pub fn stats(&self) -> TlsDistConnectionStats;
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>);
    pub fn clear_traffic_observer(&mut self);

    /// Send a tick and flush the write buffer. Liveness probe only:
    /// does NOT read inbound data and therefore does NOT consume or
    /// discard application messages queued by the peer. OTP-faithful:
    /// the tick send path and the message read path are separate
    /// (dist_util.erl::con_loop).
    pub async fn health_check(&mut self) -> Result<(), TlsDistTokioError>;

    pub async fn close(self) -> Result<(), TlsDistTokioError>;
}

pub struct TlsDistListener { /* opaque */ }

pub struct TlsAcceptOptions {
    pub epmd_address: SocketAddr,
    pub handshake_timeout: Duration,
    pub net_ticktime: Duration,
    pub tick_intensity: u32,
    pub max_pending_writes_bytes: usize,
    pub backpressure_warn_pct: u8,
    pub backpressure_recover_pct: u8,
    pub tls: TlsServerConfig,         // layered mode enum + per-mode fields
    pub check_ip: bool,               // mirrors OTP inet_tcp_dist.erl:559-589
    pub iface_provider: SharedIfaceProvider, // injectable for tests
}

pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: TlsAcceptOptions,
) -> Result<TlsDistListener, TlsDistTokioError>;

#[derive(Debug, thiserror::Error)]
pub enum TlsDistTokioError {
    EpmdLookup(#[source] EpmdTokioError),
    EpmdRegister(#[source] EpmdTokioError),
    PeerNotRegistered { name: String },
    Connect { addr: SocketAddr, source: io::Error },
    Bind { addr: SocketAddr, source: io::Error },
    Accept(#[source] io::Error),
    Write(#[source] io::Error),
    Read(#[source] io::Error),
    TlsHandshake(#[source] rustls::Error),
    TlsHandshakeIo(#[source] io::Error),
    InvalidSni { hostname: String },
    TlsCertVerification(#[source] VerifyError),
    TlsConfiguration(#[source] ConfigError),
    ClosedDuringHandshake { reason: CloseReason },
    AuthFailed { stage: AuthStage },
    PeerVersionTooOld { peer_supports: Option<u16> },
    MissingMandatoryFlags { missing: DFlags },
    EncodeOnSend(#[source] DistError),
    DecodeAfterHandshake(#[source] DistError),
    WriteBufferFull { pending_bytes: usize },
    PeerNotResponding,
    InvalidConfig { reason: &'static str },
    Closed,
    HealthCheckMismatch,
    AcceptRefused { peer: NodeName },
    PeerOutsideLocalSubnet { peer: IpAddr },
    PeerStatusNok,
    PeerStatusNotAllowed,
    HandshakeFrameTooLarge { len: usize, max: usize },
    ConnectionAliveDeclined,
    PeerAbortedAlive,
    BadAliveReply { got: Vec<u8> },
}
```

### What's in v0.1

- `tokio-rustls`-based TLS over tokio TCP.
- Same handshake / verifier / cipher-suite semantics as
  `erly-erldist-tls-blocking`.
- `check_ip` peer-IP verification: `TlsAcceptOptions::check_ip`
  + injectable `iface_provider` for test isolation. Mirrors
  OTP's `check_ip/2` in `inet_tcp_dist.erl:559-589`.
- mTLS via `TlsClientMode::MutualAuth` / `TlsServerMode::MutualAuth`.
- Listener accepts inbound TLS connections.
- `bind` adopts the EPMD-assigned creation into the local identity (TLS
  analogue of the plaintext `erly-erldist-tokio::bind`), so accepted
  connections advertise the current incarnation's creation and
  `TlsDistListener::creation()` exposes it. Mirrors OTP's
  `net_kernel:set_node(Node, Creation)`.
- Pipelined bytes after the final handshake frame are preserved
  and surfaced as the first inbound events (no data loss).

### Cancellation safety

`poll().await` is NOT cancellation-safe in the strong sense:
a future dropped mid-read may lose a partial read. All other
public async methods (`send`, `health_check`, `close`) are
state-safe: dropping the future leaves the connection state
consistent, though bytes may not be flushed. Drive `poll`
from a dedicated task.

### Out of scope

#### Out-of-domain
- **Plaintext.** Use `erly-erldist-tokio`.
- **Blocking I/O.** Use `erly-erldist-tls-blocking`.

#### Deferred
- **TLS 1.2 fallback knob.** Default supports TLS 1.2 and 1.3;
  further tuning deferred until a consumer needs it.

## Definition of done

- [ ] `just preflight` passes.
- [ ] Layer 5.
- [ ] Differential oracle inherited from `erly-erldist`.
- [ ] Sibling-equivalence vs `erly-erldist-tls-blocking`.
- [ ] OtpFixture integration with a TLS-configured BEAM peer.
- [ ] `check_ip` rejection integration test.

## Trust model

TLS-authenticated peer plus cookie auth. Cert verification is
the consumer's policy (configured via `TlsConfig` / `TlsServerConfig`).
Decode errors surface typed.

## Test strategy

- Differential vs `erly-erldist-tls-blocking` (sibling-equivalence).
- Real-OTP integration with TLS handshake.
- `check_ip` rejection via injected `IfaceProvider`.
- mTLS configuration test.
- health_check non-consuming liveness test.

## Performance budget

- Connect: TCP + TLS handshake + dist handshake. Typically
  <200ms on loopback.
- Per-send: TLS framing + tokio write.
- Idle: zero CPU (parked).

## Runtime stance

Tokio multi-thread. `tokio-rustls` is the canonical TLS-over-
tokio crate.

## Dependencies

- `erly-erldist-tokio` (base async adapter types)
- `erly-erldist` (sans-io codec)
- `erly-erldist-blocking` (check_ip helpers, IfaceProvider)
- `rustls` (workspace standard)
- `tokio-rustls`
- `rustls-pki-types`
- `tokio`
- `thiserror`

## Notes on shape

Direct sibling of `erly-erldist-tls-blocking`. Shares the
rustls / handshake / verifier code patterns; differs in async
I/O. TLS config uses the same layered `TlsConfig` / `TlsServerConfig`
types (mode enum + per-mode material), not flat fields. Layer 5
per `crates/xtask/src/main.rs::layer_map` (same-layer DAG with
`erly-erldist-tokio` and `erly-epmd-tokio` per ADR 0009).
