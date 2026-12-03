use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Instant;

use crate::{
    CloseReason, Connection, DFLAG_DIST_MANDATORY, DFlags, DistError, Framing, Handshake,
    HandshakeEvent, HandshakeIdentity, HandshakeState, PeerInfo, expand_mandatory_25_flag,
    gen_challenge,
};
use erly_epmd::blocking::{AddressFamily, PortResponse};
use erly_symbols::NodeName;

use crate::blocking::connection::DistConnection;
use crate::blocking::driver::BlockingDistState;
use crate::blocking::error::DistBlockingError;
use crate::blocking::events::TimeoutStage;
use crate::blocking::internal::{
    acceptor_pre_read_err, build_challenge_ack_frame, build_send_challenge_frame, compute_digest,
    encode_status_frame, handshake_write_err, is_timeout_error, validate_cookie,
};
use crate::blocking::options::{AcceptDecision, AcceptOptions, AliveResolution, ConnectOptions};
use crate::blocking::tick::TickConfig;
use crate::blocking::waker::WakeupPipe;

/// Establish an Erlang distribution connection to `peer`.
///
/// Performs the full initiator setup in one call:
/// 1. EPMD `port_please` lookup to find the peer's distribution port.
/// 2. TCP connect to the peer.
/// 3. Full initiator distribution handshake.
/// 4. Returns a fully-established [`DistConnection`].
///
/// Returns `Err(PeerNotRegistered)` if the peer is not registered with EPMD.
/// Returns `Err(EpmdLookup)` if the EPMD query fails (daemon down, DNS, etc.).
///
/// Validates `options.tick.tick_intensity ∈ 4..=1000` before any I/O.
pub fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistBlockingError> {
    options.validate()?;
    validate_cookie(cookie)?;

    // Step 1: EPMD lookup.
    let port_response = erly_epmd::blocking::port_please(peer.name(), peer.host(), &options.epmd)
        .map_err(|source| DistBlockingError::EpmdLookup { source })?;

    let node_reg = match port_response {
        PortResponse::Found(reg) => reg,
        PortResponse::NotFound { .. } => {
            return Err(DistBlockingError::PeerNotRegistered {
                name: peer.to_string(),
            });
        }
    };

    let peer_port = node_reg.port;

    // Step 2: resolve peer host and TCP connect.
    let peer_addr = resolve_peer(peer.host(), peer_port, options)?;

    let socket = TcpStream::connect_timeout(&peer_addr, options.connect_timeout).map_err(|e| {
        if is_timeout_error(&e) {
            DistBlockingError::Timeout {
                stage: TimeoutStage::Connect,
            }
        } else {
            DistBlockingError::Connect {
                addr: peer_addr,
                source: e,
            }
        }
    })?;

    // OTP sets TCP_NODELAY on all distribution sockets: `{nodelay, true}` is
    // in the forced option set (`inet_tcp_dist.erl:143`) and is re-applied per
    // connection by `f_setopts_pre_nodeup` (`inet_tcp_dist.erl:110-116`).
    // Without it Nagle's algorithm adds up to 200 ms of latency on small
    // messages (ticks, short control frames). OTP treats a failure as fatal to
    // the connection -- `?shutdown2({Node, Socket},
    // {f_setopts_pre_nodeup_failed, Error2})` at `dist_util.erl:542` -- so it
    // surfaces here rather than being discarded into a silently slow link.
    socket
        .set_nodelay(true)
        .map_err(|source| DistBlockingError::SocketOption {
            option: "nodelay",
            source,
        })?;

    // `peer_creation` from EPMD (stored on the NodeRegistration) is not
    // available (NodeRegistration has no creation field; that is assigned by
    // EPMD internally). We pass 0; `Handshake::initiate` accepts it as
    // `_peer_creation` (unused in the wire encoding for the initiator path).
    run_handshake(socket, local, peer, cookie, options, 0)
}

