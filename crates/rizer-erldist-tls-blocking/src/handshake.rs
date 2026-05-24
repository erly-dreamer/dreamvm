//! TLS-dist handshake drivers: initiator (`connect`) and acceptor
//! (`TlsListener::accept`).
//!
//! The structure mirrors `rizer-erldist-blocking`'s `run_handshake` and
//! `run_acceptor_handshake_inner`. The key difference: TLS handshake
//! completes first (OTP's "TLS first, then dist" layering), then the
//! unmodified dist handshake runs over the encrypted channel.
//!
//! Reference: `inet_tls_dist.erl:do_setup/7` (initiator) and
//! `inet_tls_dist.erl:accept_one/3` (acceptor).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;

use rizer_epmd_blocking::{AddressFamily, PortResponse};
use rizer_erldist::{DFlags, Framing, Handshake, HandshakeEvent};
use rizer_erldist_blocking::{TickConfig, is_timeout_error};
use rizer_symbols::NodeName;

use crate::config::{
    TlsAcceptOptions, TlsConnectOptions, build_client_config, build_server_config,
};
use crate::connection::{TlsDistConnection, TlsStream};
use crate::error::{TimeoutStage, TlsDistBlockingError, VerifyError};

// ---------------------------------------------------------------------------
// connect -- full initiator flow
// ---------------------------------------------------------------------------

/// Establish a TLS Erlang distribution connection to `peer`.
///
/// Performs in order:
/// 1. EPMD port lookup.
/// 2. TCP connect.
/// 3. TLS handshake (via rustls; TLS first per OTP's `inet_tls_dist` layering).
/// 4. Optional additional cert verification hook.
/// 5. Dist initiator handshake over the TLS stream.
/// 6. Returns a fully-established [`TlsDistConnection`].
pub fn connect(
    local: &rizer_erldist::HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    validate_tick(&options.tick)?;

    // Step 1: EPMD lookup.
    let port_response = rizer_epmd_blocking::port_please(peer.name(), peer.host(), &options.epmd)
        .map_err(|source| TlsDistBlockingError::EpmdLookup { source })?;

    let node_reg = match port_response {
        PortResponse::Found(reg) => reg,
        PortResponse::NotFound { .. } => {
            return Err(TlsDistBlockingError::PeerNotRegistered {
                name: peer.to_string(),
            });
        }
    };

    let peer_port = node_reg.port;

    // Step 2: resolve peer host and TCP connect.
    let peer_addr = resolve_peer(peer.host(), peer_port, options)?;

    let tcp = TcpStream::connect_timeout(&peer_addr, options.connect_timeout).map_err(|e| {
        if is_timeout_error(&e) {
            TlsDistBlockingError::Timeout {
                stage: TimeoutStage::Connect,
            }
        } else {
            TlsDistBlockingError::Connect {
                addr: peer_addr,
                source: e,
            }
        }
    })?;
    tcp.set_nodelay(true)
        .map_err(|source| TlsDistBlockingError::Connect {
            addr: peer_addr,
            source,
        })?;

    connect_over_tcp(tcp, local, peer, cookie, options)
}

/// Test helper: bypass EPMD and connect directly to a known address.
#[doc(hidden)]
pub fn connect_at(
    addr: SocketAddr,
    local: &rizer_erldist::HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    validate_tick(&options.tick)?;

    let tcp = TcpStream::connect_timeout(&addr, options.connect_timeout).map_err(|e| {
        if is_timeout_error(&e) {
            TlsDistBlockingError::Timeout {
                stage: TimeoutStage::Connect,
            }
        } else {
            TlsDistBlockingError::Connect { addr, source: e }
        }
    })?;
    tcp.set_nodelay(true)
        .map_err(|source| TlsDistBlockingError::Connect { addr, source })?;

    connect_over_tcp(tcp, local, peer, cookie, options)
}

