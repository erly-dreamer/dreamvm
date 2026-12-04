//! Async TLS dist handshake drivers: initiator (`connect`) and acceptor.
//!
//! TLS first, then the dist handshake, mirroring OTP's `inet_tls_dist`
//! layering: `do_setup/7` (initiator) and `accept_one/3` (acceptor).
//!
//! The dist handshake driver is generic over the underlying stream `S`
//! (default `tokio::net::TcpStream`); the TLS handshake produces a
//! `TlsStream<S>` which is then driven by the dist handshake. Callers
//! that want a non-TCP base stream can substitute `S`.
//!
//! Reference: `lib/kernel/src/inet_tls_dist.erl` (TLS dist),
//! `lib/kernel/src/dist_util.erl` (dist handshake).

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use ::tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use ::tokio::net::TcpStream;
use ::tokio::time;
use tokio_rustls::TlsStream;

use crate::{
    CloseReason, Connection, DFlags, Framing, Handshake, HandshakeEvent, HandshakeIdentity,
    MAX_HANDSHAKE_FRAME_LEN, PeerInfo,
};
use erly_epmd::tokio::{EpmdClient, PortResponse, TimeoutStage as EpmdTimeoutStage};
use erly_symbols::NodeName;

use crate::tokio::tls::TimeoutStage;
use crate::tokio::tls::config::{
    AliveResolution, ClientCertVerifier, DynamicNameAssigner, TlsConnectOptions,
    build_client_config,
};
use crate::tokio::tls::connection::{TlsDistConnection, TlsDistState, flush_tls_write_buf};
use crate::tokio::tls::error::TlsDistTokioError;
use crate::tokio::tls::verifier::try_extract_verify_error;

// ---------------------------------------------------------------------------
// connect -- full initiator flow (EPMD + TCP + TLS + dist handshake)
// ---------------------------------------------------------------------------

/// Establish an async TLS Erlang distribution connection to `peer`.
///
/// Performs in order:
/// 1. EPMD `port_please` lookup via `erly_epmd::tokio`.
/// 2. Async TCP connect with `options.connect_timeout`.
/// 3. TLS handshake (client side, via tokio-rustls).
/// 4. Optional additional cert verification hook.
/// 5. Full initiator dist handshake over the TLS stream.
///
/// Returns a fully-established [`TlsDistConnection`].
pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError> {
    options.validate()?;

    // Step 1: EPMD lookup.
    let epmd = EpmdClient::new(options.epmd_address);
    // EPMD timeout is an `EpmdLookup` failure, not a `Connect`
    // failure.  `Connect` describes a TCP connect to the *peer* node;
    // `EpmdLookup` describes all EPMD-client failures including timeouts.
    // OTP's `erl_epmd.erl` surfaces EPMD failures as distinct error atoms
    // (`{error, address}`, `{error, nxdomain}`) separate from TCP connect
    // errors.  Using `EpmdTokioError::Timeout` preserves that distinction.
    let port_response = time::timeout(options.connect_timeout, epmd.port_please(peer.name()))
        .await
        .map_err(|_| {
            TlsDistTokioError::EpmdLookup(erly_epmd::tokio::EpmdTokioError::Timeout {
                stage: EpmdTimeoutStage::Read,
            })
        })?
        .map_err(TlsDistTokioError::EpmdLookup)?;

    let node_reg = match port_response {
        PortResponse::Found(reg) => reg,
        PortResponse::NotFound { .. } => {
            return Err(TlsDistTokioError::PeerNotRegistered {
                name: peer.to_string(),
            });
        }
    };

    let peer_port = node_reg.port;

    // Step 2: TCP connect.
    let peer_addr: SocketAddr = match format!("{}:{}", peer.host(), peer_port).parse() {
        Ok(addr) => addr,
        Err(_) => {
            // Family-pinned like OTP's `inet_tls_dist` (which resolves the
            // `inet` family exactly like `inet_tcp_dist`); see the plain
            // plaintext tokio handshake for the full rationale. Resolve
            // through Tokio so hostname lookup does not block an executor
            // worker.
            let mut addrs = time::timeout(
                options.connect_timeout,
                ::tokio::net::lookup_host((peer.host(), peer_port)),
            )
            .await
            .map_err(|_| TlsDistTokioError::ResolveTimeout {
                host: peer.host().to_owned(),
                port: peer_port,
            })?
            .map_err(|source| TlsDistTokioError::Resolve {
                host: peer.host().to_owned(),
                port: peer_port,
                source,
            })?;

            addrs
                .find(SocketAddr::is_ipv4)
                .ok_or_else(|| TlsDistTokioError::Resolve {
                    host: peer.host().to_owned(),
                    port: peer_port,
                    source: std::io::Error::new(
                        std::io::ErrorKind::AddrNotAvailable,
                        format!("no IPv4 address found for {}:{}", peer.host(), peer_port),
                    ),
                })?
        }
    };

    let tcp = time::timeout(options.connect_timeout, TcpStream::connect(peer_addr))
        .await
        .map_err(|_| TlsDistTokioError::Timeout {
            stage: TimeoutStage::Connect,
        })?
        .map_err(|e| TlsDistTokioError::Connect {
            addr: peer_addr,
            source: e,
        })?;

    // OTP sets TCP_NODELAY on all distribution sockets: `{nodelay, true}` is
    // in the forced option set (`inet_tcp_dist.erl:143`) and is re-applied
    // per connection by `f_setopts_pre_nodeup` (`inet_tcp_dist.erl:110-116`).
    // A failure shuts the connection down there with
    // `{f_setopts_pre_nodeup_failed, Error2}` (`dist_util.erl:542`), so it
    // surfaces here rather than being discarded into a silently slow link
    // where Nagle adds up to 200 ms per tick.
    tcp.set_nodelay(true)
        .map_err(|source| TlsDistTokioError::SocketOption {
            option: "nodelay",
            source,
        })?;

    connect_over_tcp(tcp, local, peer, cookie, options).await
}

