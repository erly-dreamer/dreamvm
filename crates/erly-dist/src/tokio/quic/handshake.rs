//! Stream Class 0 distribution handshake drivers (initiator, reusable
//! `QuicClientEndpoint`, and acceptor) over `quinn`.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::tokio::tls::{ClientCertVerifier, VerifyError};
use crate::tokio::{AliveResolution, DynamicNameAssigner, TimeoutStage};
use crate::{
    AcceptCookieResolver, CloseReason, DFlags, DistError, Framing, Handshake, HandshakeEvent,
    HandshakeIdentity, PeerInfo,
};
use ::tokio::time;
use erly_epmd::tokio::{EpmdClient, PortResponse, TimeoutStage as EpmdTimeoutStage};
use erly_symbols::NodeName;
use rustls::pki_types::CertificateDer;

use crate::tokio::quic::config::{
    PerNodeSessionStores, QuicAcceptOptions, QuicConnectOptions, RecordingClientSessionStore,
    additional_server_verifier, build_quic_client_config, invoke_client_verifier_catching_panic,
    invoke_server_verifier_catching_panic, take_captured_verify_error,
};
use crate::tokio::quic::connection::{EstablishedQuicParams, QuicDistConnection};
use crate::tokio::quic::error::QuicDistError;
use crate::tokio::quic::lane::APP_ERR_CERT_VERIFY;

/// Reusable client-side QUIC UDP endpoint that partitions TLS 1.3 session
/// tickets by target [`NodeName`] (`1-RTT` / `0-RTT`-safe resumption without
/// cross-node ticket thrashing) and supports live UDP socket rebinding across
/// NAT/port changes via [`QuicClientEndpoint::rebind`].
#[derive(Clone)]
pub struct QuicClientEndpoint {
    endpoint: quinn::Endpoint,
    session_stores: Arc<PerNodeSessionStores>,
}

impl fmt::Debug for QuicClientEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicClientEndpoint")
            .field("local_addr", &self.endpoint.local_addr())
            .field(
                "session_tickets_stored",
                &self.session_stores.total_tickets_stored(),
            )
            .field(
                "session_tickets_taken",
                &self.session_stores.total_tickets_taken(),
            )
            .finish()
    }
}

impl QuicClientEndpoint {
    /// Bind a reusable client QUIC endpoint at `bind_addr` (for example
    /// `127.0.0.1:0` or `0.0.0.0:0`).
    pub fn bind(bind_addr: SocketAddr) -> Result<Self, QuicDistError> {
        let endpoint =
            quinn::Endpoint::client(bind_addr).map_err(|source| QuicDistError::EndpointBind {
                addr: bind_addr,
                source,
            })?;
        Ok(Self {
            endpoint,
            session_stores: PerNodeSessionStores::new(),
        })
    }

    /// Local UDP socket address currently bound by this endpoint.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Total number of TLS 1.3 session tickets cached across all peer `NodeName`s.
    #[must_use]
    pub fn session_tickets_stored(&self) -> u64 {
        self.session_stores.total_tickets_stored()
    }

    /// Number of TLS 1.3 session tickets cached specifically for `peer`.
    #[must_use]
    pub fn session_tickets_stored_for(&self, peer: &NodeName) -> u64 {
        self.session_stores.tickets_stored_for(peer)
    }

    /// Rebind this client endpoint onto a new local UDP socket without tearing
    /// down established `QuicDistConnection`s (QUIC Connection-ID path migration).
    pub fn rebind(&self, socket: std::net::UdpSocket) -> Result<(), QuicDistError> {
        socket
            .set_nonblocking(true)
            .map_err(QuicDistError::EndpointRebind)?;
        self.endpoint
            .rebind(socket)
            .map_err(QuicDistError::EndpointRebind)
    }

    /// Look up `peer` in EPMD and establish a multi-stream `QuicDistConnection`.
    pub async fn connect(
        &self,
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &QuicConnectOptions,
    ) -> Result<QuicDistConnection, QuicDistError> {
        options.validate()?;
        let peer_addr = resolve_peer_via_epmd(peer, options).await?;
        let session_store = self.session_stores.store_for(peer);
        connect_with_endpoint(
            &self.endpoint,
            false,
            session_store,
            peer_addr,
            local,
            peer,
            cookie,
            options,
        )
        .await
    }

