# erly-erldist-tls-tokio

Status: ready
Release: v0.1
Layer: 5
Peer-OTP: tracks `erly-erldist`'s pinned range

## What this crate is

Tokio implementation of `AsyncAdapter` over TLS-protected
distribution sockets. Wraps `tokio-rustls` over a base stream
of type `S` (default `tokio::net::TcpStream`); the TLS stream
is `TlsStream<S>`. The default `TlsDistConnection<TcpStream>`
covers the OTP `inet_tls_dist` shape, TLS over TCP. A non-TCP
base stream (an in-memory duplex pipe for tests, a fault-
injecting or recording wrapper) is interchangeable as `S`,
driven by the same I/O machinery. Mirrors `erly-erldist-tls-
blocking` in handshake and config shape; differs in the I/O
driver and in when the acceptor's client-certificate policy hook
runs. The tokio adapter defers that hook until the distribution
handshake supplies the final peer node name.

Sibling of `erly-erldist-tls-blocking`. Both implement
adapters over the same sans-io `erly-erldist` codec plus
the same sans-io distribution codec and rustls chain validation.

## Scope

### Public surface

```rust
pub use erly_erldist::{
    AcceptCookieFuture, AcceptCookieResolver, DistMessage, DistEvent, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason,
    Connection, DFlag, DFlags, DistError, HandshakeIdentity, HandshakeRole,
    LocalAsyncAdapter, MonitorTarget, PeerInfo,
};
pub use erly_erldist_tokio::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
pub use erly_erldist_blocking::{IfaceProvider, SharedIfaceProvider, system_iface_provider};

pub struct TlsDistConnection<S = TcpStream>
where S: AsyncRead + AsyncWrite + Unpin + Send
{ /* opaque */ }

/// The TLS-over-TCP instantiation: `TlsDistConnection<TcpStream>`.
pub type TcpTlsDistConnection = TlsDistConnection<TcpStream>;

/// Cumulative statistics for a `TlsDistConnection`.
pub struct TlsDistConnectionStats {
    pub inner: DistConnectionStats,
    pub tls_version: rustls::ProtocolVersion,
    pub cipher_suite: rustls::SupportedCipherSuite,
}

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
    pub alive_resolution: AliveResolution, // Decline | Replace; mirrors dist_util.erl:1070-1077
    pub dynamic_name_admission: Option<DynamicNameAdmission>,
}

/// Resolution policy for a simultaneous-connect `"alive"` status reply.
pub use erly_erldist_tokio::AliveResolution;

/// Closure type for assigning a concrete identity to an anonymous
/// `DFLAG_NAME_ME` initiator. Returns `Some((name, creation))` to accept or
/// `None` to reject with `not_allowed`.
pub use erly_erldist_tokio::DynamicNameAssigner;

/// Synchronous, nonblocking admission for the exact local name and creation
/// proposed by a dynamic-name acceptor. `None` auto-accepts.
pub use erly_erldist_tokio::{DynamicNameAdmission, DynamicNameAdmissionError};

/// TLS config for the initiator side (TlsClientMode enum).
pub struct TlsConfig {
    pub mode: TlsClientMode,          // ServerAuth | MutualAuth | Insecure
    pub server_name_override: Option<ServerName<'static>>,
    pub allowed_versions: Vec<&'static SupportedProtocolVersion>,
    pub require_ocsp_staple: bool,
}

pub struct VerifyError { /* opaque typed verifier failure */ }

pub enum ConfigError {
    Io { path: PathBuf, source: io::Error },
    InvalidPem { path: PathBuf, reason: String },
    InvalidPemBytes { label: &'static str, reason: String },
    NoCertsInChain { path: PathBuf },
    NoCertsInBytes { label: &'static str },
    TlsConfig { source: rustls::Error },
    VerifierBuild { source: VerifyError },
}

/// Verification posture for the acceptor (TlsDistListener) side.
pub enum TlsServerMode {
    ServerAuth,
    MutualAuth { client_cert_store: Arc<rustls::RootCertStore>,
                 client_cert_verifier: Arc<dyn ClientCertVerifier> },
    Insecure,
}

pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError>;

/// Connect directly to `peer_addr`, bypassing EPMD.
pub async fn connect_at(
    peer_addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError>;

impl<S: AsyncRead + AsyncWrite + Unpin + Send> AsyncAdapter for TlsDistConnection<S> {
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

impl<S: AsyncRead + AsyncWrite + Unpin + Send> TlsDistConnection<S> {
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

    #[doc(hidden)]
    pub fn has_pending_prepared_write(&self) -> bool;

    #[doc(hidden)]
    pub fn prepare_preencoded_send(
        &self,
        send: PreparedDistSend,
    ) -> Result<PreparedDistFrame, PreparedDistSendFailure>;

    #[doc(hidden)]
    pub fn prepare_preencoded_spawn_request(
        &self,
        request: PreparedDistSpawnRequest,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnRequestFailure>;

    #[doc(hidden)]
    pub fn prepared_spawn_request_term_budget(
        &self,
        request_id: &Ref,
        from: &Pid,
        group_leader: &Pid,
        module: &Atom,
        function: &Atom,
        arity: u32,
    ) -> Result<usize, PreparedDistSpawnRequestFailureKind>;

    #[doc(hidden)]
    pub fn enqueue_prepared(
        &mut self,
        frame: PreparedDistFrame,
    ) -> Result<(), PreparedFrameAdmissionFailure>;

    #[doc(hidden)]
    pub fn enqueue_prepared_with<E>(
        &mut self,
        frame: PreparedDistFrame,
        publish: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), PreparedFrameCommitFailure<E>>;
    pub fn net_ticktime(&self) -> Duration;
    pub fn tick_interval(&self) -> Duration;

    /// Change the ticktime on this live TLS connection while preserving the
    /// configured intensity and the consumed fraction of its liveness deadline.
    /// The caller owns OTP's fleet-level transition protocol.
    pub fn set_net_ticktime(&mut self, net_ticktime: Duration)
        -> Result<(), TlsDistTokioError>;

    /// Encode and queue a message without flushing (accumulating producer
    /// seam; mirrors the plaintext `erly_erldist_tokio::DistConnection::enqueue`).
    pub fn enqueue(&mut self, msg: DistMessage) -> Result<(), TlsDistTokioError>;

    /// Non-blocking partial flush over TLS; returns plaintext bytes drained.
    pub fn try_flush(&mut self) -> Result<usize, TlsDistTokioError>;

    // The `AsyncAdapter` impl routes `enqueue` / `try_flush` /
    // `pending_write_bytes` to these, mapping `WriteBufferFull` to
    // `erly_erldist::EnqueueError::BufferFull` (which hands the message
    // back) and every other error to `EnqueueError::Fatal`.

    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent>;
    pub fn stats(&self) -> TlsDistConnectionStats;
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>);
    pub fn clear_traffic_observer(&mut self);

    /// Send a tick and flush the write buffer. Liveness probe only:
    /// does NOT read inbound data and therefore does NOT consume or
    /// discard application messages queued by the peer. OTP-faithful:
    /// the tick send path and the message read path are separate
    /// (dist_util.erl::con_loop). Subject to the same pre-append
    /// `queued >= max_pending_writes_bytes` watermark as `enqueue`,
    /// so a tick queued from an empty buffer always fits and
    /// `WriteBufferFull` means the connection is genuinely saturated.
    /// The watermark lives at this call site, not inside
    /// `enqueue_tick`: the periodic tick path must never be refused
    /// (see the tick section below).
    pub async fn health_check(&mut self) -> Result<(), TlsDistTokioError>;

    pub async fn close(self) -> Result<(), TlsDistTokioError>;
}

pub struct TlsDistListener { /* opaque */ }

impl TlsDistListener {
    pub fn local_addr(&self) -> SocketAddr;
    pub fn epmd_registered_port(&self) -> u16;
    pub fn creation(&self) -> u32;
    pub fn set_creation(&mut self, creation: u32);
    pub async fn accept(&mut self) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError>;
    pub async fn accept_with_timeout(
        &mut self, timeout: Duration,
    ) -> Result<Option<TlsDistConnection<TcpStream>>, TlsDistTokioError>;
}

/// A TLS distribution listener without EPMD registration (testing / external
/// EPMD management only).
pub struct TlsDistListenerNoEpmd { /* opaque */ }

impl TlsDistListenerNoEpmd {
    pub fn local_addr(&self) -> SocketAddr;
    pub fn listen_port(&self) -> u16;
    pub async fn accept(&mut self) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError>;
    pub async fn accept_with_timeout(
        &mut self, timeout: Duration,
    ) -> Result<Option<TlsDistConnection<TcpStream>>, TlsDistTokioError>;
}

pub struct TlsAcceptOptions {
    pub cookie_resolver: Option<AcceptCookieResolver>, // typed rejection closes before challenge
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
    pub dynamic_name_assigner: Option<DynamicNameAssigner>, // None = reject DFLAG_NAME_ME
}

pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: TlsAcceptOptions,
) -> Result<TlsDistListener, TlsDistTokioError>;

/// Bind without EPMD registration (testing / external EPMD management only).
#[doc(hidden)]
pub async fn bind_without_epmd(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: TlsAcceptOptions,
) -> Result<TlsDistListenerNoEpmd, TlsDistTokioError>;

/// TLS configuration helpers (PEM-file constructors and node-name pinning).
pub enum PeerVerifyMode { MutualAuth, ServerAuth }
pub struct DistTlsConfig { /* PEM paths + PeerVerifyMode + node_name_pin */ }
pub struct ClientSidePinVerifier { pub pin_enabled: bool }
pub struct ServerSidePinVerifier;
pub fn verify_node_name_pin(
    cert: &rustls_pki_types::CertificateDer<'_>,
    node: &NodeName,
) -> Result<(), VerifyError>;
pub fn tls_config_server_auth_from_pem_files(ca_pem: &Path) -> Result<TlsConfig, ConfigError>;
pub fn tls_config_mutual_auth_from_pem_files(ca_pem: &Path, cert_pem: &Path, key_pem: &Path)
    -> Result<TlsConfig, ConfigError>;
pub fn tls_server_config_server_auth_from_pem_files(cert_pem: &Path, key_pem: &Path)
    -> Result<TlsServerConfig, ConfigError>;

#[derive(Debug, thiserror::Error)]
pub enum TlsDistTokioError {
    EpmdLookup(#[source] EpmdTokioError),
    EpmdRegister(#[source] EpmdTokioError),
    PeerNotRegistered { name: String },
    Resolve { host: String, port: u16, source: io::Error },
    ResolveTimeout { host: String, port: u16 },
    Connect { addr: SocketAddr, source: io::Error },
    Bind { addr: SocketAddr, source: io::Error },
    Accept(#[source] io::Error),
    SocketOption { option: &'static str, source: io::Error },
    Write(#[source] io::Error),
    Read(#[source] io::Error),
    Timeout { stage: TimeoutStage },
    CookieResolution { source: CookieResolverError },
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
    WriteBufferFull { pending_bytes: usize },  // queued >= max_pending_writes_bytes
    InvalidConfig { reason: &'static str },
    Closed,
    HealthCheckMismatch,
    AcceptRefused { peer: NodeName },
    PeerOutsideLocalSubnet { peer: IpAddr },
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
    DynamicPeerNameNotAllowed,
    // Handshake wiring invariant violated; signals a bug in the adapter.
    InternalInvariant { detail: &'static str },
}
```