/// Test helper: bypass EPMD and connect directly to a known address.
///
/// **Not intended for production use.**
#[doc(hidden)]
pub async fn connect_at(
    addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError> {
    options.validate()?;

    let tcp = time::timeout(options.connect_timeout, TcpStream::connect(addr))
        .await
        .map_err(|_| TlsDistTokioError::Timeout {
            stage: TimeoutStage::Connect,
        })?
        .map_err(|e| TlsDistTokioError::Connect { addr, source: e })?;

    // OTP sets TCP_NODELAY on all distribution sockets: `{nodelay, true}` is
    // in the forced option set (`inet_tcp_dist.erl:143`) and is re-applied
    // per connection by `f_setopts_pre_nodeup` (`inet_tcp_dist.erl:110-116`).
    // A failure shuts the connection down there with
    // `{f_setopts_pre_nodeup_failed, Error2}` (`dist_util.erl:542`), so it
    // surfaces here rather than being discarded into a silently slow link
    // where Nagle adds up to 200 ms per tick.
    tcp.set_nodelay(true)
        .map_err(|source| TlsDistTokioError::SocketOption {
            option: "nodelay",
            source,
        })?;
    connect_over_tcp(tcp, local, peer, cookie, options).await
}

async fn connect_over_tcp(
    tcp: TcpStream,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
) -> Result<TlsDistConnection<TcpStream>, TlsDistTokioError> {
    // Step 3: TLS handshake.
    // OTP's do_setup calls ssl:connect/4 and only after that builds the dist
    // HSData (inet_tls_dist.erl:664,686-694). Mirror that order.
    let client_config = build_client_config(&options.tls, peer.clone())?;

    let server_name: rustls::pki_types::ServerName<'static> =
        if let Some(sn) = options.tls.server_name_override.clone() {
            sn
        } else {
            // Use the peer's host portion as SNI, mirroring OTP's
            // {server_name_indication, Host} in do_setup/7.
            rustls::pki_types::ServerName::try_from(peer.host().to_owned()).map_err(|_| {
                TlsDistTokioError::InvalidSni {
                    hostname: peer.host().to_owned(),
                }
            })?
        };

    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config));
    let deadline = crate::tokio::options::saturating_tokio_deadline(
        time::Instant::now(),
        options.handshake_timeout,
    );

    let tls_stream = time::timeout_at(deadline, connector.connect(server_name, tcp))
        .await
        .map_err(|_| TlsDistTokioError::Timeout {
            stage: TimeoutStage::Connect,
        })?
        .map_err(|e| {
            if let Some(tls_err) = try_extract_verify_error(&e) {
                tls_err
            } else {
                // The rustls::Error case and the IO case both map onto
                // TlsHandshakeIo for now; differentiating is a future refinement.
                TlsDistTokioError::TlsHandshakeIo(e)
            }
        })?;

    // Step 4: dist initiator handshake over the TLS stream.
    // TLS dist uses Packet4 (inet_tls_dist.erl:657); plaintext uses Packet2.
    let tls_stream = TlsStream::Client(tls_stream);
    run_initiator_dist_handshake(tls_stream, local, peer, cookie, options, deadline).await
}