/// Test helper: bypass EPMD and connect directly to a known address.
///
/// The public surface is always [`connect`]. This variant exists solely for
/// unit tests that need to wire a scripted dist harness without a full
/// scripted EPMD server.
///
/// **Not intended for production use.**
#[doc(hidden)]
pub fn connect_at(
    addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistBlockingError> {
    options.validate()?;
    validate_cookie(cookie)?;

    let socket = TcpStream::connect_timeout(&addr, options.connect_timeout).map_err(|e| {
        if is_timeout_error(&e) {
            DistBlockingError::Timeout {
                stage: TimeoutStage::Connect,
            }
        } else {
            DistBlockingError::Connect { addr, source: e }
        }
    })?;
    // See `connect` for why a `set_nodelay` failure is fatal rather than
    // best-effort.
    socket
        .set_nodelay(true)
        .map_err(|source| DistBlockingError::SocketOption {
            option: "nodelay",
            source,
        })?;

    run_handshake(socket, local, peer, cookie, options, 0)
}

/// Map a `CloseReason` from a handshake `Closed` event to a `DistBlockingError`.
///
/// The typed `DistError` variants for handshake-status rejections (`PeerStatusNok`,
/// `PeerStatusNotAllowed`, `ConnectionAliveDeclined`, `PeerAbortedAlive`) surface
/// explicit blocking variants so callers can match them without digging through
/// `CloseReason`. All other close reasons forward as `ClosedDuringHandshake`.
pub(crate) fn map_close_reason(reason: CloseReason) -> DistBlockingError {
    if let CloseReason::ProtocolError(err) = &reason {
        match err.as_ref() {
            DistError::PeerStatusNok => return DistBlockingError::PeerStatusNok,
            DistError::PeerStatusNotAllowed => return DistBlockingError::PeerStatusNotAllowed,
            DistError::ConnectionAliveDeclined => {
                return DistBlockingError::ConnectionAliveDeclined;
            }
            DistError::HandshakeFrameTooLarge { len, max } => {
                return DistBlockingError::HandshakeFrameTooLarge {
                    len: *len,
                    max: *max,
                };
            }
            DistError::PeerAbortedAlive => return DistBlockingError::PeerAbortedAlive,
            DistError::BadAliveReply { got } => {
                return DistBlockingError::BadAliveReply { got: got.clone() };
            }
            // OTP `dist_util.erl` `check_dflags` surfaces the absent mandatory
            // flags via `?shutdown2(Node, {check_dflags_failed, Missing})`; the
            // `Missing` bitmask is the diagnostic. Route it to the typed variant
            // so the bitmask survives instead of being buried in the generic
            // `ClosedDuringHandshake` fallthrough.
            DistError::MandatoryFlagsMissing { missing } => {
                return DistBlockingError::MissingMandatoryFlags { missing: *missing };
            }
            // OTP `dist_util.erl:1081-1083` surfaces an unrecognised status via
            // `?shutdown2({Node, Socket}, {recv_status_failed, unknown, Other})`;
            // the raw status bytes are the diagnostic. Route them to the typed
            // variant so they survive the close instead of being buried in
            // `ClosedDuringHandshake`.
            DistError::UnknownStatus { bytes } => {
                return DistBlockingError::UnknownPeerStatus {
                    status: bytes.clone(),
                };
            }
            _ => {}
        }
    }
    DistBlockingError::ClosedDuringHandshake { reason }
}

/// Run the initiator handshake over an already-connected `TcpStream`.
fn run_handshake(
    mut socket: TcpStream,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
    peer_creation_hint: u32,
) -> Result<DistConnection, DistBlockingError> {
    // Reuse connect_timeout as the per-syscall handshake-stage timeout:
    // the user's "I want the connection up within this duration" naturally
    // covers the handshake's five wire messages too. Reset to poll_interval
    // after the handshake completes.
    let hs_timeout = options.connect_timeout;
    socket
        .set_read_timeout(Some(hs_timeout))
        .map_err(|source| DistBlockingError::Read { source })?;
    socket
        .set_write_timeout(Some(hs_timeout))
        .map_err(|source| DistBlockingError::Write { source })?;

    let (mut handshake, initial_bytes) = Handshake::initiate(
        local.clone(),
        peer.clone(),
        cookie,
        peer_creation_hint,
        Framing::Packet2,
    );

    socket
        .write_all(&initial_bytes)
        .map_err(handshake_write_err)?;

    let mut read_buf = vec![0u8; 4096];

    // On a dynamic-name (`DFLAG_NAME_ME`) connection the acceptor assigns our
    // node name and creation mid-handshake; capture them so the resulting
    // DistConnection records the granted identity rather than the
    // `undefined@host` / 0 placeholder we started with.
    let mut assigned_identity: Option<(NodeName, u32)> = None;

    // Run the handshake loop, breaking out with (PeerInfo, DFlags) on success.
    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = match socket.read(&mut read_buf) {
            Ok(0) => {
                return Err(DistBlockingError::ClosedDuringHandshake {
                    reason: crate::CloseReason::Eof,
                });
            }
            Ok(n) => n,
            Err(e) if is_timeout_error(&e) => {
                return Err(DistBlockingError::Timeout {
                    stage: TimeoutStage::HandshakeRead,
                });
            }
            Err(source) => return Err(DistBlockingError::Read { source }),
        };

        let mut events: VecDeque<_> = handshake.feed_bytes(&read_buf[..n]).into();

        // Accumulate every MissingMandatoryFlag in this batch; report the full
        // set on the terminal FlagNegotiationFailed (OTP check_mandatory/3).
        let mut missing_flags = DFlags::from_bits(0);
        while let Some(event) = events.pop_front() {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    socket.write_all(&bytes).map_err(handshake_write_err)?;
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
                    missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(map_close_reason(reason));
                }
                // StatusAlive: machine paused in AwaitingAliveDecision.
                // Resolve per the caller's knob, write the resulting bytes,
                // and continue the loop.  resolve_alive(true) -> "strue" ->
                // AwaitingChallenge; resolve_alive(false) -> "sfalse" ->
                // Failed(ConnectionAliveDeclined), which will surface as
                // ConnectionAliveDeclined on the next WriteBytes / Closed / ...
                // event -- or here since resolve_alive(false) transitions to
                // Failed and the next feed_bytes will return Closed.
                HandshakeEvent::StatusAlive { .. } => {
                    let accept = matches!(options.alive_resolution, AliveResolution::Replace);
                    let resolve_events = handshake.resolve_alive(accept);
                    for rev in resolve_events {
                        match rev {
                            HandshakeEvent::WriteBytes(bytes) => {
                                socket.write_all(&bytes).map_err(handshake_write_err)?;
                            }
                            HandshakeEvent::Closed { reason } => {
                                return Err(map_close_reason(reason));
                            }
                            // resolve_alive only emits WriteBytes (and on the
                            // decline path transitions to Failed, surfaced above
                            // as the early return below).  No other variants
                            // are produced by this call.
                            other => unreachable!(
                                "resolve_alive cannot emit {other:?}; \
                                 sans-io contract: only WriteBytes"
                            ),
                        }
                    }
                    // If we declined, the state machine is now Failed. The
                    // next read will produce a Closed event which will call
                    // map_close_reason -> ConnectionAliveDeclined. Return
                    // early to avoid an unnecessary read.
                    if !accept {
                        return Err(DistBlockingError::ConnectionAliveDeclined);
                    }
                }
                // Blocking callers preserve the existing behavior by
                // auto-accepting the validated proposal.
                HandshakeEvent::DynamicNameProposed { name, creation } => {
                    assigned_identity = Some((name, creation));
                    events.extend(handshake.resolve_dynamic_name(true));
                }
                // EarlyStatus: unrecognised status string. The sans-io machine
                // emits a `Closed { UnknownStatus { bytes } }` in the same
                // batch; `map_close_reason` carries those bytes into
                // `UnknownPeerStatus`, so the diagnostic survives without
                // handling the informational event here.
                HandshakeEvent::EarlyStatus { .. } => {}
                // ChallengeReplyMismatch: extra diagnostics; AuthFailed follows.
                HandshakeEvent::ChallengeReplyMismatch => {}
                // CookieEncodingError: extra diagnostics; AuthFailed and
                // Closed follow in the same batch.
                HandshakeEvent::CookieEncodingError { .. } => {}
                // FlagNegotiationFailed: terminal event after the per-flag
                // MissingMandatoryFlag sequence; report the full accumulated set.
                HandshakeEvent::FlagNegotiationFailed { .. } => {
                    return Err(DistBlockingError::MissingMandatoryFlags {
                        missing: missing_flags,
                    });
                }
                // AcceptorUpPending: only emitted on the acceptor path; not
                // expected in the initiator loop.
                HandshakeEvent::AcceptorUpPending { .. } => {}
                // WaitPending: only emitted on the acceptor up_pending path;
                // not expected in the initiator loop.
                HandshakeEvent::WaitPending { .. } => {}
                // DynamicPeerName: only emitted on the acceptor path when the
                // peer sends a DFLAG_NAME_ME send_name; not expected on the
                // initiator path.
                HandshakeEvent::CookieSelection { .. } => {
                    unreachable!("blocking adapter does not defer accept-cookie selection")
                }
                HandshakeEvent::DynamicPeerName { .. } => {}
            }
        }
    };

    // Use `into_connection_with_remainder` so any bytes the peer pipelined
    // immediately after the final `challenge_ack` -- read into the same
    // 4096-byte chunk -- are not silently dropped.  The returned `remainder`
    // holds post-handshake bytes buffered inside the Handshake; they are fed
    // into the Connection before the first steady-state poll so the pipelined
    // message is delivered rather than lost.
    let (connection, remainder) = handshake
        .into_connection_with_remainder()
        .expect("Handshake::into_connection_with_remainder invariant: HandshakeComplete was observed in the loop above");

    // Steady-state timeouts.
    socket
        .set_read_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Read { source })?;
    socket
        .set_write_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Write { source })?;

    let now = options.tick.clock_now();
    // Use the acceptor-assigned identity on a dynamic-name connection; otherwise
    // the configured local identity.
    let (local_node_name, local_creation) =
        assigned_identity.unwrap_or_else(|| (local.node_name.clone(), local.creation()));
    let mut dist_conn = build_dist_connection(
        socket,
        connection,
        peer_info,
        negotiated_flags,
        options.tick.clone(),
        now,
        local_node_name,
        local_creation,
    )?;

    // If the peer pipelined post-handshake bytes, process them now so they
    // are available on the first poll rather than waiting for the next read.
    // Routed through the shared remainder owner (`feed_remainder`): a BadFrame
    // sets `closed_signaled` and enqueues `DistEvent::Closed` the same way the
    // steady-state poll loop does, and pipelined ticks are counted.
    if let Err(source) = dist_conn.state.feed_remainder(remainder) {
        return Err(DistBlockingError::DecodeAfterHandshake { source });
    }

    Ok(dist_conn)
}