fn connect_over_tcp(
    tcp: TcpStream,
    local: &rizer_erldist::HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    // Set handshake-phase timeout; we use connect_timeout as a reasonable bound.
    let hs_timeout = options.connect_timeout;
    tcp.set_read_timeout(Some(hs_timeout))
        .map_err(|source| TlsDistBlockingError::Read { source })?;
    tcp.set_write_timeout(Some(hs_timeout))
        .map_err(|source| TlsDistBlockingError::Write { source })?;

    // Step 3: TLS handshake.
    // OTP's do_setup calls ssl:connect/4 and only after that builds the
    // dist HSData (inet_tls_dist.erl:664,686-694). Mirror that order.
    let client_config = build_client_config(&options.tls, peer.clone())?;

    let server_name: ServerName<'static> =
        if let Some(sn) = options.tls.server_name_override.clone() {
            sn
        } else {
            // Use the peer's host portion as SNI, mirroring OTP's
            // {server_name_indication, Host} in do_setup/7.
            ServerName::try_from(peer.host().to_owned()).map_err(|_| {
                TlsDistBlockingError::TlsHandshake {
                    source: rustls::Error::General(format!(
                        "peer host {:?} is not a valid SNI hostname",
                        peer.host()
                    )),
                }
            })?
        };

    let conn = rustls::ClientConnection::new(Arc::new(client_config), server_name)
        .map_err(|source| TlsDistBlockingError::TlsHandshake { source })?;

    let mut tls_stream = rustls::StreamOwned::new(conn, tcp);

    // Drive the TLS handshake to completion. rustls defers the handshake until
    // the first I/O operation; complete_tls_handshake_client loops on
    // complete_io until is_handshaking() is false.
    complete_tls_handshake_client(&mut tls_stream)?;

    // Step 4: additional cert verifier hook.
    // The CatchUnwindServerVerifier shim (wired during build_client_config)
    // already ran during the TLS handshake. No additional call needed here;
    // rustls invoked the shim's verify_server_cert and any error would have
    // surfaced as TlsHandshake above. The hook is in the shim.

    // Step 5: dist initiator handshake over the TLS stream.
    let stream = TlsStream::Client(tls_stream);
    run_initiator_dist_handshake(stream, local, peer, cookie, options)
}

/// Attempt to recover a typed [`VerifyError`] from an `io::Error` produced by
/// `rustls`'s `complete_io`.
///
/// `complete_io` wraps `rustls::Error` values as
/// `io::Error::new(InvalidData, rustls_error)`. When the source rustls error is
/// `Error::Other(OtherError(arc))` and the `arc` is a `VerifyError` placed there
/// by our `verify_err_to_rustls` helper, this function recovers it and returns
/// `TlsDistBlockingError::TlsCertVerification`. For all other shapes it returns
/// `None` so the caller falls through to the generic error path.
fn try_extract_verify_error(e: &std::io::Error) -> Option<TlsDistBlockingError> {
    use rustls::{Error as RustlsError, OtherError};

    // The io::Error source is the rustls::Error passed to io::Error::new.
    let rustls_err = e.get_ref()?.downcast_ref::<RustlsError>()?;

    if let RustlsError::Other(OtherError(arc)) = rustls_err
        && let Some(ve) = arc.downcast_ref::<VerifyError>()
    {
        return Some(TlsDistBlockingError::TlsCertVerification { source: ve.clone() });
    }
    None
}

/// Drive the TLS handshake to completion on the client side.
///
/// rustls defers the handshake until the first I/O operation; we loop on
/// `complete_io` until `is_handshaking()` is false rather than piggybacking
/// on a real read/write.
fn complete_tls_handshake_client(
    stream: &mut rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
) -> Result<(), TlsDistBlockingError> {
    // Loop until the full TLS handshake is complete.
    // complete_io drives both write and read halves of the handshake.
    while stream.conn.is_handshaking() {
        match stream.conn.complete_io(&mut stream.sock) {
            Ok(_) => {}
            Err(e) if is_timeout_error(&e) => {
                return Err(TlsDistBlockingError::Timeout {
                    stage: TimeoutStage::Connect,
                });
            }
            Err(e) => {
                if let Some(cert_err) = try_extract_verify_error(&e) {
                    return Err(cert_err);
                }
                return Err(TlsDistBlockingError::TlsHandshakeIo { source: e });
            }
        }
    }
    Ok(())
}

/// Drive the TLS handshake to completion on the server side.
fn complete_tls_handshake_server(
    stream: &mut rustls::StreamOwned<rustls::ServerConnection, TcpStream>,
) -> Result<(), TlsDistBlockingError> {
    while stream.conn.is_handshaking() {
        match stream.conn.complete_io(&mut stream.sock) {
            Ok(_) => {}
            Err(e) if is_timeout_error(&e) => {
                return Err(TlsDistBlockingError::Timeout {
                    stage: TimeoutStage::AcceptHandshakeRead,
                });
            }
            Err(e) => {
                if let Some(cert_err) = try_extract_verify_error(&e) {
                    return Err(cert_err);
                }
                return Err(TlsDistBlockingError::TlsHandshakeIo { source: e });
            }
        }
    }
    Ok(())
}

