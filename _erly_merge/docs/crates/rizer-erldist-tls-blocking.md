# rizer-erldist-tls-blocking

Status: anticipated
Release: v0.1
Layer: 5 (see xtask layer map; depends on `rizer-symbols`,
`rizer-erldist`, `rizer-epmd-blocking`, `rustls`, `rustls-pemfile`,
`webpki-roots` (optional))

## What this crate is

The TLS variant of `rizer-erldist-blocking`. Drives the same
sans-io `Handshake` and `Connection` state machines from
`rizer-erldist`, but the underlying transport is TLS via
`rustls` instead of plaintext TCP. Wire-compatible with OTP's
`inet_tls_dist`: TLS handshake completes first, then the
unmodified dist handshake exchanges over the encrypted channel.

Implements the same `rizer_erldist::Adapter` trait as the
plaintext sibling. Consumers depending on the trait (a
`rizer-rpc` driver, a `rizer-cluster` watcher) can swap
transports without code changes; the dist-protocol surface is
identical because the dist protocol is itself unchanged. This is
the load-bearing reason the two adapters live in sibling crates
rather than collapsing into a feature flag: the dependency tree
diverges (`rustls` is heavy) but the contract above the
transport is bit-for-bit the same.

Reference: `lib/kernel/src/inet_tls_dist.erl` (the OTP TLS-dist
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
`rizer-erldist`; the TLS adapter's job is only to drive bytes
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

pub struct TlsDistConnection { /* opaque */ }

impl TlsDistConnection {
    pub fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError>;
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError>;
    pub fn peer(&self) -> &PeerInfo;
    pub fn negotiated_flags(&self) -> DFlags;
    pub fn negotiated_tls_version(&self) -> rustls::ProtocolVersion;
    pub fn negotiated_cipher_suite(&self) -> rustls::SupportedCipherSuite;
    pub fn close(self) -> Result<(), TlsDistBlockingError>;
}

impl rizer_erldist::Adapter for TlsDistConnection {
    type Error = TlsDistBlockingError;
    fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError>;
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError>;
}

impl Drop for TlsDistConnection { /* graceful shutdown */ }
```

`HandshakeIdentity`, `DistMessage`, `DistEvent`, `Connection`,
`PeerInfo`, `DFlags`, and `Adapter` are re-exported from
`rizer-erldist`. The TLS adapter adds no new dist-wire types; it
converts bytes <-> typed values purely by delegating to the
state machine.

`TlsDistConnection::poll` honours the `Adapter` trait's closure
contract identically to the plaintext sibling: at the first
detection of peer EOF, missed-tick timeout, socket I/O error,
TLS-stream error, or post-handshake decode failure, it emits
`DistEvent::Closed` once before returning the canonical
`Err(...)` on subsequent calls.

### `connect` -- initiator flow

A single call performs the full setup:

1. **EPMD port lookup.** Calls
   `rizer_epmd_blocking::port_please(peer.name(), peer.host(),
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
4. **Additional verification.** After rustls's default X.509
   chain validation passes, if `options.tls.additional_verifier`
   is set, the adapter invokes it with the peer's leaf cert,
   the intermediate chain, and the expected peer `NodeName`.
   The callback's `Err(VerifyError)` surfaces as
   `TlsDistBlockingError::TlsCertVerification { source }` and
   the connection is dropped before the dist handshake starts.
   This is the equivalent of OTP's `verify_fun` hook in
   `lib/ssl/src/ssl.erl`: rustls validates the chain, the
   operator's callback gets to do anything else (CN/SAN match
   against node name, pinning, custom trust logic).
5. **Dist handshake.** Drives `rizer_erldist::Handshake::initiate`
   over the encrypted stream (the same `Handshake` state
   machine the plaintext sibling uses). Fault events convert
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

```text
pub struct TlsListener { /* opaque: TcpListener + server config + identity */ }

pub struct TlsAcceptOptions {
    pub accept_timeout: Duration,         // default 30 s
    pub tick: TickConfig,                 // re-exported from rizer-erldist-blocking
    pub tls: TlsServerConfig,
}

pub struct TlsServerConfig {
    pub mode: TlsMode,
    pub server_cert_chain: Vec<rustls::pki_types::CertificateDer<'static>>,
    pub server_private_key: rustls::pki_types::PrivateKeyDer<'static>,
    pub client_cert_verifier: Option<Arc<dyn ClientCertVerifier>>,
    pub allowed_versions: Vec<rustls::ProtocolVersion>,
}

pub trait ClientCertVerifier: Send + Sync {
    fn verify(
        &self,
        peer_cert: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        peer_node: &NodeName,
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
`TlsServerConfig`, runs the operator's `client_cert_verifier`
(after rustls's chain validation) if present, then drives
`rizer_erldist::Handshake::accept` over the encrypted stream to
complete the dist handshake. Successfully-accepted connections
are returned as `TlsDistConnection` -- the same type as
`connect` produces; the consumer cannot tell whether a given
`TlsDistConnection` is inbound or outbound, and does not need
to.

The acceptor flow lands in v0.1 alongside the plaintext
sibling's acceptor; the dist-handshake driver is shared via
`rizer-erldist::Handshake::accept`, and the TLS-specific
machinery (server config, client cert verification hook) is
small and isolated.

### `TlsConnectOptions` and `TlsConfig`

```text
pub struct TlsConnectOptions {
    pub epmd: rizer_epmd_blocking::ConnectOptions,
    pub connect_timeout: Duration,             // default 10 s
    pub address_family: AddressFamily,         // default Auto
    pub address: Option<IpAddr>,               // skip DNS for the peer
    pub tick: TickConfig,                      // re-exported from sibling
    pub tls: TlsConfig,
}

pub struct TlsConfig {
    pub mode: TlsMode,
    pub root_store: Arc<rustls::RootCertStore>,
    pub client_cert_chain: Option<Vec<rustls::pki_types::CertificateDer<'static>>>,
    pub client_private_key: Option<rustls::pki_types::PrivateKeyDer<'static>>,
    pub server_name_override: Option<rustls::pki_types::ServerName<'static>>,
    pub additional_verifier: Option<Arc<dyn ServerCertVerifier>>,
    pub allowed_versions: Vec<rustls::ProtocolVersion>,
}

pub enum TlsMode {
    /// One-way TLS: client verifies the server cert chain only.
    ServerAuth,
    /// Mutual TLS: client and server both present and verify certs.
    MutualAuth,
    /// No cert verification. Test fixtures only -- never production.
    Insecure,
}

pub trait ServerCertVerifier: Send + Sync {
    fn verify(
        &self,
        peer_cert: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        peer_node: &NodeName,
    ) -> Result<(), VerifyError>;
}

pub struct VerifyError { pub reason: String }
```

`TlsMode::MutualAuth` requires `client_cert_chain` and
`client_private_key` set; missing material surfaces as
`ConfigError::MissingClientMaterial` from the helper or as
`TlsConfiguration { source }` from `connect`.

`server_name_override` controls the SNI hostname sent on the
TLS handshake. By default the adapter uses the peer's host
name. Operators terminating TLS at a fronting load balancer or
testing against a self-signed cert may override.

`additional_verifier` is the equivalent of OTP's `verify_fun`:
it runs *after* rustls's default chain validation, giving the
operator a hook to do CN/SAN matching against the expected
`NodeName`, custom pinning, or other trust logic the operator
owns. The adapter does not ship a default implementation in
v0.1 -- OTP itself does not auto-match CN/SAN against node
names, and inventing that policy is the operator's call. See
Open question 1.

`allowed_versions` defaults to `[TLSv1_2, TLSv1_3]`. Operators
constraining to a single version, or testing against an older
OTP that only does TLS 1.2, can override.

### `tls_config_from_pem_files` helper

```text
pub fn tls_config_from_pem_files(
    mode: TlsMode,
    ca_pem: &Path,
    cert_pem: Option<&Path>,
    key_pem: Option<&Path>,
) -> Result<TlsConfig, ConfigError>;

pub enum ConfigError {
    Io { path: PathBuf, source: io::Error },
    InvalidPem { path: PathBuf, reason: String },
    NoCertsInChain { path: PathBuf },
    MissingClientMaterial,
}
```

The ergonomic shortcut for the common case: load a CA bundle
from a PEM file, optionally load a client cert chain and key
(required for `MutualAuth`), build a `TlsConfig` with the rest
at sensible defaults. Consumers needing more control build
`TlsConfig` by hand.

`rustls-pemfile` does the parsing. The helper does not invoke
the network; failures are file I/O or PEM-shape problems.

### `TlsDistBlockingError`

```text
pub enum TlsDistBlockingError {
    // Wraps the underlying dist + EPMD errors.
    Dist(rizer_erldist::DistError),
    EpmdLookup(rizer_epmd_blocking::EpmdBlockingError),

    // TLS-specific failures.
    TlsHandshake { source: rustls::Error },
    TlsCertVerification { source: VerifyError },
    TlsConfiguration { source: ConfigError },

    // Lifecycle + I/O, same shape as the plaintext sibling.
    PeerNotRegistered { name: String },
    Connect { addr: SocketAddr, source: io::Error },
    Write { source: io::Error },
    Read { source: io::Error },
    Timeout { stage: TimeoutStage },
    ClosedDuringHandshake { reason: rizer_erldist::CloseReason },
    AuthFailed { stage: rizer_erldist::AuthStage },
    PeerVersionTooOld { peer_supports: Option<u16> },
    MissingMandatoryFlag { flag: rizer_erldist::DFlag },
    DecodeAfterHandshake { source: rizer_erldist::DistError },
    WriteBufferFull { pending_bytes: usize },
    PeerNotResponding,
    InvalidTickConfig { reason: &'static str },
    Closed,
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
  A `rizer-erldist-tls-tokio` adapter is a focused sibling
  crate when designed.
- **`native-tls` / `openssl` backends.** `rustls` only:
  pure Rust, better for static linking, fewer system-cert /
  loader surprises across platforms. A `native-tls` adapter
  is a different crate if a consumer surfaces.
- **Salsa, logging, DoS hardening.** Same stance as the
  plaintext sibling.

### Deferred (with engineering reason)

In-domain features a tool builder would reasonably expect,
deferred for concrete engineering reasons.

- **Default `additional_verifier` for CN/SAN matching against
  node name.** Tool-builder test: a tool builder using
  `TlsMode::ServerAuth` might reasonably expect "the peer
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
  `rizer-erldist` oracle pins dist-wire shapes; the TLS frame
  layer is `rustls`'s responsibility. Property-testing over
  the combined stack would add coverage but is concrete work
  that lands when a regression escapes the integration tests.
- **Reconnection / retry policy.** Same posture as the
  plaintext sibling: a connection is a `Result`; consumers
  decide whether to reconnect. Hardcoding policy would force
  it on every consumer.

## Definition of done for v0.1

- The `connect` entry point, `TlsListener::bind` / `accept`,
  `TlsDistConnection` (with `send`, `poll`, `peer`,
  `negotiated_flags`, `negotiated_tls_version`,
  `negotiated_cipher_suite`, `close`, `Drop`),
  `TlsConnectOptions`, `TlsAcceptOptions`, `TlsConfig`,
  `TlsServerConfig`, `TlsMode`, the `ServerCertVerifier` and
  `ClientCertVerifier` traits, `VerifyError`,
  `tls_config_from_pem_files`, `ConfigError`, and
  `TlsDistBlockingError` implemented per the surface above.
  No `unsafe`, no `panic!` on user input, no `unwrap` in
  non-test code.
- `connect` performs EPMD lookup, TCP connect, TLS handshake
  (with optional `additional_verifier`), and the dist
  initiator handshake, returning a fully established
  `TlsDistConnection`. Cipher / version / cert errors surface
  as typed variants before the dist handshake starts.
- `TlsListener::accept` performs the inbound TLS handshake
  (with optional `client_cert_verifier`) and the dist
  acceptor handshake, returning a fully established
  `TlsDistConnection`.
- All three `TlsMode`s (`ServerAuth`, `MutualAuth`,
  `Insecure`) exercised by unit tests against in-process
  test certs.
- Tick keepalive and `WriteBufferFull` behaviour identical
  to the plaintext sibling, exercised by unit tests against
  the in-process TLS harness.
- Same `Adapter` trait impl as the plaintext sibling --
  consumers using the trait abstract over both.
- `Drop` calls `close`; errors swallowed.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `rizer-symbols`, `rizer-erldist`,
  `rizer-epmd-blocking`; takes `rustls`, `rustls-pemfile`,
  optionally `webpki-roots` as external deps). All five
  gates green: `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`, `cargo test
  --workspace`, `cargo fmt --check --all`, `cargo xtask
  check-layers`.
- Real-OTP integration test at
  `crates/rizer-erldist-tls-blocking/tests/realotp.rs`:
  `#[ignore]`-gated; starts a real `epmd` daemon plus a full
  OTP node configured with `inet_tls_dist` (kernel config
  pointing at a test cert chain committed under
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

- **Unit tests against an in-process TLS harness.** A
  `tests/test_tls_dist.rs` helper spawns a `TcpListener` in a
  thread, terminates TLS with a test cert chain (generated
  at test time via the `rcgen` dev-dependency, or loaded
  from committed fixtures under `tests/fixtures/tls/`), and
  replays canonical handshake bytes for the curated
  scenarios. The harness is *not* a re-implementation of the
  dist protocol; it is a per-test scripted byte-emitter
  following a wire-bytes recipe.
- **Per-`TlsMode` tests.** Three end-to-end test paths
  (`ServerAuth`, `MutualAuth`, `Insecure`) against the
  in-process harness, asserting handshake completion and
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
- **`tls_config_from_pem_files` tests.** One test per
  `ConfigError` variant against committed bad-PEM fixtures
  and missing-file scenarios.
- **Real-OTP integration test (ADR 0016 adapter posture).**
  `tests/realotp.rs` -- `#[ignore]` by default. Starts a
  real `epmd` plus a real OTP node with `inet_tls_dist`
  configured against a committed test cert chain. Performs
  `connect`, runs an `rpc:call`-equivalent `RegSend` round-
  trip, verifies the reply matches. Owns both processes via
  RAII; pins the load-bearing live-differential behaviour.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), adapters do not commit oracle TOMLs. The
  wire-format oracle lives in `rizer-erldist`; the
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
  deferred-with-trigger). Lands alongside `rizer-explorer`'s
  phase-5 workload. Criterion target at
  `crates/rizer-erldist-tls-blocking/benches/throughput.rs`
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
   `allowed_versions` as an explicit `Vec<rustls::ProtocolVersion>`.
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
4. **PEM loading helper coverage.** v0.1 ships
   `tls_config_from_pem_files` for the file-paths case.
   Trigger: a consumer needs `rustls-native-certs` (system
   trust store) or in-memory PEM-string loading; those land
   as additional constructors (`tls_config_from_native_certs`,
   `tls_config_from_pem_strings`) at that point.
5. **Iterator-return for `poll`.** v0.1 returns
   `Vec<DistEvent>`, matching the plaintext sibling. Trigger:
   warm-path benchmark shows the per-call allocation cost
   matters.
6. **TLS-side stats surface.** v0.1 exposes
   `negotiated_tls_version` and `negotiated_cipher_suite`
   accessors. A future `tls_stats() -> TlsStats` returning
   bytes-encrypted, records-sent, renegotiations would help
   long-running consumers diagnose slowdowns. Trigger:
   `rizer-explorer` or `rizer-cluster` surfaces the need.

## Notes on design choices

Five load-bearing decisions, surfaced because the alternatives
are tempting:

- **Sibling crate, not feature flag on `rizer-erldist-blocking`.**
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
  via `rizer-erldist::Handshake::accept`, the TLS-specific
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
from `dist_util.erl` via `rizer-erldist` and the plaintext
sibling's documented machinery.

The typed `TlsDistConnection`, `TlsConfig`,
`TlsServerConfig`, `TlsMode`, the verifier traits, and
`TlsDistBlockingError` are this crate's choices; the lifecycle
contracts (TLS handshake first, dist handshake over the
encrypted channel, operator-supplied verification on top of
default X.509) are verbatim from `inet_tls_dist`'s posture.
