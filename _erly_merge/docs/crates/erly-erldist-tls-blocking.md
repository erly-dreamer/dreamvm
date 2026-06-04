# erly-erldist-tls-blocking

Status: ready (v0.1)
Release: v0.1
Layer: 5 (see xtask layer map; depends on `erly-symbols`,
`erly-erldist`, `erly-epmd-blocking`, `rustls`, `rustls-pemfile`,
`webpki-roots` (optional))

## What this crate is

The TLS variant of `erly-erldist-blocking`. Drives the same
sans-io `Handshake` and `Connection` state machines from
`erly-erldist`, but the underlying transport is TLS via
`rustls` instead of plaintext TCP. Wire-compatible with OTP's
`inet_tls_dist`: TLS handshake completes first, then the
unmodified dist handshake exchanges over the encrypted channel.

Implements the same `erly_erldist::Adapter` trait as the
plaintext sibling. Consumers depending on the trait (a
`erly-rpc` driver, a `erly-cluster` watcher) can swap
transports without code changes; the dist-protocol surface is
identical because the dist protocol is itself unchanged. This is
the load-bearing reason the two adapters live in sibling crates
rather than collapsing into a feature flag: the dependency tree
diverges (`rustls` is heavy) but the contract above the
transport is bit-for-bit the same.

Reference: `lib/ssl/src/inet_tls_dist.erl` (the OTP TLS-dist
driver; the layering pattern is "TLS first, then dist over the
encrypted stream"), `lib/ssl/src/ssl.erl` (the OTP TLS surface,
including `verify_fun` -- the operator-supplied verification
callback that OTP itself uses for peer-cert checks beyond
default X.509 chain validation), and `lib/kernel/src/dist_util.erl`
(the dist-handshake driver, shared with the plaintext sibling).
Per ADR 0016 (adapter-crate oracle carve-out), the discipline
is *scope-doc -> skeleton -> implementation -> integration test
against a real OTP node configured with `inet_tls_dist`*. The
wire-format oracle for the dist protocol lives one layer down in
`erly-erldist`; the TLS adapter's job is only to drive bytes
through it over a TLS stream.

## Scope

A `TlsDistConnection` value over a
`rustls::StreamOwned<rustls::ClientConnection, TcpStream>` plus
the post-handshake `Connection` state machine, a `connect`
initiator function that performs EPMD lookup, TCP connect, TLS
handshake, and dist handshake in one call, a `TlsListener`
acceptor for inbound flows, a `TlsConfig` / `TlsServerConfig`
pair for the operator's cert + verification choices, and helper
constructors for the common file-paths-to-PEM ergonomic.

Same `Adapter` trait impl, same lifecycle contracts, same tick
machinery as the plaintext sibling -- only the transport
differs.

### Entry points

```text
pub fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError>;

/// Connect to a peer at a known address, bypassing the EPMD lookup.
/// Equivalent to `connect` but accepts a pre-resolved `SocketAddr`
/// instead of a `NodeName`; useful when EPMD is unavailable or when
/// the caller has already resolved the address through other means.
/// Parity with `erly-erldist-tokio`'s `connect_at`.
pub fn connect_at(
    peer_addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError>;

pub struct TlsDistConnection { /* opaque */ }

impl TlsDistConnection {
    pub fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError>;
    /// Block until `msg` is fully written or `deadline` passes.
    /// Parity with the plaintext sibling's `DistConnection::send_blocking`.
    pub fn send_blocking(
        &mut self,
        msg: DistMessage,
        deadline: std::time::Instant,
    ) -> Result<(), TlsDistBlockingError>;
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError>;
    pub fn peer(&self) -> &PeerInfo;
    pub fn negotiated_flags(&self) -> DFlags;
    pub fn negotiated_tls_version(&self) -> rustls::ProtocolVersion;
    pub fn negotiated_cipher_suite(&self) -> rustls::SupportedCipherSuite;
    /// Leaf cert from the peer's TLS certificate chain. None if the peer
    /// sent no cert (e.g. Insecure-mode acceptor side) or after close.
    /// OTP equivalent: ssl:peercert/1. rustls retains the chain for the
    /// connection's lifetime via CommonState::peer_certificates().
    pub fn peer_certificate(&self)
        -> Option<&rustls::pki_types::CertificateDer<'static>>;
    pub fn close(self) -> Result<(), TlsDistBlockingError>;

    /// Install a traffic observer. Called on every send and receive
    /// once the dist handshake completes. Replaces any prior observer.
    /// Parity with the plaintext sibling's `set_traffic_observer`.
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>);
    /// Remove the current traffic observer (no-op if none installed).
    pub fn clear_traffic_observer(&mut self);
    /// The local node name this connection was established from.
    pub fn local_node_name(&self) -> &NodeName;
    /// The local creation value used in this connection's handshake.
    pub fn local_creation(&self) -> u32;

    /// Mirrors the plaintext sibling's lifecycle stream.
    /// `DistConnectionEvent` and `CloseReason` are re-exported from
    /// `erly-erldist-blocking`.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent>;
    pub fn pending_write_bytes(&self) -> usize;
    /// Same probe as the plaintext sibling: RegSend to rex with
    /// `erlang:node/0`, round-trip timed.
    pub fn health_check(&mut self, timeout: Duration) -> Result<Duration, TlsDistBlockingError>;
    /// Connection counters plus the negotiated TLS surface
    /// (`tls_version`, `cipher_suite`) so a single snapshot
    /// covers both layers for diagnostic agents.
    pub fn stats(&self) -> TlsDistConnectionStats;
}

impl erly_erldist::Adapter for TlsDistConnection {
    type Error = TlsDistBlockingError;
    fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError>;
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError>;
}

impl Drop for TlsDistConnection { /* graceful shutdown */ }
```

`HandshakeIdentity`, `DistMessage`, `DistEvent`, `Connection`,
`PeerInfo`, `DFlags`, `Adapter`, and `TrafficObserver` are
re-exported from `erly-erldist`. The TLS adapter adds no new
dist-wire types; it converts bytes <-> typed values purely by
delegating to the state machine.

`DistConnectionEvent`, `CloseReason`, `TickConfig`,
`TimeoutStage`, `AcceptDecision`, `ClockSource`, and the
plaintext sibling's `ConnectOptions::address_family` /
`AddressFamily` shape are re-exported from
`erly-erldist-blocking` so consumers swapping transports do
not import the same types from two crates. The TLS-specific
surface adds `TlsConfig`, `TlsServerConfig`, `TlsClientMode`,
`TlsServerMode`, `ServerCertVerifier`, `ClientCertVerifier`,
`VerifyError`, `ConfigError`, and `TlsDistConnectionStats`;
everything else is shared.