/// Acceptor handshake logic shared between [`crate::blocking::DistListener`] and
/// [`crate::blocking::DistListenerNoEpmd`].
///
/// `cookie` was validated as Latin-1 when the listener was bound.
pub(crate) fn run_acceptor_handshake_inner(
    mut stream: TcpStream,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    accept_predicate: &dyn Fn(&NodeName) -> AcceptDecision,
) -> Result<DistConnection, DistBlockingError> {
    // See `connect` for why a `set_nodelay` failure is fatal rather than
    // best-effort. It is fatal to *this connection* only: the error leaves
    // `accept_with_timeout` the same way `AuthFailed` or
    // `PeerOutsideLocalSubnet` do, and the caller's accept loop carries on --
    // which is OTP's scope too, where `?shutdown2` ends the spawned
    // `do_accept` process and `accept_loop` keeps accepting
    // (`inet_tcp_dist.erl:297-302,339`).
    stream
        .set_nodelay(true)
        .map_err(|source| DistBlockingError::SocketOption {
            option: "nodelay",
            source,
        })?;
    // The handshake deadlines are part of connection admission: the frame
    // reads below and the state-machine loop both rely on the per-syscall
    // `SO_RCVTIMEO` / `SO_SNDTIMEO` these calls install (see
    // `is_timeout_error`'s contract), so a failed installation is fatal to
    // this connection rather than silently leaving the peer reads unbounded.
    stream
        .set_read_timeout(Some(options.handshake_timeout))
        .map_err(|source| DistBlockingError::SocketOption {
            option: "read_timeout",
            source,
        })?;
    stream
        .set_write_timeout(Some(options.handshake_timeout))
        .map_err(|source| DistBlockingError::SocketOption {
            option: "write_timeout",
            source,
        })?;

    // Read the send_name frame (2-byte length prefix + body) into one buffer:
    // the predicate parses the body, and the state machine replays the whole
    // frame.
    let mut len_buf = [0u8; 2];
    stream
        .read_exact(&mut len_buf)
        .map_err(acceptor_pre_read_err)?;
    let frame_len = u16::from_be_bytes(len_buf) as usize;
    let mut full_frame = vec![0u8; 2 + frame_len];
    full_frame[..2].copy_from_slice(&len_buf);
    stream
        .read_exact(&mut full_frame[2..])
        .map_err(acceptor_pre_read_err)?;
    let frame_body = &full_frame[2..];

    let peer_name_parsed = crate::send_name_peer(frame_body);

    let decision = match &peer_name_parsed {
        Some(name) => accept_predicate(name),
        None => AcceptDecision::Accept,
    };

    match decision {
        AcceptDecision::Accept => run_acceptor_state_machine_inner(
            stream,
            local,
            cookie,
            options,
            accept_predicate,
            &full_frame,
        ),
        AcceptDecision::AllowSimultaneous => run_manual_acceptor_handshake_inner(
            stream,
            local,
            cookie,
            options,
            frame_body,
            b"ok_simultaneous",
        ),
        // The state machine parses the peer's flags and name from the full
        // framed send_name, then routes through the up_pending path via
        // mark_up_pending().
        AcceptDecision::UpPending => run_up_pending_acceptor_handshake_inner(
            stream,
            local,
            cookie,
            options,
            accept_predicate,
            &full_frame,
        ),
        AcceptDecision::Refuse => {
            let status_frame = encode_status_frame(b"nok").expect("static status 'nok' fits u16");
            let status_write_error = stream.write_all(&status_frame).err();
            Err(DistBlockingError::AcceptRefused {
                peer: peer_name_parsed,
                decision: AcceptDecision::Refuse,
                status_write_error,
            })
        }
        AcceptDecision::NotAllowed => {
            let status_frame = encode_status_frame(b"not_allowed").expect("static status fits u16");
            let status_write_error = stream.write_all(&status_frame).err();
            Err(DistBlockingError::AcceptRefused {
                peer: peer_name_parsed,
                decision: AcceptDecision::NotAllowed,
                status_write_error,
            })
        }
        AcceptDecision::AlreadyPending => {
            // OTP `dist_util.erl:361-364`: `already_pending -> ?shutdown(Node)`.
            // Silent close: drop the socket without any `send_status` frame.
            drop(stream);
            Err(DistBlockingError::AcceptRefused {
                peer: peer_name_parsed,
                decision: AcceptDecision::AlreadyPending,
                status_write_error: None,
            })
        }
    }
}