/// Run the dist initiator handshake over an already-established TLS stream.
fn run_initiator_dist_handshake(
    mut stream: TlsStream,
    local: &rizer_erldist::HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    let (mut handshake, initial_bytes) =
        Handshake::initiate(local.clone(), peer.clone(), cookie, 0, Framing::Packet4);

    stream
        .write_all(&initial_bytes)
        .map_err(|e| hs_write_err(e, TimeoutStage::HandshakeWrite))?;

    let mut read_buf = vec![0u8; 4096];

    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = match stream.read(&mut read_buf) {
            Ok(0) => {
                return Err(TlsDistBlockingError::ClosedDuringHandshake {
                    reason: rizer_erldist::CloseReason::Eof,
                });
            }
            Ok(n) => n,
            Err(e) if is_timeout_error(&e) => {
                return Err(TlsDistBlockingError::Timeout {
                    stage: TimeoutStage::HandshakeRead,
                });
            }
            Err(source) => {
                return Err(TlsDistBlockingError::Read { source });
            }
        };

        let events = handshake.feed_bytes(&read_buf[..n]);
        for event in events {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    stream
                        .write_all(&bytes)
                        .map_err(|e| hs_write_err(e, TimeoutStage::HandshakeWrite))?;
                }
                HandshakeEvent::HandshakeComplete {
                    peer,
                    negotiated_flags,
                } => {
                    break 'hs (peer, negotiated_flags);
                }
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(TlsDistBlockingError::AuthFailed { stage });
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(TlsDistBlockingError::PeerVersionTooOld { peer_supports });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    return Err(TlsDistBlockingError::MissingMandatoryFlags {
                        missing: DFlags::from_bits(flag.bits()),
                    });
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(TlsDistBlockingError::ClosedDuringHandshake { reason });
                }
                HandshakeEvent::StatusAlive { .. }
                | HandshakeEvent::DynamicNameAssigned { .. }
                | HandshakeEvent::EarlyStatus { .. }
                | HandshakeEvent::ChallengeReplyMismatch { .. }
                | HandshakeEvent::FlagNegotiationFailed { .. }
                // AcceptorUpPending: only emitted on the acceptor path; not
                // expected in the initiator loop.
                | HandshakeEvent::AcceptorUpPending { .. }
                // WaitPending: only emitted on the acceptor up_pending path;
                // not expected in the initiator loop.
                | HandshakeEvent::WaitPending { .. } => {}
            }
        }
    };

    let connection = handshake
        .into_connection()
        .expect("Handshake::into_connection invariant: HandshakeComplete observed in loop");

    // Reset to steady-state timeouts.
    set_tcp_timeouts(&stream, options.tick.poll_interval)?;

    let now = Instant::now();
    let state = rizer_erldist_blocking::BlockingDistState::new(
        connection,
        peer_info,
        negotiated_flags,
        options.tick.clone(),
        now,
        local.node_name.clone(),
        local.creation(),
    );
    Ok(TlsDistConnection::build(stream, state))
}

// ---------------------------------------------------------------------------
// TlsListener
// ---------------------------------------------------------------------------

/// A listening TLS Erlang distribution acceptor.
///
/// Created by [`TlsListener::bind`]. Accepts inbound TLS connections,
/// completes the TLS handshake, then drives the dist acceptor handshake.
/// Returns fully-established [`TlsDistConnection`] values from `accept`.
pub struct TlsListener {
    listener: TcpListener,
    local: rizer_erldist::HandshakeIdentity,
    cookie: String,
    options: TlsAcceptOptions,
    // Built once at bind time and shared across accept() calls. Building
    // here means configuration errors (missing client verifier in
    // MutualAuth, bad cert chain) surface from `bind`, not lazily from
    // the first `accept`.
    server_config: Arc<rustls::ServerConfig>,
}

impl TlsListener {
    /// Bind a TLS dist listener to `addr`.
    pub fn bind(
        addr: SocketAddr,
        identity: rizer_erldist::HandshakeIdentity,
        cookie: String,
        options: TlsAcceptOptions,
    ) -> Result<Self, TlsDistBlockingError> {
        use crate::config::TlsServerConfig;

        validate_tick(&options.tick)?;

        // Build the rustls ServerConfig eagerly so configuration errors
        // surface at bind time rather than lazily on first accept.
        let tls_for_build = TlsServerConfig {
            mode: options.tls.mode.clone(),
            server_cert_chain: options.tls.server_cert_chain.clone(),
            server_private_key: options.tls.server_private_key.clone_key(),
            allowed_versions: options.tls.allowed_versions.clone(),
            ocsp_response: options.tls.ocsp_response.clone(),
        };
        let server_config = Arc::new(build_server_config(tls_for_build)?);

        let listener = TcpListener::bind(addr)
            .map_err(|source| TlsDistBlockingError::Bind { addr, source })?;
        Ok(TlsListener {
            listener,
            local: identity,
            cookie,
            options,
            server_config,
        })
    }