`TimeoutStage` is re-exported from `erly_erldist_tokio` (the
plaintext sibling defines it; see its scope doc for the variant
list). The TLS adapter uses the same vocabulary so callers swapping
transports pattern-match on identical stage names.

### What's in v0.1

Inbound options accept the same `AcceptCookieResolver` as the plaintext Tokio
adapter. The canonical distribution handshake pauses at its name-known
challenge boundary, after dynamic-name assignment when needed. The TLS adapter
awaits selection once under the handshake timeout and resumes that same machine.
Typed rejection exposes `CookieResolution` without challenge publication or
bind-time fallback. Dropping this future cannot resume a retired handshake;
already admitted resolver work follows its own cancellation contract.
An absent answer retains the configured cookie, while an explicit empty answer
still performs challenge authentication. The selected cookie remains fixed for
reply and ack. TLS certificate policy and verification order are unchanged;
Debug output never prints cookie material or the callback.

- `tokio-rustls`-based TLS over tokio TCP.
- Same handshake / verifier / cipher-suite semantics as
  `erly-erldist-tls-blocking`.
- `check_ip` peer-IP verification: `TlsAcceptOptions::check_ip`
  + injectable `iface_provider` for test isolation. Mirrors
  OTP's `check_ip/2` in `inet_tcp_dist.erl:559-589`.