pub(crate) fn run_acceptor_state_machine_inner(
    mut stream: TcpStream,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    accept_predicate: &dyn Fn(&NodeName) -> AcceptDecision,
    initial_bytes: &[u8],
) -> Result<DistConnection, DistBlockingError> {
    let mut handshake = Handshake::accept(local.clone(), cookie, Framing::Packet2);

    // Feed already-read send_name bytes.
    let events = handshake.feed_bytes(initial_bytes);
    // Accumulate every MissingMandatoryFlag in this batch; report the full set
    // on the terminal FlagNegotiationFailed (OTP check_mandatory/3).
    let mut missing_flags = DFlags::from_bits(0);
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
                missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
            }
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(DistBlockingError::PeerVersionTooOld { peer_supports });
            }
            // FlagNegotiationFailed: terminal event after the per-flag
            // MissingMandatoryFlag sequence; report the full accumulated set.
            HandshakeEvent::FlagNegotiationFailed { .. } => {
                return Err(DistBlockingError::MissingMandatoryFlags {
                    missing: missing_flags,
                });
            }
            // The following variants cannot fire from AwaitingName (the only
            // state active when this initial feed_bytes call processes the
            // send_name frame).  The state machine never transitions to Complete
            // or emits initiator-side events on the acceptor path.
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
            HandshakeEvent::ChallengeReplyMismatch => unreachable!(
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
                    &mut stream,
                    &mut handshake,
                    options,
                    accept_predicate,
                    host,
                )?;
            }
        }
    }

    let mut read_buf = vec![0u8; 4096];
    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = match stream.read(&mut read_buf) {
            Ok(0) => {
                return Err(DistBlockingError::ClosedDuringHandshake {
                    reason: crate::CloseReason::Eof,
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
        // Accumulate every MissingMandatoryFlag in this batch; report the full
        // set on the terminal FlagNegotiationFailed (OTP check_mandatory/3).
        let mut missing_flags = DFlags::from_bits(0);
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
                    missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(map_close_reason(reason));
                }
                HandshakeEvent::StatusAlive { .. } => {}
                HandshakeEvent::DynamicNameProposed { .. } => {}
                HandshakeEvent::EarlyStatus { .. } => {}
                HandshakeEvent::ChallengeReplyMismatch => {}
                HandshakeEvent::CookieEncodingError { .. } => {}
                HandshakeEvent::FlagNegotiationFailed { .. } => {
                    return Err(DistBlockingError::MissingMandatoryFlags {
                        missing: missing_flags,
                    });
                }
                // AcceptorUpPending: not expected on the normal acceptor path.
                HandshakeEvent::AcceptorUpPending { .. } => {}
                // WaitPending: only emitted on the up_pending path; not
                // expected on the normal acceptor path.
                HandshakeEvent::WaitPending { .. } => {}
                HandshakeEvent::CookieSelection { .. } => {
                    unreachable!("blocking adapter does not defer accept-cookie selection")
                }
                HandshakeEvent::DynamicPeerName { host, .. } => {
                    handle_dynamic_peer_name(
                        &mut stream,
                        &mut handshake,
                        options,
                        accept_predicate,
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
        .set_read_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Read { source })?;
    stream
        .set_write_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Write { source })?;

    let now = options.tick.clock_now();
    let mut dist_conn = build_dist_connection(
        stream,
        connection,
        peer_info,
        negotiated_flags,
        options.tick.clone(),
        now,
        local.node_name.clone(),
        local.creation(),
    )?;

    // Feed any bytes the peer pipelined after the final challenge_reply frame.
    // Routed through the shared remainder owner (`feed_remainder`) so the
    // tick accounting and the BadFrame close path are identical to the TLS
    // adapter and the steady-state poll loop (driver.rs).
    if let Err(source) = dist_conn.state.feed_remainder(remainder) {
        return Err(DistBlockingError::DecodeAfterHandshake { source });
    }

    Ok(dist_conn)
}

/// Acceptor handshake for the up_pending simultaneous-connect path.
///
/// Called when the caller's accept predicate returns
/// [`AcceptDecision::UpPending`]. Feeds the already-read `send_name` bytes
/// into an acceptor state machine that has been pre-configured to take the
/// `up_pending` branch via [`Handshake::mark_up_pending`]:
///
/// 1. The state machine parses `recv_name` and emits
///    `WriteBytes("salive")` instead of the normal `WriteBytes("ok") +
///    WriteBytes(challenge)`.
/// 2. The adapter writes `"alive"` and then reads the initiator's reply.
/// 3. On `"strue"` the state machine emits `WriteBytes(challenge)` and the
///    handshake continues normally.
/// 4. On `"sfalse"` the state machine transitions to
///    `Failed(PeerAbortedAlive)`; the adapter maps this to
///    [`crate::blocking::DistBlockingError::PeerAbortedAlive`].
///
/// Reference: `dist_util.erl` `do_alive/1` ~385-388 and
/// `recv_status_reply/1` ~1092-1110.
pub(crate) fn run_up_pending_acceptor_handshake_inner(
    stream: TcpStream,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    accept_predicate: &dyn Fn(&NodeName) -> AcceptDecision,
    initial_bytes: &[u8],
) -> Result<DistConnection, DistBlockingError> {
    // Reuse the normal acceptor state machine path, but mark the handshake
    // as up_pending so handle_recv_name takes the alive branch.
    let mut handshake = Handshake::accept(local.clone(), cookie, Framing::Packet2);
    handshake.mark_up_pending();
    run_up_pending_state_machine_inner(
        stream,
        local,
        options,
        accept_predicate,
        initial_bytes,
        handshake,
    )
}

/// Drive the up_pending-marked acceptor state machine over the given stream.
///
/// Feeds `initial_bytes` (the pre-read `send_name` frame) first, then enters
/// the read loop. The `AwaitingAliveReply` state is handled transparently by
/// the sans-io state machine; the adapter loop only needs to write bytes and
/// handle `HandshakeComplete` / error events as usual.
fn run_up_pending_state_machine_inner(
    mut stream: TcpStream,
    local: &HandshakeIdentity,
    options: &AcceptOptions,
    accept_predicate: &dyn Fn(&NodeName) -> AcceptDecision,
    initial_bytes: &[u8],
    mut handshake: Handshake,
) -> Result<DistConnection, DistBlockingError> {
    // Write timeout already set by the caller (run_acceptor_handshake_inner).
    // Write any output from the initial send_name frame (i.e. "salive").
    let events = handshake.feed_bytes(initial_bytes);
    // Accumulate every MissingMandatoryFlag in this batch; report the full set
    // on the terminal FlagNegotiationFailed (OTP check_mandatory/3).
    let mut missing_flags = DFlags::from_bits(0);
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
                missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
            }
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(DistBlockingError::PeerVersionTooOld { peer_supports });
            }
            // AcceptorUpPending: informational; the "salive" WriteBytes was
            // already dispatched above.  Emitted alongside WriteBytes when
            // up_pending is set and recv_name succeeds.
            HandshakeEvent::AcceptorUpPending { .. } => {}
            // FlagNegotiationFailed: terminal event after the per-flag
            // MissingMandatoryFlag sequence; report the full accumulated set.
            HandshakeEvent::FlagNegotiationFailed { .. } => {
                return Err(DistBlockingError::MissingMandatoryFlags {
                    missing: missing_flags,
                });
            }
            // The following variants cannot fire from AwaitingName on the up_pending
            // acceptor path.  The state machine processes only the send_name frame
            // in this call; Complete and initiator-side events are impossible here.
            HandshakeEvent::HandshakeComplete { .. } => unreachable!(
                "HandshakeComplete cannot fire from AwaitingName on the up_pending acceptor path"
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
            HandshakeEvent::WaitPending { .. } => unreachable!(
                "WaitPending cannot fire from AwaitingName; \
                 only emitted after challenge_reply on the up_pending path"
            ),
            HandshakeEvent::CookieSelection { .. } => {
                unreachable!("blocking adapter does not defer accept-cookie selection")
            }
            HandshakeEvent::DynamicPeerName { host, .. } => {
                handle_dynamic_peer_name(
                    &mut stream,
                    &mut handshake,
                    options,
                    accept_predicate,
                    host,
                )?;
            }
        }
    }

    // Check whether the state machine transitioned to AwaitingAliveReply
    // (expected after send_name in up_pending mode) or failed early.
    if matches!(handshake.state(), HandshakeState::Failed(_)) {
        // Already failed (e.g. missing mandatory flags); map_close_reason will
        // have been called via the Closed event above.
        return Err(DistBlockingError::ClosedDuringHandshake {
            reason: CloseReason::ProtocolError(Box::new(DistError::PeerStatusNotAllowed)),
        });
    }

    // Continue the read loop. The state machine handles the alive reply
    // automatically in AwaitingAliveReply and then transitions to
    // AwaitingChallengeReply after emitting WriteBytes(challenge).
    let mut read_buf = vec![0u8; 4096];
    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = match stream.read(&mut read_buf) {
            Ok(0) => {
                return Err(DistBlockingError::ClosedDuringHandshake {
                    reason: crate::CloseReason::Eof,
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
        // Accumulate every MissingMandatoryFlag in this batch; report the full
        // set on the terminal FlagNegotiationFailed (OTP check_mandatory/3).
        let mut missing_flags = DFlags::from_bits(0);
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
                    missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(map_close_reason(reason));
                }
                HandshakeEvent::AcceptorUpPending { .. } => {}
                HandshakeEvent::StatusAlive { .. } => {}
                HandshakeEvent::DynamicNameProposed { .. } => {}
                HandshakeEvent::EarlyStatus { .. } => {}
                HandshakeEvent::ChallengeReplyMismatch => {}
                HandshakeEvent::CookieEncodingError { .. } => {}
                HandshakeEvent::FlagNegotiationFailed { .. } => {
                    return Err(DistBlockingError::MissingMandatoryFlags {
                        missing: missing_flags,
                    });
                }
                HandshakeEvent::CookieSelection { .. } => {
                    unreachable!("blocking adapter does not defer accept-cookie selection")
                }
                HandshakeEvent::DynamicPeerName { host, .. } => {
                    handle_dynamic_peer_name(
                        &mut stream,
                        &mut handshake,
                        options,
                        accept_predicate,
                        host,
                    )?;
                }
                // WaitPending: the sans-io machine paused after validating
                // challenge_reply on the up_pending path, between
                // challenge_reply validation and challenge_ack send. This
                // mirrors OTP's `wait_pending/1` in `dist_util.erl:371-381`,
                // where net_kernel is asked to confirm the old connection is
                // dead before the new one sends `challenge_ack`.
                //
                // When `options.wait_pending_resolver` is `Some`, invoke it
                // so cluster builders using a shared listener with
                // `AcceptDecision::UpPending` can coordinate the death of the
                // old per-peer connection before allowing the new one to
                // complete. An `Err` return aborts the handshake with
                // `WaitPendingRejected`; the peer sees the connection close
                // without receiving a `challenge_ack`.
                //
                // When `None` (the default), auto-resolve immediately --
                // correct for single-connection clients but loses OTP's
                // split-brain protection for visible-node cluster members.
                HandshakeEvent::WaitPending { peer_name } => {
                    if let Some(resolver) = options.wait_pending_resolver.as_ref() {
                        resolver(&peer_name)
                            .map_err(|source| DistBlockingError::WaitPendingRejected { source })?;
                    }
                    // Resolver Ok (or unset): resume by acking and completing.
                    let resolve_events = handshake.resolve_pending();
                    for rev in resolve_events {
                        match rev {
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
                            // resolve_pending only emits WriteBytes(ack) +
                            // HandshakeComplete; both are handled above.
                            // No other variants are produced by this call.
                            other => unreachable!(
                                "resolve_pending cannot emit {other:?}; \
                                 sans-io contract: only WriteBytes + HandshakeComplete"
                            ),
                        }
                    }
                }
            }
        }
    };

    let (connection, remainder) = handshake.into_connection_with_remainder().expect(
        "Handshake::into_connection_with_remainder invariant: HandshakeComplete was observed",
    );

    stream
        .set_read_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Read { source })?;
    stream
        .set_write_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Write { source })?;

    let now = options.tick.clock_now();
    let mut dist_conn = build_dist_connection(
        stream,
        connection,
        peer_info,
        negotiated_flags,
        options.tick.clone(),
        now,
        local.node_name.clone(),
        local.creation(),
    )?;

    // Feed any pipelined post-handshake bytes through the shared remainder
    // owner (`feed_remainder`) for the same tick accounting and BadFrame
    // close path as the other acceptor variants.
    if let Err(source) = dist_conn.state.feed_remainder(remainder) {
        return Err(DistBlockingError::DecodeAfterHandshake { source });
    }

    Ok(dist_conn)
}