    /// Connect directly to `peer_addr` (bypassing EPMD) using this endpoint's
    /// shared UDP socket and per-`NodeName` TLS 1.3 resumption cache.
    pub async fn connect_at(
        &self,
        peer_addr: SocketAddr,
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &QuicConnectOptions,
    ) -> Result<QuicDistConnection, QuicDistError> {
        options.validate()?;
        let session_store = self.session_stores.store_for(peer);
        connect_with_endpoint(
            &self.endpoint,
            false,
            session_store,
            peer_addr,
            local,
            peer,
            cookie,
            options,
        )
        .await
    }
}

/// Establish a standalone outbound multi-stream QUIC distribution connection
/// to `peer` via EPMD discovery.
pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &QuicConnectOptions,
) -> Result<QuicDistConnection, QuicDistError> {
    options.validate()?;
    let peer_addr = resolve_peer_via_epmd(peer, options).await?;
    connect_at(peer_addr, local, peer, cookie, options).await
}

/// Establish a standalone outbound multi-stream QUIC distribution connection
/// directly to `peer_addr`, bypassing EPMD.
pub async fn connect_at(
    peer_addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &QuicConnectOptions,
) -> Result<QuicDistConnection, QuicDistError> {
    options.validate()?;
    let bind_addr = if peer_addr.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };
    let endpoint =
        quinn::Endpoint::client(bind_addr).map_err(|source| QuicDistError::EndpointBind {
            addr: bind_addr,
            source,
        })?;
    let session_store = RecordingClientSessionStore::new(16);
    connect_with_endpoint(
        &endpoint,
        true,
        session_store,
        peer_addr,
        local,
        peer,
        cookie,
        options,
    )
    .await
}

async fn resolve_peer_via_epmd(
    peer: &NodeName,
    options: &QuicConnectOptions,
) -> Result<SocketAddr, QuicDistError> {
    let epmd = EpmdClient::new(options.epmd_address);
    let port_response = time::timeout(options.connect_timeout, epmd.port_please(peer.name()))
        .await
        .map_err(|_| {
            QuicDistError::EpmdLookup(erly_epmd::tokio::EpmdTokioError::Timeout {
                stage: EpmdTimeoutStage::Read,
            })
        })?
        .map_err(QuicDistError::EpmdLookup)?;

    let reg = match port_response {
        PortResponse::Found(r) => r,
        PortResponse::NotFound { .. } => {
            return Err(QuicDistError::PeerNotRegistered {
                name: peer.to_string(),
            });
        }
    };
    let port = reg.port;

    let host = peer.host();
    let bare_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }

    let mut addrs = time::timeout(
        options.connect_timeout,
        ::tokio::net::lookup_host((bare_host, port)),
    )
    .await
    .map_err(|_| QuicDistError::ResolveTimeout {
        host: host.to_owned(),
        port,
    })?
    .map_err(|source| QuicDistError::Resolve {
        host: host.to_owned(),
        port,
        source,
    })?;

    addrs.next().ok_or_else(|| QuicDistError::Resolve {
        host: host.to_owned(),
        port,
        source: io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("no socket address found for {host}:{port}"),
        ),
    })
}

fn sni_hostname(options: &QuicConnectOptions, peer: &NodeName) -> Result<String, QuicDistError> {
    if let Some(sn) = &options.tls.server_name_override {
        return Ok(sn.to_str().into_owned());
    }
    let host = peer.host();
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    validate_server_name(bare, host)?;
    Ok(bare.to_owned())
}