    /// The local address this listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("TcpListener::local_addr after successful bind")
    }

    /// Accept one incoming TLS distribution connection, blocking for at most
    /// `timeout`.
    ///
    /// Returns `Err(Timeout { AcceptHandshakeRead })` if no TCP connection
    /// arrives within `timeout`. Once a TCP connection arrives the TLS + dist
    /// handshakes proceed with `self.options.accept_timeout` as the handshake
    /// timeout (identical to [`TlsListener::accept`]).
    ///
    /// Uses the same non-blocking poll loop as `DistListener::accept_with_timeout`
    /// in `rizer-erldist-blocking`: puts the listening socket into non-blocking
    /// mode, polls in 1 ms increments until a connection arrives or the deadline
    /// passes, then restores blocking mode before driving the handshakes.
    pub fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<TlsDistConnection, TlsDistBlockingError> {
        let deadline = Instant::now() + timeout;

        self.listener
            .set_nonblocking(true)
            .map_err(|source| TlsDistBlockingError::Accept { source })?;

        let (tcp, peer_addr) = loop {
            match self.listener.accept() {
                Ok(pair) => break pair,
                Err(e) if is_timeout_error(&e) || e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        self.listener.set_nonblocking(false).ok();
                        return Err(TlsDistBlockingError::Timeout {
                            stage: TimeoutStage::AcceptHandshakeRead,
                        });
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(source) => {
                    self.listener.set_nonblocking(false).ok();
                    return Err(TlsDistBlockingError::Accept { source });
                }
            }
        };

        self.listener.set_nonblocking(false).ok();

        if self.options.check_ip {
            let local_ip = self.local_addr().ip();
            if !check_ip_for_peer(local_ip, peer_addr.ip()) {
                return Err(TlsDistBlockingError::PeerOutsideLocalSubnet {
                    peer: peer_addr.ip(),
                });
            }
        }

        self.run_tls_accept(tcp)
    }

    /// Accept one incoming TLS distribution connection.
    ///
    /// Blocks until a peer connects, then performs:
    /// 1. TLS handshake (server side).
    /// 2. Optional `client_cert_verifier` hook.
    /// 3. Dist acceptor handshake.
    /// 4. Returns a fully-established [`TlsDistConnection`].
    ///
    /// On a verifier panic or error, returns a typed error and the listener
    /// continues serving subsequent connections.
    pub fn accept(&mut self) -> Result<TlsDistConnection, TlsDistBlockingError> {
        let (tcp, peer_addr) = self
            .listener
            .accept()
            .map_err(|source| TlsDistBlockingError::Accept { source })?;

        if self.options.check_ip {
            let local_ip = self.local_addr().ip();
            if !check_ip_for_peer(local_ip, peer_addr.ip()) {
                return Err(TlsDistBlockingError::PeerOutsideLocalSubnet {
                    peer: peer_addr.ip(),
                });
            }
        }

        self.run_tls_accept(tcp)
    }

    fn run_tls_accept(
        &self,
        tcp: std::net::TcpStream,
    ) -> Result<TlsDistConnection, TlsDistBlockingError> {
        tcp.set_nodelay(true)
            .map_err(|source| TlsDistBlockingError::Accept { source })?;
        tcp.set_read_timeout(Some(self.options.accept_timeout))
            .map_err(|source| TlsDistBlockingError::Accept { source })?;
        tcp.set_write_timeout(Some(self.options.accept_timeout))
            .map_err(|source| TlsDistBlockingError::Accept { source })?;

        let server_conn = rustls::ServerConnection::new(Arc::clone(&self.server_config))
            .map_err(|source| TlsDistBlockingError::TlsHandshake { source })?;

        let mut tls_stream = rustls::StreamOwned::new(server_conn, tcp);

        complete_tls_handshake_server(&mut tls_stream)?;

        let stream = TlsStream::Server(tls_stream);
        run_acceptor_dist_handshake(stream, &self.local, &self.cookie, &self.options)
    }
}