// ---------------------------------------------------------------------------
// Initiator dist handshake state machine
// ---------------------------------------------------------------------------

async fn run_initiator_dist_handshake<S>(
    mut stream: TlsStream<S>,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &TlsConnectOptions,
    deadline: time::Instant,
) -> Result<TlsDistConnection<S>, TlsDistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // TLS dist uses Packet4 per inet_tls_dist.erl:657 (initiator).
    let (mut handshake, initial_bytes) =
        Handshake::initiate(local.clone(), peer.clone(), cookie, 0, Framing::Packet4);

    time::timeout_at(deadline, stream.write_all(&initial_bytes))
        .await
        .map_err(|_| TlsDistTokioError::Timeout {
            stage: TimeoutStage::HandshakeWrite,
        })?
        .map_err(TlsDistTokioError::Write)?;

    let mut read_buf = vec![0u8; 4096];

    // Set after DynamicNameProposed is admitted (DFLAG_NAME_ME path).
    // OTP's dist_util.erl:recv_status handles "snamed:"
    // at lines 1041-1050: updates HSData.this_node / this_creation and passes
    // the updated values to do_setnode. We mirror that here.
    let mut assigned_identity: Option<(NodeName, u32)> = None;
    // Accumulate per-flag MissingMandatoryFlag events; the terminal
    // FlagNegotiationFailed event signals when the full set is known.
    // The shared machine emits one event per named missing flag, then the
    // terminal diagnostic (or a Closed carrying the full mask when only
    // unnamed bits are absent) -- report the complete set like the
    // plaintext tokio and blocking adapters do.
    let mut missing_flags = DFlags::from_bits(0);

    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = time::timeout_at(deadline, stream.read(&mut read_buf))
            .await
            .map_err(|_| TlsDistTokioError::Timeout {
                stage: TimeoutStage::HandshakeRead,
            })?
            .map_err(TlsDistTokioError::Read)?;

        if n == 0 {
            return Err(TlsDistTokioError::ClosedDuringHandshake {
                reason: CloseReason::Eof,
            });
        }

        let mut events: VecDeque<_> = handshake.feed_bytes(&read_buf[..n]).into();
        while let Some(event) = events.pop_front() {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    time::timeout_at(deadline, stream.write_all(&bytes))
                        .await
                        .map_err(|_| TlsDistTokioError::Timeout {
                            stage: TimeoutStage::HandshakeWrite,
                        })?
                        .map_err(TlsDistTokioError::Write)?;
                }
                HandshakeEvent::HandshakeComplete {
                    peer,
                    negotiated_flags,
                } => break 'hs (peer, negotiated_flags),
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(TlsDistTokioError::AuthFailed { stage });
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(TlsDistTokioError::PeerVersionTooOld { peer_supports });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(map_close_reason(reason));
                }
                // StatusAlive: Per OTP's dist_util.erl:recv_status (lines 1041-1050),
                // status "alive" means simultaneous-connect. OTP consults
                // is_pending(Kernel, Node) at dist_util.erl:1070-1077 to decide
                // whether to accept (`true`) or decline (`false`) the takeover.
                // The caller expresses that decision via `alive_resolution`.
                HandshakeEvent::StatusAlive { .. } => {
                    let accept = matches!(options.alive_resolution, AliveResolution::Replace);
                    let resolve_events = handshake.resolve_alive(accept);
                    for rev in resolve_events {
                        match rev {
                            HandshakeEvent::WriteBytes(bytes) => {
                                time::timeout_at(deadline, stream.write_all(&bytes))
                                    .await
                                    .map_err(|_| TlsDistTokioError::Timeout {
                                        stage: TimeoutStage::HandshakeWrite,
                                    })?
                                    .map_err(TlsDistTokioError::Write)?;
                            }
                            HandshakeEvent::Closed { reason } => {
                                return Err(map_close_reason(reason));
                            }
                            other => unreachable!(
                                "resolve_alive cannot emit {other:?}; \
                                 sans-io contract: WriteBytes, Closed, or \
                                 ConnectionAliveDeclined only"
                            ),
                        }
                    }
                }
                HandshakeEvent::DynamicNameProposed { name, creation } => {
                    if let Some(admit) = options.dynamic_name_admission.as_ref()
                        && let Err(source) = admit(&name, creation)
                    {
                        let rejection_events = handshake.resolve_dynamic_name(false);
                        debug_assert!(rejection_events.is_empty());
                        return Err(TlsDistTokioError::DynamicNameRejected {
                            name,
                            creation,
                            source,
                        });
                    }
                    assigned_identity = Some((name, creation));
                    events.extend(handshake.resolve_dynamic_name(true));
                }
                HandshakeEvent::CookieSelection { .. } => {
                    unreachable!("initiator does not request accept-cookie selection")
                }
                HandshakeEvent::EarlyStatus { .. }
                | HandshakeEvent::ChallengeReplyMismatch
                | HandshakeEvent::CookieEncodingError { .. }
                | HandshakeEvent::AcceptorUpPending { .. }
                | HandshakeEvent::WaitPending { .. }
                | HandshakeEvent::DynamicPeerName { .. } => {}
                HandshakeEvent::FlagNegotiationFailed { .. } => {
                    return Err(TlsDistTokioError::MissingMandatoryFlags {
                        missing: missing_flags,
                    });
                }
            }
        }
    };

    let (connection, remainder) = handshake
        .into_connection_with_remainder()
        .expect("HandshakeComplete was observed in loop");

    let now = Instant::now();
    let (local_node_name, local_creation) =
        assigned_identity.unwrap_or_else(|| (local.node_name.clone(), local.creation()));
    build_tls_connection(
        stream,
        connection,
        peer_info,
        negotiated_flags,
        options,
        now,
        local_node_name,
        local_creation,
        remainder,
    )
}

