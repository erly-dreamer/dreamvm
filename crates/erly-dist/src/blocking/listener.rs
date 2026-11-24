use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use crate::{CloseReason, DFlags, Framing, Handshake, HandshakeEvent, HandshakeIdentity};
use erly_symbols::NodeName;

use crate::blocking::connection::DistConnection;
use crate::blocking::error::DistBlockingError;
use crate::blocking::events::TimeoutStage;
use crate::blocking::handshake::{
    build_dist_connection, handle_dynamic_peer_name, map_close_reason, run_acceptor_handshake_inner,
};
use crate::blocking::internal::{
    accept_before_deadline, deadline_after, encode_status_frame, is_timeout_error,
};
use crate::blocking::options::{AcceptDecision, AcceptOptions};
use crate::check_ip::check_ip_for_peer_with_provider;

/// A listening Erlang distribution node that accepts incoming connections.
///
/// Created by [`crate::blocking::bind`]. Keeps the EPMD registration alive via the
/// held [`EpmdRegistration`](erly_epmd::blocking::EpmdRegistration); dropping `DistListener` deregisters the node.
///
/// Drive via [`DistListener::accept`] or [`DistListener::accept_with_timeout`].
pub struct DistListener {
    pub(crate) listener: TcpListener,
    pub(crate) local: HandshakeIdentity,
    pub(crate) cookie: String,
    pub(crate) options: AcceptOptions,
    /// Kept alive to maintain the EPMD registration.
    #[allow(dead_code)]
    pub(crate) epmd_reg: erly_epmd::blocking::EpmdRegistration,
    pub(crate) epmd_port: u16,
    pub(crate) accept_predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    pub(crate) pending_handshakes: u32,
}

impl fmt::Debug for DistListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistListener")
            .field("local", &self.local)
            .field("epmd_port", &self.epmd_port)
            .field("pending_handshakes", &self.pending_handshakes)
            .finish_non_exhaustive()
    }
}

/// Map an error from the acceptor's pre-read of the `send_name` frame.
///
/// The socket carries the `handshake_timeout` read deadline, so a read
/// timeout is expected here and must surface as
/// `Timeout { AcceptHandshakeRead }` rather than a generic `Read` error --
/// the same distinction the acceptor state machine's read loop makes.
fn map_pre_read_err(source: std::io::Error) -> DistBlockingError {
    if is_timeout_error(&source) {
        DistBlockingError::Timeout {
            stage: TimeoutStage::AcceptHandshakeRead,
        }
    } else {
        DistBlockingError::Read { source }
    }
}