- mTLS via `TlsClientMode::MutualAuth` / `TlsServerMode::MutualAuth`.
- Acceptor-side mTLS performs two distinct checks: rustls validates the
  client chain during TLS, then the required `ClientCertVerifier` hook runs
  once after the distribution handshake with `Some(&peer_node)`. This lets
  callers reject a certificate that chains to the correct CA but is not
  authorized for the node name it claimed. Hook errors and panics surface as
  `TlsCertVerification`, and the connection is not returned by `accept`.
- Listener accepts inbound TLS connections.
- `bind` adopts the EPMD-assigned creation into the local identity (TLS
  analogue of the plaintext `erly-erldist-tokio::bind`), so accepted
  connections advertise the current incarnation's creation and
  `TlsDistListener::creation()` exposes it. Mirrors OTP's
  `net_kernel:set_node(Node, Creation)`.
- Registered and externally managed listeners expose `set_creation` so a
  node coordinator can finalize the local incarnation after registration and
  before any accept reads the handshake identity.
- Pipelined bytes after the final handshake frame are preserved
  and surfaced as the first inbound events (no data loss).
- Prepared-frame admission mirrors the plaintext adapter. The retained frame
  becomes the FIFO plaintext head only after older output drains and the full
  frame fits the configured bound. Each `try_flush` call feeds at most one
  retained segment and at most the 16 KiB TLS feed window into rustls. Later
  output stays behind it, and refusal returns the exact frame.

