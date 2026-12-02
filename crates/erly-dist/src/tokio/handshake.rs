//! Async dist handshake driver.
//!
//! Drives the sans-io `Handshake` state machine from [`crate`] over
//! any `S: AsyncRead + AsyncWrite + Unpin + Send`. Plain TCP
//! (`S = TcpStream`) is the default stream type for both the outbound
//! [`connect`] path and the inbound (via [`DistListener`]) paths. Tests
//! and downstream wrappers can substitute an in-memory duplex pipe or a
//! fault-injecting wrapper as `S` via [`connect_with_stream`] /
//! [`accept_with_stream`].
//!
//! [`connect`]: crate::tokio::connect
//! [`DistListener`]: crate::tokio::DistListener
//! [`connect_with_stream`]: crate::tokio::connect_with_stream
//! [`accept_with_stream`]: crate::tokio::accept_with_stream

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::Instant;

use ::tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use ::tokio::net::TcpStream;
use ::tokio::time;

use crate::{
    CloseReason, Connection, DFlags, Framing, Handshake, HandshakeEvent, HandshakeIdentity,
    PeerInfo,
};
use erly_epmd::tokio::{
    EpmdClient, EpmdTokioError, PortResponse, TimeoutStage as EpmdTimeoutStage,
};
use erly_symbols::NodeName;

use crate::tokio::connection::DistConnection;
use crate::tokio::error::DistTokioError;
use crate::tokio::events::TimeoutStage;
use crate::tokio::options::{AcceptDecision, AcceptOptions, AliveResolution, ConnectOptions};
use crate::tokio::transport::AsyncDistState;

#[derive(Debug, Clone, Copy)]
enum AcceptorMode {
    Normal,
    AllowSimultaneous,
    UpPending,
}

// ---------------------------------------------------------------------------
// map_close_reason
// ---------------------------------------------------------------------------

/// Map a `CloseReason` from a handshake `Closed` event to a `DistTokioError`.
pub(crate) fn map_close_reason(reason: CloseReason) -> DistTokioError {
    use crate::DistError;
    if let CloseReason::ProtocolError(ref err) = reason {
        match err.as_ref() {
            DistError::PeerStatusNok => return DistTokioError::PeerStatusNok,
            DistError::PeerStatusNotAllowed => return DistTokioError::PeerStatusNotAllowed,
            DistError::ConnectionAliveDeclined => return DistTokioError::ConnectionAliveDeclined,
            DistError::HandshakeFrameTooLarge { len, max } => {
                return DistTokioError::HandshakeFrameTooLarge {
                    len: *len,
                    max: *max,
                };
            }
            DistError::PeerAbortedAlive => return DistTokioError::PeerAbortedAlive,
            DistError::BadAliveReply { got } => {
                return DistTokioError::BadAliveReply { got: got.clone() };
            }
            _ => {}
        }
    }
    DistTokioError::ClosedDuringHandshake { reason }
}

// ---------------------------------------------------------------------------
// connect
// ---------------------------------------------------------------------------