```text
pub struct TlsDistConnectionStats {
    pub inner: erly_erldist_blocking::DistConnectionStats,
    pub tls_version: rustls::ProtocolVersion,
    pub cipher_suite: rustls::SupportedCipherSuite,
}
```

The shared connection counters live under `inner`; the two
TLS-specific fields sit alongside. When the plaintext sibling
adds a new counter, this struct picks it up automatically.
`impl From<&TlsDistConnectionStats> for DistConnectionStats`
projects to the common shape via `s.inner.clone()` for
consumers that hold the trait-erased value.

#### Lifecycle: graceful close, `Drop`, and `UnexpectedEof`

`TlsDistConnection::close(self)` is the explicit graceful-close
entry point. It flushes pending writes, sends a TLS
`close_notify` alert (`conn.send_close_notify()` followed by
`conn.complete_io(&mut sock)`), half-closes the underlying
TCP via `shutdown(Write)`, and then drains the peer's inbound
`close_notify` from the read side with a 500 ms timeout (matching
OTP's `tls_gen_connection:close/2` at `tls_gen_connection.erl:562-574`).
The drain is best-effort; drain errors are discarded silently since
the local close has already been initiated. Errors from the flush,
`send_close_notify`, or `shutdown` steps are returned to the caller.
`Drop` runs the same close path best-effort and swallows errors;
consumers wanting to observe close failures call `close()`
explicitly. Discarding the `Result` via `let _ = conn.close();`
is equivalent to letting `Drop` run.

A reader handling `TlsDistBlockingError::Read { source }` (or
the rustls error chain through the connection) will sometimes
see `io::ErrorKind::UnexpectedEof` rather than a clean EOF.
That is **not** a bug: rustls surfaces a peer-side TCP
shutdown that arrived without a preceding `close_notify` alert
as `UnexpectedEof`. OTP's `ssl:close` does emit `close_notify`
on a clean shutdown, but any failure path (peer crash, network
blip, our own `Drop` without an explicit `close()`) ends up
tearing the TCP down without the alert. Tools should treat
`UnexpectedEof` after a successful handshake the same way the
plaintext sibling treats EOF -- a peer-initiated channel-down
signal, not a protocol violation.

`TlsDistConnection::poll` honours the `Adapter` trait's closure
contract identically to the plaintext sibling: at the first
detection of peer EOF, missed-tick timeout, socket I/O error,
TLS-stream error, or post-handshake decode failure, it emits
`DistEvent::Closed` once before returning the canonical
`Err(...)` on subsequent calls.

### `connect` -- initiator flow

A single call performs the full setup. Verified against
`~/github/erlang/otp/lib/ssl/src/inet_tls_dist.erl:642-694`
(`do_setup` -- the OTP initiator path):

1. **EPMD port lookup.** Calls
   `erly_epmd_blocking::port_please(peer.name(), peer.host(),
   options.epmd)` to fetch the peer's TLS-dist port. (OTP runs
   one EPMD; the registered port for an `inet_tls_dist`-enabled
   node is the TLS port.) Errors surface identically to the
   plaintext sibling -- `PeerNotRegistered`, `EpmdLookup`.
2. **TCP connect.** Connects to `(peer_host, peer_port)` using
   `options.connect_timeout`. Address-family selection mirrors
   the EPMD adapter's (`AddressFamily::V4 | V6 | Auto`).
3. **TLS handshake.** Constructs a `rustls::ClientConnection`
   from `options.tls`, wraps the `TcpStream` in a
   `rustls::Stream`, and drives the TLS handshake to
   completion. Cipher suite, TLS version, and certificate
   negotiation happen here. TLS handshake failures surface as
   `TlsDistBlockingError::TlsHandshake { source: rustls::Error }`.
   The layering is "TLS first, then dist": OTP's `do_setup`
   calls `ssl:connect/4` (`inet_tls_dist.erl:664`) and only
   *after* that succeeds builds the dist `HSData` against
   the resulting `SslSocket` for `dist_util:handshake_we_started`
   (lines 686-694). The adapter mirrors that order.
4. **Additional verification (during TLS handshake).** If
   `options.tls.additional_verifier` is set, the adapter
   installs a custom `rustls::client::ServerCertVerifier` shim
   that rustls invokes during its TLS handshake cert-verification
   pipeline. The shim chains rustls's built-in X.509 validation
   first, then calls the consumer's hook with the peer's leaf
   cert, the intermediate chain, and the expected peer `NodeName`.
   The hook fires inside the TLS handshake, not after it completes.
   An `Err(VerifyError)` or panic surfaces as
   `TlsDistBlockingError::TlsCertVerification { source }` and
   the handshake fails before the dist handshake starts.
   This is the equivalent of OTP's `verify_fun` hook in
   `lib/ssl/src/ssl.erl`: rustls validates the chain, the
   operator's callback gets to do anything else (extra pinning,
   custom trust logic, fingerprint match against a config
   value). See also "Notes on OTP's verification posture"
   below for the partial CN/SAN check OTP itself performs in
   the *inbound* direction; the adapter does not replicate it
   automatically, leaving the policy choice to the operator.
5. **Dist handshake.** Drives `erly_erldist::Handshake::initiate`
   with `Framing::Packet4` over the encrypted stream. OTP's
   `inet_tls_dist` uses a 4-byte length prefix for the handshake
   stage (`{packet, 4}` at `inet_tls_dist.erl:657` initiator and
   `inet_tls_dist.erl:367` acceptor), unlike the plaintext sibling's
   2-byte prefix (`{packet, 2}` at `inet_tcp_dist.erl:143`). The
   same `Handshake` state machine is used; `Framing::Packet4` tells
   it which prefix width to expect and emit. Fault events convert
   to the same typed errors -- `AuthFailed`, `PeerVersionTooOld`,
   `MissingMandatoryFlag`, `ClosedDuringHandshake`.
6. **Promote.** Calls `Handshake::into_connection`, wraps the
   `rustls::StreamOwned<rustls::ClientConnection, TcpStream>`
   plus `Connection` in a `TlsDistConnection`. Read/write
   timeouts on the underlying `TcpStream` are reset to match
   `options.tick.poll_interval`.

The 16-bit length-prefix handshake framing and the 4-byte
post-handshake framing both ride transparently over TLS; rustls
handles the record-layer chunking. Read chunks are bounded per
the plaintext sibling's pattern.

### `TlsListener` -- acceptor flow

