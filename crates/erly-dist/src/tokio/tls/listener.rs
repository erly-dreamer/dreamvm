//! Async TLS dist listener: accepts inbound TLS distribution connections.
//!
//! Mirrors [`crate::tokio`] in shape; adds TLS server-side
//! handshake before the dist handshake.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::time;
use tokio_rustls::TlsStream;

use crate::HandshakeIdentity;
use erly_epmd::tokio::{EpmdClient, EpmdRegistration, RegisterRequest};

use crate::check_ip::{
    SharedIfaceProvider, check_ip_for_peer_with_provider, system_iface_provider,
};

use crate::tokio::tls::TimeoutStage;
use crate::tokio::tls::config::{
    ClientCertVerifier, DynamicNameAssigner, TlsServerConfig, TlsServerMode, build_server_config,
};
use crate::tokio::tls::connection::TlsDistConnection;
use crate::tokio::tls::error::TlsDistTokioError;
use crate::tokio::tls::handshake::run_acceptor_dist_handshake;

// ---------------------------------------------------------------------------
// TlsAcceptOptions
// ---------------------------------------------------------------------------

/// Options for [`bind`] and [`TlsDistListener::accept`].
pub struct TlsAcceptOptions {
    /// Await the inbound peer's cookie immediately before its challenge.
    /// Dropping the handshake drops this future without resuming its core.
    /// `None` keeps the construction cookie; a resolver returning `Some("")`
    /// selects ordinary authentication with the empty cookie.
    pub cookie_resolver: Option<crate::AcceptCookieResolver>,
    /// Address of the EPMD daemon for registration. Default: `127.0.0.1:4369`.
    pub epmd_address: SocketAddr,
    /// Per-accept TLS + dist handshake timeout. Default: 30 s.
    pub handshake_timeout: Duration,
    /// How long without inbound data before the peer is declared dead.
    /// Default: 60 s.
    pub net_ticktime: Duration,
    /// Tick divisor. Default: 4.
    pub tick_intensity: u32,
    /// Maximum write-buffer bytes. Default: 16 MiB.
    ///
    /// Minimum: one byte. Validation rejects a zero watermark because the
    /// pre-append refusal predicate (`pending >= watermark`) fires on an
    /// empty buffer and no message could ever be queued.
    pub max_pending_writes_bytes: usize,
    /// Backpressure warn percentage. Default: 50.
    pub backpressure_warn_pct: u8,
    /// Backpressure recover percentage. Default: 25.
    pub backpressure_recover_pct: u8,
    /// TLS server configuration.
    pub tls: TlsServerConfig,
    /// Reject inbound connections whose peer IP is outside the listener's
    /// local subnet.
    ///
    /// Mirrors OTP's `check_ip/2` in `inet_tcp_dist.erl:559-589` (the
    /// plaintext and TLS adapters share the same check).  When `true`, the
    /// acceptor compares the peer's IP against the local interface's netmask
    /// using `if_addrs::get_if_addrs()`, mirroring OTP's bitwise
    /// `PeerIp band Netmask =:= ListenIp band Netmask` test.
    ///
    /// Default: `false` (matching OTP's default when the `check_ip`
    /// environment variable is unset).
    pub check_ip: bool,
    /// Source of the local-interface list the `check_ip` filter scans.
    ///
    /// Defaults to `crate::blocking::system_iface_provider()`, which
    /// calls `if_addrs::get_if_addrs()`.  Integration tests substitute a
    /// scripted fake provider to exercise the rejection path without having
    /// to spoof the kernel's peer IP.  Ignored when `check_ip == false`.
    pub iface_provider: SharedIfaceProvider,
    /// Assign a concrete node identity to an inbound `DFLAG_NAME_ME` peer.
    ///
    /// Called when the connecting initiator sends `DFLAG_NAME_ME` (its local
    /// node name is anonymous). The closure receives the `host` string from
    /// the initiator's `send_name` frame and returns `Some((name, creation))`
    /// to accept, or `None` to reject with `not_allowed`.
    ///
    /// Default: `None`, which rejects all dynamic-name inbound peers with
    /// [`TlsDistTokioError::DynamicPeerNameNotAllowed`].
    ///
    /// Reference: `dist_util.erl:recv_name_new/1` dynamic-name arm
    /// (`dist_util.erl:784-790`), dispatched from `recv_name/1`
    /// (`dist_util.erl:741-749`).
    pub dynamic_name_assigner: Option<DynamicNameAssigner>,
}