/// Run the dist acceptor handshake over an already-established TLS stream.
///
/// Mirrors `run_acceptor_handshake_inner` in `rizer-erldist-blocking`.
/// Always uses `AcceptDecision::Accept` (no predicate in the TLS path v0.1).
fn run_acceptor_dist_handshake(
    mut stream: TlsStream,
    local: &rizer_erldist::HandshakeIdentity,
    cookie: &str,
    options: &TlsAcceptOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    // Read the send_name frame using the Framing-aware prefix size.
    // TLS dist uses {packet, 4} per inet_tls_dist.erl:367 (acceptor) and
    // inet_tls_dist.erl:657 (initiator); unlike plaintext which uses
    // {packet, 2}. Routing through Framing avoids duplicating the
    // prefix-decode logic that lives on the state machine.
    let framing = Framing::Packet4;
    let prefix_len = framing.prefix_len();
    let mut len_buf = vec![0u8; prefix_len];
    stream
        .read_exact(&mut len_buf)
        .map_err(|source| TlsDistBlockingError::Read { source })?;
    let frame_len = framing
        .decode_len(&len_buf)
        .expect("read_exact filled prefix bytes; decode_len cannot fail here");
    let mut frame_body = vec![0u8; frame_len];
    stream
        .read_exact(&mut frame_body)
        .map_err(|source| TlsDistBlockingError::Read { source })?;

    // Reconstitute the full framed bytes for Handshake::accept.
    let mut full_frame = Vec::with_capacity(prefix_len + frame_len);
    full_frame.extend_from_slice(&len_buf);
    full_frame.extend_from_slice(&frame_body);

    let mut handshake = Handshake::accept(local.clone(), cookie, framing);

    let events = handshake.feed_bytes(&full_frame);
    for event in events {
        match event {
            HandshakeEvent::WriteBytes(bytes) => {
                stream
                    .write_all(&bytes)
                    .map_err(|e| hs_write_err(e, TimeoutStage::AcceptHandshakeWrite))?;
            }
            HandshakeEvent::Closed { reason } => {
                return Err(TlsDistBlockingError::ClosedDuringHandshake { reason });
            }
            HandshakeEvent::AuthFailed { stage } => {
                return Err(TlsDistBlockingError::AuthFailed { stage });
            }
            HandshakeEvent::MissingMandatoryFlag { flag } => {
                return Err(TlsDistBlockingError::MissingMandatoryFlags {
                    missing: DFlags::from_bits(flag.bits()),
                });
            }
            // UnsupportedVersion: the peer sent a legacy 'n' (OTP 22 or older)
            // send_name.  The state machine transitions to Failed and emits
            // Closed immediately after, but surface this as a typed error here
            // so the caller sees PeerVersionTooOld rather than ClosedDuringHandshake.
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(TlsDistBlockingError::PeerVersionTooOld { peer_supports });
            }
            // FlagNegotiationFailed: diagnostic companion to MissingMandatoryFlag;
            // the blocking adapter already returns on the first MissingMandatoryFlag
            // arm above.  Informational only at this site.
            HandshakeEvent::FlagNegotiationFailed { .. } => {}
            // The following variants cannot fire from AwaitingName (the only
            // state active when this initial feed_bytes call processes the
            // send_name frame on the TLS acceptor path).
            HandshakeEvent::HandshakeComplete { .. } => unreachable!(
                "HandshakeComplete cannot fire from AwaitingName on the TLS acceptor path"
            ),
            HandshakeEvent::StatusAlive { .. } => {
                unreachable!("StatusAlive is initiator-only; cannot fire on the acceptor path")
            }
            HandshakeEvent::DynamicNameAssigned { .. } => unreachable!(
                "DynamicNameAssigned is initiator-only; cannot fire on the acceptor path"
            ),
            HandshakeEvent::EarlyStatus { .. } => {
                unreachable!("EarlyStatus is initiator-only; cannot fire on the acceptor path")
            }
            HandshakeEvent::ChallengeReplyMismatch { .. } => unreachable!(
                "ChallengeReplyMismatch cannot fire from AwaitingName; \
                 only emitted during challenge_reply validation"
            ),
            HandshakeEvent::AcceptorUpPending { .. } => unreachable!(
                "AcceptorUpPending cannot fire on this acceptor path; \
                 mark_up_pending is not called in run_acceptor_dist_handshake"
            ),
            HandshakeEvent::WaitPending { .. } => unreachable!(
                "WaitPending cannot fire from AwaitingName; \
                 only emitted after challenge_reply on the up_pending path"
            ),
        }
    }

    let mut read_buf = vec![0u8; 4096];

    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = match stream.read(&mut read_buf) {
            Ok(0) => {
                return Err(TlsDistBlockingError::ClosedDuringHandshake {
                    reason: rizer_erldist::CloseReason::Eof,
                });
            }
            Ok(n) => n,
            Err(e) if is_timeout_error(&e) => {
                return Err(TlsDistBlockingError::Timeout {
                    stage: TimeoutStage::AcceptHandshakeRead,
                });
            }
            Err(source) => return Err(TlsDistBlockingError::Read { source }),
        };

        let events = handshake.feed_bytes(&read_buf[..n]);
        for event in events {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    stream
                        .write_all(&bytes)
                        .map_err(|e| hs_write_err(e, TimeoutStage::AcceptHandshakeWrite))?;
                }
                HandshakeEvent::HandshakeComplete {
                    peer,
                    negotiated_flags,
                } => {
                    break 'hs (peer, negotiated_flags);
                }
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(TlsDistBlockingError::AuthFailed { stage });
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(TlsDistBlockingError::PeerVersionTooOld { peer_supports });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    return Err(TlsDistBlockingError::MissingMandatoryFlags {
                        missing: DFlags::from_bits(flag.bits()),
                    });
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(TlsDistBlockingError::ClosedDuringHandshake { reason });
                }
                HandshakeEvent::StatusAlive { .. }
                | HandshakeEvent::DynamicNameAssigned { .. }
                | HandshakeEvent::EarlyStatus { .. }
                | HandshakeEvent::ChallengeReplyMismatch { .. }
                | HandshakeEvent::FlagNegotiationFailed { .. }
                // AcceptorUpPending: only emitted on the acceptor path; not
                // expected in the initiator loop.
                | HandshakeEvent::AcceptorUpPending { .. }
                // WaitPending: only emitted on the up_pending path; not
                // expected in the TLS acceptor loop (no mark_up_pending called).
                | HandshakeEvent::WaitPending { .. } => {}
            }
        }
    };

    let connection = handshake
        .into_connection()
        .expect("Handshake::into_connection invariant: HandshakeComplete observed in loop");

    set_tcp_timeouts(&stream, options.tick.poll_interval)?;

    let now = Instant::now();
    let state = rizer_erldist_blocking::BlockingDistState::new(
        connection,
        peer_info,
        negotiated_flags,
        options.tick.clone(),
        now,
        local.node_name.clone(),
        local.creation(),
    );
    Ok(TlsDistConnection::build(stream, state))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn validate_tick(tick: &TickConfig) -> Result<(), TlsDistBlockingError> {
    if !(4..=1000).contains(&tick.tick_intensity) {
        return Err(TlsDistBlockingError::InvalidTickConfig {
            reason: "tick_intensity must be in 4..=1000",
        });
    }
    if tick.backpressure_warn_pct == 0
        || tick.backpressure_warn_pct >= 100
        || tick.backpressure_recover_pct == 0
        || tick.backpressure_recover_pct >= 100
        || tick.backpressure_recover_pct >= tick.backpressure_warn_pct
    {
        return Err(TlsDistBlockingError::InvalidTickConfig {
            reason: "backpressure thresholds must be in 1..=99 and warn > recover",
        });
    }
    Ok(())
}