Verified against `inet_tls_dist.erl:357-395` (`accept_one`):
OTP drives the inbound TLS via `ssl:handshake(Socket, Opts,
Timeout)` (line 367), not the older `ssl:ssl_accept/2`. The
adapter mirrors that semantic via rustls's
`rustls::server::Acceptor` / `ServerConnection::accept`
path: TLS handshake completes against the configured
`TlsServerConfig`, then the dist acceptor handshake runs
over the encrypted stream.

```text
pub struct TlsListener { /* opaque: TcpListener + server config + identity */ }

pub struct TlsAcceptOptions {
    pub accept_timeout: Duration,         // default 30 s
    pub tick: TickConfig,                 // re-exported from erly-erldist-blocking
    pub tls: TlsServerConfig,
    pub check_ip: bool,                   // default false; see below
}

pub enum TlsServerMode {
    /// Server presents its cert; clients do not authenticate via cert.
    ServerAuth,
    /// Server presents its cert AND verifies the client's cert.
    /// `client_cert_verifier` is required -- no Option.
    MutualAuth { client_cert_verifier: Arc<dyn ClientCertVerifier> },
    /// No client-cert verification. Test fixtures only -- never production.
    Insecure,
}

pub struct TlsServerConfig {
    pub mode: TlsServerMode,
    pub server_cert_chain: Vec<rustls::pki_types::CertificateDer<'static>>,
    pub server_private_key: rustls::pki_types::PrivateKeyDer<'static>,
    pub allowed_versions: Vec<&'static rustls::SupportedProtocolVersion>,
    /// Optional DER-encoded OCSP staple to attach to the TLS handshake.
    /// When `Some`, passed to rustls 0.23's
    /// `ConfigBuilder::with_single_cert_with_ocsp`. When `None`, no staple
    /// is attached. Connector-side enforcement via `TlsConfig::require_ocsp_staple`.
    pub ocsp_response: Option<Vec<u8>>,
}

pub trait ClientCertVerifier: Send + Sync {
    fn verify(
        &self,
        peer_cert: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError>;
}

impl TlsListener {
    pub fn bind(
        addr: SocketAddr,
        identity: HandshakeIdentity,
        cookie: String,
        options: TlsAcceptOptions,
    ) -> Result<Self, TlsDistBlockingError>;

    pub fn accept(&mut self) -> Result<TlsDistConnection, TlsDistBlockingError>;
    pub fn local_addr(&self) -> SocketAddr;
}
```

`accept` blocks on the underlying `TcpListener::accept`, drives
the inbound TLS handshake to completion against the configured
`TlsServerConfig`. For `TlsServerMode::MutualAuth`, the operator's
`client_cert_verifier` hook is invoked during the TLS handshake
via a rustls `WebPkiClientVerifier` shim -- not as a separate
post-TLS step. The shim runs rustls's built-in client-cert chain
validation first, then calls the consumer's hook. Only after the
full TLS handshake (including any cert verification) succeeds does
the adapter drive `erly_erldist::Handshake::accept` over the
encrypted stream to complete the dist handshake. Successfully-accepted
connections are returned as `TlsDistConnection` -- the same type
as `connect` produces; the consumer cannot tell whether a given
`TlsDistConnection` is inbound or outbound, and does not need to.

`bind` builds the `rustls::ServerConfig` eagerly so configuration
errors surface from `bind`, not lazily from the first `accept`.
For `TlsServerMode::MutualAuth`, the `client_cert_verifier` is
a required field (not `Option`) -- the asymmetry is enforced by
the type: `TlsClientMode::MutualAuth.additional_verifier` is
`Option`, `TlsServerMode::MutualAuth.client_cert_verifier` is
required. rustls has no implicit "verify against the server's own
CA" fallback for client certs, and silently installing an accept-
any verifier on the acceptor would defeat the mode. Operators
happy with "any cert that chains to a CA I trust" wire a thin
`ClientCertVerifier` impl that returns `Ok(())` after their own
chain check.

The acceptor flow lands in v0.1 alongside the plaintext
sibling's acceptor; the dist-handshake driver is shared via
`erly-erldist::Handshake::accept`, and the TLS-specific
machinery (server config, client cert verification hook) is
small and isolated.

#### check_ip -- opt-in subnet filter

When `TlsAcceptOptions::check_ip = true`, `TlsListener::accept`
and `accept_with_timeout` reject inbound connections whose peer
IP is outside the listener's local subnet, returning
`TlsDistBlockingError::PeerOutsideLocalSubnet { peer }`.

This mirrors OTP's `application:get_env(kernel, check_ip)` /
`check_ip/1` in `inet_tls_dist.erl:713-735`. OTP uses
`inet:getifaddrs/0` to obtain the exact netmask for the listening
interface and applies it as a bitwise mask
(`inet_tls_dist.erl:749-757` `mask/2`):
`PeerIp band Netmask =:= ListenIp band Netmask`.

This adapter does the same via the `if-addrs` workspace
dependency (`if_addrs::get_if_addrs()`): it walks the host's
interface list to find the one whose IP matches the listener's
local address, extracts the exact netmask, and applies the same
bitmask comparison. If no matching interface is found (e.g.
wildcard-bound listener) or if interface enumeration fails, the
check permits the connection rather than blocking it. The
`is_same_subnet` helper takes the interface list as a parameter
for unit testability; production callers go through
`check_ip_for_peer`, which queries the real system interfaces.

Default: `false`, matching OTP's default when the `check_ip`
env var is absent.

### `TlsConnectOptions` and `TlsConfig`

```text
pub struct TlsConnectOptions {
    pub epmd: erly_epmd_blocking::ConnectOptions,
    pub connect_timeout: Duration,             // default 10 s
    pub address_family: AddressFamily,         // default Auto
    pub address: Option<IpAddr>,               // skip DNS for the peer
    pub tick: TickConfig,                      // re-exported from sibling
    pub tls: TlsConfig,
}

pub enum TlsClientMode {
    /// One-way TLS: client verifies the server cert chain only.
    ServerAuth {
        root_store: Arc<rustls::RootCertStore>,
        additional_verifier: Option<Arc<dyn ServerCertVerifier>>,
    },
    /// Mutual TLS: client and server both present and verify certs.
    MutualAuth {
        root_store: Arc<rustls::RootCertStore>,
        client_cert_chain: Vec<rustls::pki_types::CertificateDer<'static>>,
        client_private_key: rustls::pki_types::PrivateKeyDer<'static>,
        additional_verifier: Option<Arc<dyn ServerCertVerifier>>,
    },
    /// No cert verification. Test fixtures only -- never production.
    Insecure,
}

pub struct TlsConfig {
    pub mode: TlsClientMode,
    pub server_name_override: Option<rustls::pki_types::ServerName<'static>>,
    pub allowed_versions: Vec<&'static rustls::SupportedProtocolVersion>,
    /// When `true`, the connector requires the peer to supply a non-empty
    /// OCSP staple during the TLS handshake. Does not validate the staple's
    /// content (rustls 0.23 does not ship built-in OCSP validation);
    /// enforcement is at the "absent staple = rejected" level.
    pub require_ocsp_staple: bool,
}

pub trait ServerCertVerifier: Send + Sync {
    fn verify(
        &self,
        peer_cert: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        peer_node: &NodeName,
    ) -> Result<(), VerifyError>;
}

pub struct VerifyError {
    pub reason: String,
    // source: private Arc field; use VerifyError::new(reason) or
    // VerifyError::with_source(reason, source) to construct.
}
impl VerifyError {
    pub fn new(reason: impl Into<String>) -> Self;
    pub fn with_source(
        reason: impl Into<String>,
        source: impl Error + Send + Sync + 'static,
    ) -> Self;
}
```