### What's in v0.1 (additions, unreleased): pluggable transport (dreamvm ADR 0035)

(The "ADR 0035" here is the *dreamvm* workspace's
`0035-pluggable-distribution-transport.md`, not this repo's ADR
0035, which covers the inbound spawn-request seam.)

`TlsDistConnection` becomes generic over the underlying stream
type `S` (default `tokio::net::TcpStream`); the TLS stream is
`TlsStream<S>`. The default `TlsDistConnection<TcpStream>` (also
exported as `TcpTlsDistConnection`) covers the OTP `inet_tls_dist`
shape -- TLS over TCP. A non-TCP base stream (an in-memory duplex
pipe for tests, a fault-injecting or recording wrapper) is
interchangeable as `S`, driven by the same I/O machinery.

The TLS sibling stays as a distinct type rather than collapsing to
`DistConnection<S>` with `S = TlsStream<TcpStream>`. Collapsing
would force every TLS-specific constructor (PEM loading, cert
verifier hooks, ALPN control) through a generic that does not need
them, and would lose the TLS-specific accessors
(`negotiated_tls_version`, `negotiated_cipher_suite`,
`peer_certificate`) that read from `TlsStream::get_ref().1`.
`TlsDistConnection<S>` wraps `TlsStream<S>` and owns that surface
directly.

- `pub struct TlsDistConnection<S = TcpStream>` with the bounds on
  `S`; `pub type TcpTlsDistConnection = TlsDistConnection<TcpStream>;`
  for callers that prefer an explicit name.
- Re-export of `EnqueueError` (from `erly-erldist`): part of the
  `AsyncAdapter::enqueue` contract, so anyone implementing the
  re-exported trait can name it without a direct `erly-erldist` dep.
  The gate does not see this class -- it skips trait method signatures.
- Re-exports of `TrafficObserver` (from `erly-erldist`),
  `erly_symbols::NodeName`, and `erly_epmd_tokio::EpmdTokioError`
  -- respectively the argument of `set_traffic_observer`, the return of
  `local_node_name`, and what `TlsDistTokioError::EpmdLookup` carries.