pub(crate) fn run_manual_acceptor_handshake_inner(
    mut stream: TcpStream,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    frame_body: &[u8],
    status_bytes: &[u8],
) -> Result<DistConnection, DistBlockingError> {
    // Reject legacy 'n' (OTP 22 and older) before touching any other frame
    // fields. The AllowSimultaneous path bypasses the Handshake state machine,
    // so version detection must be explicit here.
    if frame_body.first().copied() == Some(b'n') {
        let peer_supports = if frame_body.len() >= 3 {
            Some(u16::from_be_bytes([frame_body[1], frame_body[2]]))
        } else {
            None
        };
        return Err(DistBlockingError::PeerVersionTooOld { peer_supports });
    }

    let peer_flags_bits = if frame_body.len() >= 9 {
        u64::from_be_bytes(frame_body[1..9].try_into().unwrap_or([0u8; 8]))
    } else {
        DFlags::default().bits()
    };
    // Expand expand_mandatory_25_flag on the PEER flags only, then intersect
    // with the local flags as-is. This mirrors OTP exactly:
    //   PreOtherFlags = expand_mandatory_25_flag(PreOtherFlags0)  (dist_util.erl:210, peer)
    //   PreThisFlags  = make_this_flags(...)                      (dist_util.erl:212-213, NOT expanded)
    //   ChosenFlags   = adjust_flags(PreThisFlags, PreOtherFlags) (dist_util.erl:232, the AND)
    // A peer that sets DFLAG_MANDATORY_25_DIGEST without the individual flags
    // is asserting they are all set; expanding the peer side recovers them.
    // The local side is NOT expanded: OTP's `this_flags` come from
    // `make_this_flags`, which never runs `expand_mandatory_25_flag`. Expanding
    // it here would AND a mandatory-25 bit into existence that the local node
    // never advertised (harmless with DFlags::default(), which already carries
    // every individual mandatory-25 bit, but wrong for a non-default config).
    let expanded_peer_flags_bits = expand_mandatory_25_flag(peer_flags_bits);
    let negotiated_flags = DFlags::from_bits(local.dflags.bits() & expanded_peer_flags_bits);

    // Validate that the peer advertises all mandatory flags BEFORE committing
    // the positive `ok_simultaneous` status to the wire. Mirrors the main
    // acceptor state machine (crate::handshake) and OTP's
    // `dist_util.erl:222` `check_dflags`, which runs before the status-bearing
    // pending decision (`mark_pending` -> send_challenge) on the acceptor
    // side (dist.h:80-98 defines the set). A peer that fails admission must
    // observe `not_allowed`, never a positive status followed by a rejection.
    let missing_mandatory = DFLAG_DIST_MANDATORY & !expanded_peer_flags_bits;
    if missing_mandatory != 0 {
        let status_frame = encode_status_frame(b"not_allowed").expect("static status fits u16");
        stream.write_all(&status_frame).ok();
        return Err(DistBlockingError::MissingMandatoryFlags {
            missing: DFlags::from_bits(missing_mandatory),
        });
    }

    // Send custom status. `status_bytes` is always a small static literal
    // (`b"ok_simultaneous"`); the propagated `?` is defensive.
    let status_frame = encode_status_frame(status_bytes)?;
    stream.write_all(&status_frame).map_err(|e| {
        if is_timeout_error(&e) {
            DistBlockingError::Timeout {
                stage: TimeoutStage::AcceptHandshakeWrite,
            }
        } else {
            DistBlockingError::Write { source: e }
        }
    })?;

    // Use the canonical challenge generator, matching the main state-machine path.
    let challenge: u32 = gen_challenge();

    let local_name = local.node_name.to_string();
    // Send send_challenge with the FULL local flag set (pre-intersection).
    // OTP sends PreThisFlags (the make_this_flags output) in send_challenge at
    // dist_util.erl:228; adjust_flags (intersection with the peer) happens at
    // :232 AFTER the frame is on the wire. In this crate's flag model the
    // caller pre-configures the complete advertised set in
    // HandshakeIdentity.dflags (DFLAG_PUBLISHED / DFLAG_NAME_ME / the mandatory
    // set are the caller's responsibility per DFlags::default's docs), so
    // local.dflags IS the make_this_flags analogue; send it raw. This matches
    // the non-manual acceptor path, which also sends local.dflags.bits()
    // verbatim (crate::handshake continue_acceptor_after_name).
    let challenge_frame = build_send_challenge_frame(
        local.dflags.bits(),
        challenge,
        local.creation(),
        &local_name,
    )?;
    stream.write_all(&challenge_frame).map_err(|e| {
        if is_timeout_error(&e) {
            DistBlockingError::Timeout {
                stage: TimeoutStage::AcceptHandshakeWrite,
            }
        } else {
            DistBlockingError::Write { source: e }
        }
    })?;

    // Read challenge_reply. The socket carries the handshake read deadline,
    // so a timeout here must surface as `Timeout { AcceptHandshakeRead }`,
    // the same stage the state-machine acceptor's read loop reports.
    let mut len_buf = [0u8; 2];
    stream
        .read_exact(&mut len_buf)
        .map_err(acceptor_pre_read_err)?;
    let reply_len = u16::from_be_bytes(len_buf) as usize;
    let mut reply_body = vec![0u8; reply_len];
    stream
        .read_exact(&mut reply_body)
        .map_err(acceptor_pre_read_err)?;

    // This reader owns the complete declared frame, so the reply must be
    // exactly OTP's shape: `[r][challenge:4][digest:16]` = 21 bytes. OTP's
    // `recv_challenge_reply` (`dist_util.erl:987-1010`) matches
    // `[$r, CB3, CB2, CB1, CB0 | SumB] when length(SumB) =:= 16` -- trailing
    // bytes inside the declared frame fail the pattern and shut the
    // connection down, exactly like a digest mismatch's neighbour
    // `{recv_challenge_reply_failed, Other}`. The shared state-machine
    // handler applies the same exact extent.
    if reply_body.len() != 21 || reply_body[0] != b'r' {
        return Err(DistBlockingError::AuthFailed {
            stage: crate::AuthStage::ChallengeReply,
        });
    }
    let received_digest: [u8; 16] = reply_body[5..21]
        .try_into()
        .expect("21-byte reply body has a 16-byte digest at [5..21]");
    let expected_digest = compute_digest(cookie, challenge);
    if received_digest != expected_digest {
        return Err(DistBlockingError::AuthFailed {
            stage: crate::AuthStage::ChallengeReply,
        });
    }

    let initiator_challenge = u32::from_be_bytes(
        reply_body[1..5]
            .try_into()
            .expect("4-byte challenge at [1..5]"),
    );

    let ack_digest = compute_digest(cookie, initiator_challenge);
    let ack_frame = build_challenge_ack_frame(&ack_digest);
    stream.write_all(&ack_frame).map_err(|e| {
        if is_timeout_error(&e) {
            DistBlockingError::Timeout {
                stage: TimeoutStage::AcceptHandshakeWrite,
            }
        } else {
            DistBlockingError::Write { source: e }
        }
    })?;

    // Parse send_name fields. OTP's `recv_name_new`
    // (`dist_util.erl:773-794`) shuts down the connection on a malformed
    // frame -- it never fabricates a synthetic peer name to keep going.
    // Mirror that here: surface `HandshakeFrameMalformed` rather than
    // continue under a fake `unknown@unknown` identity (which would
    // also break legacy-peer reply matching downstream).
    if frame_body.len() < 15 {
        return Err(DistBlockingError::HandshakeFrameMalformed {
            frame: "send_name",
            reason: "truncated body (expected >= 15 bytes for 'N' frame)",
        });
    }
    let peer_creation = u32::from_be_bytes(frame_body[9..13].try_into().expect("4-byte slice"));
    let name_len = u16::from_be_bytes([frame_body[13], frame_body[14]]) as usize;
    if frame_body.len() < 15 + name_len {
        return Err(DistBlockingError::HandshakeFrameMalformed {
            frame: "send_name",
            reason: "declared name length exceeds frame body",
        });
    }
    let name_bytes = &frame_body[15..15 + name_len];
    let name_str = std::str::from_utf8(name_bytes).map_err(|_| {
        DistBlockingError::HandshakeFrameMalformed {
            frame: "send_name",
            reason: "non-UTF-8 bytes in peer node name",
        }
    })?;
    let peer_node_name =
        NodeName::parse(name_str).map_err(|_| DistBlockingError::HandshakeFrameMalformed {
            frame: "send_name",
            reason: "peer node name is not a valid `name@host`",
        })?;

    let peer_info = PeerInfo {
        name: peer_node_name,
        creation: peer_creation,
    };

    let connection = Connection::establish(negotiated_flags, local.creation(), peer_info.creation);

    stream
        .set_read_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Read { source })?;
    stream
        .set_write_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Write { source })?;

    let now = options.tick.clock_now();
    build_dist_connection(
        stream,
        connection,
        peer_info,
        negotiated_flags,
        options.tick.clone(),
        now,
        local.node_name.clone(),
        local.creation(),
    )
}