`TlsClientMode::MutualAuth` owns `client_cert_chain` and
`client_private_key` directly in the variant; the type system
makes the material-missing error impossible by construction.

`server_name_override` controls the SNI hostname sent on the
TLS handshake. By default the adapter uses the peer's host
name -- mirroring OTP's `do_setup` which passes
`{server_name_indication, Host}` to `ssl:connect/4` per
`inet_tls_dist.erl:659`. Operators terminating TLS at a
fronting load balancer or testing against a self-signed cert
may override.

`additional_verifier` is the equivalent of OTP's `verify_fun`:
it runs *after* rustls's default chain validation, giving the
operator a hook to do CN/SAN matching against the expected
`NodeName`, custom pinning, or other trust logic the operator
owns. The adapter does not ship a default implementation in
v0.1; see "Notes on OTP's verification posture" below for
what OTP itself does and why we leave the policy choice to
the operator. See also Open question 1.

#### Notes on OTP's verification posture

OTP's `inet_tls_dist` is asymmetric across the two
directions, which the doc previously elided:

- **Outbound (initiator).** OTP relies on the operator-
  configured `verify_fun` plus the standard chain validation
  rustls already does. No automatic hostname matching against
  the target node's host portion -- the operator wires their
  own `verify_fun` if they want it. This adapter's default
  posture matches: `additional_verifier` is the operator hook,
  no built-in CN/SAN match.
- **Inbound (acceptor).** OTP automatically wires its own
  `verify_client/3` callback per
  `~/github/erlang/otp/lib/ssl/src/inet_tls_dist.erl:482-499`,
  which calls `public_key:pkix_verify_hostname/2` against the
  peer cert and the list of host portions from the kernel's
  `net_kernel:allowed/0` set. This is partial-by-design:
  OTP enforces that the inbound peer's cert names one of the
  hosts the operator has allowed via `-kernel inet_dist_listen_*`
  or `-kernel start_with_allowed`. The check happens only if
  `net_kernel:allowed/0` is non-empty (a node accepting all
  peers, the default, skips the hostname check entirely;
  `inet_tls_dist.erl:489-491`).

The adapter's `ClientCertVerifier` hook is the place where
operators replicate this posture if they want it. The
default-implementation deferral in Open question 1 is for
*both* directions: the asymmetry above means a single default
is wrong half the time (outbound has no allow-list, inbound
has one only when the operator opts in), and the right v0.1
shape is to ship the hook with no policy baked in. A future
release lands a `default_verifier::host_match_allowed_nodes`
helper that mirrors OTP's inbound posture once we have a
clean way to surface "the allow-list the consumer has
configured" through the operator's `ClientCertVerifier`
trait impl.

`allowed_versions` defaults to `[TLSv1_2, TLSv1_3]`. OTP's
`inet_tls_dist.erl:dist_defaults/1` (see `~/github/erlang/otp/lib/ssl/src/inet_tls_dist.erl`
around the `dist_defaults` function) defaults to `['tlsv1.2']` only when the
operator has not configured `versions`; erly is intentionally more permissive
because TLS version negotiation makes the broader set safe -- a TLS 1.2-only
peer will simply negotiate TLS 1.2. Operators constraining to a single version,
or testing against an older OTP that only does TLS 1.2, can override.

### Handler panic semantics

The two consumer-supplied verifier traits -- `ServerCertVerifier`
on the initiator side and `ClientCertVerifier` on the acceptor
side -- are user-facing input at the framework boundary, the
same posture that `stewardship/resilience.md` describes for
parser input: degrade gracefully, do not bring the listener or
the in-flight handshake down. Real services will eventually
have a verifier bug; the adapter's job is to keep the listener
serving new connections while surfacing the panic so the
operator can fix it.

The adapter wraps each verifier invocation in
`std::panic::catch_unwind`. On a caught panic:

- The panic payload is rendered to a `String` (`to_string()` on
  string-typed payloads; `"non-string panic payload"` for
  others) and converted into a synthetic `VerifyError`:
  `VerifyError { reason: format!("verifier panicked: {}", payload) }`.
- The handshake attempt fails cleanly with
  `TlsDistBlockingError::TlsCertVerification { source: VerifyError }`,
  identical in shape to a verifier that returned `Err(VerifyError)`
  the ordinary way. The connection is dropped before the dist
  handshake starts; no half-open state lingers.
- On the acceptor (`TlsListener::accept`), only the in-flight
  connection is affected. The listener returns the
  `TlsCertVerification` error from `accept`; the operator's
  accept loop calls `accept` again and the listener continues
  serving subsequent connections. The listener's `TcpListener`,
  the `TlsServerConfig`, and the cached identity are unchanged.

Implementation note: rustls's verifier API expects
`Result<rustls::client::WebPkiServerVerifier ...>` /
equivalent from its trait method, not a `panic!`. The adapter
internally implements rustls's verifier traits with a thin
shim that wraps the consumer's callback in `catch_unwind`,
converts a caught panic to a `rustls::Error::General` carrying
the rendered payload, and lets rustls's normal error path
surface it. The adapter then translates the
`rustls::Error::General` back into
`TlsDistBlockingError::TlsCertVerification` so the consumer
sees the verifier-shaped error rather than a leaked rustls
internal error. The two layers exist because rustls and the
adapter own different error shapes; the round-trip preserves
both contracts.

