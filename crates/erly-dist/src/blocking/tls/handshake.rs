//! TLS-dist handshake drivers: initiator (`connect`) and acceptor
//! (`TlsListener::accept`).
//!
//! The structure mirrors [`crate::blocking::handshake`]'s `run_handshake` and
//! `run_acceptor_handshake_inner`. The key difference: TLS handshake
//! completes first (OTP's "TLS first, then dist" layering), then the
//! unmodified dist handshake runs over the encrypted channel.
//!
//! Reference: `inet_tls_dist.erl:do_setup/7` (initiator) and
//! `inet_tls_dist.erl:accept_one/3` (acceptor).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;

use crate::blocking::internal::deadline_after;
use crate::blocking::{
    TickConfig, accept_before_deadline, check_ip_for_peer_with_provider, is_timeout_error,
};
use crate::{Framing, Handshake, HandshakeEvent, MAX_HANDSHAKE_FRAME_LEN};
use erly_epmd::blocking::{AddressFamily, PortResponse};
use erly_symbols::NodeName;

use crate::blocking::tls::config::{
    TlsAcceptOptions, TlsConnectOptions, build_client_config, build_server_config,
};
use crate::blocking::tls::connection::{TlsDistConnection, TlsStream};
use crate::blocking::tls::error::{TimeoutStage, TlsDistBlockingError, VerifyError};

// ---------------------------------------------------------------------------
// connect -- full initiator flow
// ---------------------------------------------------------------------------

/// Establish a TLS Erlang distribution connection to `peer`.
///
/// Performs in order:
/// 1. EPMD port lookup.
/// 2. TCP connect.
/// 3. TLS handshake (via rustls; TLS first per OTP's `inet_tls_dist`
///    layering). The optional additional cert verification hook
///    (`TlsConfig::additional_verifier`) runs inside this step: rustls
///    invokes it during certificate validation, before the dist handshake.
/// 4. Dist initiator handshake over the TLS stream.
/// 5. Returns a fully-established [`TlsDistConnection`].
pub fn connect(
    local: &crate::HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    validate_tick(&options.tick)?;

    // Step 1: EPMD lookup.
    let port_response = erly_epmd::blocking::port_please(peer.name(), peer.host(), &options.epmd)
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
        .map_err(|source| TlsDistBlockingError::SocketOption {
            option: "nodelay",
            source,
        })?;

    connect_over_tcp(tcp, local, peer, cookie, options)
}

/// Test helper: bypass EPMD and connect directly to a known address.
#[doc(hidden)]
pub fn connect_at(
    addr: SocketAddr,
    local: &crate::HandshakeIdentity,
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
        .map_err(|source| TlsDistBlockingError::SocketOption {
            option: "nodelay",
            source,
        })?;

    connect_over_tcp(tcp, local, peer, cookie, options)
}