fn validate_server_name(bare: &str, original: &str) -> Result<(), QuicDistError> {
    rustls::pki_types::ServerName::try_from(bare.to_owned()).map_err(|_| {
        QuicDistError::InvalidSni {
            hostname: original.to_owned(),
        }
    })?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn connect_with_endpoint(
    endpoint: &quinn::Endpoint,
    owns_client_endpoint: bool,
    session_store: Arc<RecordingClientSessionStore>,
    peer_addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &QuicConnectOptions,
) -> Result<QuicDistConnection, QuicDistError> {
    let tickets_before = session_store.tickets_taken();
    let (client_cfg, captured_verify_err, shim_verified) = build_quic_client_config(
        &options.tls,
        peer.clone(),
        &options.transport,
        Arc::clone(&session_store),
    )?;
    let server_name = sni_hostname(options, peer)?;

    let connecting = endpoint
        .connect_with(client_cfg, peer_addr, &server_name)
        .map_err(|source| QuicDistError::Connect {
            addr: peer_addr,
            source,
        })?;

    let (mut hs, initial_out) =
        Handshake::initiate(local.clone(), peer.clone(), cookie, 0, Framing::Packet4);

    let handshake_fut = async {
        let mut used_0rtt = false;
        let (quinn_conn, mut ctrl_send, mut ctrl_recv) = if options.transport.allow_0rtt_handshake {
            match connecting.into_0rtt() {
                Ok((conn_0rtt, zero_rtt_accepted)) => {
                    // Re-verify `ServerSidePinVerifier` / `additional_verifier`
                    // against the resumed ticket's peer certificate BEFORE
                    // transmitting any 0-RTT `send_name` bytes!
                    verify_resumed_server_cert(&conn_0rtt, options, peer)?;
                    let (mut send, recv) = conn_0rtt.open_bi().await?;
                    send.write_all(&initial_out).await?;
                    let accepted = zero_rtt_accepted.await;
                    if !shim_verified.load(Ordering::Acquire) {
                        verify_resumed_server_cert(&conn_0rtt, options, peer)?;
                    }
                    if accepted {
                        used_0rtt = true;
                        (conn_0rtt, send, recv)
                    } else {
                        // Server declined 0-RTT; reopen Stream 0 on the 1-RTT connection.
                        let (mut send_1rtt, recv_1rtt) = conn_0rtt.open_bi().await?;
                        send_1rtt.write_all(&initial_out).await?;
                        (conn_0rtt, send_1rtt, recv_1rtt)
                    }
                }
                Err(connecting) => {
                    let conn = connecting.await.map_err(|e| {
                        if let Some(ve) = take_captured_verify_error(&captured_verify_err) {
                            QuicDistError::TlsCertVerification(ve)
                        } else {
                            QuicDistError::Connection(e)
                        }
                    })?;
                    if !shim_verified.load(Ordering::Acquire) {
                        verify_resumed_server_cert(&conn, options, peer)?;
                    }
                    let (mut send, recv) = conn.open_bi().await?;
                    send.write_all(&initial_out).await?;
                    (conn, send, recv)
                }
            }
        } else {
            let conn = connecting.await.map_err(|e| {
                if let Some(ve) = take_captured_verify_error(&captured_verify_err) {
                    QuicDistError::TlsCertVerification(ve)
                } else {
                    QuicDistError::Connection(e)
                }
            })?;
            if !shim_verified.load(Ordering::Acquire) {
                verify_resumed_server_cert(&conn, options, peer)?;
            }
            let (mut send, recv) = conn.open_bi().await?;
            send.write_all(&initial_out).await?;
            (conn, send, recv)
        };

        let tickets_after = session_store.tickets_taken();
        let session_resumed = used_0rtt || (tickets_after > tickets_before);

        let mut scratch = [0u8; 4096];
        let mut assigned_identity: Option<(NodeName, u32)> = None;

        let (peer_info, negotiated_flags) = 'hs: loop {
            let n = ctrl_recv
                .read(&mut scratch)
                .await?
                .ok_or(QuicDistError::HandshakeUnexpectedEof)?;
            let mut events = VecDeque::from(hs.feed_bytes(&scratch[..n]));
            while let Some(event) = events.pop_front() {
                match event {
                    HandshakeEvent::WriteBytes(out) => {
                        ctrl_send.write_all(&out).await?;
                    }
                    HandshakeEvent::HandshakeComplete {
                        peer,
                        negotiated_flags,
                    } => break 'hs (peer, negotiated_flags),
                    HandshakeEvent::AuthFailed { stage } => {
                        return Err(QuicDistError::AuthFailed { stage });
                    }
                    HandshakeEvent::UnsupportedVersion { peer_supports } => {
                        return Err(QuicDistError::PeerVersionTooOld { peer_supports });
                    }
                    HandshakeEvent::MissingMandatoryFlag { flag } => {
                        return Err(QuicDistError::MissingMandatoryFlags {
                            missing: DFlags::from_bits(flag.bits()),
                        });
                    }
                    HandshakeEvent::Closed { reason } => {
                        return Err(classify_handshake_close(reason));
                    }
                    HandshakeEvent::StatusAlive { .. } => {
                        let accept = matches!(options.alive_resolution, AliveResolution::Replace);
                        for rev in hs.resolve_alive(accept) {
                            match rev {
                                HandshakeEvent::WriteBytes(bytes) => {
                                    ctrl_send.write_all(&bytes).await?;
                                }
                                HandshakeEvent::Closed { reason } => {
                                    let _ = ctrl_send.finish();
                                    return Err(classify_handshake_close(reason));
                                }
                                _ => {}
                            }
                        }
                    }
                    HandshakeEvent::DynamicNameProposed { name, creation } => {
                        if let Some(admit) = options.dynamic_name_admission.as_ref()
                            && let Err(source) = admit(&name, creation)
                        {
                            let _ = hs.resolve_dynamic_name(false);
                            return Err(QuicDistError::DynamicNameRejected {
                                name,
                                creation,
                                source,
                            });
                        }
                        assigned_identity = Some((name, creation));
                        events.extend(hs.resolve_dynamic_name(true));
                    }
                    HandshakeEvent::CookieSelection { .. }
                    | HandshakeEvent::DynamicPeerName { .. } => {
                        return Err(QuicDistError::ProtocolViolation {
                            reason: "unexpected acceptor event during initiator handshake".into(),
                        });
                    }
                    HandshakeEvent::EarlyStatus { .. }
                    | HandshakeEvent::ChallengeReplyMismatch { .. }
                    | HandshakeEvent::CookieEncodingError { .. }
                    | HandshakeEvent::FlagNegotiationFailed { .. }
                    | HandshakeEvent::AcceptorUpPending { .. }
                    | HandshakeEvent::WaitPending { .. } => {}
                }
            }
        };

        let (_conn_state, ctrl_unread) = hs
            .into_connection_with_remainder()
            .expect("HandshakeComplete observed in loop");
        let peer_cert = extract_peer_leaf_cert(&quinn_conn);
        let (local_node_name, local_creation) =
            assigned_identity.unwrap_or_else(|| (local.node_name.clone(), local.creation()));

        Ok(QuicDistConnection::spawn_established(
            EstablishedQuicParams {
                quinn_conn,
                endpoint: endpoint.clone(),
                owns_client_endpoint,
                ctrl_send,
                ctrl_recv,
                ctrl_unread,
                peer_info,
                negotiated_flags,
                local_node_name,
                local_creation,
                net_ticktime: options.net_ticktime,
                tick_intensity: options.tick_intensity,
                tick_interval: options.tick_interval(),
                max_pending_writes_bytes: options.max_pending_writes_bytes,
                backpressure_warn_pct: options.backpressure_warn_pct,
                backpressure_recover_pct: options.backpressure_recover_pct,
                causal_lanes: options.transport.causal_lanes,
                bulk_threshold_bytes: options.transport.bulk_threshold_bytes,
                max_inflight_bulk_bytes: options.transport.max_inflight_bulk_bytes,
                peer_cert,
                session_resumed,
                used_0rtt_handshake: used_0rtt,
            },
        ))
    };

    let res = time::timeout(options.handshake_timeout, handshake_fut)
        .await
        .map_err(|_| QuicDistError::Timeout {
            stage: TimeoutStage::HandshakeRead,
        })?;
    res.map_err(|err| {
        if let Some(ve) = take_captured_verify_error(&captured_verify_err) {
            QuicDistError::TlsCertVerification(ve)
        } else {
            err
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_acceptor_handshake(
    endpoint: quinn::Endpoint,
    connecting: quinn::Connecting,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &QuicAcceptOptions,
    post_handshake_verifier: Option<&Arc<dyn ClientCertVerifier>>,
) -> Result<QuicDistConnection, QuicDistError> {
    let accept_fut = async {
        // Complete the full TLS 1.3 handshake before sending challenge bytes so
        // mutual-TLS client certificates are cryptographically verified first
        // (while still buffering any 0-RTT `send_name` bytes sent by a resuming
        // initiator).
        let quinn_conn = connecting.await.map_err(QuicDistError::Connection)?;
        let (mut ctrl_send, mut ctrl_recv) = quinn_conn.accept_bi().await?;

        let mut hs = Handshake::accept(local.clone(), cookie, Framing::Packet4);
        if options.cookie_resolver.is_some() {
            hs = hs.with_deferred_accept_cookie();
        }
        let mut done: Option<(PeerInfo, DFlags)> = None;
        let mut scratch = [0u8; 4096];

        while done.is_none() {
            let n = ctrl_recv
                .read(&mut scratch)
                .await?
                .ok_or(QuicDistError::HandshakeUnexpectedEof)?;
            let events = hs.feed_bytes(&scratch[..n]);
            process_acceptor_events(
                events,
                &mut hs,
                &mut ctrl_send,
                options.dynamic_name_assigner.as_ref(),
                options.cookie_resolver.as_ref(),
                &mut done,
            )
            .await?;
        }

        let (peer_info, negotiated_flags) = done.expect("loop exited with HandshakeComplete");
        let certs = extract_peer_cert_chain(&quinn_conn);
        if let Some(verifier) = post_handshake_verifier {
            let Some((leaf, intermediates)) = certs.as_deref().and_then(|c| c.split_first()) else {
                quinn_conn.close(
                    quinn::VarInt::from_u32(APP_ERR_CERT_VERIFY),
                    b"missing client cert",
                );
                return Err(QuicDistError::MissingPeerCertificate);
            };
            if let Err(err) = invoke_client_verifier_catching_panic(
                verifier.as_ref(),
                leaf,
                intermediates,
                &peer_info.name,
            ) {
                quinn_conn.close(
                    quinn::VarInt::from_u32(APP_ERR_CERT_VERIFY),
                    b"client cert pin rejected",
                );
                return Err(QuicDistError::TlsCertVerification(err));
            }
        }

        let peer_cert = certs.and_then(|mut c| {
            if c.is_empty() {
                None
            } else {
                Some(c.swap_remove(0))
            }
        });
        let (_conn_state, ctrl_unread) = hs
            .into_connection_with_remainder()
            .expect("HandshakeComplete observed in loop");

        Ok(QuicDistConnection::spawn_established(
            EstablishedQuicParams {
                quinn_conn,
                endpoint,
                owns_client_endpoint: false,
                ctrl_send,
                ctrl_recv,
                ctrl_unread,
                peer_info,
                negotiated_flags,
                local_node_name: local.node_name.clone(),
                local_creation: local.creation(),
                net_ticktime: options.net_ticktime,
                tick_intensity: options.tick_intensity,
                tick_interval: options.tick_interval(),
                max_pending_writes_bytes: options.max_pending_writes_bytes,
                backpressure_warn_pct: options.backpressure_warn_pct,
                backpressure_recover_pct: options.backpressure_recover_pct,
                causal_lanes: options.transport.causal_lanes,
                bulk_threshold_bytes: options.transport.bulk_threshold_bytes,
                max_inflight_bulk_bytes: options.transport.max_inflight_bulk_bytes,
                peer_cert,
                session_resumed: false,
                used_0rtt_handshake: false,
            },
        ))
    };

    time::timeout(options.handshake_timeout, accept_fut)
        .await
        .map_err(|_| QuicDistError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        })?
}

async fn process_acceptor_events(
    events: Vec<HandshakeEvent>,
    hs: &mut Handshake,
    ctrl_send: &mut quinn::SendStream,
    dynamic_assigner: Option<&DynamicNameAssigner>,
    cookie_resolver: Option<&AcceptCookieResolver>,
    done: &mut Option<(PeerInfo, DFlags)>,
) -> Result<(), QuicDistError> {
    let mut queue = VecDeque::from(events);
    while let Some(event) = queue.pop_front() {
        match event {
            HandshakeEvent::WriteBytes(out) => {
                ctrl_send.write_all(&out).await?;
            }
            HandshakeEvent::HandshakeComplete {
                peer,
                negotiated_flags,
            } => {
                *done = Some((peer, negotiated_flags));
            }
            HandshakeEvent::AuthFailed { stage } => {
                return Err(QuicDistError::AuthFailed { stage });
            }
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(QuicDistError::PeerVersionTooOld { peer_supports });
            }
            HandshakeEvent::MissingMandatoryFlag { flag } => {
                return Err(QuicDistError::MissingMandatoryFlags {
                    missing: DFlags::from_bits(flag.bits()),
                });
            }
            HandshakeEvent::Closed { reason } => {
                return Err(classify_handshake_close(reason));
            }
            HandshakeEvent::CookieSelection { peer } => {
                let resolver =
                    cookie_resolver.expect("deferred cookie selection requires resolver");
                let result = resolver(peer).await;
                let failure = result.as_ref().err().copied();
                queue.extend(hs.resolve_accept_cookie(result));
                if let Some(source) = failure {
                    return Err(QuicDistError::CookieResolution { source });
                }
            }
            HandshakeEvent::DynamicPeerName { host, .. } => {
                let Some(assigner) = dynamic_assigner else {
                    let _ = ctrl_send.write_all(&encode_not_allowed_frame()).await;
                    return Err(QuicDistError::DynamicPeerNameNotAllowed);
                };
                let Some((assigned_name, creation)) = assigner(&host) else {
                    let _ = ctrl_send.write_all(&encode_not_allowed_frame()).await;
                    return Err(QuicDistError::DynamicPeerNameNotAllowed);
                };
                queue.extend(hs.assign_dynamic_peer(assigned_name, creation));
            }
            HandshakeEvent::StatusAlive { .. } | HandshakeEvent::DynamicNameProposed { .. } => {
                return Err(QuicDistError::ProtocolViolation {
                    reason: "unexpected initiator event during acceptor handshake".into(),
                });
            }
            HandshakeEvent::AcceptorUpPending { .. } | HandshakeEvent::WaitPending { .. } => {
                return Err(QuicDistError::ProtocolViolation {
                    reason: "unexpected up_pending state on QUIC acceptor".into(),
                });
            }
            HandshakeEvent::EarlyStatus { .. }
            | HandshakeEvent::ChallengeReplyMismatch { .. }
            | HandshakeEvent::CookieEncodingError { .. }
            | HandshakeEvent::FlagNegotiationFailed { .. } => {}
        }
    }
    Ok(())
}

fn encode_not_allowed_frame() -> [u8; 16] {
    let status = b"snot_allowed";
    let mut frame = [0u8; 16];
    frame[..4].copy_from_slice(&(status.len() as u32).to_be_bytes());
    frame[4..].copy_from_slice(status);
    frame
}

fn verify_resumed_server_cert(
    quinn_conn: &quinn::Connection,
    options: &QuicConnectOptions,
    peer: &NodeName,
) -> Result<(), QuicDistError> {
    let Some(verifier) = additional_server_verifier(&options.tls) else {
        return Ok(());
    };
    let certs = extract_peer_cert_chain(quinn_conn);
    let Some((leaf, intermediates)) = certs.as_deref().and_then(|c| c.split_first()) else {
        quinn_conn.close(
            quinn::VarInt::from_u32(APP_ERR_CERT_VERIFY),
            b"missing server cert on resumed session",
        );
        return Err(QuicDistError::TlsCertVerification(VerifyError::new(
            "resumed TLS 1.3 session retained no server certificate chain",
        )));
    };
    if let Err(err) =
        invoke_server_verifier_catching_panic(verifier.as_ref(), leaf, intermediates, peer)
    {
        quinn_conn.close(
            quinn::VarInt::from_u32(APP_ERR_CERT_VERIFY),
            b"server cert pin rejected on resumption",
        );
        return Err(QuicDistError::TlsCertVerification(err));
    }
    Ok(())
}

fn classify_handshake_close(reason: CloseReason) -> QuicDistError {
    if let CloseReason::ProtocolError(ref err) = reason
        && matches!(err.as_ref(), DistError::ConnectionAliveDeclined)
    {
        return QuicDistError::ConnectionAliveDeclined;
    }
    QuicDistError::ClosedDuringHandshake { reason }
}

fn extract_peer_cert_chain(quinn_conn: &quinn::Connection) -> Option<Vec<CertificateDer<'static>>> {
    quinn_conn
        .peer_identity()?
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()
        .map(|b| *b)
}

fn extract_peer_leaf_cert(quinn_conn: &quinn::Connection) -> Option<CertificateDer<'static>> {
    extract_peer_cert_chain(quinn_conn).and_then(|mut c| {
        if c.is_empty() {
            None
        } else {
            Some(c.swap_remove(0))
        }
    })
}