This posture follows `stewardship/resilience.md`: fail fast on
framework-level invariant violations (which a consumer
verifier's bug is not), degrade gracefully on user-facing input
(which a verifier callback's panic is). A verifier is consumer
code crossing the framework boundary; the same forgiveness the
format crates extend to malformed wire bytes applies here.

### PEM file helpers

```text
pub fn tls_config_server_auth_from_pem_files(
    ca_pem: &Path,
) -> Result<TlsConfig, ConfigError>;

pub fn tls_config_mutual_auth_from_pem_files(
    ca_pem: &Path,
    cert_pem: &Path,
    key_pem: &Path,
) -> Result<TlsConfig, ConfigError>;

pub fn tls_server_config_server_auth_from_pem_files(
    cert_pem: &Path,
    key_pem: &Path,
) -> Result<TlsServerConfig, ConfigError>;

pub fn tls_server_config_mutual_auth_from_pem_files(
    cert_pem: &Path,
    key_pem: &Path,
    client_cert_verifier: Arc<dyn ClientCertVerifier>,
) -> Result<TlsServerConfig, ConfigError>;

pub enum ConfigError {
    Io { path: PathBuf, source: io::Error },
    InvalidPem { path: PathBuf, reason: String },
    NoCertsInChain { path: PathBuf },
    VerifierBuild { source: rustls::server::VerifierBuilderError },
    TlsConfig { source: rustls::Error },
    /// PEM bytes (in-memory path) contained invalid PEM data.
    /// `label` identifies which bytes slice failed (e.g. "ca_pem").
    InvalidPemBytes { label: &'static str, reason: String },
    /// PEM bytes contained no certificate entries.
    NoCertsInBytes { label: &'static str },
}
```

Four focused helpers, one per mode per side. Each produces a
`TlsConfig` or `TlsServerConfig` with
`allowed_versions = [TLSv1.2, TLSv1.3]` and (for the initiator
helpers) `server_name_override = None`. Consumers needing
different defaults build the structs by hand.

`rustls-pemfile` does the parsing. The helpers do not invoke
the network; failures are file I/O or PEM-shape problems.

A second set of four helpers accepts in-memory PEM bytes (`&[u8]`)
via `io::Cursor` rather than file paths:

```text
pub fn tls_config_server_auth_from_pem_bytes(
    ca_pem: &[u8],
) -> Result<TlsConfig, ConfigError>;

pub fn tls_config_mutual_auth_from_pem_bytes(
    ca_pem: &[u8],
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<TlsConfig, ConfigError>;

pub fn tls_server_config_server_auth_from_pem_bytes(
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<TlsServerConfig, ConfigError>;

pub fn tls_server_config_mutual_auth_from_pem_bytes(
    cert_pem: &[u8],
    key_pem: &[u8],
    client_cert_verifier: Arc<dyn ClientCertVerifier>,
) -> Result<TlsServerConfig, ConfigError>;
```

Same shapes as the file-based helpers; errors use
`ConfigError::InvalidPemBytes` and `ConfigError::NoCertsInBytes`
(carrying a `label` string) instead of `InvalidPem` /
`NoCertsInChain` (carrying a `PathBuf`). Useful for test fixtures,
embedded-credential deployments, and environments where cert
material arrives over the wire rather than from disk.

The `MissingClientMaterial` and `MissingClientVerifier` error
variants are gone: per-mode data now lives in the variant fields
of `TlsClientMode` and `TlsServerMode`, making those errors
impossible by construction.

### `TlsDistBlockingError`

```text
pub enum TlsDistBlockingError {
    // EPMD + address resolution.
    EpmdLookup { source: erly_epmd_blocking::EpmdBlockingError },
    PeerNotRegistered { name: String },
    Resolve { host: String, source: io::Error },
    NoAddress { host: String, family: erly_epmd_blocking::AddressFamily },

    // TLS-specific failures. TlsHandshakeIo carries the io::Error
    // typed source separately from TlsHandshake (rustls::Error)
    // so socket failures during the TLS handshake remain pattern-
    // matchable rather than collapsed into a rustls::Error::General.
    TlsHandshake { source: rustls::Error },
    TlsHandshakeIo { source: io::Error },
    // SNI hostname derived from the peer node name is not a valid
    // TLS server name (e.g. raw IP without server_name_override).
    InvalidSni { hostname: String },
    TlsCertVerification { source: VerifyError },
    TlsConfiguration { source: ConfigError },

    // TCP / acceptor lifecycle.
    Connect { addr: SocketAddr, source: io::Error },
    Bind { addr: SocketAddr, source: io::Error },
    Accept { source: io::Error },
    // set_nodelay failed; not a connection-lifecycle error.
    SocketOption { value: bool, source: io::Error },

    // Dist handshake + I/O, same shape as the plaintext sibling.
    Write { source: io::Error },
    Read { source: io::Error },
    Timeout { stage: TimeoutStage },
    ClosedDuringHandshake { reason: erly_erldist::CloseReason },
    // Acceptor returned not_allowed (mirrors DistBlockingError::PeerStatusNotAllowed).
    PeerStatusNotAllowed,
    AuthFailed { stage: erly_erldist::AuthStage },
    PeerVersionTooOld { peer_supports: Option<u16> },
    MissingMandatoryFlags { missing: erly_erldist::DFlags },
    EncodeOnSend { source: erly_erldist::DistError },
    DecodeAfterHandshake { source: erly_erldist::DistError },
    WriteBufferFull { pending_bytes: usize },
    PeerNotResponding,
    InvalidTickConfig { reason: &'static str },
    HealthCheckMismatch,
    Closed,
    // check_ip subnet filter rejected the peer (TlsAcceptOptions::check_ip = true).
    PeerOutsideLocalSubnet { peer: IpAddr },
    // Dynamic-name peer rejected: no dynamic_name_assigner configured,
    // or assigner returned None. Mirrors DistBlockingError::PeerStatusNotAllowed.
    DynamicPeerNameNotAllowed,
    // Handshake wiring invariant violated; signals a bug in the adapter.
    InternalInvariant { detail: &'static str },
}
```

No `panic!` on user input; no `unwrap` outside tests.

## Out of scope

### Out of domain

Permanent, principled scope cuts. A future release of this
crate does not pick these up.

- **Protocol-level changes to dist.** The dist protocol is
  unchanged under TLS. If a tool needs a different protocol
  shape, that is a different crate.
- **Certificate management, rotation, issuance.** Loading PEM
  files from disk is the adapter's job; generating certs,
  rotating them, talking to ACME, talking to an HSM, watching
  the filesystem for cert updates -- those are operator /
  consumer concerns. The `TlsConfig` is a value; consumers
  rebuild and reconnect when they want to rotate.
- **Automatic CN/SAN matching against the peer node name.**
  OTP itself does not do this; `verify_fun` is the operator's
  hook. The adapter ships the equivalent hook
  (`additional_verifier`); inventing a hostname-vs-cert policy
  on top is the operator's call. See Open question 1.
- **SNI inference from peer node name.** Operators terminating
  TLS at a fronting load balancer or testing against
  self-signed certs need to control SNI; the adapter exposes
  `server_name_override` for that. An automatic
  "node-name-becomes-SNI" rule would be wrong half the time.
- **Async runtimes.** `tokio`, `async-std`, `mio` are banned.
  A `erly-erldist-tls-tokio` adapter is a focused sibling
  crate when designed.
- **`native-tls` / `openssl` backends.** `rustls` only:
  pure Rust, better for static linking, fewer system-cert /
  loader surprises across platforms. A `native-tls` adapter
  is a different crate if a consumer surfaces.
- **Salsa, logging, DoS hardening.** Same stance as the
  plaintext sibling.

### Must build before ready

(None outstanding.)

- **In-memory PEM loading.** Shipped. Four helpers mirror the
  file-based helpers but accept `&[u8]` via `io::Cursor`:
  `tls_config_server_auth_from_pem_bytes`,
  `tls_config_mutual_auth_from_pem_bytes`,
  `tls_server_config_server_auth_from_pem_bytes`,
  `tls_server_config_mutual_auth_from_pem_bytes`. Uses
  `rustls-pemfile 2` (the workspace-pinned version) to parse
  from a `BufReader<Cursor<&[u8]>>`; same `ConfigError` type
  with two new variants (`InvalidPemBytes`, `NoCertsInBytes`)
  carrying a label string instead of a `PathBuf`.
- **OCSP stapling support.** Shipped. `TlsServerConfig` gains
  `ocsp_response: Option<Vec<u8>>`; when `Some`,
  `build_server_config` calls rustls 0.23's
  `ConfigBuilder::with_single_cert_with_ocsp` (sets
  `CertifiedKey::ocsp = Some(ocsp)`). `TlsConfig` gains
  `require_ocsp_staple: bool`; when `true`, the
  `CatchUnwindServerVerifier::verify_server_cert` checks that
  `ocsp_response` (rustls 0.23's `ServerCertVerifier` trait
  parameter) is non-empty and returns
  `rustls::Error::General` otherwise. There is no built-in
  OCSP response validation in rustls 0.23's
  `WebPkiServerVerifier` ("Unvalidated OCSP response" is
  logged); enforcement at this level is the connector
  rejecting an absent staple, not validating its content.

### Deferred (with engineering reason)

In-domain features a tool builder would reasonably expect,
deferred for concrete engineering reasons.

- **Default `additional_verifier` for CN/SAN matching against
  node name.** Tool-builder test: a tool builder using
  `TlsClientMode::ServerAuth` might reasonably expect "the peer
  cert's CN or SAN matches the node name I asked for" as a
  default check. Engineering reason for deferral: there is no
  single right policy. OTP itself does not auto-match; some
  operators use SAN, some CN, some pin by fingerprint, some
  use a node-name-to-cert-DN mapping table. Shipping a default
  forces a policy choice on every consumer. v0.1 ships the
  hook (`additional_verifier`); a default implementation
  lands when a consumer surfaces a concrete shape and we can
  see which policy is the right default.
- **Cert rotation / hot reload.** Tool-builder test: a
  long-running tool talking to a TLS-dist cluster wants to
  rotate certs without dropping every connection. Engineering
  reason for deferral: rotation policy is consumer-shaped
  (rotate-all, drain-then-rotate, blue/green) and depends on
  the consumer's connection-lifecycle model. v0.1 ships
  immutable `TlsConfig`; consumers rotate by building a new
  config and reconnecting. A future helper landing when a
  consumer surfaces a concrete need.
- **Named cipher / version profiles.** Tool-builder test: a
  hardened-deployment tool might expect "modern" / "intermediate"
  named profiles a la Mozilla's SSL configuration generator.
  Engineering reason for deferral: the profile set drifts
  over time and is a recurring upstream-tracking obligation;
  v0.1 ships `allowed_versions` as an explicit list and lets
  consumers pin themselves. Named profiles land as additive
  constants when a consumer surfaces.
- **Round-trip property tests over TLS frames.** The
  `erly-erldist` oracle pins dist-wire shapes; the TLS frame
  layer is `rustls`'s responsibility. Property-testing over
  the combined stack would add coverage but is concrete work
  that lands when a regression escapes the integration tests.
- **Reconnection / retry policy.** Same posture as the
  plaintext sibling: a connection is a `Result`; consumers
  decide whether to reconnect. Hardcoding policy would force
  it on every consumer.
- **System trust store loading via `rustls-native-certs`.**
  v0.1 ships the PEM file helpers for the file-paths case;
  system trust store ("trust whatever the OS already
  trusts") is the natural shape for tools running in a
  managed enterprise environment where certs come from an
  internal CA already in the system bundle. Engineering
  reason: `rustls-native-certs` is an additional dep and
  the loader has platform-specific failure modes (keychain
  access on macOS, `CertEnumCertificatesInStore` on Windows)
  that need real fixtures from each platform CI lane to pin
  behaviour. Without macOS and Windows CI lanes the cross-
  platform correctness is untested; that is the concrete
  blocker. Lands as `tls_config_from_native_certs` when the
  platform CI lanes exist; the trait surface stays unchanged.
- **TLS 1.3 PSK / session resumption.** rustls 0.23+ supports
  external PSK and resumption tickets; for long-running tool
  builders maintaining many short-lived connections to the
  same peer (e.g. a sampling probe that disconnects/reconnects),
  PSK resumption skips the asymmetric handshake. Engineering
  reason (genuine blocker): rustls's resumption API is non-trivial
  -- a session-cache trait implementation, ticket-lifetime
  configuration, and PSK identity-hint handling, each carrying
  correctness obligations -- and that integration is the unbuilt
  work, not a missing consumer. Out-of-domain alternative
  considered: "use a long-lived `TlsDistConnection` and skip
  reconnect" -- valid for steady-state RPC but doesn't help probes.
  Unblocks when the rustls session-cache integration is built; no
  consumer dependency.

## Definition of done for v0.1

- The `connect` entry point, `TlsListener::bind` / `accept`,
  `TlsDistConnection` (with `send`, `send_blocking`, `poll`, `peer`,
  `negotiated_flags`, `negotiated_tls_version`,
  `negotiated_cipher_suite`, `lifecycle_events`,
  `pending_write_bytes`, `health_check`, `stats`, `close`,
  `Drop`), `TlsDistConnectionStats`, `TlsConnectOptions`,
  `TlsAcceptOptions`, `TlsConfig`, `TlsServerConfig`,
  `TlsClientMode`, `TlsServerMode`, the `ServerCertVerifier`
  and `ClientCertVerifier` traits, `VerifyError`, the four
  PEM helper functions, `ConfigError`, and
  `TlsDistBlockingError` implemented per the surface above.
  Re-exports of `DistConnectionEvent`, `CloseReason`,
  `TickConfig`, `TimeoutStage`, `AcceptDecision`,
  `ClockSource`, and `AddressFamily` from
  `erly-erldist-blocking`. No `unsafe`, no `panic!` on user
  input, no `unwrap` in non-test code.
- `connect` performs EPMD lookup, TCP connect, TLS handshake
  (with optional `additional_verifier`), and the dist
  initiator handshake, returning a fully established
  `TlsDistConnection`. Cipher / version / cert errors surface
  as typed variants before the dist handshake starts.
- `TlsListener::accept` performs the inbound TLS handshake
  (with optional `client_cert_verifier`) and the dist
  acceptor handshake, returning a fully established
  `TlsDistConnection`.
- All three modes per side (`ServerAuth`, `MutualAuth`,
  `Insecure`) exercised by unit tests against in-process
  test certs.
- Tick keepalive and `WriteBufferFull` behaviour identical
  to the plaintext sibling, exercised by unit tests against
  the in-process TLS harness.
- Same `Adapter` trait impl as the plaintext sibling --
  consumers using the trait abstract over both.
- `Drop` calls `close`; errors swallowed.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-erldist`,
  `erly-epmd-blocking`; takes `rustls`, `rustls-pemfile`,
  optionally `webpki-roots` as external deps). All five
  gates green: `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`, `cargo test
  --workspace`, `cargo fmt --check --all`, `cargo xtask
  check-layers`.
- Real-OTP integration test at
  `crates/erly-erldist-tls-blocking/tests/realotp.rs`:
  self-skipping via `OtpFixture::start` (returns `None`
  when the toolchain is absent; runs in standard `cargo
  test` when present). Starts a real `epmd` daemon plus a
  full OTP node configured with `inet_tls_dist` (kernel
  config pointing at a test cert chain committed under
  `tests/fixtures/tls/`), performs `connect`, sends a
  `RegSend` to `rex` (a minimal `rpc:call`-shaped
  envelope), receives the reply, asserts shape. The test
  owns the daemon and node lifecycles via RAII guards. The
  integration test is the live differential per ADR 0016.
- Cross-adapter framing test: a single `RegSend` value
  encoded by the plaintext adapter and decoded by the TLS
  adapter (and vice versa) produces identical post-decode
  events, confirming the dist-wire shape is transport-
  agnostic.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` flipped to
  `ready (v0.1)`.

## Test strategy

- **Unit tests against an in-process TLS harness.**
  `tests/unit.rs` spawns a `TcpListener` in a thread,
  terminates TLS with a test cert chain (generated at test
  time via the `rcgen` dev-dependency, or loaded from
  committed fixtures under `tests/fixtures/tls/`), and
  replays canonical handshake bytes for the curated
  scenarios. The harness is *not* a re-implementation of the
  dist protocol; it is a per-test scripted byte-emitter
  following a wire-bytes recipe.
- **Per-mode tests.** Three end-to-end test paths
  (`ServerAuth`, `MutualAuth`, `Insecure`) per side against
  the in-process harness, asserting handshake completion and
  reply round-trip.
- **Cert-verifier hook tests.** Verify the
  `additional_verifier` is invoked after rustls's chain
  validation, that an `Err(VerifyError)` from the callback
  surfaces as `TlsCertVerification`, and that the connection
  is dropped before the dist handshake starts. Symmetric
  test for `client_cert_verifier` on the acceptor.
- **Per-error unit tests.** One test per
  `TlsDistBlockingError` variant. TLS-side errors exercised
  by feeding the harness mismatched certs, unsupported
  versions, or premature aborts; dist-side errors by feeding
  the harness malformed bytes; lifecycle errors by
  manipulating the harness timing.
- **PEM helper tests.** One test per helper asserting a
  sensible config is produced, plus error-path tests
  (`ConfigError::Io` on missing file) against the four
  helper functions.
- **ADR 0030 waker tests.** `tests/waker.rs` verifies that
  the waker interrupt mechanism fires correctly under
  blocked-send and blocked-recv scenarios, and that
  `close`-under-waker leaves the adapter in a clean state.
- **Transport-swap parity test.** `tests/adapter_swap.rs`
  encodes a `RegSend` through the plaintext adapter and
  decodes via the TLS adapter (and vice versa), confirming
  the dist-wire shape is transport-agnostic.
- **Real-OTP integration test (ADR 0016 adapter posture).**
  `tests/realotp.rs` -- self-skipping via `OtpFixture::start`
  (returns `None` when the toolchain is absent; runs in
  standard `cargo test` when present). Starts a real `epmd`
  plus a real OTP node with `inet_tls_dist` configured
  against a committed test cert chain. Performs `connect`,
  runs an `rpc:call`-equivalent `RegSend` round-trip,
  verifies the reply matches. Owns both processes via RAII;
  pins the load-bearing live-differential behaviour.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), adapters do not commit oracle TOMLs. The
  wire-format oracle lives in `erly-erldist`; the
  integration test is the live differential for the
  transport adapter.

## Trust model

TLS provides transport-layer confidentiality and integrity
plus cert-based authentication. The dist cookie is checked on
top of TLS as a second factor (defense-in-depth, matching OTP's
`inet_tls_dist` behaviour: TLS auth establishes the channel
identity, the dist cookie authenticates the dist-protocol
participant).

Same-access caveat: a user attacking themselves (their own
PEM files, their own configured trust store, their own
cookie) is out of scope. Per `stewardship/trust-model.md`,
adapter crates inherit their underlying protocol's trust
model: this adapter trusts authenticated peers (cert + cookie)
for protocol claims about identity and framing.

Cert verification is layered: rustls performs default X.509
chain validation against the configured root store; the
operator's `additional_verifier` runs on top. Neither layer
is optional in `ServerAuth` or `MutualAuth` modes;
`Insecure` mode skips both and is documented as
testing-only.

## Performance budget

- Workload split, mirroring the plaintext sibling:
  - **Cold path.** `connect` and `TlsListener::accept`. TLS
    handshake adds ~1 RTT plus crypto work (cert validation,
    key exchange, symmetric key derivation); sub-second on a
    LAN. One per peer.
  - **Warm path.** `send` plus `poll` for steady-state RPC
    traffic. Per-message overhead is bounded by the
    state-machine encode/decode cost plus rustls's AES-GCM
    encryption (microseconds for typical message sizes).
- **Allocation.** Read buffer reused across `poll`; write
  buffer reused across `send`. rustls's record buffers are
  reused per its own internal management. The
  `Vec<DistEvent>` returned by `poll` is fresh per call --
  the iterator-return shape lands when profiling shows it
  matters.
- **Benchmarks.** Deferred for v0.1, matching the
  format-crate and protocol-crate pattern (ADR 0015
  deferred-with-trigger). Lands when a consumer surfaces
  a measured workload. Criterion target at
  `crates/erly-erldist-tls-blocking/benches/throughput.rs`
  with the same three input sizes as the plaintext sibling.

"Don't be embarrassing" is the bar; cold-path TLS handshake
work is acceptable so long as it is named.

## Runtime stance

`std::net` plus `rustls`. No async, no `tokio` / `async-std` /
`mio` / `socket2`. No salsa, no logging. `Send + 'static`
value types where useful; `TlsDistConnection` is `Send` but not
`Sync` (the internal write buffer plus the rustls connection
state are not safe to concurrently access; consumers needing
that wrap with their own `Mutex`).

The adapter does **not** spawn threads internally. The
consumer drives the connection via `poll` from whichever
thread they prefer. Same blocking-adapter expectation as the
plaintext sibling: the consumer owns the threading model.

## Open questions

These are deferred design decisions, each with a concrete
trigger for revisiting. Resolved questions are removed.

1. **Default `additional_verifier` for CN/SAN matching
   against node name.** v0.1 ships the hook without a default
   implementation. OTP itself does not auto-match; the right
   policy varies by deployment (CN, SAN, fingerprint pin,
   node-name-to-DN map). Trigger: a consumer surfaces a
   concrete deployment shape and the right default becomes
   visible. At that point, a `default_verifier::cn_san_match`
   helper lands as an additive value.
2. **Named cipher / version profiles.** v0.1 ships
   `allowed_versions` as an explicit `Vec<&'static rustls::SupportedProtocolVersion>`.
   Named profiles ("modern", "intermediate") matching
   Mozilla's SSL configuration generator are an ergonomic
   nice-to-have but bring upstream-tracking obligation.
   Trigger: enough consumers stand up `TlsConfig` boilerplate
   that the named-profile shortcut earns its place.
3. **Cert rotation / hot reload.** v0.1 ships immutable
   `TlsConfig`; consumers rotate by building a new config and
   reconnecting. Trigger: a long-running consumer surfaces a
   rotation shape (rotate-all, drain-then-rotate, blue/green)
   and the right helper becomes visible.
4. **PEM loading helper coverage.** v0.1 ships four PEM file
   helpers and four in-memory bytes helpers (both modes per
   side per surface). `tls_config_from_native_certs` is
   tracked in *Deferred (with engineering reason)* above.
   This entry stays as an open question for *which* loader
   becomes the default ergonomic recommendation; the answer
   depends on consumer profiles we have not gathered yet
   (managed enterprise -> native-certs; ephemeral CI ->
   PEM-bytes; classic operator -> file paths).
5. **Iterator-return for `poll`.** v0.1 returns
   `Vec<DistEvent>`, matching the plaintext sibling. Trigger:
   warm-path benchmark shows the per-call allocation cost
   matters.
6. **TLS-side stats surface.** v0.1 exposes
   `negotiated_tls_version` and `negotiated_cipher_suite`
   accessors. A future `tls_stats() -> TlsStats` returning
   bytes-encrypted, records-sent, peer-cert-fingerprint
   would help long-running consumers diagnose slowdowns and
   confirm cert pinning. Trigger: `erly-cluster` or another
   consumer surfaces the need. Note: TLS 1.3
   forbids renegotiation, so a counter for that is
   permanently zero for TLS 1.3-only deployments; the
   stats surface omits it.

## Notes on design choices

Five load-bearing decisions, surfaced because the alternatives
are tempting:

- **Sibling crate, not feature flag on `erly-erldist-blocking`.**
  `rustls` is a heavy dependency tree (ring / aws-lc-rs, plus
  the trust roots crates). Forcing every plaintext consumer
  to pull it via a feature would bloat unrelated downstream
  crates' build times. Keeping the TLS variant a sibling crate
  lets consumers pick exactly what they need and matches the
  ADR-0002 sans-io / -adapter split posture.
- **Same `Adapter` trait impl as the plaintext sibling.**
  Consumers naming the trait can swap transports without
  changing call-site code. This is the load-bearing reason the
  two adapters exist as siblings rather than as a single
  protocol-changing crate -- the dist protocol is unchanged
  under TLS, and the consumer's contract above the transport
  should reflect that.
- **Acceptor in v0.1.** Per the "fully built foundations"
  stewardship posture and matching the plaintext sibling's
  foundation buildout: the dist-handshake driver is shared
  via `erly-erldist::Handshake::accept`, the TLS-specific
  acceptor machinery is small (server config plus client cert
  verifier hook), and shipping initiator-only would force a
  v0.2 sweep for something that fits cleanly today. The TLS
  acceptor lands together with the plaintext acceptor.
- **`rustls`, not `native-tls`.** Pure Rust; cleaner static
  linking; fewer per-platform surprises with system cert
  stores and OpenSSL versions. A `native-tls` adapter would
  be a different sibling crate if a consumer surfaces a
  concrete need; v0.1 picks the path with the fewest
  cross-platform footguns.
- **Operator-provided cert verifier callback, no default
  CN/SAN match.** OTP's `verify_fun` is the same posture: the
  TLS library validates the chain; the operator's callback
  does whatever else. Inventing a default
  "node-name-becomes-cert-CN" rule would be wrong in real
  deployments (SAN-based, fingerprint-pinned, DN-mapped).
  v0.1 ships the hook; a default implementation lands when a
  consumer surfaces a concrete deployment shape.

## Notes on shape

The public API is designed against
`lib/kernel/src/inet_tls_dist.erl` and `lib/ssl/src/ssl.erl`
as the canonical references for the TLS-dist layering pattern
and the operator-verification hook. The dist-protocol
contracts (handshake, tick, framing) are inherited directly
from `dist_util.erl` via `erly-erldist` and the plaintext
sibling's documented machinery.

The typed `TlsDistConnection`, `TlsConfig`,
`TlsServerConfig`, `TlsClientMode`, `TlsServerMode`, the
verifier traits, and `TlsDistBlockingError` are this crate's
choices; the lifecycle contracts (TLS handshake first, dist
handshake over the encrypted channel, operator-supplied
verification on top of default X.509) are verbatim from
`inet_tls_dist`'s posture.