// ---------------------------------------------------------------------------
// Acceptor dist handshake state machine (called from listener.rs)
// ---------------------------------------------------------------------------

/// Run the dist acceptor handshake over an already-established TLS stream.
///
/// The options' dynamic-name assigner is consulted when the initiator sends
/// `DFLAG_NAME_ME`; an absent assigner rejects dynamic-name peers.
pub(crate) async fn run_acceptor_dist_handshake<S>(
    mut stream: TlsStream<S>,
    local: &HandshakeIdentity,
    cookie: &str,
    accept_options: &crate::tokio::tls::TlsAcceptOptions,
    client_cert_verifier: Option<&dyn ClientCertVerifier>,
    deadline: time::Instant,
) -> Result<TlsDistConnection<S>, TlsDistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let connection_options = accept_opts_as_connect_opts(accept_options);
    let options = &connection_options;
    let dynamic_name_assigner = accept_options.dynamic_name_assigner.as_ref();
    // TLS dist uses Packet4 per inet_tls_dist.erl:367 (acceptor).
    let framing = Framing::Packet4;
    let prefix_len = framing.prefix_len();
    let mut len_buf = vec![0u8; prefix_len];
    time::timeout_at(deadline, stream.read_exact(&mut len_buf))
        .await
        .map_err(|_| TlsDistTokioError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        })?
        .map_err(TlsDistTokioError::Read)?;

    let frame_len = framing
        .decode_len(&len_buf)
        .expect("read_exact filled prefix bytes; decode_len cannot fail here");
    // Correctness-bound cap, enforced before the body allocation: the length
    // prefix is attacker-controlled and the shared state machine only sees
    // the frame after this adapter has assembled it. Mirrors the blocking
    // TLS acceptor's pre-allocation guard.
    if frame_len > MAX_HANDSHAKE_FRAME_LEN {
        return Err(TlsDistTokioError::HandshakeFrameTooLarge {
            len: frame_len,
            max: MAX_HANDSHAKE_FRAME_LEN,
        });
    }
    let mut frame_body = vec![0u8; frame_len];
    time::timeout_at(deadline, stream.read_exact(&mut frame_body))
        .await
        .map_err(|_| TlsDistTokioError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        })?
        .map_err(TlsDistTokioError::Read)?;

    // Verify the client certificate against the claimed peer node name as soon
    // as `send_name` reveals it — before emitting `status`, `challenge`, or
    // `challenge_ack` — so a rejected impostor never observes an acknowledged
    // handshake. Dynamic-name (`DFLAG_NAME_ME`) peers are verified immediately
    // after name assignment below.
    let mut cert_verified = false;
    if let (Some(verifier), Some(peer_name)) =
        (client_cert_verifier, crate::send_name_peer(&frame_body))
    {
        verify_client_cert_for_node(&stream, verifier, &peer_name)?;
        cert_verified = true;
    }

    let mut full_frame = Vec::with_capacity(prefix_len + frame_len);
    full_frame.extend_from_slice(&len_buf);
    full_frame.extend_from_slice(&frame_body);

    let mut handshake = Handshake::accept(local.clone(), cookie, framing);
    if accept_options.cookie_resolver.is_some() {
        handshake = handshake.with_deferred_accept_cookie();
    }

    // Feed the initial send_name frame.
    let events = handshake.feed_bytes(&full_frame);
    // Accumulate per-flag MissingMandatoryFlag events; the terminal
    // FlagNegotiationFailed event signals when the full set is known.
    let mut missing_flags = DFlags::from_bits(0);
    let mut pending = VecDeque::from(events);
    while let Some(event) = pending.pop_front() {
        match event {
            HandshakeEvent::WriteBytes(bytes) => {
                time::timeout_at(deadline, stream.write_all(&bytes))
                    .await
                    .map_err(|_| TlsDistTokioError::Timeout {
                        stage: TimeoutStage::AcceptHandshakeWrite,
                    })?
                    .map_err(TlsDistTokioError::Write)?;
            }
            HandshakeEvent::Closed { reason } => return Err(map_close_reason(reason)),
            HandshakeEvent::AuthFailed { stage } => {
                return Err(TlsDistTokioError::AuthFailed { stage });
            }
            HandshakeEvent::MissingMandatoryFlag { flag } => {
                missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
            }
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(TlsDistTokioError::PeerVersionTooOld { peer_supports });
            }
            HandshakeEvent::FlagNegotiationFailed { .. } => {
                return Err(TlsDistTokioError::MissingMandatoryFlags {
                    missing: missing_flags,
                });
            }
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
            HandshakeEvent::ChallengeReplyMismatch => {
                unreachable!("ChallengeReplyMismatch cannot fire from AwaitingName")
            }
            HandshakeEvent::CookieEncodingError { .. } => {
                unreachable!("CookieEncodingError cannot fire from AwaitingName")
            }
            HandshakeEvent::AcceptorUpPending { .. } => unreachable!(
                "AcceptorUpPending cannot fire on this acceptor path; \
                 mark_up_pending is not called in run_acceptor_dist_handshake"
            ),
            HandshakeEvent::WaitPending { .. } => unreachable!(
                "WaitPending cannot fire from AwaitingName; \
                 only emitted after challenge_reply on the up_pending path"
            ),
            HandshakeEvent::CookieSelection { peer } => {
                let resolver = accept_options
                    .cookie_resolver
                    .as_ref()
                    .expect("deferred cookie selection requires its admitted resolver");
                let result = time::timeout_at(deadline, resolver(peer))
                    .await
                    .map_err(|_| TlsDistTokioError::Timeout {
                        stage: TimeoutStage::CookieResolution,
                    })?;
                let failure = result.as_ref().err().copied();
                pending.extend(handshake.resolve_accept_cookie(result));
                if let Some(source) = failure {
                    return Err(TlsDistTokioError::CookieResolution { source });
                }
            }
            // DynamicPeerName fires from AwaitingName when the
            // initiator sets DFLAG_NAME_ME. The SM pauses in
            // AwaitingDynamicNameAssignment until assign_dynamic_peer is
            // called. Silently discarding the event leaves the SM permanently
            // paused and the stream.read() below blocks forever.
            HandshakeEvent::DynamicPeerName { host, .. } => {
                pending.extend(
                    handle_dynamic_peer_name_tls(
                        &mut stream,
                        &mut handshake,
                        dynamic_name_assigner,
                        client_cert_verifier,
                        &mut cert_verified,
                        host,
                        deadline,
                    )
                    .await?,
                );
            }
        }
    }

    // Continue acceptor handshake loop.
    let mut read_buf = vec![0u8; 4096];
    let mut withheld_ack: Vec<u8> = Vec::new();
    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = time::timeout_at(deadline, stream.read(&mut read_buf))
            .await
            .map_err(|_| TlsDistTokioError::Timeout {
                stage: TimeoutStage::AcceptHandshakeRead,
            })?
            .map_err(TlsDistTokioError::Read)?;

        if n == 0 {
            return Err(TlsDistTokioError::ClosedDuringHandshake {
                reason: CloseReason::Eof,
            });
        }

        let events = handshake.feed_bytes(&read_buf[..n]);
        let mut pending = VecDeque::from(events);
        while let Some(event) = pending.pop_front() {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    if !cert_verified
                        && client_cert_verifier.is_some()
                        && matches!(
                            pending.front(),
                            Some(HandshakeEvent::HandshakeComplete { .. })
                        )
                    {
                        withheld_ack.extend_from_slice(&bytes);
                    } else {
                        time::timeout_at(deadline, stream.write_all(&bytes))
                            .await
                            .map_err(|_| TlsDistTokioError::Timeout {
                                stage: TimeoutStage::AcceptHandshakeWrite,
                            })?
                            .map_err(TlsDistTokioError::Write)?;
                    }
                }
                HandshakeEvent::HandshakeComplete {
                    peer,
                    negotiated_flags,
                } => break 'hs (peer, negotiated_flags),
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(TlsDistTokioError::AuthFailed { stage });
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(TlsDistTokioError::PeerVersionTooOld { peer_supports });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
                }
                HandshakeEvent::Closed { reason } => return Err(map_close_reason(reason)),
                HandshakeEvent::StatusAlive { .. }
                | HandshakeEvent::DynamicNameProposed { .. }
                | HandshakeEvent::EarlyStatus { .. }
                | HandshakeEvent::ChallengeReplyMismatch
                | HandshakeEvent::CookieEncodingError { .. } => {}
                HandshakeEvent::FlagNegotiationFailed { .. } => {
                    return Err(TlsDistTokioError::MissingMandatoryFlags {
                        missing: missing_flags,
                    });
                }
                // AcceptorUpPending / WaitPending: unreachable on the TLS
                // acceptor path because run_acceptor_dist_handshake never
                // calls mark_up_pending, and the sans-io machine gates both
                // events behind the up_pending flag (the sans-io
                // handshake.rs continue_acceptor_after_name / challenge_reply).
                // A silent drop here would cause an indistinguishable hang if a
                // future refactor wired up_pending without updating this site.
                // Surface a typed error so the failure is loud and diagnosable
                // rather than misclassified as an InvalidConfig. Mirrors the
                // blocking TLS sibling.
                HandshakeEvent::AcceptorUpPending { .. } | HandshakeEvent::WaitPending { .. } => {
                    return Err(TlsDistTokioError::InternalInvariant {
                        detail: "AcceptorUpPending/WaitPending unreachable on TLS acceptor; \
                                 up_pending is not wired into run_acceptor_dist_handshake. \
                                 If this fires, the acceptor's pending-resolution path \
                                 needs to be implemented (see the plaintext tokio handshake for the pattern).",
                    });
                }
                HandshakeEvent::CookieSelection { peer } => {
                    let resolver = accept_options
                        .cookie_resolver
                        .as_ref()
                        .expect("deferred cookie selection requires its admitted resolver");
                    let result =
                        time::timeout_at(deadline, resolver(peer))
                            .await
                            .map_err(|_| TlsDistTokioError::Timeout {
                                stage: TimeoutStage::CookieResolution,
                            })?;
                    let failure = result.as_ref().err().copied();
                    pending.extend(handshake.resolve_accept_cookie(result));
                    if let Some(source) = failure {
                        return Err(TlsDistTokioError::CookieResolution { source });
                    }
                }
                HandshakeEvent::DynamicPeerName { host, .. } => {
                    pending.extend(
                        handle_dynamic_peer_name_tls(
                            &mut stream,
                            &mut handshake,
                            dynamic_name_assigner,
                            client_cert_verifier,
                            &mut cert_verified,
                            host,
                            deadline,
                        )
                        .await?,
                    );
                }
            }
        }
    };

    if !cert_verified && let Some(verifier) = client_cert_verifier {
        verify_client_cert_for_node(&stream, verifier, &peer_info.name)?;
    }
    if !withheld_ack.is_empty() {
        time::timeout_at(deadline, stream.write_all(&withheld_ack))
            .await
            .map_err(|_| TlsDistTokioError::Timeout {
                stage: TimeoutStage::AcceptHandshakeWrite,
            })?
            .map_err(TlsDistTokioError::Write)?;
    }

    let (connection, remainder) = handshake
        .into_connection_with_remainder()
        .expect("HandshakeComplete was observed in loop");

    let now = Instant::now();
    build_tls_connection(
        stream,
        connection,
        peer_info,
        negotiated_flags,
        options,
        now,
        local.node_name.clone(),
        local.creation(),
        remainder,
    )
}