- Re-exports of `tokio::io::{AsyncRead, AsyncWrite}`,
  `tokio::net::TcpStream`, and `tokio_rustls::TlsStream` so callers
  can name the bounds and the `TlsStream<S>` shape without adding
  tokio / tokio-rustls as direct deps.
- The TLS handshake path stays TCP-specific (`connect`, `connect_at`,
  and `TlsDistListener::accept` instantiate `S = TcpStream`). The
  plaintext sibling carries the `connect_with_stream` /
  `accept_with_stream` public seams for non-TCP transports; a
  future refinement could expose TLS-over-arbitrary-`S` variants
  gated on a caller need.

The crate version stays at 0.1.0 (unreleased); the generic surface
ships as part of the first v0.1 cut alongside the plaintext sibling.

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
- **File-based TLS config helpers crate-wide `#[allow(dead_code,
  unused_imports)]`.** The public surface includes the
  `tls_config_*_from_pem_files` constructors for operator code that
  loads TLS material from disk at startup. The lower-level
  `load_ca_store`, `load_cert_chain`, `load_private_key`, and
  `parse_*_from_bytes` helpers remain private implementation details
  exercised only through those constructors. The crate-level allow in
  `src/lib.rs` silences dead-code warnings for the private helpers and
  their imports; remove the allow once an in-tree caller invokes the
  helpers directly rather than through the public constructors.
- **OTP-live TLS integration test.** The in-process `rcgen` harness covers
  the full handshake and lifecycle contract. A test against a real
  OTP-started TLS distribution peer (equivalent to the plaintext
  `erly-erldist-tokio` OtpFixture tests) requires `erly-otp-harness`
  TLS fixture support, which is not yet wired for TLS peers. The
  in-process tests cover protocol correctness against the sans-io codec.

### Known gaps

- **Acceptor `up_pending` (simultaneous-connect coordination).** (ADR 0015)
  OTP's acceptor enters a coordination phase when a simultaneous
  connection arrives: `mark_pending`'s `up_pending` arm
  (`dist_util.erl:344-359`) calls `do_alive` (`dist_util.erl:383`),
  which sends `"alive"` and waits for the initiator's `true`/`false`
  reply before resolving which connection wins, then `wait_pending`
  (`dist_util.erl:373`, invoked from `handshake_other_started` at
  `dist_util.erl:238`) waits for the old connection to die. The TLS acceptor in
  `run_acceptor_dist_handshake` never calls `mark_up_pending`, and the
  sans-io state machine gates both `AcceptorUpPending` and `WaitPending`
  behind that flag (`erly-erldist` `continue_acceptor_after_name` /
  `challenge_reply`), so neither event can fire on the TLS acceptor path.
  The handshake driver treats the arm as an unreachable internal-invariant
  guard: if it ever fires (a future refactor wiring up_pending without
  updating the site) the adapter surfaces a typed
  `InternalInvariant` error rather than misclassifying it as
  `InvalidConfig` or completing a fabricated coordination. Impact: the TLS
  acceptor does not offer the OTP simultaneous-connect coordination phase;
  a genuine race runs the standard "ok" + challenge path instead,
  potentially admitting a duplicate connection where OTP would have entered
  `up_pending`. Full coordination remains deferred consistently with the
  blocking sibling (`erly-erldist-tls-blocking`), which surfaces the same
  `InternalInvariant` guard; the plaintext siblings
  (`erly-erldist-tokio` / `erly-erldist-blocking`) wire it fully via an
  accept predicate + `wait_pending_resolver`. Wiring it into the TLS
  acceptors is a paired change across both TLS siblings (the crate's
  sibling-equivalence DoD), tracked as a dedicated task rather than a
  one-sided tokio addition.

## Send policy

`send` and `health_check` drain both the plaintext queue and rustls' encrypted
records before reporting success. Accepting plaintext alone does not guarantee
that TLS records reached the underlying stream: tokio-rustls can accept the
last plaintext while its socket is backpressured. The existing TLS stream
remains the sole owner of those pending records.