/// Establish an async Erlang distribution connection to `peer`.
///
/// Performs in order:
/// 1. EPMD `port_please` lookup via `erly_epmd::tokio`.
/// 2. Async TCP connect with `options.connect_timeout`.
/// 3. Full initiator dist handshake with `options.handshake_timeout`.
///
/// Returns a fully-established [`DistConnection<TcpStream>`].
pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection<TcpStream>, DistTokioError> {
    options.validate()?;

    // Step 1: EPMD lookup.
    let epmd = EpmdClient::new(options.epmd_address);
    let port_response = time::timeout(options.connect_timeout, epmd.port_please(peer.name()))
        .await
        .map_err(|_| {
            DistTokioError::EpmdLookup(EpmdTokioError::Timeout {
                stage: EpmdTimeoutStage::Read,
            })
        })?
        .map_err(DistTokioError::EpmdLookup)?;

    let node_reg = match port_response {
        PortResponse::Found(reg) => reg,
        PortResponse::NotFound { .. } => {
            return Err(DistTokioError::PeerNotRegistered {
                name: peer.to_string(),
            });
        }
    };

    let peer_port = node_reg.port;

    // Step 2: TCP connect.
    let peer_addr: SocketAddr = match format!("{}:{}", peer.host(), peer_port).parse() {
        Ok(addr) => addr,
        Err(_) => {
            // Family-pinned like OTP: `inet_tcp_dist` resolves through
            // `erl_epmd:address_please(Name, Host, inet)` (`inet_tcp:family()`
            // is `inet`), so a host whose unspecified-family lookup returns an
            // IPv6 (possibly link-local) address first must still connect over
            // IPv4. Resolve through Tokio so hostname lookup does not block an
            // executor worker.
            let mut addrs = time::timeout(
                options.connect_timeout,
                ::tokio::net::lookup_host((peer.host(), peer_port)),
            )
            .await
            .map_err(|_| DistTokioError::ResolveTimeout {
                host: peer.host().to_owned(),
                port: peer_port,
            })?
            .map_err(|source| DistTokioError::Resolve {
                host: peer.host().to_owned(),
                port: peer_port,
                source,
            })?;

            addrs
                .find(SocketAddr::is_ipv4)
                .ok_or_else(|| DistTokioError::Resolve {
                    host: peer.host().to_owned(),
                    port: peer_port,
                    source: std::io::Error::new(
                        std::io::ErrorKind::AddrNotAvailable,
                        format!("no IPv4 address found for {}:{}", peer.host(), peer_port),
                    ),
                })?
        }
    };

    let stream = time::timeout(options.connect_timeout, TcpStream::connect(peer_addr))
        .await
        .map_err(|_| DistTokioError::Timeout {
            stage: TimeoutStage::Connect,
        })?
        .map_err(|e| DistTokioError::Connect {
            addr: peer_addr,
            source: e,
        })?;

    // OTP forces TCP_NODELAY on every distribution socket
    // (`inet_tcp_dist.erl:110-115`, `f_setopts_pre_nodeup`) and treats the
    // failure as fatal -- `dist_util.erl:542` shuts the connection down with
    // `{f_setopts_pre_nodeup_failed, Error}`. We do the same: a dist socket
    // left under Nagle coalesces small frames into the delayed-ACK window,
    // which is exactly the latency this adapter exists to avoid.
    // TCP-specific: applied here before the stream enters the generic
    // handshake driver, which is parameterised over `S: AsyncRead +
    // AsyncWrite + Unpin + Send`.
    stream
        .set_nodelay(true)
        .map_err(|source| DistTokioError::SocketOption {
            option: "nodelay",
            source,
        })?;

    // Step 3: async handshake.
    run_handshake(stream, local, peer, cookie, options, 0).await
}

/// Drive the initiator dist handshake over an arbitrary stream.
///
/// This is the public seam for callers that need a non-TCP transport: an
/// in-memory `tokio::io::DuplexStream` (see `tests/in_memory_transport.rs`),
/// a fault-injecting or recording wrapper, or a future QUIC stream. The
/// caller is responsible for any transport-specific setup (e.g. `TCP_NODELAY`
/// for `TcpStream`, which the [`connect`](crate::tokio::connect) and
/// [`connect_at`](crate::tokio::connect_at) constructors apply for plain TCP).
///
/// Marks `#[doc(hidden)]` because the surface is aimed at test rigs and
/// advanced integrations; production callers should use
/// [`connect`](crate::tokio::connect) / [`connect_at`](crate::tokio::connect_at), which
/// handle the EPMD lookup and TCP setup.
#[doc(hidden)]
pub async fn connect_with_stream<S>(
    stream: S,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection<S>, DistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    options.validate()?;
    run_handshake(stream, local, peer, cookie, options, 0).await
}