fn verify_client_cert_for_node<S>(
    stream: &TlsStream<S>,
    verifier: &dyn ClientCertVerifier,
    peer_node: &NodeName,
) -> Result<(), TlsDistTokioError> {
    let certificates = peer_certificates(stream).ok_or_else(|| {
        TlsDistTokioError::TlsCertVerification(crate::tokio::tls::config::VerifyError::new(
            "mutual TLS completed without a retained client certificate",
        ))
    })?;
    let (peer_cert, intermediates) = certificates.split_first().ok_or_else(|| {
        TlsDistTokioError::TlsCertVerification(crate::tokio::tls::config::VerifyError::new(
            "mutual TLS retained an empty client certificate chain",
        ))
    })?;
    crate::tokio::tls::verifier::call_client_hook_catching_panic(
        verifier,
        peer_cert,
        intermediates,
        peer_node,
    )
    .map_err(TlsDistTokioError::TlsCertVerification)
}

fn peer_certificates<S>(
    stream: &TlsStream<S>,
) -> Option<&[rustls::pki_types::CertificateDer<'static>]> {
    match stream {
        TlsStream::Client(stream) => stream.get_ref().1.peer_certificates(),
        TlsStream::Server(stream) => stream.get_ref().1.peer_certificates(),
    }
}

