use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};

use crate::{AuthStage, CloseReason, DFlags, DistError};
use erly_epmd::blocking::AddressFamily;
use erly_symbols::NodeName;

use crate::blocking::events::TimeoutStage;
use crate::blocking::options::AcceptDecision;

/// Errors returned by the plaintext blocking adapter ([`crate::blocking`]).
#[derive(Debug)]
pub enum DistBlockingError {
    /// The EPMD `port_please` call failed.
    EpmdLookup {
        /// The underlying EPMD adapter error.
        source: erly_epmd::blocking::EpmdBlockingError,
    },
    /// The EPMD registration call failed.
    EpmdRegister {
        /// The underlying EPMD adapter error.
        source: erly_epmd::blocking::EpmdBlockingError,
    },
    /// The peer node is not registered with EPMD.
    PeerNotRegistered {
        /// The full node name that was not found.
        name: String,
    },
    /// DNS / address resolution failed for the peer host.
    Resolve {
        /// The hostname that failed to resolve.
        host: String,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// DNS resolved but no address matched the requested address family.
    NoAddress {
        /// The hostname that was resolved.
        host: String,
        /// The address-family filter that was applied.
        family: AddressFamily,
    },
    /// TCP connect to the peer failed.
    Connect {
        /// The address that was attempted.
        addr: SocketAddr,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// TCP bind failed.
    Bind {
        /// The address that was attempted.
        addr: SocketAddr,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// TCP accept failed.
    Accept {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Applying a mandatory socket option to a distribution socket failed.
    ///
    /// Every option this covers is load-bearing, so none is discarded:
    ///
    /// - `nodelay` is in OTP's forced option set for distribution sockets
    ///   (`inet_tcp_dist.erl:143` for the listener, re-applied per connection
    ///   by `f_setopts_pre_nodeup` at `inet_tcp_dist.erl:110-116`). OTP shuts
    ///   the connection down with `{f_setopts_pre_nodeup_failed, Error}` when
    ///   it fails (`dist_util.erl:542`); Nagle's algorithm would otherwise add
    ///   up to 200 ms of latency to every tick and short control frame.
    /// - `nonblocking` is the mode the whole steady-state driver is written
    ///   against (see [`BlockingTransport`](crate::blocking::BlockingTransport)). A
    ///   connection whose socket stayed blocking would park the caller's
    ///   thread inside `poll` instead of returning at the requested timeout.
    /// - `read_timeout` / `write_timeout` install the handshake deadlines the
    ///   acceptor's frame reads and state-machine loop rely on (see
    ///   [`is_timeout_error`](crate::blocking::is_timeout_error)'s contract).
    ///   Without them a peer can hold an acceptor thread indefinitely.
    /// - `wakeup` allocates the wakeup descriptor pair the driver's `select`
    ///   loop watches; without it the adapter cannot be constructed.
    ///
    /// This is a per-connection failure: an acceptor that sees it should drop
    /// the connection and keep accepting, which is what OTP's `accept_loop`
    /// does -- `?shutdown2` ends only the spawned `do_accept` process
    /// (`inet_tcp_dist.erl:297-302,339`).
    SocketOption {
        /// The option that could not be applied: `"nodelay"`, `"nonblocking"`,
        /// `"read_timeout"`, `"write_timeout"`, or `"wakeup"`.
        option: &'static str,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Writing to the socket failed.
    Write {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Reading from the socket failed.
    Read {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// A timeout occurred at the given stage.
    Timeout {
        /// Which stage timed out.
        stage: TimeoutStage,
    },
    /// The peer closed the connection mid-handshake.
    ClosedDuringHandshake {
        /// The reason the connection closed.
        reason: CloseReason,
    },
    /// Cookie digest mismatch; the peer used a different cookie.
    AuthFailed {
        /// Which handshake stage produced the failure.
        stage: AuthStage,
    },
    /// The configured cookie contains codepoints above U+00FF and cannot be
    /// encoded as Latin-1.
    ///
    /// OTP's `dist_util.erl:gen_digest/2` builds the digest from the
    /// atom's byte list (one byte per codepoint); codepoints above
    /// `0xFF` cannot be represented as a single Latin-1 byte. Mirrors
    /// the `{error, bad_cookie}` envelope OTP raises before any digest
    /// is computed, distinct from `AuthFailed` (which is a digest
    /// mismatch -- a successfully-computed digest disagreed with the
    /// peer's).
    ///
    /// Validated once at handshake entry rather than each `compute_digest`
    /// call so the digest function can trust a validated cookie and be
    /// infallible w.r.t. encoding.
    CookieNotLatin1 {
        /// The first offending codepoint (above U+00FF).
        codepoint: u32,
    },
    /// The peer uses an older dist protocol version than this build supports.
    PeerVersionTooOld {
        /// The version the peer reported, if it could be parsed.
        peer_supports: Option<u16>,
    },
    /// The peer did not set one or more flags that this build requires.
    ///
    /// `missing` is the bitwise AND of `DFLAG_DIST_MANDATORY` with the
    /// complement of the peer's expanded flag set -- i.e. every mandatory bit
    /// the peer failed to set after `expand_mandatory_25_flag` normalisation.
    /// Check individual bits against [`crate::DFlag`] variants or inspect
    /// the raw bitmask for unnamed legacy bits.
    MissingMandatoryFlags {
        /// The full set of absent mandatory bits (named and legacy).
        missing: DFlags,
    },
    /// `Connection::send` failed to encode the outbound message.
    ///
    /// Returned by [`crate::blocking::DistConnection::send`] when the sans-io encode step
    /// fails (e.g. the encoded frame exceeds `u32::MAX` bytes, or the message
    /// requires a capability flag that was not negotiated).
    EncodeOnSend {
        /// The underlying state-machine error.
        source: DistError,
    },
    /// The `Connection::feed_bytes` call returned a `BadFrame` event.
    DecodeAfterHandshake {
        /// The underlying state-machine error.
        source: DistError,
    },
    /// The internal write buffer had already reached
    /// `TickConfig::max_pending_writes_bytes` when another message was offered.
    WriteBufferFull {
        /// Bytes queued in the write buffer when the message was refused.
        pending_bytes: usize,
    },
    /// No inbound data was received within `TickConfig::net_ticktime`.
    PeerNotResponding,
    /// `TickConfig::tick_intensity` is outside the required `4..=1000` range,
    /// or backpressure thresholds are invalid. Also raised by
    /// `set_net_ticktime` when the rescaled tick cadence
    /// (`net_ticktime / tick_intensity`) would drop below one millisecond.
    InvalidTickConfig {
        /// Human-readable explanation.
        reason: &'static str,
    },
    /// The connection has reached its terminal closed state, so no further
    /// I/O is possible on it. This is the same surface whether the socket
    /// is still owned by the connection or already handed over via
    /// `into_inner`.
    Closed,
    /// Too many simultaneous handshakes are already in progress.
    TooManyPendingHandshakes {
        /// The configured limit.
        limit: u32,
    },
    /// A health-check reply did not match the expected shape.
    HealthCheckMismatch,
    /// The accept predicate refused the incoming connection.
    AcceptRefused {
        /// The peer node name (best-effort parsed from the wire frame).
        peer: Option<NodeName>,
        /// The decision that caused the refusal.
        decision: AcceptDecision,
        /// The I/O error from writing the status frame to the peer, if any.
        ///
        /// OTP's `send_status` treats a send failure as fatal
        /// (`dist_util.erl:1129-1137`). The connection is dropped on return
        /// regardless; this field preserves the diagnostic for callers that
        /// want to distinguish a clean refusal from one where the status
        /// frame could not be delivered. Exposed to callers through
        /// [`std::error::Error::source`] when present.
        status_write_error: Option<io::Error>,
    },

    /// The acceptor reported `nok`: the connection was rejected because a
    /// conflicting pending connection already exists.
    ///
    /// Surface of `DistError::PeerStatusNok` at the blocking adapter boundary.
    PeerStatusNok,

    /// The acceptor reported `not_allowed`: this node is not permitted to
    /// connect (missing mandatory flags or explicit deny policy).
    ///
    /// Surface of `DistError::PeerStatusNotAllowed` at the blocking adapter boundary.
    PeerStatusNotAllowed,

    /// The acceptor reported `alive` and we declined the takeover.
    ///
    /// Raised when `AliveResolution::Decline` is in effect (the default) and
    /// the acceptor sends status `"alive"`.
    ///
    /// Surface of `DistError::ConnectionAliveDeclined` at the blocking adapter boundary.
    ConnectionAliveDeclined,

    /// A handshake frame declared a length exceeding the correctness bound.
    ///
    /// Surface of `DistError::HandshakeFrameTooLarge` at the blocking adapter boundary.
    HandshakeFrameTooLarge {
        /// The length declared in the frame's length prefix.
        len: usize,
        /// The maximum the state machine accepts.
        max: usize,
    },

    /// The initiator replied `"false"` to the acceptor's `"alive"` status
    /// in the up_pending simultaneous-connect path.
    ///
    /// The initiator explicitly declined to continue with the new connection
    /// while the old one is still alive. This is a clean rejection, not a
    /// protocol error.
    ///
    /// Surface of `DistError::PeerAbortedAlive` at the blocking adapter boundary.
    PeerAbortedAlive,

    /// The acceptor received an unexpected body in the up_pending
    /// `recv_status_reply` frame.
    ///
    /// Surface of `DistError::BadAliveReply` at the blocking adapter boundary.
    BadAliveReply {
        /// The raw bytes received (after the `'s'` tag was stripped).
        got: Vec<u8>,
    },

    /// The peer's `recv_status` body was not one of the recognised status
    /// strings (`ok`, `ok_simultaneous`, `nok`, `not_allowed`, `alive`, or the
    /// `named:` prefix).
    ///
    /// OTP `dist_util.erl:1081-1083` surfaces the unknown status via
    /// `?shutdown2({Node, Socket}, {recv_status_failed, unknown, Other})`. The
    /// `status` field preserves the raw bytes the peer sent so a tool builder
    /// debugging a rejected connection can see exactly what arrived.
    ///
    /// Surface of `DistError::UnknownStatus` at the blocking adapter boundary.
    UnknownPeerStatus {
        /// The raw status bytes (after the `'s'` tag was stripped).
        status: Vec<u8>,
    },

    /// The up_pending `wait_pending_resolver` closure returned an error;
    /// the handshake was aborted before challenge_ack was sent. The peer
    /// will observe the connection closing without an ack.
    WaitPendingRejected {
        /// The error returned by the resolver closure.
        source: std::io::Error,
    },

    /// A handshake frame from the peer was structurally malformed.
    ///
    /// Raised on the up-front AllowSimultaneous send_name parse when the
    /// frame is truncated, declares an out-of-range name length, or carries
    /// non-UTF-8 bytes where a node name is expected. Mirrors OTP's
    /// `dist_util.erl:recv_name_new` clause failure, which shuts down the
    /// connection with `?shutdown({name, Data})` (lines 773-794). The peer
    /// identity is NOT fabricated -- a malformed send_name closes the
    /// connection rather than continuing under a synthetic name.
    HandshakeFrameMalformed {
        /// Which frame failed to parse (e.g. `"send_name"`).
        frame: &'static str,
        /// Human-readable reason (e.g. `"truncated body"`, `"non-UTF-8 name"`).
        reason: &'static str,
    },

    /// The peer's IP address is outside the listener's local subnet.
    ///
    /// Only produced when [`crate::blocking::AcceptOptions::check_ip`] is `true`.
    /// Mirrors OTP's `check_ip/2` in `inet_tcp_dist.erl:559-570`.
    PeerOutsideLocalSubnet {
        /// The peer IP that was rejected.
        peer: IpAddr,
    },
}

impl fmt::Display for DistBlockingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EpmdLookup { source } => {
                write!(f, "EPMD port lookup failed: {source}")
            }
            Self::EpmdRegister { source } => {
                write!(f, "EPMD registration failed: {source}")
            }
            Self::PeerNotRegistered { name } => {
                write!(f, "peer node {name:?} is not registered with EPMD")
            }
            Self::Resolve { host, source } => {
                write!(f, "DNS resolution failed for {host:?}: {source}")
            }
            Self::NoAddress { host, family } => write!(
                f,
                "no {family} address found for {host:?} after DNS resolution"
            ),
            Self::Connect { addr, source } => {
                write!(f, "TCP connect to {addr} failed: {source}")
            }
            Self::Bind { addr, source } => {
                write!(f, "TCP bind to {addr} failed: {source}")
            }
            Self::Accept { source } => {
                write!(f, "TCP accept failed: {source}")
            }
            Self::SocketOption { option, source } => {
                write!(
                    f,
                    "set_{option} failed on the distribution socket: {source}"
                )
            }
            Self::Write { source } => write!(f, "socket write failed: {source}"),
            Self::Read { source } => write!(f, "socket read failed: {source}"),
            Self::Timeout { stage } => write!(f, "distribution {stage} timed out"),
            Self::ClosedDuringHandshake { reason } => {
                write!(f, "connection closed during handshake: {reason}")
            }
            Self::AuthFailed { stage } => {
                write!(f, "authentication failed at {stage} stage (bad cookie)")
            }
            Self::CookieNotLatin1 { codepoint } => write!(
                f,
                "cookie contains codepoint U+{codepoint:04X} (> U+00FF); \
                 dist cookies must be representable as Latin-1"
            ),
            Self::HandshakeFrameMalformed { frame, reason } => {
                write!(f, "handshake frame {frame:?} malformed: {reason}")
            }
            Self::PeerVersionTooOld { peer_supports } => match peer_supports {
                Some(v) => {
                    write!(
                        f,
                        "peer supports dist version {v}; dist version 6 (OTP 23+) or \
                         newer is required"
                    )
                }
                None => write!(
                    f,
                    "peer sent legacy 'n' packet (OTP 22 or earlier); requires OTP 23+"
                ),
            },
            Self::MissingMandatoryFlags { missing } => {
                use crate::NAMED_MANDATORY_FLAGS;
                write!(f, "peer is missing required capability flags (")?;
                let mut first = true;
                for &flag in NAMED_MANDATORY_FLAGS {
                    if missing.contains(flag) {
                        if !first {
                            write!(f, ", ")?;
                        }
                        write!(f, "{flag:?}")?;
                        first = false;
                    }
                }
                // Unnamed bits not covered by NAMED_MANDATORY_FLAGS.
                let named_bits: u64 = NAMED_MANDATORY_FLAGS
                    .iter()
                    .map(|f| f.bits())
                    .fold(0, |a, b| a | b);
                let unnamed = missing.bits() & !named_bits;
                if unnamed != 0 {
                    if !first {
                        write!(f, ", ")?;
                    }
                    write!(f, "unnamed bits {unnamed:#x}")?;
                }
                write!(f, ")")
            }
            Self::EncodeOnSend { source } => {
                write!(f, "message encode failed on send: {source}")
            }
            Self::DecodeAfterHandshake { source } => {
                write!(f, "distribution frame decode error: {source}")
            }
            Self::WriteBufferFull { pending_bytes } => {
                write!(f, "write buffer full: {pending_bytes} bytes pending")
            }
            Self::PeerNotResponding => write!(
                f,
                "peer not responding: no inbound data within net_ticktime"
            ),
            Self::InvalidTickConfig { reason } => {
                write!(f, "invalid tick configuration: {reason}")
            }
            Self::Closed => write!(f, "connection is already closed"),
            Self::TooManyPendingHandshakes { limit } => {
                write!(f, "too many simultaneous handshakes (limit: {limit})")
            }
            Self::HealthCheckMismatch => {
                write!(f, "health check reply did not match expected shape")
            }
            Self::AcceptRefused {
                peer,
                decision,
                status_write_error,
            } => {
                match peer {
                    Some(peer) => write!(
                        f,
                        "accept predicate refused connection from {peer} ({decision:?})"
                    )?,
                    None => write!(
                        f,
                        "accept predicate refused connection from unknown peer ({decision:?})"
                    )?,
                }
                if let Some(e) = status_write_error {
                    write!(f, "; status frame write failed: {e}")?;
                }
                Ok(())
            }
            Self::PeerStatusNok => {
                write!(f, "acceptor rejected connection with status 'nok'")
            }
            Self::PeerStatusNotAllowed => {
                write!(f, "acceptor rejected connection with status 'not_allowed'")
            }
            Self::ConnectionAliveDeclined => {
                write!(
                    f,
                    "acceptor reported existing connection alive; initiator declined takeover"
                )
            }
            Self::HandshakeFrameTooLarge { len, max } => {
                write!(
                    f,
                    "handshake frame declared length {len} bytes; \
                     exceeds correctness-bound cap of {max} bytes"
                )
            }
            Self::PeerAbortedAlive => {
                write!(
                    f,
                    "initiator replied 'false' to acceptor's 'alive' status \
                     (up_pending path aborted by initiator)"
                )
            }
            Self::BadAliveReply { got } => {
                write!(
                    f,
                    "unexpected reply to 'alive' status in up_pending path: \
                     expected 'true' or 'false', got {:?}",
                    got
                )
            }
            Self::UnknownPeerStatus { status } => {
                write!(
                    f,
                    "peer sent an unrecognised handshake status: {:?}",
                    String::from_utf8_lossy(status)
                )
            }
            Self::WaitPendingRejected { source } => {
                write!(
                    f,
                    "wait_pending_resolver aborted the up_pending handshake: {source}"
                )
            }
            Self::PeerOutsideLocalSubnet { peer } => {
                write!(
                    f,
                    "peer IP {peer} is outside the listener's local subnet (check_ip)"
                )
            }
        }
    }
}

impl std::error::Error for DistBlockingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EpmdLookup { source } => Some(source),
            Self::EpmdRegister { source } => Some(source),
            Self::Resolve { source, .. } => Some(source),
            Self::Connect { source, .. } => Some(source),
            Self::Bind { source, .. } => Some(source),
            Self::Accept { source } => Some(source),
            Self::SocketOption { source, .. } => Some(source),
            Self::Write { source } => Some(source),
            Self::Read { source } => Some(source),
            Self::EncodeOnSend { source } => Some(source),
            Self::DecodeAfterHandshake { source } => Some(source),
            Self::WaitPendingRejected { source } => Some(source),
            Self::AcceptRefused {
                status_write_error: Some(source),
                ..
            } => Some(source),
            _ => None,
        }
    }
}