/// Assemble the post-handshake [`DistConnection`] and hand the socket to the
/// steady-state driver.
///
/// This is the single point where a plaintext connection crosses from the
/// handshake's blocking, `SO_RCVTIMEO`-bounded socket into the driver's
/// non-blocking one, so the mode flip lives here: once, on the way in, rather
/// than simulated per send and per poll cycle. A failure is fatal to the
/// connection -- every driver function is written against non-blocking
/// semantics -- so it surfaces as `SocketOption` instead of being discarded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_dist_connection(
    socket: TcpStream,
    connection: Connection,
    peer_info: PeerInfo,
    negotiated_flags: DFlags,
    tick: TickConfig,
    now: Instant,
    local_node_name: NodeName,
    local_creation: u32,
) -> Result<DistConnection, DistBlockingError> {
    socket
        .set_nonblocking(true)
        .map_err(|source| DistBlockingError::SocketOption {
            option: "nonblocking",
            source,
        })?;
    let state = BlockingDistState::new(
        connection,
        peer_info,
        negotiated_flags,
        tick,
        now,
        local_node_name,
        local_creation,
    );
    let wakeup = WakeupPipe::new().map_err(|source| DistBlockingError::SocketOption {
        option: "wakeup",
        source,
    })?;
    Ok(DistConnection {
        socket: Some(socket),
        state,
        wakeup_rx: wakeup.rx,
        wakeup_tx: wakeup.tx,
    })
}