/// Drive the acceptor dist handshake over an arbitrary stream.
///
/// Companion to [`connect_with_stream`]: the listener side, taking an
/// already-accepted stream. The caller is responsible for any
/// transport-specific setup on the stream before handing it over.
///
/// Like [`connect_with_stream`], the options are validated before the
/// stream is transferred to the handshake: the shared connection state is
/// built from these fields on completion, and an invalid divisor there
/// would reach unchecked arithmetic instead of this typed error.
#[doc(hidden)]
pub async fn accept_with_stream<S>(
    stream: S,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    accept_predicate: &(dyn Fn(&NodeName) -> AcceptDecision + Send + Sync),
) -> Result<DistConnection<S>, DistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    options.validate()?;
    run_acceptor_handshake(stream, local, cookie, options, accept_predicate).await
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
    options: &ConnectOptions,
) -> Result<DistConnection<TcpStream>, DistTokioError> {
    options.validate()?;

    let stream = time::timeout(options.connect_timeout, TcpStream::connect(addr))
        .await
        .map_err(|_| DistTokioError::Timeout {
            stage: TimeoutStage::Connect,
        })?
        .map_err(|e| DistTokioError::Connect { addr, source: e })?;

    // TCP_NODELAY, fatal on failure; see `connect` above.
    stream
        .set_nodelay(true)
        .map_err(|source| DistTokioError::SocketOption {
            option: "nodelay",
            source,
        })?;
    run_handshake(stream, local, peer, cookie, options, 0).await
}

// ---------------------------------------------------------------------------
// Initiator handshake state machine
// ---------------------------------------------------------------------------