impl fmt::Debug for TlsAcceptOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsAcceptOptions")
            .field(
                "cookie_resolver",
                &self.cookie_resolver.as_ref().map(|_| "<resolver>"),
            )
            .field("epmd_address", &self.epmd_address)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("net_ticktime", &self.net_ticktime)
            .field("tick_intensity", &self.tick_intensity)
            .field("max_pending_writes_bytes", &self.max_pending_writes_bytes)
            .field("backpressure_warn_pct", &self.backpressure_warn_pct)
            .field("backpressure_recover_pct", &self.backpressure_recover_pct)
            .field("tls", &self.tls)
            .field("check_ip", &self.check_ip)
            .field(
                "dynamic_name_assigner",
                &self.dynamic_name_assigner.as_ref().map(|_| "<assigner>"),
            )
            .finish_non_exhaustive()
    }
}

impl Default for TlsAcceptOptions {
    fn default() -> Self {
        Self {
            cookie_resolver: None,
            epmd_address: SocketAddr::from(([127, 0, 0, 1], 4369)),
            handshake_timeout: Duration::from_secs(30),
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            tls: TlsServerConfig {
                mode: crate::tokio::tls::config::TlsServerMode::Insecure,
                server_cert_chain: vec![],
                server_private_key: rustls::pki_types::PrivateKeyDer::Pkcs8(
                    rustls::pki_types::PrivatePkcs8KeyDer::from(vec![]),
                ),
                // Default to TLS 1.3 with TLS 1.2 fallback, matching OTP's
                // `inet_tls_dist` default and the blocking sibling.
                allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
                ocsp_response: None,
            },
            check_ip: false,
            iface_provider: system_iface_provider(),
            dynamic_name_assigner: None,
        }
    }
}

// ---------------------------------------------------------------------------
// TlsDistListener
// ---------------------------------------------------------------------------

/// A listening TLS Erlang distribution node that accepts incoming connections.
///
/// Created by [`bind`]. Keeps the EPMD registration alive via the held
/// [`EpmdRegistration`]; dropping `TlsDistListener` deregisters the node.
pub struct TlsDistListener {
    listener: TcpListener,
    local: HandshakeIdentity,
    cookie: String,
    options: TlsAcceptOptions,
    /// Kept alive to maintain the EPMD registration.
    #[allow(dead_code)]
    epmd_reg: EpmdRegistration,
    epmd_port: u16,
    /// Built once at bind time; shared across accept() calls.
    server_config: Arc<rustls::ServerConfig>,
}

impl fmt::Debug for TlsDistListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsDistListener")
            .field("local", &self.local)
            .field("epmd_port", &self.epmd_port)
            .finish_non_exhaustive()
    }
}