fn hs_write_err(e: std::io::Error, stage: TimeoutStage) -> TlsDistBlockingError {
    if is_timeout_error(&e) {
        TlsDistBlockingError::Timeout { stage }
    } else {
        TlsDistBlockingError::Write { source: e }
    }
}

fn resolve_peer(
    host: &str,
    port: u16,
    options: &TlsConnectOptions,
) -> Result<SocketAddr, TlsDistBlockingError> {
    if let Some(ip) = options.address {
        let addr = SocketAddr::new(ip, port);
        let passes = match options.address_family {
            AddressFamily::V4 => addr.is_ipv4(),
            AddressFamily::V6 => addr.is_ipv6(),
            AddressFamily::Auto => true,
        };
        if !passes {
            return Err(TlsDistBlockingError::NoAddress {
                host: host.to_owned(),
                family: options.address_family,
            });
        }
        return Ok(addr);
    }

    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|source| TlsDistBlockingError::Resolve {
            host: host.to_owned(),
            source,
        })?
        .collect();

    let filtered: Vec<SocketAddr> = match options.address_family {
        AddressFamily::V4 => addrs.into_iter().filter(|a| a.is_ipv4()).collect(),
        AddressFamily::V6 => addrs.into_iter().filter(|a| a.is_ipv6()).collect(),
        AddressFamily::Auto => {
            let v4: Vec<_> = addrs.iter().filter(|a| a.is_ipv4()).copied().collect();
            if !v4.is_empty() {
                v4
            } else {
                addrs.into_iter().filter(|a| a.is_ipv6()).collect()
            }
        }
    };

    filtered
        .into_iter()
        .next()
        .ok_or_else(|| TlsDistBlockingError::NoAddress {
            host: host.to_owned(),
            family: options.address_family,
        })
}

fn set_tcp_timeouts(stream: &TlsStream, dur: Duration) -> Result<(), TlsDistBlockingError> {
    let tcp = stream.get_ref_tcp();
    tcp.set_read_timeout(Some(dur))
        .map_err(|source| TlsDistBlockingError::Read { source })?;
    tcp.set_write_timeout(Some(dur))
        .map_err(|source| TlsDistBlockingError::Write { source })
}