fn connect_over_tcp(
    tcp: TcpStream,
    local: &crate::HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    // Single whole-handshake deadline across both TLS negotiation and the
    // distribution handshake, so a slow-drip peer cannot extend the total by
    // resetting a per-read socket timeout. The deadline is enforced between
    // I/O steps: each check refreshes the socket timeout to the remaining
    // budget, but one rustls `complete_io` call may itself perform several
    // socket reads under the timeout installed on entry, so a single driver
    // call can overshoot the remaining budget before the next check fires.
    let deadline = deadline_after(options.connect_timeout);
    apply_remaining_deadline(&tcp, deadline, TimeoutStage::Connect)?;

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
                TlsDistBlockingError::InvalidSni {
                    hostname: peer.host().to_owned(),
                }
            })?
        };

    let conn = rustls::ClientConnection::new(Arc::new(client_config), server_name)
        .map_err(|source| TlsDistBlockingError::TlsHandshake { source })?;

    let mut tls_stream = rustls::StreamOwned::new(conn, tcp);

    // Drive the TLS handshake to completion. rustls defers the handshake until
    // the first I/O operation; complete_tls_handshake_client loops on
    // complete_io until is_handshaking() is false.
    complete_tls_handshake_client(&mut tls_stream, deadline)?;

    // Step 4: dist initiator handshake over the TLS stream.
    let stream = TlsStream::Client(tls_stream);
    run_initiator_dist_handshake(stream, local, peer, cookie, options, deadline)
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
///
/// Deadline granularity: the deadline is re-checked before every
/// `complete_io` call, and each check refreshes the socket timeout to the
/// remaining budget, so the timeout is per operation rather than a
/// whole-handshake bound. One `complete_io` may itself perform several
/// socket reads (rustls loops internally while the peer keeps supplying
/// bytes), so a slow-drip peer can overshoot the budget within a single
/// call before the next deadline check fires.
fn complete_tls_handshake_client(
    stream: &mut rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
    deadline: Instant,
) -> Result<(), TlsDistBlockingError> {
    // Loop until the full TLS handshake is complete.
    // complete_io drives both write and read halves of the handshake.
    while stream.conn.is_handshaking() {
        apply_remaining_deadline(&stream.sock, deadline, TimeoutStage::Connect)?;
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
///
/// Deadline granularity: the deadline is re-checked before every
/// `complete_io` call, and each check refreshes the socket timeout to the
/// remaining budget, so the timeout is per operation rather than a
/// whole-handshake bound. One `complete_io` may itself perform several
/// socket reads (rustls loops internally while the peer keeps supplying
/// bytes), so a slow-drip peer can overshoot the budget within a single
/// call before the next deadline check fires.
fn complete_tls_handshake_server(
    stream: &mut rustls::StreamOwned<rustls::ServerConnection, TcpStream>,
    deadline: Instant,
) -> Result<(), TlsDistBlockingError> {
    while stream.conn.is_handshaking() {
        apply_remaining_deadline(&stream.sock, deadline, TimeoutStage::AcceptHandshakeRead)?;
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
    local: &crate::HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
    deadline: Instant,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    let (mut handshake, initial_bytes) =
        Handshake::initiate(local.clone(), peer.clone(), cookie, 0, Framing::Packet4);

    apply_remaining_deadline(stream.get_ref_tcp(), deadline, TimeoutStage::HandshakeWrite)?;
    stream
        .write_all(&initial_bytes)
        .map_err(|e| hs_write_err(e, TimeoutStage::HandshakeWrite))?;

    let mut read_buf = vec![0u8; 4096];
    // Set after DynamicNameProposed is auto-accepted in response to
    // DFLAG_NAME_ME. Mirrors the plaintext and tokio initiator
    // handling (crate::blocking::handshake.rs:272-278).
    let mut assigned_identity: Option<(NodeName, u32)> = None;

    let (peer_info, negotiated_flags) = 'hs: loop {
        apply_remaining_deadline(stream.get_ref_tcp(), deadline, TimeoutStage::HandshakeRead)?;
        let n = match stream.read(&mut read_buf) {
            Ok(0) => {
                return Err(TlsDistBlockingError::ClosedDuringHandshake {
                    reason: crate::CloseReason::Eof,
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

        let mut events: VecDeque<_> = handshake.feed_bytes(&read_buf[..n]).into();
        while let Some(event) = events.pop_front() {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    apply_remaining_deadline(
                        stream.get_ref_tcp(),
                        deadline,
                        TimeoutStage::HandshakeWrite,
                    )?;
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
                // MissingMandatoryFlag / FlagNegotiationFailed are per-flag
                // diagnostics; the canonical terminal Closed below carries the
                // FULL missing mask (named and unnamed bits together), which
                // the arm maps to the typed error.
                HandshakeEvent::MissingMandatoryFlag { .. }
                | HandshakeEvent::FlagNegotiationFailed { .. } => {}
                HandshakeEvent::Closed { reason } => {
                    // A `not_allowed` status from the acceptor surfaces as
                    // `ProtocolError(PeerStatusNotAllowed)`; route it to the
                    // dedicated variant so callers can match it without digging
                    // through `CloseReason`. Mirrors the plaintext sibling's
                    // `map_close_reason` (crate::blocking::handshake.rs).
                    // OTP `dist_util.erl:1055-1057` raises
                    // `{recv_status_failed, not_allowed}`. A mandatory-flag
                    // rejection surfaces as the canonical
                    // `ProtocolError(MandatoryFlagsMissing { missing })` with
                    // the full mask; surface it as the typed
                    // `MissingMandatoryFlags` instead of a bare close.
                    if let crate::CloseReason::ProtocolError(err) = &reason {
                        match err.as_ref() {
                            crate::DistError::PeerStatusNotAllowed => {
                                return Err(TlsDistBlockingError::PeerStatusNotAllowed);
                            }
                            crate::DistError::MandatoryFlagsMissing { missing } => {
                                return Err(TlsDistBlockingError::MissingMandatoryFlags {
                                    missing: *missing,
                                });
                            }
                            _ => {}
                        }
                    }
                    return Err(TlsDistBlockingError::ClosedDuringHandshake { reason });
                }
                // StatusAlive: machine paused in AwaitingAliveDecision.
                // Per OTP's dist_util.erl::recv_status, status "alive" means
                // simultaneous-connect: the acceptor is asking whether this
                // initiator wants to replace an existing connection. This
                // adapter always claims the takeover (resolve_alive(true) ->
                // "strue" -> AwaitingChallenge). Unlike the plaintext blocking
                // adapter, whose `ConnectOptions::alive_resolution` knob lets
                // the caller decline, no such knob exists here yet, so this
                // arm only fires against a foreign acceptor running OTP's
                // simultaneous-connect flow.
                HandshakeEvent::StatusAlive { .. } => {
                    let resolve_events = handshake.resolve_alive(true);
                    for rev in resolve_events {
                        match rev {
                            HandshakeEvent::WriteBytes(bytes) => {
                                apply_remaining_deadline(
                                    stream.get_ref_tcp(),
                                    deadline,
                                    TimeoutStage::HandshakeWrite,
                                )?;
                                stream
                                    .write_all(&bytes)
                                    .map_err(|e| hs_write_err(e, TimeoutStage::HandshakeWrite))?;
                            }
                            HandshakeEvent::Closed { reason } => {
                                return Err(TlsDistBlockingError::ClosedDuringHandshake { reason });
                            }
                            // resolve_alive(true) only emits WriteBytes.
                            other => unreachable!(
                                "resolve_alive(true) cannot emit {other:?}; \
                                 sans-io contract: only WriteBytes"
                            ),
                        }
                    }
                }
                // Blocking callers preserve the existing behavior by
                // auto-accepting the validated proposal.
                HandshakeEvent::DynamicNameProposed { name, creation } => {
                    assigned_identity = Some((name, creation));
                    events.extend(handshake.resolve_dynamic_name(true));
                }
                HandshakeEvent::CookieSelection { .. } => {
                    unreachable!("blocking adapter does not defer accept-cookie selection")
                }
                HandshakeEvent::EarlyStatus { .. }
                | HandshakeEvent::ChallengeReplyMismatch
                | HandshakeEvent::CookieEncodingError { .. }
                // AcceptorUpPending: only emitted on the acceptor path; not
                // expected in the initiator loop.
                | HandshakeEvent::AcceptorUpPending { .. }
                // WaitPending: only emitted on the acceptor up_pending path;
                // not expected in the initiator loop.
                | HandshakeEvent::WaitPending { .. }
                // DynamicPeerName: only emitted on the acceptor path when the
                // peer sends DFLAG_NAME_ME; not expected in the initiator loop.
                | HandshakeEvent::DynamicPeerName { .. } => {}
            }
        }
    };

    let (connection, remainder) = handshake
        .into_connection_with_remainder()
        .expect("Handshake::into_connection_with_remainder: HandshakeComplete observed in loop");

    // Reset to steady-state timeouts.
    set_tcp_timeouts(&stream, options.tick.poll_interval)?;

    // Seed the driver's keepalive arithmetic from the configured clock, not
    // the system clock: the driver later compares the seeded deadline against
    // `tick.clock_now()`, so an injected clock starting at a different
    // instant would otherwise declare a live peer dead (or a dead peer live)
    // on the first tick check. Same seeding the plaintext handoffs use.
    let now = options.tick.clock_now();
    let (local_node_name, local_creation) =
        assigned_identity.unwrap_or_else(|| (local.node_name.clone(), local.creation()));
    let mut state = crate::blocking::BlockingDistState::new(
        connection,
        peer_info,
        negotiated_flags,
        options.tick.clone(),
        now,
        local_node_name,
        local_creation,
    );

    // Feed any bytes the peer pipelined after the final challenge_ack frame.
    // Mirrors the plaintext and tokio sibling behaviour: bytes arriving
    // before the poll loop starts are not discarded.
    if let Err(source) = state.feed_remainder(remainder) {
        return Err(TlsDistBlockingError::DecodeAfterHandshake { source });
    }

    TlsDistConnection::build(stream, state)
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
    local: crate::HandshakeIdentity,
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
    ///
    /// Validates the tick configuration, the cookie's Latin-1
    /// representation, and the TLS server configuration before binding, so
    /// a listener that could never complete a handshake is never bound.
    pub fn bind(
        addr: SocketAddr,
        identity: crate::HandshakeIdentity,
        cookie: String,
        options: TlsAcceptOptions,
    ) -> Result<Self, TlsDistBlockingError> {
        validate_tick(&options.tick)?;
        if let Some(ch) = cookie.chars().find(|ch| u32::from(*ch) > 0xFF) {
            return Err(TlsDistBlockingError::CookieNotLatin1 {
                codepoint: u32::from(ch),
            });
        }

        // Build the rustls ServerConfig eagerly so configuration errors
        // surface at bind time rather than lazily on first accept. The
        // builder borrows `options.tls`; the listener keeps the accepted
        // options untouched instead of a pre-build copy.
        let server_config = Arc::new(build_server_config(&options.tls)?);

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

    /// Accept one incoming TLS distribution connection, waiting at most
    /// `timeout` for the inbound TCP connection to arrive.
    ///
    /// Returns `Err(Timeout { AcceptHandshakeRead })` if no TCP connection
    /// arrives within `timeout`. Once a TCP connection arrives the TLS + dist
    /// handshakes proceed with `self.options.accept_timeout` as the handshake
    /// timeout (identical to [`TlsListener::accept`]).
    ///
    /// Waits for the incoming TCP connection through
    /// `crate::blocking::accept_before_deadline`, the same
    /// `poll(2)`-parked wait `DistListener::accept_with_timeout` uses: the
    /// thread sleeps at the kernel level instead of spinning on a 1 ms tick.
    pub fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<TlsDistConnection, TlsDistBlockingError> {
        // Saturating deadline: a caller-supplied duration beyond `Instant`'s
        // representable range must surface as the method's typed result, not
        // an `Instant + Duration` overflow panic. Same helper the plaintext
        // listener uses.
        let deadline = deadline_after(timeout);

        let (tcp, peer_addr) =
            accept_before_deadline(&self.listener, deadline).map_err(|source| {
                if is_timeout_error(&source) {
                    TlsDistBlockingError::Timeout {
                        stage: TimeoutStage::AcceptHandshakeRead,
                    }
                } else {
                    TlsDistBlockingError::Accept { source }
                }
            })?;

        if self.options.check_ip
            && !check_ip_for_peer_with_provider(
                peer_addr.ip(),
                self.options.iface_provider.as_ref(),
            )
        {
            return Err(TlsDistBlockingError::PeerOutsideLocalSubnet {
                peer: peer_addr.ip(),
            });
        }

        self.run_tls_accept(tcp)
    }

    /// Accept one incoming TLS distribution connection.
    ///
    /// Blocks until a peer connects, then performs:
    /// 1. TLS handshake (server side). The optional
    ///    `client_cert_verifier` hook runs inside this step: rustls invokes
    ///    it during certificate validation, before the dist handshake.
    /// 2. Dist acceptor handshake.
    /// 3. Returns a fully-established [`TlsDistConnection`].
    ///
    /// On a verifier panic or error, returns a typed error and the listener
    /// continues serving subsequent connections.
    pub fn accept(&mut self) -> Result<TlsDistConnection, TlsDistBlockingError> {
        let (tcp, peer_addr) = self
            .listener
            .accept()
            .map_err(|source| TlsDistBlockingError::Accept { source })?;

        if self.options.check_ip
            && !check_ip_for_peer_with_provider(
                peer_addr.ip(),
                self.options.iface_provider.as_ref(),
            )
        {
            return Err(TlsDistBlockingError::PeerOutsideLocalSubnet {
                peer: peer_addr.ip(),
            });
        }

        self.run_tls_accept(tcp)
    }

    fn run_tls_accept(
        &self,
        tcp: std::net::TcpStream,
    ) -> Result<TlsDistConnection, TlsDistBlockingError> {
        let deadline = deadline_after(self.options.accept_timeout);
        tcp.set_nodelay(true)
            .map_err(|source| TlsDistBlockingError::SocketOption {
                option: "nodelay",
                source,
            })?;
        apply_remaining_deadline(&tcp, deadline, TimeoutStage::AcceptHandshakeRead)?;

        let server_conn = rustls::ServerConnection::new(Arc::clone(&self.server_config))
            .map_err(|source| TlsDistBlockingError::TlsHandshake { source })?;

        let mut tls_stream = rustls::StreamOwned::new(server_conn, tcp);

        complete_tls_handshake_server(&mut tls_stream, deadline)?;

        let stream = TlsStream::Server(tls_stream);
        run_acceptor_dist_handshake(stream, &self.local, &self.cookie, &self.options, deadline)
    }
}

/// Run the dist acceptor handshake over an already-established TLS stream.
///
/// Mirrors `run_acceptor_handshake_inner` in [`crate::blocking::handshake`].
/// Always uses `AcceptDecision::Accept` (no accept predicate in the TLS path).
fn run_acceptor_dist_handshake(
    mut stream: TlsStream,
    local: &crate::HandshakeIdentity,
    cookie: &str,
    options: &TlsAcceptOptions,
    deadline: Instant,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    // Read the send_name frame using the Framing-aware prefix size.
    // TLS dist uses {packet, 4} per inet_tls_dist.erl:367 (acceptor) and
    // inet_tls_dist.erl:657 (initiator); unlike plaintext which uses
    // {packet, 2}. Routing through Framing avoids duplicating the
    // prefix-decode logic that lives on the state machine.
    let framing = Framing::Packet4;
    let prefix_len = framing.prefix_len();
    let mut len_buf = vec![0u8; prefix_len];
    read_exact_before_deadline(&mut stream, &mut len_buf, deadline)?;
    let frame_len = framing
        .decode_len(&len_buf)
        .expect("read_exact filled prefix bytes; decode_len cannot fail here");
    // Correctness-bound cap, enforced before the body allocation: the length
    // prefix is attacker-controlled, and the shared state machine only sees
    // the frame after this adapter has assembled it. A declared length beyond
    // MAX_HANDSHAKE_FRAME_LEN is rejected here without allocating or reading
    // a single body byte, mirroring the same guard the state machine applies
    // to bytes it buffers itself.
    if frame_len > MAX_HANDSHAKE_FRAME_LEN {
        return Err(TlsDistBlockingError::HandshakeFrameTooLarge {
            len: frame_len,
            max: MAX_HANDSHAKE_FRAME_LEN,
        });
    }
    let mut frame_body = vec![0u8; frame_len];
    read_exact_before_deadline(&mut stream, &mut frame_body, deadline)?;

    // Reconstitute the full framed bytes for Handshake::accept.
    let mut full_frame = Vec::with_capacity(prefix_len + frame_len);
    full_frame.extend_from_slice(&len_buf);
    full_frame.extend_from_slice(&frame_body);

    let mut handshake = Handshake::accept(local.clone(), cookie, framing);

    let events = handshake.feed_bytes(&full_frame);
    for event in events {
        match event {
            HandshakeEvent::WriteBytes(bytes) => {
                apply_remaining_deadline(
                    stream.get_ref_tcp(),
                    deadline,
                    TimeoutStage::AcceptHandshakeWrite,
                )?;
                stream
                    .write_all(&bytes)
                    .map_err(|e| hs_write_err(e, TimeoutStage::AcceptHandshakeWrite))?;
            }
            HandshakeEvent::Closed { reason } => {
                // The canonical mandatory-flag rejection carries the FULL
                // missing mask; surface it as the typed error (see the
                // initiator loop above).
                if let crate::CloseReason::ProtocolError(err) = &reason
                    && let crate::DistError::MandatoryFlagsMissing { missing } = err.as_ref()
                {
                    return Err(TlsDistBlockingError::MissingMandatoryFlags { missing: *missing });
                }
                return Err(TlsDistBlockingError::ClosedDuringHandshake { reason });
            }
            HandshakeEvent::AuthFailed { stage } => {
                return Err(TlsDistBlockingError::AuthFailed { stage });
            }
            // Per-flag diagnostics; the canonical Closed above carries the
            // full mask.
            HandshakeEvent::MissingMandatoryFlag { .. }
            | HandshakeEvent::FlagNegotiationFailed { .. } => {}
            // UnsupportedVersion: the peer sent a legacy 'n' (OTP 22 or older)
            // send_name.  The state machine transitions to Failed and emits
            // Closed immediately after, but surface this as a typed error here
            // so the caller sees PeerVersionTooOld rather than ClosedDuringHandshake.
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(TlsDistBlockingError::PeerVersionTooOld { peer_supports });
            }
            // The following variants cannot fire from AwaitingName (the only
            // state active when this initial feed_bytes call processes the
            // send_name frame on the TLS acceptor path).
            HandshakeEvent::HandshakeComplete { .. } => unreachable!(
                "HandshakeComplete cannot fire from AwaitingName on the TLS acceptor path"
            ),
            HandshakeEvent::StatusAlive { .. } => {
                unreachable!("StatusAlive is initiator-only; cannot fire on the acceptor path")
            }
            HandshakeEvent::DynamicNameProposed { .. } => unreachable!(
                "DynamicNameProposed is initiator-only; cannot fire on the acceptor path"
            ),
            HandshakeEvent::EarlyStatus { .. } => {
                unreachable!("EarlyStatus is initiator-only; cannot fire on the acceptor path")
            }
            HandshakeEvent::ChallengeReplyMismatch => unreachable!(
                "ChallengeReplyMismatch cannot fire from AwaitingName; \
                 only emitted during challenge_reply validation"
            ),
            HandshakeEvent::CookieEncodingError { .. } => unreachable!(
                "CookieEncodingError cannot fire from AwaitingName; \
                 only emitted during digest computation"
            ),
            HandshakeEvent::AcceptorUpPending { .. } => unreachable!(
                "AcceptorUpPending cannot fire on this acceptor path; \
                 mark_up_pending is not called in run_acceptor_dist_handshake"
            ),
            HandshakeEvent::WaitPending { .. } => unreachable!(
                "WaitPending cannot fire from AwaitingName; \
                 only emitted after challenge_reply on the up_pending path"
            ),
            // DynamicPeerName: emitted from AwaitingName when the peer's
            // send_name carries DFLAG_NAME_ME (host-only node name field).
            // The state machine is now paused in AwaitingDynamicNameAssignment;
            // it will not advance until assign_dynamic_peer is called.
            // Call the handler to derive and assign the name, or reject with
            // not_allowed if no assigner is configured.
            // Reference: dist_util.erl recv_name/1, DFLAG_NAME_ME handling.
            HandshakeEvent::CookieSelection { .. } => {
                unreachable!("blocking adapter does not defer accept-cookie selection")
            }
            HandshakeEvent::DynamicPeerName { host, .. } => {
                handle_dynamic_peer_name_tls(&mut stream, &mut handshake, options, host, deadline)?;
            }
        }
    }

    let mut read_buf = vec![0u8; 4096];

    let (peer_info, negotiated_flags) = 'hs: loop {
        apply_remaining_deadline(
            stream.get_ref_tcp(),
            deadline,
            TimeoutStage::AcceptHandshakeRead,
        )?;
        let n = match stream.read(&mut read_buf) {
            Ok(0) => {
                return Err(TlsDistBlockingError::ClosedDuringHandshake {
                    reason: crate::CloseReason::Eof,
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
                    apply_remaining_deadline(
                        stream.get_ref_tcp(),
                        deadline,
                        TimeoutStage::AcceptHandshakeWrite,
                    )?;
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
                // Per-flag diagnostics; the canonical Closed below carries
                // the full mask (see the initiator loop above).
                HandshakeEvent::MissingMandatoryFlag { .. }
                | HandshakeEvent::FlagNegotiationFailed { .. } => {}
                HandshakeEvent::Closed { reason } => {
                    // The canonical mandatory-flag rejection carries the
                    // FULL missing mask; surface it as the typed error.
                    if let crate::CloseReason::ProtocolError(err) = &reason
                        && let crate::DistError::MandatoryFlagsMissing { missing } = err.as_ref()
                    {
                        return Err(TlsDistBlockingError::MissingMandatoryFlags {
                            missing: *missing,
                        });
                    }
                    return Err(TlsDistBlockingError::ClosedDuringHandshake { reason });
                }
                HandshakeEvent::StatusAlive { .. }
                | HandshakeEvent::DynamicNameProposed { .. }
                | HandshakeEvent::EarlyStatus { .. }
                | HandshakeEvent::ChallengeReplyMismatch
                | HandshakeEvent::CookieEncodingError { .. } => {}
                // AcceptorUpPending / WaitPending: unreachable on the TLS
                // acceptor path because run_acceptor_dist_handshake never
                // calls mark_up_pending. A silent drop here would cause an
                // indistinguishable hang if a future refactor wired up_pending
                // without updating this site. Surface as a typed error so the
                // failure is loud and diagnosable rather than silent.
                HandshakeEvent::AcceptorUpPending { .. } | HandshakeEvent::WaitPending { .. } => {
                    return Err(TlsDistBlockingError::InternalInvariant {
                        detail: "AcceptorUpPending/WaitPending unreachable on TLS acceptor; \
                                 up_pending is not wired into run_acceptor_dist_handshake. \
                                 If this fires, the acceptor's pending-resolution path \
                                 needs to be implemented (see the plaintext blocking handshake for the pattern).",
                    });
                }
                // DynamicPeerName: handled in the first event loop above
                // (from AwaitingName after the send_name frame). If it fires
                // here in the main read loop the state machine has already
                // advanced past AwaitingDynamicNameAssignment, so this arm
                // is unreachable in practice.
                HandshakeEvent::CookieSelection { .. } => {
                    unreachable!("blocking adapter does not defer accept-cookie selection")
                }
                HandshakeEvent::DynamicPeerName { host, .. } => {
                    handle_dynamic_peer_name_tls(
                        &mut stream,
                        &mut handshake,
                        options,
                        host,
                        deadline,
                    )?;
                }
            }
        }
    };

    let (connection, remainder) = handshake
        .into_connection_with_remainder()
        .expect("Handshake::into_connection_with_remainder: HandshakeComplete observed in loop");

    set_tcp_timeouts(&stream, options.tick.poll_interval)?;

    // Seed from the configured clock so the driver's keepalive deadline and
    // the timestamps it is later compared against share one time source; see
    // the connect-path comment above.
    let now = options.tick.clock_now();
    let mut state = crate::blocking::BlockingDistState::new(
        connection,
        peer_info,
        negotiated_flags,
        options.tick.clone(),
        now,
        local.node_name.clone(),
        local.creation(),
    );

    // Feed any bytes the peer pipelined after the final challenge_ack frame.
    // Mirrors the plaintext and tokio sibling behaviour.
    if let Err(source) = state.feed_remainder(remainder) {
        return Err(TlsDistBlockingError::DecodeAfterHandshake { source });
    }

    TlsDistConnection::build(stream, state)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Map an error from the acceptor's pre-read of the first dist frame.
///
/// The socket carries the configured `accept_timeout` read deadline, so a
/// read timeout is expected here and must surface as
/// `Timeout { AcceptHandshakeRead }` rather than a generic `Read` error --
/// the same stage classification the later handshake read loop below makes,
/// and the same distinction the plaintext adapter's `map_pre_read_err`
/// draws. Without it, the caller's stage report would depend on whether the
/// timeout happened before or after the first frame arrived.
fn map_pre_read_err(source: std::io::Error) -> TlsDistBlockingError {
    if is_timeout_error(&source) {
        TlsDistBlockingError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        }
    } else {
        TlsDistBlockingError::Read { source }
    }
}

/// Assign a dynamic name to a connecting `DFLAG_NAME_ME` peer.
///
/// Called from both event loops in `run_acceptor_dist_handshake` when the
/// sans-io `Handshake` emits `HandshakeEvent::DynamicPeerName { host }` and
/// enters the `AwaitingDynamicNameAssignment` pause state. The state machine
/// will not advance (and `feed_bytes` will not produce new events) until
/// `handshake.assign_dynamic_peer(name, creation)` is called.
///
/// If no `dynamic_name_assigner` is configured or it returns `None`, this
/// function sends a `not_allowed` status frame to the peer and returns
/// `Err(DynamicPeerNameNotAllowed)`.
///
/// Mirrors `handle_dynamic_peer_name` in [`crate::blocking::handshake`]
/// (plaintext adapter). Key differences: uses TLS framing (Packet4 4-byte
/// length prefix) and `TlsStream` instead of `TcpStream`.
///
/// Reference: OTP's `dist_util.erl` `recv_name/1` handling of
/// `DFLAG_NAME_ME`.
fn handle_dynamic_peer_name_tls(
    stream: &mut TlsStream,
    handshake: &mut Handshake,
    options: &TlsAcceptOptions,
    host: String,
    deadline: Instant,
) -> Result<(), TlsDistBlockingError> {
    let Some(assigner) = options.dynamic_name_assigner.as_ref() else {
        // No assigner: reject with not_allowed status (Packet4 framing).
        if apply_remaining_deadline(
            stream.get_ref_tcp(),
            deadline,
            TimeoutStage::AcceptHandshakeWrite,
        )
        .is_ok()
        {
            let status_frame = encode_status_frame_packet4(b"not_allowed");
            stream.write_all(&status_frame).ok();
        }
        return Err(TlsDistBlockingError::DynamicPeerNameNotAllowed);
    };
    let Some((name, creation)) = assigner(&host) else {
        if apply_remaining_deadline(
            stream.get_ref_tcp(),
            deadline,
            TimeoutStage::AcceptHandshakeWrite,
        )
        .is_ok()
        {
            let status_frame = encode_status_frame_packet4(b"not_allowed");
            stream.write_all(&status_frame).ok();
        }
        return Err(TlsDistBlockingError::DynamicPeerNameNotAllowed);
    };

    // Feed the assignment back into the state machine. assign_dynamic_peer
    // transitions from AwaitingDynamicNameAssignment to AwaitingStatus and
    // emits the WriteBytes frames the acceptor must send to the initiator.
    for event in handshake.assign_dynamic_peer(name, creation) {
        match event {
            HandshakeEvent::WriteBytes(bytes) => {
                apply_remaining_deadline(
                    stream.get_ref_tcp(),
                    deadline,
                    TimeoutStage::AcceptHandshakeWrite,
                )?;
                stream
                    .write_all(&bytes)
                    .map_err(|e| hs_write_err(e, TimeoutStage::AcceptHandshakeWrite))?;
            }
            HandshakeEvent::Closed { reason } => {
                // The canonical mandatory-flag rejection carries the FULL
                // missing mask (see the initiator loop above).
                if let crate::CloseReason::ProtocolError(err) = &reason
                    && let crate::DistError::MandatoryFlagsMissing { missing } = err.as_ref()
                {
                    return Err(TlsDistBlockingError::MissingMandatoryFlags { missing: *missing });
                }
                return Err(TlsDistBlockingError::ClosedDuringHandshake { reason });
            }
            HandshakeEvent::AuthFailed { stage } => {
                return Err(TlsDistBlockingError::AuthFailed { stage });
            }
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(TlsDistBlockingError::PeerVersionTooOld { peer_supports });
            }
            HandshakeEvent::MissingMandatoryFlag { .. }
            | HandshakeEvent::FlagNegotiationFailed { .. } => {}
            other => unreachable!(
                "assign_dynamic_peer cannot emit {other:?}; \
                 sans-io contract: WriteBytes or terminal errors only"
            ),
        }
    }
    Ok(())
}

/// Encode a dist-handshake status frame using Packet4 (4-byte big-endian
/// length prefix): `[len:4][b's'][status_bytes]`.
///
/// TLS dist uses `{packet, 4}` throughout
/// (`inet_tls_dist`, both initiator and acceptor), so the status
/// frame prefix must be 4 bytes, not the 2-byte prefix used by the
/// plaintext dist adapter.
fn encode_status_frame_packet4(status: &[u8]) -> Vec<u8> {
    let body_len = 1 + status.len(); // b's' tag + status bytes
    let mut buf = Vec::with_capacity(4 + body_len);
    buf.extend_from_slice(&(body_len as u32).to_be_bytes());
    buf.push(b's');
    buf.extend_from_slice(status);
    buf
}

fn validate_tick(tick: &TickConfig) -> Result<(), TlsDistBlockingError> {
    if !(4..=1000).contains(&tick.tick_intensity) {
        return Err(TlsDistBlockingError::InvalidTickConfig {
            reason: "tick_intensity must be in 4..=1000",
        });
    }
    // Integer division rounds toward zero, so a tiny `net_ticktime`
    // computes a zero interval, which would fire a tick on every poll
    // slice. Same 1ms floor as `BlockingDistState::set_net_ticktime`.
    if tick.tick_interval() < Duration::from_millis(1) {
        return Err(TlsDistBlockingError::InvalidTickConfig {
            reason: "net_ticktime / tick_intensity must be at least 1ms; \
                     increase net_ticktime or decrease tick_intensity",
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
    if tick.max_pending_writes_bytes == 0 {
        return Err(TlsDistBlockingError::InvalidTickConfig {
            reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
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

    // First preferred address in resolution order, with an IPv6 fallback
    // for `Auto`. The resolver's Vec is scanned in place; no filtered copy.
    let chosen = match options.address_family {
        AddressFamily::V4 => addrs.iter().find(|a| a.is_ipv4()).copied(),
        AddressFamily::V6 => addrs.iter().find(|a| a.is_ipv6()).copied(),
        AddressFamily::Auto => addrs
            .iter()
            .find(|a| a.is_ipv4())
            .or_else(|| addrs.iter().find(|a| a.is_ipv6()))
            .copied(),
    };

    chosen.ok_or_else(|| TlsDistBlockingError::NoAddress {
        host: host.to_owned(),
        family: options.address_family,
    })
}

fn apply_remaining_deadline(
    tcp: &TcpStream,
    deadline: Instant,
    stage: TimeoutStage,
) -> Result<(), TlsDistBlockingError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(TlsDistBlockingError::Timeout { stage });
    }
    tcp.set_read_timeout(Some(remaining))
        .map_err(|source| TlsDistBlockingError::Read { source })?;
    tcp.set_write_timeout(Some(remaining))
        .map_err(|source| TlsDistBlockingError::Write { source })?;
    Ok(())
}

/// Fill `buf` completely before `deadline`, refreshing the socket read timeout
/// before each `read` syscall so a peer dripping 1 byte at a time cannot extend
/// the handshake past `deadline`.
fn read_exact_before_deadline(
    stream: &mut TlsStream,
    buf: &mut [u8],
    deadline: Instant,
) -> Result<(), TlsDistBlockingError> {
    let mut filled = 0;
    while filled < buf.len() {
        apply_remaining_deadline(
            stream.get_ref_tcp(),
            deadline,
            TimeoutStage::AcceptHandshakeRead,
        )?;
        match stream.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(TlsDistBlockingError::Read {
                    source: std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "failed to fill whole buffer",
                    ),
                });
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_pre_read_err(e)),
        }
    }
    Ok(())
}

fn set_tcp_timeouts(stream: &TlsStream, dur: Duration) -> Result<(), TlsDistBlockingError> {
    let tcp = stream.get_ref_tcp();
    tcp.set_read_timeout(Some(dur))
        .map_err(|source| TlsDistBlockingError::Read { source })?;
    tcp.set_write_timeout(Some(dur))
        .map_err(|source| TlsDistBlockingError::Write { source })
}

// is_same_subnet and check_ip_for_peer live in crate::check_ip
// (shared between plaintext and TLS adapters). check_ip_for_peer is imported
// above; no re-export needed here.