pub(crate) fn handle_dynamic_peer_name(
    stream: &mut TcpStream,
    handshake: &mut Handshake,
    options: &AcceptOptions,
    accept_predicate: &dyn Fn(&NodeName) -> AcceptDecision,
    host: String,
) -> Result<(), DistBlockingError> {
    let Some(assigner) = options.dynamic_name_assigner.as_ref() else {
        let status_frame = encode_status_frame(b"not_allowed").expect("static status fits u16");
        stream.write_all(&status_frame).ok();
        return Err(DistBlockingError::PeerStatusNotAllowed);
    };
    let Some((name, creation)) = assigner(&host) else {
        let status_frame = encode_status_frame(b"not_allowed").expect("static status fits u16");
        stream.write_all(&status_frame).ok();
        return Err(DistBlockingError::PeerStatusNotAllowed);
    };
    let decision = accept_predicate(&name);
    if !matches!(decision, AcceptDecision::Accept) {
        let status_frame = encode_status_frame(b"not_allowed").expect("static status fits u16");
        let status_write_error = stream.write_all(&status_frame).err();
        return Err(DistBlockingError::AcceptRefused {
            peer: Some(name),
            decision,
            status_write_error,
        });
    }

    // Accumulate every MissingMandatoryFlag event in this batch; the sans-io
    // machine emits one per named missing flag followed by a single terminal
    // FlagNegotiationFailed, mirroring OTP's check_mandatory/3 full-list report
    // (dist_util.erl). Reporting on the first event would discard the rest.
    let mut missing_flags = DFlags::from_bits(0);
    for event in handshake.assign_dynamic_peer(name, creation) {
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
            HandshakeEvent::Closed { reason } => return Err(map_close_reason(reason)),
            HandshakeEvent::AuthFailed { stage } => {
                return Err(DistBlockingError::AuthFailed { stage });
            }
            HandshakeEvent::MissingMandatoryFlag { flag } => {
                missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
            }
            HandshakeEvent::UnsupportedVersion { peer_supports } => {
                return Err(DistBlockingError::PeerVersionTooOld { peer_supports });
            }
            HandshakeEvent::FlagNegotiationFailed { .. } => {
                return Err(DistBlockingError::MissingMandatoryFlags {
                    missing: missing_flags,
                });
            }
            other => unreachable!(
                "assign_dynamic_peer cannot emit {other:?}; \
                 sans-io contract: only WriteBytes or terminal errors"
            ),
        }
    }
    Ok(())
}