async fn run_handshake<S>(
    mut stream: S,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
    peer_creation_hint: u32,
) -> Result<DistConnection<S>, DistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let deadline = crate::tokio::options::saturating_tokio_deadline(
        time::Instant::now(),
        options.handshake_timeout,
    );

    let (mut handshake, initial_bytes) = Handshake::initiate(
        local.clone(),
        peer.clone(),
        cookie,
        peer_creation_hint,
        Framing::Packet2,
    );

    // Write the initial send_name frame.
    time::timeout_at(deadline, stream.write_all(&initial_bytes))
        .await
        .map_err(|_| DistTokioError::Timeout {
            stage: TimeoutStage::HandshakeWrite,
        })?
        .map_err(DistTokioError::Write)?;

    let mut read_buf = vec![0u8; 4096];
    let mut assigned_identity: Option<(NodeName, u32)> = None;
    // Accumulate per-flag MissingMandatoryFlag events; the terminal
    // FlagNegotiationFailed event signals when the full set is known.
    // OTP accumulates all missing flags before reporting (dist_util.erl
    // check_mandatory/3); we mirror that by ORing each flag here and
    // returning the full set at the terminal event.
    let mut missing_flags = DFlags::from_bits(0);

    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = time::timeout_at(deadline, stream.read(&mut read_buf))
            .await
            .map_err(|_| DistTokioError::Timeout {
                stage: TimeoutStage::HandshakeRead,
            })?
            .map_err(DistTokioError::Read)?;

        if n == 0 {
            return Err(DistTokioError::ClosedDuringHandshake {
                reason: CloseReason::Eof,
            });
        }

        let mut events: VecDeque<_> = handshake.feed_bytes(&read_buf[..n]).into();
        while let Some(event) = events.pop_front() {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    time::timeout_at(deadline, stream.write_all(&bytes))
                        .await
                        .map_err(|_| DistTokioError::Timeout {
                            stage: TimeoutStage::HandshakeWrite,
                        })?
                        .map_err(DistTokioError::Write)?;
                }
                HandshakeEvent::HandshakeComplete {
                    peer,
                    negotiated_flags,
                } => break 'hs (peer, negotiated_flags),
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(DistTokioError::AuthFailed { stage });
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(DistTokioError::PeerVersionTooOld { peer_supports });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(map_close_reason(reason));
                }
                HandshakeEvent::StatusAlive { .. } => {
                    let accept = matches!(options.alive_resolution, AliveResolution::Replace);
                    let resolve_events = handshake.resolve_alive(accept);
                    for rev in resolve_events {
                        match rev {
                            HandshakeEvent::WriteBytes(bytes) => {
                                time::timeout_at(deadline, stream.write_all(&bytes))
                                    .await
                                    .map_err(|_| DistTokioError::Timeout {
                                        stage: TimeoutStage::HandshakeWrite,
                                    })?
                                    .map_err(DistTokioError::Write)?;
                            }
                            HandshakeEvent::Closed { reason } => {
                                return Err(map_close_reason(reason));
                            }
                            other => unreachable!(
                                "resolve_alive cannot emit {other:?}; \
                                 sans-io contract: only WriteBytes"
                            ),
                        }
                    }
                    if !accept {
                        return Err(DistTokioError::ConnectionAliveDeclined);
                    }
                }
                HandshakeEvent::DynamicNameProposed { name, creation } => {
                    if let Some(admit) = options.dynamic_name_admission.as_ref()
                        && let Err(source) = admit(&name, creation)
                    {
                        let rejection_events = handshake.resolve_dynamic_name(false);
                        debug_assert!(rejection_events.is_empty());
                        return Err(DistTokioError::DynamicNameRejected {
                            name,
                            creation,
                            source,
                        });
                    }
                    assigned_identity = Some((name, creation));
                    events.extend(handshake.resolve_dynamic_name(true));
                }
                HandshakeEvent::EarlyStatus { .. } => {}
                HandshakeEvent::ChallengeReplyMismatch => {}
                HandshakeEvent::CookieEncodingError { .. } => {}
                HandshakeEvent::FlagNegotiationFailed { .. } => {
                    return Err(DistTokioError::MissingMandatoryFlags {
                        missing: missing_flags,
                    });
                }
                HandshakeEvent::AcceptorUpPending { .. } => {}
                HandshakeEvent::WaitPending { .. } => {}
                HandshakeEvent::DynamicPeerName { .. } => {}
                HandshakeEvent::CookieSelection { .. } => {
                    unreachable!("the initiator never requests an acceptor cookie selection")
                }
            }
        }
    };

    let (connection, remainder) = handshake
        .into_connection_with_remainder()
        .expect("HandshakeComplete was observed");

    let now = Instant::now();
    let (local_node_name, local_creation) =
        assigned_identity.unwrap_or_else(|| (local.node_name.clone(), local.creation()));

    build_dist_connection(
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
    .await
}

// ---------------------------------------------------------------------------
// Acceptor handshake state machine
// ---------------------------------------------------------------------------