/// Check whether `peer` is in the same subnet as the listener's local IP.
///
/// Walks `ifaces` to find the interface whose IP matches `local`, then applies
/// that interface's exact netmask. Mirrors OTP's `check_ip/1` in
/// `inet_tls_dist.erl:713-735` which uses `inet:getifaddrs/0` to find the
/// listener's exact netmask and computes
/// `PeerIp band Netmask =:= ListenIp band Netmask`.
///
/// If no interface matching `local` is found (e.g. the listener is bound to
/// `0.0.0.0`), returns `true` to avoid spurious rejections -- the same
/// permissive behaviour OTP uses when `check_ip` cannot resolve the interface.
///
/// The `ifaces` parameter enables dependency injection for unit tests.
/// Production callers use [`check_ip_for_peer`], which queries the real
/// system interfaces via `if_addrs::get_if_addrs()`.
pub(crate) fn is_same_subnet(
    local: std::net::IpAddr,
    peer: std::net::IpAddr,
    ifaces: &[if_addrs::Interface],
) -> bool {
    use if_addrs::IfAddr;
    use std::net::IpAddr;

    // Find the interface matching the listener's local IP.
    let matching = ifaces.iter().find(|iface| iface.ip() == local);

    let iface = match matching {
        Some(i) => i,
        // No interface found for this IP (wildcard bind, etc.): permit.
        None => return true,
    };

    match (&iface.addr, peer) {
        (IfAddr::V4(ifv4), IpAddr::V4(p)) => {
            // OTP: PeerIp band Netmask =:= ListenIp band Netmask
            let netmask = ifv4.netmask.octets();
            let local_octets = ifv4.ip.octets();
            let peer_octets = p.octets();
            let mut i = 0;
            while i < 4 {
                if (local_octets[i] & netmask[i]) != (peer_octets[i] & netmask[i]) {
                    return false;
                }
                i += 1;
            }
            true
        }
        (IfAddr::V6(ifv6), IpAddr::V6(p)) => {
            // OTP: PeerIp band Netmask =:= ListenIp band Netmask
            let netmask = ifv6.netmask.octets();
            let local_octets = ifv6.ip.octets();
            let peer_octets = p.octets();
            let mut i = 0;
            while i < 16 {
                if (local_octets[i] & netmask[i]) != (peer_octets[i] & netmask[i]) {
                    return false;
                }
                i += 1;
            }
            true
        }
        // Mixed address families: different subnets.
        _ => false,
    }
}

/// Query the real system interfaces and check whether `peer` is in the same
/// subnet as the listener's local IP.
///
/// Returns `true` if `if_addrs::get_if_addrs()` fails (best-effort; avoids
/// spurious rejections on systems where interface enumeration is unavailable).
pub(crate) fn check_ip_for_peer(local: std::net::IpAddr, peer: std::net::IpAddr) -> bool {
    match if_addrs::get_if_addrs() {
        Ok(ifaces) => is_same_subnet(local, peer, &ifaces),
        // Interface enumeration failed: permit rather than block.
        Err(_) => true,
    }
}