// ---------------------------------------------------------------------------
// Build TlsDistConnection
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_tls_connection<S>(
    stream: TlsStream<S>,
    connection: Connection,
    peer_info: PeerInfo,
    negotiated_flags: DFlags,
    options: &TlsConnectOptions,
    now: Instant,
    local_node_name: NodeName,
    local_creation: u32,
    remainder: Vec<u8>,
) -> Result<TlsDistConnection<S>, TlsDistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // Extract TLS-specific snapshot before moving the stream.
    let tls_version = get_tls_version(&stream)
        .expect("TLS version invariant: connection only built after handshake completes");
    let cipher_suite = get_cipher_suite(&stream)
        .expect("cipher suite invariant: connection only built after handshake completes");

    if !crate::tokio::options::is_representable_deadline(now, options.net_ticktime) {
        return Err(TlsDistTokioError::InvalidConfig {
            reason: "net_ticktime is too large to represent as a deadline instant",
        });
    }

    let mut state = TlsDistState::new(
        connection,
        peer_info,
        negotiated_flags,
        options.net_ticktime,
        options.tick_intensity,
        options.tick_interval(),
        options.max_pending_writes_bytes,
        options.backpressure_warn_pct,
        options.backpressure_recover_pct,
        now,
        local_node_name,
        local_creation,
    );

    // Feed any bytes the peer pipelined after the final handshake frame.
    if !remainder.is_empty() {
        let events = state.feed_bytes(&remainder);
        for event in events {
            if let crate::DistEvent::BadFrame { source } = event {
                return Err(state.signal_bad_frame(source));
            }
            state.event_queue.push_back(event);
        }
    }

    Ok(TlsDistConnection {
        tls_stream: Some(stream),
        state,
        tls_version,
        cipher_suite,
    })
}