/// Run the acceptor handshake on an already-accepted stream.
///
/// The stream can be any `S: AsyncRead + AsyncWrite + Unpin + Send`; the
/// listener's accept path hands in a `TcpStream` and is responsible for any
/// TCP-specific setup (e.g. `TCP_NODELAY`) before calling this driver.
pub(crate) async fn run_acceptor_handshake<S>(
    mut stream: S,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    accept_predicate: &(dyn Fn(&NodeName) -> AcceptDecision + Send + Sync),
) -> Result<DistConnection<S>, DistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let deadline = crate::tokio::options::saturating_tokio_deadline(
        time::Instant::now(),
        options.handshake_timeout,
    );

    // Read the send_name frame: 2-byte length prefix + body.
    let mut len_buf = [0u8; 2];
    time::timeout_at(deadline, stream.read_exact(&mut len_buf))
        .await
        .map_err(|_| DistTokioError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        })?
        .map_err(DistTokioError::Read)?;

    let frame_len = u16::from_be_bytes(len_buf) as usize;
    let mut frame_body = vec![0u8; frame_len];
    time::timeout_at(deadline, stream.read_exact(&mut frame_body))
        .await
        .map_err(|_| DistTokioError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        })?
        .map_err(DistTokioError::Read)?;

    let peer_name_parsed = crate::send_name_peer(&frame_body);

    let decision = match &peer_name_parsed {
        Some(name) => accept_predicate(name),
        None => AcceptDecision::Accept,
    };

    match decision {
        AcceptDecision::Accept => {
            let mut full_frame = Vec::with_capacity(2 + frame_len);
            full_frame.extend_from_slice(&len_buf);
            full_frame.extend_from_slice(&frame_body);
            run_acceptor_state_machine(
                stream,
                local,
                cookie,
                options,
                &full_frame,
                AcceptorMode::Normal,
                accept_predicate,
                deadline,
            )
            .await
        }
        AcceptDecision::AllowSimultaneous => {
            let mut full_frame = Vec::with_capacity(2 + frame_len);
            full_frame.extend_from_slice(&len_buf);
            full_frame.extend_from_slice(&frame_body);
            run_acceptor_state_machine(
                stream,
                local,
                cookie,
                options,
                &full_frame,
                AcceptorMode::AllowSimultaneous,
                accept_predicate,
                deadline,
            )
            .await
        }
        AcceptDecision::Refuse => {
            let status_frame = encode_status_frame(b"nok");
            write_refusal_bounded(&mut stream, &status_frame, deadline).await;
            Err(DistTokioError::AcceptRefused {
                peer: peer_name_parsed,
                decision: AcceptDecision::Refuse,
            })
        }
        AcceptDecision::NotAllowed => {
            let status_frame = encode_status_frame(b"not_allowed");
            write_refusal_bounded(&mut stream, &status_frame, deadline).await;
            Err(DistTokioError::AcceptRefused {
                peer: peer_name_parsed,
                decision: AcceptDecision::NotAllowed,
            })
        }
        AcceptDecision::UpPending => {
            let mut full_frame = Vec::with_capacity(2 + frame_len);
            full_frame.extend_from_slice(&len_buf);
            full_frame.extend_from_slice(&frame_body);
            run_acceptor_state_machine(
                stream,
                local,
                cookie,
                options,
                &full_frame,
                AcceptorMode::UpPending,
                accept_predicate,
                deadline,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_acceptor_state_machine<S>(
    mut stream: S,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    initial_bytes: &[u8],
    mode: AcceptorMode,
    accept_predicate: &(dyn Fn(&NodeName) -> AcceptDecision + Send + Sync),
    deadline: time::Instant,
) -> Result<DistConnection<S>, DistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut handshake = Handshake::accept(local.clone(), cookie, Framing::Packet2);
    if options.cookie_resolver.is_some() {
        handshake = handshake.with_deferred_accept_cookie();
    }
    match mode {
        AcceptorMode::Normal => {}
        AcceptorMode::AllowSimultaneous => handshake.mark_allow_simultaneous(),
        AcceptorMode::UpPending => handshake.mark_up_pending(),
    }

    let events = handshake.feed_bytes(initial_bytes);
    // Accumulate per-flag MissingMandatoryFlag events; the terminal
    // FlagNegotiationFailed event signals when the full set is known.
    let mut missing_flags = DFlags::from_bits(0);
    if let Some(done) = dispatch_acceptor_events(
        &mut stream,
        &mut handshake,
        options,
        accept_predicate,
        events,
        &mut missing_flags,
        deadline,
    )
    .await?
    {
        return finish_acceptor_handshake(stream, handshake, done, local, options).await;
    }

    let mut read_buf = vec![0u8; 4096];
    // Accumulate per-flag MissingMandatoryFlag events across reads; the
    // terminal FlagNegotiationFailed event signals when the full set is known.
    let mut missing_flags = DFlags::from_bits(0);
    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = time::timeout_at(deadline, stream.read(&mut read_buf))
            .await
            .map_err(|_| DistTokioError::Timeout {
                stage: TimeoutStage::AcceptHandshakeRead,
            })?
            .map_err(DistTokioError::Read)?;

        if n == 0 {
            return Err(DistTokioError::ClosedDuringHandshake {
                reason: CloseReason::Eof,
            });
        }

        let events = handshake.feed_bytes(&read_buf[..n]);
        if let Some(done) = dispatch_acceptor_events(
            &mut stream,
            &mut handshake,
            options,
            accept_predicate,
            events,
            &mut missing_flags,
            deadline,
        )
        .await?
        {
            break 'hs done;
        }
    };

    finish_acceptor_handshake(
        stream,
        handshake,
        (peer_info, negotiated_flags),
        local,
        options,
    )
    .await
}

/// Write a best-effort refusal status frame, bounded by the handshake
/// deadline.
///
/// A refused connection is being torn down; the write must never hold the
/// acceptor hostage on a transport that never completes it, so unlike the
/// ordinary handshake writes above there is no typed failure to report --
/// past the bound the refusal simply proceeds without the notification.
async fn write_refusal_bounded<S>(stream: &mut S, status_frame: &[u8], deadline: time::Instant)
where
    S: AsyncWrite + Unpin,
{
    let _ = time::timeout_at(deadline, stream.write_all(status_frame)).await;
}

async fn dispatch_acceptor_events<S>(
    stream: &mut S,
    handshake: &mut Handshake,
    options: &AcceptOptions,
    accept_predicate: &(dyn Fn(&NodeName) -> AcceptDecision + Send + Sync),
    events: Vec<HandshakeEvent>,
    missing_flags: &mut DFlags,
    deadline: time::Instant,
) -> Result<Option<(PeerInfo, DFlags)>, DistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut pending = VecDeque::from(events);
    while let Some(event) = pending.pop_front() {
        match event {
            HandshakeEvent::WriteBytes(bytes) => {
                time::timeout_at(deadline, stream.write_all(&bytes))
                    .await
                    .map_err(|_| DistTokioError::Timeout {
                        stage: TimeoutStage::AcceptHandshakeWrite,
                    })?
                    .map_err(DistTokioError::Write)?;
            }
            HandshakeEvent::HandshakeComplete {
                peer,
                negotiated_flags,
            } => return Ok(Some((peer, negotiated_flags))),
            HandshakeEvent::AuthFailed { stage } => {
                return Err(DistTokioError::AuthFailed { stage });
            }
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(DistTokioError::PeerVersionTooOld { peer_supports });
            }
            HandshakeEvent::MissingMandatoryFlag { flag } => {
                *missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
            }
            HandshakeEvent::Closed { reason } => return Err(map_close_reason(reason)),
            HandshakeEvent::CookieSelection { peer } => {
                let resolver = options
                    .cookie_resolver
                    .as_ref()
                    .expect("deferred cookie selection requires its admitted resolver");
                let result = time::timeout_at(deadline, resolver(peer))
                    .await
                    .map_err(|_| DistTokioError::Timeout {
                        stage: TimeoutStage::CookieResolution,
                    })?;
                let failure = result.as_ref().err().copied();
                pending.extend(handshake.resolve_accept_cookie(result));
                if let Some(source) = failure {
                    return Err(DistTokioError::CookieResolution { source });
                }
            }
            HandshakeEvent::DynamicPeerName { host, .. } => {
                let Some(assigner) = options.dynamic_name_assigner.as_ref() else {
                    let status_frame = encode_status_frame(b"not_allowed");
                    write_refusal_bounded(stream, &status_frame, deadline).await;
                    return Err(DistTokioError::PeerStatusNotAllowed);
                };
                let Some((name, creation)) = assigner(&host) else {
                    let status_frame = encode_status_frame(b"not_allowed");
                    write_refusal_bounded(stream, &status_frame, deadline).await;
                    return Err(DistTokioError::PeerStatusNotAllowed);
                };
                let decision = accept_predicate(&name);
                if !matches!(decision, AcceptDecision::Accept) {
                    let status_frame = encode_status_frame(b"not_allowed");
                    write_refusal_bounded(stream, &status_frame, deadline).await;
                    return Err(DistTokioError::AcceptRefused {
                        peer: Some(name),
                        decision,
                    });
                }
                pending.extend(handshake.assign_dynamic_peer(name, creation));
            }
            HandshakeEvent::WaitPending { peer_name } => {
                if let Some(resolver) = options.wait_pending_resolver.as_ref() {
                    time::timeout_at(deadline, resolver(peer_name))
                        .await
                        .map_err(|_| DistTokioError::Timeout {
                            stage: TimeoutStage::AcceptHandshakeWrite,
                        })?
                        .map_err(|source| DistTokioError::WaitPendingRejected { source })?;
                }
                pending.extend(handshake.resolve_pending());
            }
            HandshakeEvent::FlagNegotiationFailed { .. } => {
                return Err(DistTokioError::MissingMandatoryFlags {
                    missing: *missing_flags,
                });
            }
            HandshakeEvent::AcceptorUpPending { .. }
            | HandshakeEvent::StatusAlive { .. }
            | HandshakeEvent::DynamicNameProposed { .. }
            | HandshakeEvent::EarlyStatus { .. }
            | HandshakeEvent::ChallengeReplyMismatch
            | HandshakeEvent::CookieEncodingError { .. } => {}
        }
    }
    Ok(None)
}