Accepted plaintext is accounted for and removed before awaiting the final TLS
flush. Cancelling that flush leaves no plaintext to replay; the original
`try_flush` or `poll` path drains records still pending in rustls, including
when the plaintext queue is empty. The owner must continue driving the
connection before parking it. A custom buffered underlying stream can still
have a pending flush after rustls drains its records; these methods do not
guarantee resumption of that underlying flush. The default TCP stream has no
such buffered flush.

## Read policy

`poll` reads until the codec decodes something or the tick interval
expires -- not once per call, and for the same reason the plaintext
sibling does. A read that lands mid-frame produces no events, and so
does every read that completes a `DFLAG_FRAGMENTS` fragment, since
reassembly buffers it silently until the last one arrives. Returning
an empty vector there is indistinguishable from a quiet peer, so a
driver that parks between poll rounds sleeps out its idle interval
with the next chunk already decrypted and waiting; a 10 MiB message
then needs one read per park instead of one drain.

`feed_read_buf` exists here for the same reason it does in the
plaintext sibling: `BytesMut::split_to` advances the buffer window
rather than rewinding it, so a `clear` / read / `split_to` cycle
sheds spare capacity on every read. Harmless at one read per poll;
with the loop, the scratch would walk to nothing inside a single
bulk message and the reads would degenerate to a byte or two.

An idle connection pays nothing: the loop re-enters only after a
read that returned bytes, so a quiet peer still spends the whole
window inside one `timeout` and returns once. See
`docs/crates/erly-erldist-tokio.md` for the derivation and the
measurements.

## Tick policy

`set_tick_configuration(time, intensity)` applies an owning coordinator's
initial kernel configuration after transport construction, before or between
polls. It validates both inputs before changing either, preserves the
consumed fraction of the outstanding dead-peer deadline, and supplies the
divisor retained by later `set_net_ticktime` calls. It does not alter socket,
handshake, write-buffer, or connection ownership. Divisors outside 4..=1000
and intervals below one millisecond are refused without state changes.

`next_tick_deadline` projects the original last-write time plus the current
tick interval through the same live-connection and visible/hidden traffic
predicate as the periodic tick decision. An outer idle wait can use that
absolute deadline without adding another interval after a bounded read.
Ineligible visible backpressured output has no periodic deadline, so this
query does not turn its already-due tick into a busy loop. Ordinary socket
wakes and connection polling remain owned by the caller.


The live connection exposes the same `net_ticktime`, `tick_interval`, and
`set_net_ticktime` primitives as the plaintext tokio adapter. A successful
change preserves the connection's tick intensity, applies the new cadence to
the next poll, and rescales the outstanding not-responding deadline. It does
not implement `net_kernel`'s fleet-level transition: rounding, auxiliary ticks,
deferred shortening, and `{ongoing_change_to, T}` remain the caller's job.

`should_send_tick` implements all three of OTP's `need_to_tick/4`
clauses (`dist_util.erl:1231-1238`):

- clauses 1 and 2 (lines 1231-1234) -- nothing written and an empty
  send queue;
- clause 3 (line 1235), `need_to_tick(hidden, 0, _, _) -> true` -- a
  *hidden* peer we have read nothing from since the last tick, which
  fires **even with pending writes**, because a hidden node only ticks
  reactively and would otherwise declare us dead mid-write.
  `send_aux_tick/2` (line 1240) splits the same way: it returns `ok`
  without sending only for `publish_type = normal`.

`publish_type` derives from `DFLAG_PUBLISHED` the way OTP's does
(`dist_util.erl:~915-921`); `bytes_received_at_last_tick` is the
`RDiff == 0` baseline (`dist_util.erl:1200`), re-based by every
`enqueue_tick`.

`enqueue_tick` carries **no** watermark, matching the plaintext sibling
`erly-erldist-tokio`. Clause 3 ticks a backpressured peer on purpose,
and `poll_inner` propagates `enqueue_tick()?` before it reads, so a
watermark there would turn a backpressured hidden peer's `poll` into
`Err(WriteBufferFull)` and discard that turn's inbound events --
permanently, since the flush that would drain the buffer never runs.
The check lives at the `health_check` call site instead: the on-demand
tick with no OTP analogue is the one that can genuinely overrun the
buffer, and refusing it costs only that call.