// ---------------------------------------------------------------------------
// Wire helpers
// ---------------------------------------------------------------------------

pub(crate) fn map_close_reason(reason: CloseReason) -> TlsDistTokioError {
    use crate::DistError;
    if let CloseReason::ProtocolError(ref err) = reason {
        match err.as_ref() {
            DistError::PeerStatusNok => return TlsDistTokioError::PeerStatusNok,
            DistError::PeerStatusNotAllowed => return TlsDistTokioError::PeerStatusNotAllowed,
            DistError::MandatoryFlagsMissing { missing } => {
                return TlsDistTokioError::MissingMandatoryFlags { missing: *missing };
            }
            DistError::ConnectionAliveDeclined => {
                return TlsDistTokioError::ConnectionAliveDeclined;
            }
            DistError::HandshakeFrameTooLarge { len, max } => {
                return TlsDistTokioError::HandshakeFrameTooLarge {
                    len: *len,
                    max: *max,
                };
            }
            DistError::PeerAbortedAlive => return TlsDistTokioError::PeerAbortedAlive,
            DistError::BadAliveReply { got } => {
                return TlsDistTokioError::BadAliveReply { got: got.clone() };
            }
            _ => {}
        }
    }
    TlsDistTokioError::ClosedDuringHandshake { reason }
}

fn get_tls_version<S>(stream: &TlsStream<S>) -> Option<rustls::ProtocolVersion>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match stream {
        TlsStream::Client(s) => s.get_ref().1.protocol_version(),
        TlsStream::Server(s) => s.get_ref().1.protocol_version(),
    }
}