async fn finish_acceptor_handshake<S>(
    stream: S,
    handshake: Handshake,
    (peer_info, negotiated_flags): (PeerInfo, DFlags),
    local: &HandshakeIdentity,
    options: &AcceptOptions,
) -> Result<DistConnection<S>, DistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (connection, remainder) = handshake
        .into_connection_with_remainder()
        .expect("HandshakeComplete was observed");

    let now = Instant::now();
    // For the acceptor path, use the accept options to build a ConnectOptions-like view.
    let connect_options = options.as_connect_options();
    build_dist_connection(
        stream,
        connection,
        peer_info,
        negotiated_flags,
        &connect_options,
        now,
        local.node_name.clone(),
        local.creation(),
        remainder,
    )
    .await
}

// ---------------------------------------------------------------------------
// Build DistConnection
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn build_dist_connection<S>(
    stream: S,
    connection: Connection,
    peer_info: PeerInfo,
    negotiated_flags: DFlags,
    options: &ConnectOptions,
    now: Instant,
    local_node_name: NodeName,
    local_creation: u32,
    remainder: Vec<u8>,
) -> Result<DistConnection<S>, DistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    if !crate::tokio::options::is_representable_deadline(now, options.net_ticktime) {
        return Err(DistTokioError::InvalidConfig {
            reason: "net_ticktime is too large to represent as a deadline instant",
        });
    }

    let mut state = AsyncDistState::new(
        connection,
        peer_info,
        negotiated_flags,
        options,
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

    Ok(DistConnection {
        socket: Some(stream),
        state,
    })
}