## Definition of done

- [x] `just preflight` passes.
- [x] Layer 5.
- [x] Differential oracle inherited from `erly-erldist` (ADR 0016
      adapter-crate oracle carve-out; `erly-erldist-tls-tokio` is an I/O
      adapter over the same sans-io codec whose oracle lives in
      `erly-erldist`).
- [x] Sibling-equivalence vs `erly-erldist-tls-blocking`: same handshake,
      verifier, config, and error shapes; differs only in async I/O driver.
      Confirmed by parallel test coverage and code review.
- [x] In-process TLS integration tests via `rcgen`-generated test certs
      (insecure mode, ServerAuth, mTLS, check_ip rejection, dynamic naming,
      tick attribution, lifecycle events). OTP-live TLS integration deferred
      (see Deferred).
- [x] Dynamic local-name admission runs before the challenge reply; acceptance,
      source-preserving rejection, peer EOF, and `None` auto-accept are covered
      through the in-process TLS pair.
- [x] `check_ip` rejection integration test (see `unit.rs:check_ip_rejects_peer_outside_local_subnet`).

## Trust model

TLS-authenticated peer plus cookie auth. Cert verification is the
caller's policy (configured via `TlsConfig` / `TlsServerConfig`):
`ServerAuth` validates the peer cert chain; `MutualAuth` adds a
client-cert requirement; `Insecure` skips cert verification and is
suitable for test fixtures only. The optional `additional_verifier`
hook (post-chain callback) lets callers enforce CN/SAN matching or
fingerprint pinning on the initiator side. On the acceptor side,
`client_cert_verifier` is required: WebPKI chain validation runs during TLS,
then the hook receives the retained leaf/intermediate chain and final peer
node after the distribution handshake. Cookie digest mismatch surfaces as
`AuthFailed`.
A TLS handshake I/O error (including TLS alert, peer cert failure, or
timeout) surfaces as `TlsHandshakeIo` or `TlsCertVerification`.
Handshake races (simultaneous connect) are handled per `alive_resolution`
policy. Decode errors surface typed; format boundary errors do not panic.

## Test strategy

- Differential vs `erly-erldist-tls-blocking` (sibling-equivalence).
- Real-OTP integration with TLS handshake.
- `check_ip` rejection via injected `IfaceProvider`.
- mTLS configuration plus CA-valid/wrong-node rejection and verifier-panic
  containment tests.
- health_check non-consuming liveness test.
- live net-ticktime mutation tests: cadence update, deadline rescaling, and
  rejection-without-mutation below the one-millisecond interval floor.

## Performance budget

- **Workload.** Establish a loopback TLS distribution connection
  (TCP connect, TLS handshake, dist handshake) and drive steady-state
  send/poll on an already-connected socket.
- **Budget.** Connect should typically stay under 200 ms on loopback.
  Steady-state send/poll should add only tokio scheduling, rustls
  framing, and sans-io dist encode/decode work. Partial plaintext
  writes advance through the reusable queue without shifting its
  residual suffix. Idle CPU is zero (parked tasks).
- **Benchmarks.** Deferred for v0.1 per ADR 0015, matching the
  plaintext tokio and TLS blocking siblings. A meaningful budget
  number requires a representative tokio TLS workload shape; the test
  harness does not provide one, and a synthetic measurement would not
  be an honest budget.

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
- `x509-parser`
- `tokio`
- `thiserror`

## Notes on shape

Direct sibling of `erly-erldist-tls-blocking`. Shares the
rustls / handshake / verifier code patterns; differs in async
I/O. TLS config uses the same layered `TlsConfig` / `TlsServerConfig`
types (mode enum + per-mode material), not flat fields. Layer 5
per `crates/xtask/src/main.rs::layer_map` (same-layer DAG with
`erly-erldist-tokio` and `erly-epmd-tokio` per ADR 0009).