// ---------------------------------------------------------------------------
// Unit tests for is_same_subnet
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::is_same_subnet;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    /// Build a synthetic `if_addrs::Interface` for the given IPv4 address and netmask.
    fn make_iface_v4(ip: Ipv4Addr, netmask: Ipv4Addr) -> if_addrs::Interface {
        if_addrs::Interface {
            name: "test0".to_owned(),
            addr: if_addrs::IfAddr::V4(if_addrs::Ifv4Addr {
                ip,
                netmask,
                prefixlen: netmask.octets().iter().map(|b| b.count_ones() as u8).sum(),
                broadcast: None,
            }),
            index: None,
            oper_status: if_addrs::IfOperStatus::Up,
            is_p2p: false,
        }
    }

    /// Build a synthetic `if_addrs::Interface` for the given IPv6 address and netmask.
    fn make_iface_v6(ip: Ipv6Addr, netmask: Ipv6Addr) -> if_addrs::Interface {
        if_addrs::Interface {
            name: "test0".to_owned(),
            addr: if_addrs::IfAddr::V6(if_addrs::Ifv6Addr {
                ip,
                netmask,
                prefixlen: netmask.octets().iter().map(|b| b.count_ones() as u8).sum(),
                broadcast: None,
            }),
            index: None,
            oper_status: if_addrs::IfOperStatus::Up,
            is_p2p: false,
        }
    }

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn v6(segments: [u16; 8]) -> IpAddr {
        IpAddr::V6(Ipv6Addr::new(
            segments[0],
            segments[1],
            segments[2],
            segments[3],
            segments[4],
            segments[5],
            segments[6],
            segments[7],
        ))
    }

    #[test]
    fn same_subnet_loopback_ipv4() {
        // Loopback: /8 netmask (255.0.0.0).
        let iface = make_iface_v4(Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(255, 0, 0, 0));
        let ifaces = vec![iface];
        assert!(is_same_subnet(v4(127, 0, 0, 1), v4(127, 0, 0, 1), &ifaces));
        assert!(is_same_subnet(v4(127, 0, 0, 1), v4(127, 0, 0, 2), &ifaces));
        assert!(is_same_subnet(v4(127, 0, 0, 1), v4(127, 1, 2, 3), &ifaces));
    }

    #[test]
    fn same_subnet_loopback_ipv6() {
        // IPv6 loopback: /128 netmask (all bits set).
        let netmask = Ipv6Addr::new(
            0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff,
        );
        let iface = make_iface_v6(Ipv6Addr::LOCALHOST, netmask);
        let ifaces = vec![iface];
        let lo = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert!(is_same_subnet(lo, lo, &ifaces));
    }

    #[test]
    fn same_subnet_ipv4_same_24() {
        // /24 netmask (255.255.255.0).
        let iface = make_iface_v4(
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(255, 255, 255, 0),
        );
        let ifaces = vec![iface];
        assert!(is_same_subnet(
            v4(192, 168, 1, 10),
            v4(192, 168, 1, 20),
            &ifaces
        ));
        assert!(is_same_subnet(
            v4(192, 168, 1, 10),
            v4(192, 168, 1, 254),
            &ifaces
        ));
    }

    #[test]
    fn different_subnet_ipv4_third_octet_differs() {
        // /24 netmask: .1.x vs .2.x are different subnets.
        let iface = make_iface_v4(
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(255, 255, 255, 0),
        );
        let ifaces = vec![iface];
        assert!(!is_same_subnet(
            v4(192, 168, 1, 1),
            v4(192, 168, 2, 1),
            &ifaces
        ));
    }

    #[test]
    fn different_subnet_ipv4_second_octet_differs() {
        // /16 netmask: 10.1.x.x vs 10.2.x.x are different subnets.
        let iface = make_iface_v4(Ipv4Addr::new(10, 1, 0, 1), Ipv4Addr::new(255, 255, 0, 0));
        let ifaces = vec![iface];
        assert!(!is_same_subnet(v4(10, 1, 0, 1), v4(10, 2, 0, 1), &ifaces));
    }

    #[test]
    fn different_subnet_ipv4_loopback_vs_non_loopback() {
        // Loopback listener with /8 netmask; 192.168.x.x peer is outside.
        let iface = make_iface_v4(Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(255, 0, 0, 0));
        let ifaces = vec![iface];
        assert!(!is_same_subnet(
            v4(127, 0, 0, 1),
            v4(192, 168, 1, 1),
            &ifaces
        ));
    }

    #[test]
    fn same_subnet_ipv6_same_64() {
        // /64 prefix: first 8 bytes masked, last 8 bytes zero in netmask.
        let netmask = Ipv6Addr::new(0xffff, 0xffff, 0xffff, 0xffff, 0, 0, 0, 0);
        let local_ip = Ipv6Addr::new(0x2001, 0x0db8, 0x0001, 0x0002, 0, 0, 0, 1);
        let iface = make_iface_v6(local_ip, netmask);
        let ifaces = vec![iface];
        let a = v6([0x2001, 0xdb8, 0x1, 0x2, 0, 0, 0, 1]);
        let b = v6([0x2001, 0xdb8, 0x1, 0x2, 0xffff, 0xffff, 0xffff, 0xffff]);
        assert!(is_same_subnet(a, b, &ifaces));
    }

    #[test]
    fn different_subnet_ipv6_64_differs() {
        // /64 prefix: different 4th segment means different subnet.
        let netmask = Ipv6Addr::new(0xffff, 0xffff, 0xffff, 0xffff, 0, 0, 0, 0);
        let local_ip = Ipv6Addr::new(0x2001, 0x0db8, 0x0001, 0x0002, 0, 0, 0, 1);
        let iface = make_iface_v6(local_ip, netmask);
        let ifaces = vec![iface];
        let a = v6([0x2001, 0xdb8, 0x1, 0x2, 0, 0, 0, 1]);
        let b = v6([0x2001, 0xdb8, 0x1, 0x3, 0, 0, 0, 1]);
        assert!(!is_same_subnet(a, b, &ifaces));
    }

    #[test]
    fn different_subnet_mixed_v4_v6() {
        // A V4 interface cannot match a V6 peer.
        let iface = make_iface_v4(Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(255, 0, 0, 0));
        let ifaces = vec![iface];
        let v4_addr = v4(127, 0, 0, 1);
        let v6_addr = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert!(!is_same_subnet(v4_addr, v6_addr, &ifaces));
    }

    #[test]
    fn no_matching_interface_permits() {
        // When no interface matches `local`, is_same_subnet returns true (permissive).
        let ifaces: Vec<if_addrs::Interface> = Vec::new();
        // No interface for 10.0.0.1 -- permit rather than block.
        assert!(is_same_subnet(v4(10, 0, 0, 1), v4(192, 168, 1, 1), &ifaces));
    }
}