// ---------------------------------------------------------------------------
// Wire helpers
// ---------------------------------------------------------------------------

/// Encode a status frame (`\x00\x01s` + status_bytes).
fn encode_status_frame(status: &[u8]) -> Vec<u8> {
    // Packet2 framing: 2-byte big-endian length + tag `'s'` + status bytes.
    let body_len = 1 + status.len(); // 's' tag + status
    let mut frame = Vec::with_capacity(2 + body_len);
    frame.extend_from_slice(&(body_len as u16).to_be_bytes());
    frame.push(b's');
    frame.extend_from_slice(status);
    frame
}

/// Adapter that projects `AcceptOptions` to a `ConnectOptions`-shaped view
/// for the shared `build_dist_connection` call.
impl AcceptOptions {
    pub(crate) fn as_connect_options(&self) -> ConnectOptions {
        ConnectOptions {
            epmd_address: self.epmd_address,
            connect_timeout: self.handshake_timeout,
            handshake_timeout: self.handshake_timeout,
            net_ticktime: self.net_ticktime,
            tick_intensity: self.tick_intensity,
            max_pending_writes_bytes: self.max_pending_writes_bytes,
            backpressure_warn_pct: self.backpressure_warn_pct,
            backpressure_recover_pct: self.backpressure_recover_pct,
            alive_resolution: AliveResolution::Decline,
            dynamic_name_admission: None,
        }
    }
}