impl DistListener {
    /// The local address the listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("DistListener: listener still bound")
    }

    /// The port registered with EPMD.
    pub fn epmd_registered_port(&self) -> u16 {
        self.epmd_port
    }

    /// Set the accept predicate.
    ///
    /// The predicate is called with the peer's `NodeName` (parsed from the
    /// `send_name` frame) before any challenge handshake. Return one of
    /// the [`AcceptDecision`] variants to control what happens.
    ///
    /// Default: always [`AcceptDecision::Accept`].
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        self.accept_predicate = predicate;
    }

    /// Accept the next incoming connection, blocking indefinitely.
    pub fn accept(&mut self) -> Result<DistConnection, DistBlockingError> {
        self.accept_with_timeout(Duration::from_secs(u64::MAX / 2))
    }

    /// Accept the next incoming connection, blocking for at most `timeout`.
    ///
    /// Returns `Err(Timeout { AcceptHandshakeRead })` if no connection arrives
    /// within the timeout.
    pub fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<DistConnection, DistBlockingError> {
        if self.pending_handshakes >= self.options.max_simultaneous_handshakes {
            return Err(DistBlockingError::TooManyPendingHandshakes {
                limit: self.options.max_simultaneous_handshakes,
            });
        }

        self.pending_handshakes += 1;
        let result = self.run_accept(timeout);
        self.pending_handshakes = self.pending_handshakes.saturating_sub(1);
        result
    }

    fn run_accept(&self, timeout: Duration) -> Result<DistConnection, DistBlockingError> {
        let deadline = deadline_after(timeout);
        let (stream, peer_addr) =
            accept_before_deadline(&self.listener, deadline).map_err(|source| {
                if is_timeout_error(&source) {
                    DistBlockingError::Timeout {
                        stage: TimeoutStage::AcceptHandshakeRead,
                    }
                } else {
                    DistBlockingError::Accept { source }
                }
            })?;

        if self.options.check_ip
            && !check_ip_for_peer_with_provider(
                peer_addr.ip(),
                self.options.iface_provider.as_ref(),
            )
        {
            return Err(DistBlockingError::PeerOutsideLocalSubnet {
                peer: peer_addr.ip(),
            });
        }

        self.run_acceptor_handshake(stream)
    }

    fn run_acceptor_handshake(
        &self,
        mut stream: TcpStream,
    ) -> Result<DistConnection, DistBlockingError> {
        // OTP sets TCP_NODELAY on all distribution sockets: `{nodelay, true}`
        // is in the forced option set (`inet_tcp_dist.erl:143`) and is
        // re-applied per connection by `f_setopts_pre_nodeup`
        // (`inet_tcp_dist.erl:110-116`); a failure shuts the connection down
        // with `{f_setopts_pre_nodeup_failed, Error2}` (`dist_util.erl:542`).
        // Fatal to *this connection* only: the error leaves
        // `accept_with_timeout` the way `AuthFailed` and
        // `PeerOutsideLocalSubnet` already do, and the caller keeps accepting
        // -- OTP's `?shutdown2` likewise ends only the spawned `do_accept`
        // process while `accept_loop` carries on
        // (`inet_tcp_dist.erl:297-302,339`).
        stream
            .set_nodelay(true)
            .map_err(|source| DistBlockingError::SocketOption {
                option: "nodelay",
                source,
            })?;
        stream
            .set_read_timeout(Some(self.options.handshake_timeout))
            .ok();
        stream
            .set_write_timeout(Some(self.options.handshake_timeout))
            .ok();

        // Read the send_name frame: 2-byte length prefix + body. The read
        // timeout set above (handshake_timeout) can fire here, so a timeout
        // must surface as Timeout { AcceptHandshakeRead }, not a generic Read
        // error -- matching the acceptor state machine's read loop and OTP's
        // gen_tcp:recv timeout handling (dist_util.erl handshake_other_started).
        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).map_err(map_pre_read_err)?;
        let frame_len = u16::from_be_bytes(len_buf) as usize;
        let mut frame_body = vec![0u8; frame_len];
        stream
            .read_exact(&mut frame_body)
            .map_err(map_pre_read_err)?;

        // Parse peer NodeName for the accept predicate.
        // Frame body layout (after the 2-byte length prefix):
        //   [0]       = tag = 'N'
        //   [1..9]    = Flags:u64 big-endian
        //   [9..13]   = Creation:u32 big-endian
        //   [13..15]  = NameLen:u16 big-endian
        //   [15..]    = Name (UTF-8)
        let peer_name_parsed = if frame_body.len() >= 15 && frame_body[0] == b'N' {
            let name_len = u16::from_be_bytes([frame_body[13], frame_body[14]]) as usize;
            if frame_body.len() >= 15 + name_len {
                let name_bytes = &frame_body[15..15 + name_len];
                std::str::from_utf8(name_bytes)
                    .ok()
                    .and_then(|s| NodeName::parse(s).ok())
            } else {
                None
            }
        } else {
            None
        };

        // Evaluate accept predicate.
        let decision = match &peer_name_parsed {
            Some(name) => (self.accept_predicate)(name),
            None => AcceptDecision::Accept, // can't parse name; let state machine handle
        };

        match decision {
            AcceptDecision::Accept => {
                // Reconstitute the full frame (length prefix + body) and feed
                // to the Handshake::accept state machine.
                let mut full_frame = Vec::with_capacity(2 + frame_len);
                full_frame.extend_from_slice(&len_buf);
                full_frame.extend_from_slice(&frame_body);
                self.run_acceptor_state_machine(stream, &full_frame)
            }
            AcceptDecision::AllowSimultaneous => {
                // Route through the single consolidated manual-handshake
                // implementation (crate::blocking::handshake) shared with the
                // DistListenerNoEpmd path, so the flag-negotiation logic
                // cannot drift between the two acceptor call sites.
                crate::blocking::handshake::run_manual_acceptor_handshake_inner(
                    stream,
                    &self.local,
                    &self.cookie,
                    &self.options,
                    &frame_body,
                    b"ok_simultaneous",
                )
            }
            AcceptDecision::UpPending => {
                // Simultaneous-connect up_pending path: reconstitute the full
                // frame and route through run_up_pending_acceptor_handshake_inner.
                let mut full_frame = Vec::with_capacity(2 + frame_len);
                full_frame.extend_from_slice(&len_buf);
                full_frame.extend_from_slice(&frame_body);
                crate::blocking::handshake::run_up_pending_acceptor_handshake_inner(
                    stream,
                    &self.local,
                    &self.cookie,
                    &self.options,
                    &*self.accept_predicate,
                    &full_frame,
                )
            }
            AcceptDecision::Refuse => {
                let status_frame =
                    encode_status_frame(b"nok").expect("static status 'nok' fits u16");
                let status_write_error = stream.write_all(&status_frame).err();
                Err(DistBlockingError::AcceptRefused {
                    peer: peer_name_parsed,
                    decision: AcceptDecision::Refuse,
                    status_write_error,
                })
            }
            AcceptDecision::NotAllowed => {
                let status_frame =
                    encode_status_frame(b"not_allowed").expect("static status fits u16");
                let status_write_error = stream.write_all(&status_frame).err();
                Err(DistBlockingError::AcceptRefused {
                    peer: peer_name_parsed,
                    decision: AcceptDecision::NotAllowed,
                    status_write_error,
                })
            }
            AcceptDecision::AlreadyPending => {
                // OTP `dist_util.erl:361-364`: `already_pending -> ?shutdown(Node)`.
                // No `send_status` call -- the socket is closed silently. Drop
                // `stream` without writing any status frame; `status_write_error`
                // is None because nothing was sent. The initiator observes EOF,
                // not a rejection status.
                drop(stream);
                Err(DistBlockingError::AcceptRefused {
                    peer: peer_name_parsed,
                    decision: AcceptDecision::AlreadyPending,
                    status_write_error: None,
                })
            }
        }
    }

    /// Use `Handshake::accept` state machine for the normal Accept path.
    fn run_acceptor_state_machine(
        &self,
        mut stream: TcpStream,
        initial_bytes: &[u8],
    ) -> Result<DistConnection, DistBlockingError> {
        let mut handshake = Handshake::accept(self.local.clone(), &self.cookie, Framing::Packet2);

        // Seed the state machine with the already-read send_name bytes.
        let events = handshake.feed_bytes(initial_bytes);
        self.dispatch_handshake_events(&mut stream, events, &mut handshake)?;

        let mut read_buf = vec![0u8; 4096];
        let (peer_info, negotiated_flags) = 'hs: loop {
            let n = match stream.read(&mut read_buf) {
                Ok(0) => {
                    return Err(DistBlockingError::ClosedDuringHandshake {
                        reason: CloseReason::Eof,
                    });
                }
                Ok(n) => n,
                Err(e) if is_timeout_error(&e) => {
                    return Err(DistBlockingError::Timeout {
                        stage: TimeoutStage::AcceptHandshakeRead,
                    });
                }
                Err(source) => return Err(DistBlockingError::Read { source }),
            };

            let events = handshake.feed_bytes(&read_buf[..n]);
            for event in events {
                match event {
                    HandshakeEvent::WriteBytes(bytes) => {
                        stream.write_all(&bytes).map_err(|e| {
                            if is_timeout_error(&e) {
                                DistBlockingError::Timeout {
                                    stage: TimeoutStage::AcceptHandshakeWrite,
                                }
                            } else {
                                DistBlockingError::Write { source: e }
                            }
                        })?;
                    }
                    HandshakeEvent::HandshakeComplete {
                        peer,
                        negotiated_flags,
                    } => {
                        break 'hs (peer, negotiated_flags);
                    }
                    HandshakeEvent::AuthFailed { stage } => {
                        return Err(DistBlockingError::AuthFailed { stage });
                    }
                    HandshakeEvent::UnsupportedVersion { peer_supports } => {
                        return Err(DistBlockingError::PeerVersionTooOld { peer_supports });
                    }
                    HandshakeEvent::MissingMandatoryFlag { flag } => {
                        return Err(DistBlockingError::MissingMandatoryFlags {
                            missing: DFlags::from_bits(flag.bits()),
                        });
                    }
                    HandshakeEvent::Closed { reason } => {
                        return Err(map_close_reason(reason));
                    }
                    HandshakeEvent::StatusAlive { .. } => {}
                    HandshakeEvent::DynamicNameProposed { .. } => {}
                    HandshakeEvent::EarlyStatus { .. } => {}
                    HandshakeEvent::ChallengeReplyMismatch { .. } => {}
                    HandshakeEvent::CookieEncodingError { .. } => {}
                    HandshakeEvent::FlagNegotiationFailed { .. } => {}
                    HandshakeEvent::AcceptorUpPending { .. } => {}
                    // WaitPending: only emitted on the up_pending path; not
                    // expected in the DistListener acceptor loop.
                    HandshakeEvent::WaitPending { .. } => {}
                    HandshakeEvent::CookieSelection { .. } => {
                        unreachable!("blocking adapter does not defer accept-cookie selection")
                    }
                    HandshakeEvent::DynamicPeerName { host, .. } => {
                        handle_dynamic_peer_name(
                            &mut stream,
                            &mut handshake,
                            &self.options,
                            &*self.accept_predicate,
                            host,
                        )?;
                    }
                }
            }
        };

        let (connection, remainder) = handshake
            .into_connection_with_remainder()
            .expect("Handshake::into_connection_with_remainder invariant: HandshakeComplete was observed in the loop");

        stream
            .set_read_timeout(Some(self.options.tick.poll_interval))
            .map_err(|source| DistBlockingError::Read { source })?;
        stream
            .set_write_timeout(Some(self.options.tick.poll_interval))
            .map_err(|source| DistBlockingError::Write { source })?;

        let now = self.options.tick.clock_now();
        let mut dist_conn = build_dist_connection(
            stream,
            connection,
            peer_info,
            negotiated_flags,
            self.options.tick.clone(),
            now,
            self.local.node_name.clone(),
            self.local.creation(),
        )?;

        // Feed any bytes the peer pipelined after the final challenge_reply frame.
        // BadFrame events from remainder bytes are routed through the same close path
        // as the steady-state poll loop (driver.rs) so closed_signaled is set and
        // DistEvent::Closed is emitted rather than the connection lingering.
        if !remainder.is_empty()
            && let Some(conn) = dist_conn.state.connection.as_mut()
        {
            for event in conn.feed_bytes(&remainder) {
                if let crate::DistEvent::BadFrame { source } = event {
                    return Err(dist_conn.state.signal_remainder_close(source));
                }
                dist_conn.state.event_queue.push_back(event);
            }
        }

        Ok(dist_conn)
    }

    /// Dispatch initial handshake events from `feed_bytes` back to the stream.
    fn dispatch_handshake_events(
        &self,
        stream: &mut TcpStream,
        events: Vec<HandshakeEvent>,
        _handshake: &mut Handshake,
    ) -> Result<(), DistBlockingError> {
        for event in events {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    stream.write_all(&bytes).map_err(|e| {
                        if is_timeout_error(&e) {
                            DistBlockingError::Timeout {
                                stage: TimeoutStage::AcceptHandshakeWrite,
                            }
                        } else {
                            DistBlockingError::Write { source: e }
                        }
                    })?;
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(map_close_reason(reason));
                }
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(DistBlockingError::AuthFailed { stage });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    return Err(DistBlockingError::MissingMandatoryFlags {
                        missing: DFlags::from_bits(flag.bits()),
                    });
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(DistBlockingError::PeerVersionTooOld { peer_supports });
                }
                // FlagNegotiationFailed: diagnostic companion to MissingMandatoryFlag;
                // the blocking adapter already returns on the first MissingMandatoryFlag
                // arm above.  Informational only at this site.
                HandshakeEvent::FlagNegotiationFailed { .. } => {}
                // The following variants cannot fire from AwaitingName (the only
                // state active when dispatch_handshake_events processes the
                // initial send_name frame on the normal acceptor path).
                HandshakeEvent::HandshakeComplete { .. } => unreachable!(
                    "HandshakeComplete cannot fire from AwaitingName on the normal acceptor path"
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
                HandshakeEvent::ChallengeReplyMismatch { .. } => unreachable!(
                    "ChallengeReplyMismatch cannot fire from AwaitingName; \
                     only emitted during challenge_reply validation"
                ),
                HandshakeEvent::CookieEncodingError { .. } => unreachable!(
                    "CookieEncodingError cannot fire from AwaitingName; \
                     only emitted during digest computation"
                ),
                HandshakeEvent::AcceptorUpPending { .. } => unreachable!(
                    "AcceptorUpPending cannot fire on the normal (non-up_pending) acceptor path"
                ),
                HandshakeEvent::WaitPending { .. } => unreachable!(
                    "WaitPending cannot fire from AwaitingName; \
                     only emitted after challenge_reply on the up_pending path"
                ),
                HandshakeEvent::CookieSelection { .. } => {
                    unreachable!("blocking adapter does not defer accept-cookie selection")
                }
                HandshakeEvent::DynamicPeerName { host, .. } => {
                    handle_dynamic_peer_name(
                        stream,
                        _handshake,
                        &self.options,
                        &*self.accept_predicate,
                        host,
                    )?;
                }
            }
        }
        Ok(())
    }
}