/// Resolve a peer `host:port` to a `SocketAddr`, respecting address options.
pub(crate) fn resolve_peer(
    host: &str,
    port: u16,
    options: &ConnectOptions,
) -> Result<SocketAddr, DistBlockingError> {
    if let Some(ip) = options.address {
        let addr = SocketAddr::new(ip, port);
        let passes = match options.address_family {
            AddressFamily::V4 => addr.is_ipv4(),
            AddressFamily::V6 => addr.is_ipv6(),
            AddressFamily::Auto => true,
        };
        if !passes {
            return Err(DistBlockingError::NoAddress {
                host: host.to_owned(),
                family: options.address_family,
            });
        }
        return Ok(addr);
    }

    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|source| DistBlockingError::Resolve {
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
        .ok_or_else(|| DistBlockingError::NoAddress {
            host: host.to_owned(),
            family: options.address_family,
        })
}

#[cfg(test)]
mod tests {
    use super::map_close_reason;
    use crate::blocking::error::DistBlockingError;
    use crate::{CloseReason, DFlags, DistError};

    /// The AllowSimultaneous manual path rejects a legacy `'n'` send_name
    /// before reading or writing any further frame, surfacing
    /// `PeerVersionTooOld` with the peer's declared version.
    ///
    /// Fail-when-reverted: the manual path bypasses the `Handshake` state
    /// machine, so losing its explicit version check would let a legacy
    /// frame's 3-byte body fail later with an untyped truncation error.
    #[test]
    fn manual_acceptor_rejects_legacy_n_before_the_state_machine() {
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let accepted =
            std::thread::spawn(move || listener.accept().map(|(s, _)| s).expect("accept"));

        let stream = TcpStream::connect(addr).expect("connect loopback");
        let accepted = accepted.join().expect("accept thread");
        // The legacy rejection fires before any frame I/O, so the client
        // socket never carries traffic; it is held open until the acceptor's
        // stream is consumed below.
        let _ = stream;

        let local = crate::HandshakeIdentity::new(
            crate::NodeName::parse("acceptor@127.0.0.1").expect("valid"),
            1,
            crate::HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let options = crate::blocking::AcceptOptions::default();
        // Legacy send_name body: tag 'n' + 16-bit version 6.
        let frame_body: &[u8] = b"n\x00\x06";

        let err = super::run_manual_acceptor_handshake_inner(
            accepted,
            &local,
            "cookie",
            &options,
            frame_body,
            b"ok_simultaneous",
        )
        .expect_err("legacy 'n' must be rejected on the manual path");

        match err {
            DistBlockingError::PeerVersionTooOld {
                peer_supports: Some(6),
            } => {}
            other => panic!("expected PeerVersionTooOld(Some(6)), got: {other}"),
        }
    }

    /// a close caused by `DistError::MandatoryFlagsMissing` must route
    /// to the typed `MissingMandatoryFlags` variant carrying the `missing`
    /// bitmask, not the generic `ClosedDuringHandshake` fallthrough (which
    /// discards the bitmask). Mirrors OTP `dist_util.erl` `check_dflags`
    /// `?shutdown2(Node, {check_dflags_failed, Missing})`.
    ///
    /// Fail-when-reverted: before the routing arm, `MandatoryFlagsMissing` hits
    /// the `_ => {}` fallthrough and surfaces as `ClosedDuringHandshake`.
    #[test]
    fn mandatory_flags_missing_routes_to_typed_bitmask() {
        let missing = DFlags::from_bits(0x1_0000 | 0x0100_0000);
        let reason =
            CloseReason::ProtocolError(Box::new(DistError::MandatoryFlagsMissing { missing }));

        match map_close_reason(reason) {
            DistBlockingError::MissingMandatoryFlags { missing: got } => {
                assert_eq!(got.bits(), missing.bits(), "bitmask must survive the close");
            }
            other => panic!("expected MissingMandatoryFlags, got: {other}"),
        }
    }

    /// a close caused by `DistError::UnknownStatus` must route to the
    /// typed `UnknownPeerStatus` variant carrying the raw status bytes, not the
    /// generic `ClosedDuringHandshake` fallthrough. Mirrors OTP
    /// `dist_util.erl:1081-1083`
    /// `?shutdown2({Node, Socket}, {recv_status_failed, unknown, Other})`.
    ///
    /// Fail-when-reverted: before the routing arm, `UnknownStatus` hits the
    /// `_ => {}` fallthrough and the status bytes are buried in
    /// `ClosedDuringHandshake.reason`.
    #[test]
    fn unknown_status_routes_to_typed_payload() {
        let bytes = b"wat".to_vec();
        let reason = CloseReason::ProtocolError(Box::new(DistError::UnknownStatus {
            bytes: bytes.clone(),
        }));

        match map_close_reason(reason) {
            DistBlockingError::UnknownPeerStatus { status } => {
                assert_eq!(status, bytes, "raw status bytes must survive the close");
            }
            other => panic!("expected UnknownPeerStatus, got: {other}"),
        }
    }
}
