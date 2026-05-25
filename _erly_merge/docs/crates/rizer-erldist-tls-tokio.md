# rizer-erldist-tls-tokio

Status: anticipated (Wave 2 of the concurrency buildout)
Release: v0.1
Layer: 3
Peer-OTP: tracks `rizer-erldist`'s pinned range

## What this crate is

Tokio implementation of `AsyncAdapter` over TLS-protected
distribution sockets. Wraps `tokio-rustls` over
`tokio::net::TcpStream`. Mirrors `rizer-erldist-tls-blocking`
in handshake, verifier, and config shape; differs only in
the I/O driver.

Sibling of `rizer-erldist-tls-blocking`. Both implement
adapters over the same sans-io `rizer-erldist` codec plus
the same TLS handshake semantics; they differ only in the
async vs sync I/O.

## Scope

### Public surface

```rust
pub use rizer_erldist::{DistMessage, DistEvent, AsyncAdapter};

pub struct TlsDistConnection { /* opaque */ }

pub struct TlsConnectOptions {
    pub epmd_address: Option<SocketAddr>,
    pub connect_timeout: Option<Duration>,
    pub handshake_timeout: Option<Duration>,
    pub net_ticktime: Duration,
    pub tls_config: Arc<rustls::ClientConfig>,
    pub server_name: rustls_pki_types::ServerName<'static>,
    // ... mirrors rizer-erldist-tls-blocking::ConnectOptions ...
}

pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistAsyncError>;

impl AsyncAdapter for TlsDistConnection {
    type Error = TlsDistAsyncError;

    async fn send(&mut self, msg: DistMessage)
        -> Result<(), Self::Error>;
    async fn poll(&mut self)
        -> Result<Vec<DistEvent>, Self::Error>;
}

impl TlsDistConnection {
    pub fn peer(&self) -> &PeerInfo;
    pub fn stats(&self) -> DistConnectionStats;
    pub fn peer_certificate(&self) -> Option<&rustls::pki_types::CertificateDer<'static>>;
    pub async fn health_check(&mut self) -> Result<(), TlsDistAsyncError>;
    pub async fn close(self) -> Result<(), TlsDistAsyncError>;
}

pub struct TlsDistListener { /* opaque */ }

pub struct TlsAcceptOptions {
    pub tls_config: Arc<rustls::ServerConfig>,
    pub check_ip: Option<IpVerifier>,
    // ... mirrors rizer-erldist-tls-blocking::AcceptOptions ...
}

pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    options: &TlsAcceptOptions,
) -> Result<TlsDistListener, TlsDistAsyncError>;

#[derive(Debug, thiserror::Error)]
pub enum TlsDistAsyncError {
    #[error("tcp connect failed: {0}")]
    Connect(#[source] std::io::Error),
    #[error("tls handshake failed: {0}")]
    TlsHandshake(#[source] rustls::Error),
    #[error("dist handshake failed: {0}")]
    DistHandshake(String),
    #[error("certificate verification failed: {0}")]
    CertVerify(String),
    #[error("io error: {0}")]
    Io(#[source] std::io::Error),
    #[error("peer closed connection")]
    Closed,
    #[error("net-tick timeout: peer did not respond")]
    NetTickTimeout,
    #[error("dist decode error: {0}")]
    Decode(#[source] rizer_erldist::DecodeError),
    #[error("dist encode error: {0}")]
    Encode(#[source] rizer_erldist::EncodeError),
    #[error("epmd lookup failed: {0}")]
    Epmd(#[source] rizer_epmd_tokio::EpmdError),
    #[error("check_ip rejected peer at {0}: not in allowed subnet")]
    CheckIpRejected(SocketAddr),
}
```

### What's in v0.1

- `tokio-rustls`-based TLS over tokio TCP.
- Same handshake / verifier / cipher-suite semantics as
  `rizer-erldist-tls-blocking`.
- `check_ip` peer-IP verification (carry-forward of the A3
  feature from blocking).
- mTLS via configurable `tls_config`.
- Listener accepts inbound TLS connections.
- Cancellation-safe across all async methods.

### Out of scope

#### Out-of-domain
- **Plaintext.** Use `rizer-erldist-tokio`.
- **Blocking I/O.** Use `rizer-erldist-tls-blocking`.

#### Deferred
- **TLS 1.2 fallback knob.** Default to TLS 1.3 only.
  Configurable via the rustls `ClientConfig` if a consumer
  surfaces a need.

## Definition of done

- [ ] `just preflight` passes.
- [ ] Layer 3.
- [ ] Differential oracle inherited from `rizer-erldist`.
- [ ] Sibling-equivalence vs `rizer-erldist-tls-blocking`.
- [ ] OtpFixture integration with a TLS-configured BEAM peer.
- [ ] Cancellation-safety tests.
- [ ] `check_ip` rejection integration test.

## Trust model

TLS-authenticated peer plus cookie auth. Cert verification is
the consumer's policy (passed via `tls_config`). Decode errors
surface typed.

## Test strategy

- Differential vs `rizer-erldist-tls-blocking` (sibling-
  equivalence).
- Real-OTP integration with TLS handshake.
- Cancellation-safety.
- mTLS configuration test.

## Performance budget

- Connect: TCP + TLS handshake + dist handshake. Typically
  <200ms on loopback.
- Per-send: TLS framing + tokio write.
- Idle: zero CPU (parked).

## Runtime stance

Tokio multi-thread. `tokio-rustls` is the canonical TLS-over-
tokio crate.

## Dependencies

- `rizer-erldist-tokio` (base async adapter)
- `rizer-erldist` (sans-io codec)
- `rustls` (workspace standard)
- `tokio-rustls`
- `rustls-pki-types`
- `tokio`
- `tracing`
- `thiserror`

## Notes on shape

Direct sibling of `rizer-erldist-tls-blocking`. Shares the
rustls / handshake / verifier code patterns; differs in async
I/O.