/// Start a listening Erlang distribution node.
///
/// Binds `addr`, registers with EPMD, and returns a [`DistListener`].
/// The `DistListener` keeps the EPMD registration alive; dropping it
/// deregisters the node.
///
/// Validates `options.tick` before any I/O.
pub fn bind(
    addr: SocketAddr,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
) -> Result<DistListener, DistBlockingError> {
    options.validate()?;

    let listener =
        TcpListener::bind(addr).map_err(|source| DistBlockingError::Bind { addr, source })?;
    let actual_port = listener
        .local_addr()
        .map_err(|source| DistBlockingError::Bind { addr, source })?
        .port();

    let req =
        erly_epmd::blocking::RegisterRequest::new(local.node_name.name().to_owned(), actual_port);
    let epmd_reg = erly_epmd::blocking::register(&req, &options.epmd)
        .map_err(|source| DistBlockingError::EpmdRegister { source })?;

    Ok(DistListener {
        listener,
        local,
        cookie,
        epmd_port: actual_port,
        options,
        epmd_reg,
        accept_predicate: Box::new(|_| AcceptDecision::Accept),
        pending_handshakes: 0,
    })
}

/// Test helper: bind without EPMD registration.
///
/// The public surface is always [`bind`]. This variant exists solely for
/// unit tests that need an acceptor without a running EPMD daemon.
///
/// **Not intended for production use.**
#[doc(hidden)]
pub fn bind_without_epmd(
    addr: SocketAddr,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
) -> Result<DistListenerNoEpmd, DistBlockingError> {
    options.validate()?;

    let listener =
        TcpListener::bind(addr).map_err(|source| DistBlockingError::Bind { addr, source })?;
    let epmd_port = listener
        .local_addr()
        .map_err(|source| DistBlockingError::Bind { addr, source })?
        .port();

    Ok(DistListenerNoEpmd {
        listener,
        local,
        cookie,
        options,
        epmd_port,
        accept_predicate: Box::new(|_| AcceptDecision::Accept),
        pending_handshakes: 0,
    })
}