fn get_cipher_suite<S>(stream: &TlsStream<S>) -> Option<rustls::SupportedCipherSuite>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match stream {
        TlsStream::Client(s) => s.get_ref().1.negotiated_cipher_suite(),
        TlsStream::Server(s) => s.get_ref().1.negotiated_cipher_suite(),
    }
}

/// A `TlsConnectOptions` built from `AcceptOptions` for the shared
/// `build_tls_connection` call on the acceptor path.
///
/// `alive_resolution` is set to `Decline` on the acceptor path: the
/// simultaneous-connect `StatusAlive` event is initiator-only and can never
/// fire here, so the value does not matter in practice.
pub(crate) fn accept_opts_as_connect_opts(
    accept_opts: &crate::tokio::tls::listener::TlsAcceptOptions,
) -> TlsConnectOptions {
    TlsConnectOptions {
        epmd_address: accept_opts.epmd_address,
        connect_timeout: accept_opts.handshake_timeout,
        handshake_timeout: accept_opts.handshake_timeout,
        net_ticktime: accept_opts.net_ticktime,
        tick_intensity: accept_opts.tick_intensity,
        max_pending_writes_bytes: accept_opts.max_pending_writes_bytes,
        backpressure_warn_pct: accept_opts.backpressure_warn_pct,
        backpressure_recover_pct: accept_opts.backpressure_recover_pct,
        tls: crate::tokio::tls::config::TlsConfig {
            mode: crate::tokio::tls::config::TlsClientMode::Insecure,
            server_name_override: None,
            allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
            require_ocsp_staple: false,
        },
        alive_resolution: AliveResolution::Decline,
        dynamic_name_admission: None,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Assign a dynamic name to a connecting `DFLAG_NAME_ME` peer.
///
/// Called from both event loops in `run_acceptor_dist_handshake` when the
/// sans-io `Handshake` emits `HandshakeEvent::DynamicPeerName { host }` and
/// enters the `AwaitingDynamicNameAssignment` pause state. The SM will not
/// advance (`feed_bytes` produces no events) until
/// `handshake.assign_dynamic_peer(name, creation)` is called.
///
/// If no `dynamic_name_assigner` is configured or it returns `None`, sends a
/// `not_allowed` status frame (Packet4 framing) and returns
/// `Err(DynamicPeerNameNotAllowed)`.
///
/// Reference: `dist_util.erl:recv_name/1` DFLAG_NAME_ME handling,
/// `dist_util.erl:1246-1270`. Mirrors `handle_dynamic_peer_name_tls` in
/// [`crate::blocking::tls::handshake`].
async fn handle_dynamic_peer_name_tls<S>(
    stream: &mut TlsStream<S>,
    handshake: &mut crate::Handshake,
    assigner: Option<&DynamicNameAssigner>,
    client_cert_verifier: Option<&dyn ClientCertVerifier>,
    cert_verified: &mut bool,
    host: String,
    deadline: time::Instant,
) -> Result<Vec<HandshakeEvent>, TlsDistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Some(assigner) = assigner else {
        // No assigner: reject with not_allowed status (Packet4 framing),
        // bounded so a stalled peer cannot hold the acceptor open.
        let frame = encode_not_allowed_frame();
        let _ = time::timeout_at(deadline, stream.write_all(&frame)).await;
        return Err(TlsDistTokioError::DynamicPeerNameNotAllowed);
    };
    let Some((name, creation)) = assigner(&host) else {
        let frame = encode_not_allowed_frame();
        let _ = time::timeout_at(deadline, stream.write_all(&frame)).await;
        return Err(TlsDistTokioError::DynamicPeerNameNotAllowed);
    };

    if let Some(verifier) = client_cert_verifier {
        verify_client_cert_for_node(stream, verifier, &name)?;
        *cert_verified = true;
    }

    Ok(handshake.assign_dynamic_peer(name, creation))
}

/// Encode a dist-handshake `not_allowed` status frame using Packet4
/// (4-byte big-endian length prefix): `[len:4][b's']b"not_allowed"`.
///
/// TLS dist uses `{packet, 4}` throughout (`inet_tls_dist.erl:367` acceptor,
/// `:657` initiator), so the status frame prefix must be 4 bytes.
fn encode_not_allowed_frame() -> Vec<u8> {
    // Status frame body: b's' followed by the status string.
    let status = b"snot_allowed";
    let mut frame = Vec::with_capacity(4 + status.len());
    let len = status.len() as u32;
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(status);
    frame
}