#[cfg(test)]
mod refusal_write_tests {
    //! The refusal status write is best-effort but bounded: a transport that
    //! never completes the write must not hold the acceptor past its
    //! handshake budget.

    use super::*;
    use crate::HandshakeRole;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use std::time::Duration;

    /// A writer whose futures never resolve.
    struct StalledWriter;

    impl AsyncWrite for StalledWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Pending
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Pending
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Pending
        }
    }

    impl AsyncRead for StalledWriter {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ::tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Poll::Pending
        }
    }

    #[tokio::test]
    async fn refusal_write_is_bounded_by_the_handshake_timeout() {
        let started = Instant::now();
        let frame = encode_status_frame(b"nok");
        write_refusal_bounded(
            &mut StalledWriter,
            &frame,
            time::Instant::now() + std::time::Duration::from_millis(50),
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the refusal write must return at the handshake bound, not park forever"
        );
    }

    #[tokio::test]
    async fn wait_pending_resolver_is_bounded_by_handshake_timeout() {
        let local = HandshakeIdentity::new(
            NodeName::parse("acc@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut hs = Handshake::accept(local, "cookie", Framing::Packet2);
        let options = AcceptOptions {
            handshake_timeout: Duration::from_millis(30),
            wait_pending_resolver: Some(Arc::new(|_peer| Box::pin(std::future::pending()))),
            ..Default::default()
        };
        let mut missing = DFlags::from_bits(0);
        let peer_name = NodeName::parse("init@127.0.0.1").unwrap();
        let started = Instant::now();
        let deadline = crate::tokio::options::saturating_tokio_deadline(
            time::Instant::now(),
            options.handshake_timeout,
        );
        let err = dispatch_acceptor_events(
            &mut StalledWriter,
            &mut hs,
            &options,
            &|_| AcceptDecision::Accept,
            vec![HandshakeEvent::WaitPending { peer_name }],
            &mut missing,
            deadline,
        )
        .await
        .expect_err("stalled wait_pending_resolver must time out");
        assert!(
            matches!(
                err,
                DistTokioError::Timeout {
                    stage: TimeoutStage::AcceptHandshakeWrite
                }
            ),
            "expected Timeout(AcceptHandshakeWrite), got {err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn slow_drip_peer_hits_whole_handshake_deadline() {
        let (client_io, mut server_io) = ::tokio::io::duplex(256);
        let local = HandshakeIdentity::new(
            NodeName::parse("init@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        let peer = NodeName::parse("acc@127.0.0.1").unwrap();
        let opts = ConnectOptions {
            handshake_timeout: Duration::from_millis(80),
            ..Default::default()
        };
        // Drip 1 byte every 25 ms (below the 80 ms per-read budget, so a
        // per-read reset would never time out) across an incomplete frame.
        let drip = ::tokio::spawn(async move {
            let mut sink = [0u8; 256];
            let _ = server_io.read(&mut sink).await;
            // Send a 2-byte length declaring 20 bytes, then drip 1 byte every 25ms.
            let _ = server_io.write_all(&[0x00, 0x14]).await;
            for _ in 0..10 {
                time::sleep(Duration::from_millis(25)).await;
                if server_io.write_all(b"x").await.is_err() {
                    break;
                }
            }
        });
        let started = Instant::now();
        let err = connect_with_stream(client_io, &local, &peer, "cookie", &opts)
            .await
            .expect_err("slow-drip peer must hit the whole-handshake deadline");
        assert!(
            matches!(
                err,
                DistTokioError::Timeout {
                    stage: TimeoutStage::HandshakeRead
                }
            ),
            "expected HandshakeRead timeout, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(220),
            "whole-handshake deadline exceeded: {:?}",
            started.elapsed()
        );
        drip.abort();
    }
}