/// Test-only listener variant without EPMD registration.
///
/// Returned by [`bind_without_epmd`]. Exposes the same accept interface as
/// [`DistListener`] but does not hold an [`EpmdRegistration`].
#[doc(hidden)]
pub struct DistListenerNoEpmd {
    listener: TcpListener,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
    epmd_port: u16,
    accept_predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    pending_handshakes: u32,
}

impl fmt::Debug for DistListenerNoEpmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistListenerNoEpmd")
            .field("local", &self.local)
            .field("epmd_port", &self.epmd_port)
            .field("pending_handshakes", &self.pending_handshakes)
            .finish_non_exhaustive()
    }
}

impl DistListenerNoEpmd {
    /// The local address the listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("DistListenerNoEpmd: listener still bound")
    }

    /// The port that would be registered with EPMD.
    pub fn epmd_registered_port(&self) -> u16 {
        self.epmd_port
    }

    /// Set the accept predicate.
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        self.accept_predicate = predicate;
    }

    /// Accept the next incoming connection, blocking indefinitely.
    pub fn accept(&mut self) -> Result<DistConnection, DistBlockingError> {
        self.accept_with_timeout(Duration::from_secs(u64::MAX / 2))
    }

    /// Accept the next incoming connection, blocking for at most `timeout`.
    pub fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<DistConnection, DistBlockingError> {
        if self.pending_handshakes >= self.options.max_simultaneous_handshakes {
            return Err(DistBlockingError::TooManyPendingHandshakes {
                limit: self.options.max_simultaneous_handshakes,
            });
        }

        self.pending_handshakes += 1;
        let result = self.run_accept(timeout);
        self.pending_handshakes = self.pending_handshakes.saturating_sub(1);
        result
    }

    fn run_accept(&self, timeout: Duration) -> Result<DistConnection, DistBlockingError> {
        let deadline = deadline_after(timeout);
        let (stream, peer_addr) =
            accept_before_deadline(&self.listener, deadline).map_err(|source| {
                if is_timeout_error(&source) {
                    DistBlockingError::Timeout {
                        stage: TimeoutStage::AcceptHandshakeRead,
                    }
                } else {
                    DistBlockingError::Accept { source }
                }
            })?;

        if self.options.check_ip
            && !check_ip_for_peer_with_provider(
                peer_addr.ip(),
                self.options.iface_provider.as_ref(),
            )
        {
            return Err(DistBlockingError::PeerOutsideLocalSubnet {
                peer: peer_addr.ip(),
            });
        }

        // Delegate to a shared helper using the same logic as DistListener.
        run_acceptor_handshake_inner(
            stream,
            &self.local,
            &self.cookie,
            &self.options,
            &self.accept_predicate,
        )
    }
}