impl TlsDistListener {
    /// The local address the listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("TlsDistListener: listener still bound")
    }

    /// The port registered with EPMD.
    pub fn epmd_registered_port(&self) -> u16 {
        self.epmd_port
    }

    /// The creation value EPMD assigned to this registration.
    ///
    /// [`bind`] adopts the EPMD-assigned creation into the listener's
    /// [`HandshakeIdentity`] (the TLS analogue of the plaintext
    /// the plaintext tokio listener's behaviour), so every accepted connection advertises
    /// it and `TlsDistConnection::local_creation` reflects it. This accessor
    /// exposes the same value for a caller minting local pids/ports/refs.
    /// Mirrors OTP's `net_kernel:set_node(Node, Creation)` ->
    /// `erlang:setnode(Node, Creation)` (`lib/kernel/src/net_kernel.erl`).
    pub fn creation(&self) -> u32 {
        self.local.creation()
    }

    /// Finalize the creation every subsequently accepted connection advertises.
    ///
    /// [`bind`] initially adopts EPMD's registration response. A node
    /// coordinator may need to choose a different final creation before the
    /// accept loop starts, for example after resolving a same-name
    /// incarnation collision. Call this before the first `accept*`; each
    /// accepted handshake reads the listener's current local identity.
    pub fn set_creation(&mut self, creation: u32) {
        self.local.set_creation(creation);
    }

    /// Accept the next incoming TLS distribution connection, waiting indefinitely.
    ///
    /// Completes the TLS handshake (server side), then runs the dist acceptor
    /// handshake, and returns a fully-established [`TlsDistConnection<TcpStream>`].
    pub async fn accept(&mut self) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError> {
        let (tcp, peer_addr) = self
            .listener
            .accept()
            .await
            .map_err(TlsDistTokioError::Accept)?;

        if self.options.check_ip
            && !check_ip_for_peer_with_provider(
                peer_addr.ip(),
                self.options.iface_provider.as_ref(),
            )
        {
            return Err(TlsDistTokioError::PeerOutsideLocalSubnet {
                peer: peer_addr.ip(),
            });
        }

        // See `connect` in handshake.rs for why this is fatal rather than
        // best-effort. Fatal to *this connection* only: the error leaves
        // `accept` the way `PeerOutsideLocalSubnet` above already does, and
        // the caller keeps accepting -- OTP's `?shutdown2` likewise ends only
        // the spawned `do_accept` process while `accept_loop` carries on
        // (`inet_tcp_dist.erl:297-302,339`).
        tcp.set_nodelay(true)
            .map_err(|source| TlsDistTokioError::SocketOption {
                option: "nodelay",
                source,
            })?;

        self.run_tls_accept(tcp).await
    }

    /// Accept the next incoming TLS connection, waiting at most `timeout`.
    ///
    /// The bound spans socket arrival plus the TLS and dist handshakes.
    /// Whichever deadline elapses first decides the outcome: `Ok(None)`
    /// when this caller-supplied bound is the shorter one, and the typed
    /// handshake [`TlsDistTokioError::Timeout`] error when the configured
    /// handshake budget fires first (a peer that arrives and then stalls
    /// under a long caller-supplied bound).
    pub async fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<TlsDistConnection<TcpStream>>, TlsDistTokioError> {
        match time::timeout(timeout, self.accept()).await {
            Ok(result) => result.map(Some),
            Err(_elapsed) => Ok(None),
        }
    }

    async fn run_tls_accept(
        &self,
        tcp: ::tokio::net::TcpStream,
    ) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError> {
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::clone(&self.server_config));
        let deadline = crate::tokio::options::saturating_tokio_deadline(
            time::Instant::now(),
            self.options.handshake_timeout,
        );

        let tls_stream = time::timeout_at(deadline, acceptor.accept(tcp))
            .await
            .map_err(|_| TlsDistTokioError::Timeout {
                stage: TimeoutStage::AcceptHandshakeRead,
            })?
            .map_err(|e| {
                if let Some(tls_err) = crate::tokio::tls::verifier::try_extract_verify_error(&e) {
                    tls_err
                } else {
                    TlsDistTokioError::TlsHandshakeIo(e)
                }
            })?;

        let stream = TlsStream::Server(tls_stream);
        run_acceptor_dist_handshake(
            stream,
            &self.local,
            &self.cookie,
            &self.options,
            client_cert_verifier(&self.options.tls),
            deadline,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// TlsDistListenerNoEpmd
// ---------------------------------------------------------------------------

/// A TLS distribution listener without an EPMD registration.
///
/// Useful for testing or for nodes that manage EPMD registration externally.
pub struct TlsDistListenerNoEpmd {
    listener: TcpListener,
    local: HandshakeIdentity,
    cookie: String,
    options: TlsAcceptOptions,
    actual_port: u16,
    server_config: Arc<rustls::ServerConfig>,
}

impl TlsDistListenerNoEpmd {
    /// The local address the listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("TlsDistListenerNoEpmd: listener still bound")
    }

    /// The actual port bound.
    pub fn listen_port(&self) -> u16 {
        self.actual_port
    }

    /// The creation counter every accepted connection will advertise.
    pub fn creation(&self) -> u32 {
        self.local.creation()
    }

    /// Adopt the creation assigned by an external registrar.
    ///
    /// The TLS twin of [`DistListenerNoEpmd::set_creation`][twin]: when a
    /// `-epmd_module` + TLS-dist node registers, stamp the registrar's
    /// assigned creation so inbound handshakes advertise it rather than the
    /// bind-time placeholder. Must be called before the accept loop clones
    /// `local` into a handshake.
    ///
    /// [twin]: crate::tokio::DistListenerNoEpmd::set_creation
    pub fn set_creation(&mut self, creation: u32) {
        self.local.set_creation(creation);
    }

    /// Accept the next incoming TLS distribution connection.
    pub async fn accept(&mut self) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError> {
        let (tcp, peer_addr) = self
            .listener
            .accept()
            .await
            .map_err(TlsDistTokioError::Accept)?;

        if self.options.check_ip
            && !check_ip_for_peer_with_provider(
                peer_addr.ip(),
                self.options.iface_provider.as_ref(),
            )
        {
            return Err(TlsDistTokioError::PeerOutsideLocalSubnet {
                peer: peer_addr.ip(),
            });
        }

        // See `connect` in handshake.rs for why this is fatal rather than
        // best-effort. Fatal to *this connection* only: the error leaves
        // `accept` the way `PeerOutsideLocalSubnet` above already does, and
        // the caller keeps accepting -- OTP's `?shutdown2` likewise ends only
        // the spawned `do_accept` process while `accept_loop` carries on
        // (`inet_tcp_dist.erl:297-302,339`).
        tcp.set_nodelay(true)
            .map_err(|source| TlsDistTokioError::SocketOption {
                option: "nodelay",
                source,
            })?;

        self.run_tls_accept(tcp).await
    }

    /// Accept the next incoming TLS connection, waiting at most `timeout`.
    ///
    /// The bound spans socket arrival plus the TLS and dist handshakes.
    /// Whichever deadline elapses first decides the outcome: `Ok(None)`
    /// when this caller-supplied bound is the shorter one, and the typed
    /// handshake [`TlsDistTokioError::Timeout`] error when the configured
    /// handshake budget fires first (a peer that arrives and then stalls
    /// under a long caller-supplied bound).
    pub async fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<TlsDistConnection<TcpStream>>, TlsDistTokioError> {
        match time::timeout(timeout, self.accept()).await {
            Ok(result) => result.map(Some),
            Err(_elapsed) => Ok(None),
        }
    }

    async fn run_tls_accept(
        &self,
        tcp: ::tokio::net::TcpStream,
    ) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError> {
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::clone(&self.server_config));
        let deadline = crate::tokio::options::saturating_tokio_deadline(
            time::Instant::now(),
            self.options.handshake_timeout,
        );

        let tls_stream = time::timeout_at(deadline, acceptor.accept(tcp))
            .await
            .map_err(|_| TlsDistTokioError::Timeout {
                stage: TimeoutStage::AcceptHandshakeRead,
            })?
            .map_err(|e| {
                if let Some(tls_err) = crate::tokio::tls::verifier::try_extract_verify_error(&e) {
                    tls_err
                } else {
                    TlsDistTokioError::TlsHandshakeIo(e)
                }
            })?;

        let stream = TlsStream::Server(tls_stream);
        run_acceptor_dist_handshake(
            stream,
            &self.local,
            &self.cookie,
            &self.options,
            client_cert_verifier(&self.options.tls),
            deadline,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// bind
// ---------------------------------------------------------------------------

/// Bind a TLS distribution listener and register with EPMD.
///
/// Binds a `TcpListener` on `listen_addr`, registers the node name with EPMD
/// at `options.epmd_address`, and returns a [`TlsDistListener`].
///
/// Building the rustls `ServerConfig` is done eagerly here so configuration
/// errors (bad cert chain, missing verifier) surface from `bind`, not lazily
/// from the first `accept`.
pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: TlsAcceptOptions,
) -> Result<TlsDistListener, TlsDistTokioError> {
    validate_accept_options(&options)?;

    // Build rustls ServerConfig eagerly.
    let tls_for_build = clone_tls_server_config(&options.tls);
    let server_config = Arc::new(build_server_config(tls_for_build)?);

    let listener = TcpListener::bind(listen_addr)
        .await
        .map_err(|e| TlsDistTokioError::Bind {
            addr: listen_addr,
            source: e,
        })?;

    let actual_port = listener
        .local_addr()
        .map_err(|e| TlsDistTokioError::Bind {
            addr: listen_addr,
            source: e,
        })?
        .port();

    let epmd_client = EpmdClient::new(options.epmd_address);
    let request = RegisterRequest {
        name: local.node_name.name().to_owned(),
        port: actual_port,
        node_type: erly_epmd::tokio::NodeType::Normal,
        protocol: erly_epmd::tokio::Protocol::TcpIpv4,
        highest_version: erly_epmd::tokio::OUR_DIST_HIGH,
        lowest_version: erly_epmd::tokio::OUR_DIST_LOW,
        extra: vec![],
    };

    let epmd_reg = epmd_client
        .register(&request)
        .await
        .map_err(TlsDistTokioError::EpmdRegister)?;

    // Adopt the EPMD-assigned creation into the local identity (the TLS analogue
    // of the plaintext tokio `bind`): EPMD hands back a fresh
    // creation on every registration, and the node must use it so the
    // pids/ports/refs it mints carry the current incarnation's value. Mirrors
    // OTP's `net_kernel:set_node(Node, Creation)` -> `erlang:setnode(...)`.
    let mut local = local.clone();
    local.set_creation(epmd_reg.creation());

    Ok(TlsDistListener {
        listener,
        local,
        cookie: cookie.to_owned(),
        options,
        epmd_reg,
        epmd_port: actual_port,
        server_config,
    })
}

/// Bind a TLS distribution listener **without** EPMD registration.
///
/// Useful for testing or for nodes that manage EPMD registration externally.
///
/// **Not intended for production use** unless EPMD is managed externally.
#[doc(hidden)]
pub async fn bind_without_epmd(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: TlsAcceptOptions,
) -> Result<TlsDistListenerNoEpmd, TlsDistTokioError> {
    validate_accept_options(&options)?;

    let tls_for_build = clone_tls_server_config(&options.tls);
    let server_config = Arc::new(build_server_config(tls_for_build)?);

    let listener = TcpListener::bind(listen_addr)
        .await
        .map_err(|e| TlsDistTokioError::Bind {
            addr: listen_addr,
            source: e,
        })?;

    let actual_port = listener
        .local_addr()
        .map_err(|e| TlsDistTokioError::Bind {
            addr: listen_addr,
            source: e,
        })?
        .port();

    Ok(TlsDistListenerNoEpmd {
        listener,
        local: local.clone(),
        cookie: cookie.to_owned(),
        options,
        actual_port,
        server_config,
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn validate_accept_options(opts: &TlsAcceptOptions) -> Result<(), TlsDistTokioError> {
    let intensity = opts.tick_intensity;
    if !(4..=1000).contains(&intensity) {
        return Err(TlsDistTokioError::InvalidConfig {
            reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
        });
    }
    if opts.net_ticktime / intensity < Duration::from_millis(1) {
        return Err(TlsDistTokioError::InvalidConfig {
            reason: "net_ticktime / tick_intensity must be at least 1ms; increase net_ticktime or decrease tick_intensity",
        });
    }
    if !crate::tokio::options::is_representable_deadline(
        std::time::Instant::now(),
        opts.net_ticktime,
    ) {
        return Err(TlsDistTokioError::InvalidConfig {
            reason: "net_ticktime is too large to represent as a deadline instant",
        });
    }
    let warn = opts.backpressure_warn_pct;
    let recover = opts.backpressure_recover_pct;
    if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
        return Err(TlsDistTokioError::InvalidConfig {
            reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
        });
    }
    if opts.max_pending_writes_bytes == 0 {
        return Err(TlsDistTokioError::InvalidConfig {
            reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
        });
    }
    Ok(())
}

/// Clone the TlsServerConfig for eager server config building.
///
/// `TlsServerConfig` fields are not automatically `Clone` because
/// `TlsServerMode` contains trait objects (non-Clone). We clone what we
/// can and move the rest via helper; mirrors the blocking TLS sibling's
/// pattern in `TlsListener::bind`.
fn clone_tls_server_config(tls: &TlsServerConfig) -> TlsServerConfig {
    TlsServerConfig {
        mode: tls.mode.clone(),
        server_cert_chain: tls.server_cert_chain.clone(),
        server_private_key: tls.server_private_key.clone_key(),
        allowed_versions: tls.allowed_versions.clone(),
        ocsp_response: tls.ocsp_response.clone(),
    }
}

fn client_cert_verifier(tls: &TlsServerConfig) -> Option<&dyn ClientCertVerifier> {
    match &tls.mode {
        TlsServerMode::MutualAuth {
            client_cert_verifier,
            ..
        } => Some(client_cert_verifier.as_ref()),
        TlsServerMode::ServerAuth | TlsServerMode::Insecure => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokio::tls::TlsConnectOptions;

    #[test]
    fn tls_options_reject_unrepresentable_net_ticktime() {
        let accept = TlsAcceptOptions {
            net_ticktime: Duration::MAX,
            ..Default::default()
        };
        assert!(matches!(
            validate_accept_options(&accept),
            Err(TlsDistTokioError::InvalidConfig { .. })
        ));

        let connect = TlsConnectOptions {
            net_ticktime: Duration::MAX,
            ..Default::default()
        };
        assert!(matches!(
            connect.validate(),
            Err(TlsDistTokioError::InvalidConfig { .. })
        ));
    }

    #[test]
    fn tls_options_reject_zero_write_watermark() {
        let accept = TlsAcceptOptions {
            max_pending_writes_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            validate_accept_options(&accept),
            Err(TlsDistTokioError::InvalidConfig { .. })
        ));

        let connect = TlsConnectOptions {
            max_pending_writes_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            connect.validate(),
            Err(TlsDistTokioError::InvalidConfig { .. })
        ));

        let connect = TlsConnectOptions {
            max_pending_writes_bytes: 1,
            ..Default::default()
        };
        connect.validate().expect("one-byte watermark is valid");
    }
}
