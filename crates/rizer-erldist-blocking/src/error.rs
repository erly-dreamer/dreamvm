use std::fmt;
use std::io;
use std::net::SocketAddr;

use rizer_epmd_blocking::AddressFamily;
use rizer_erldist::{AuthStage, CloseReason, DFlag, DistError};
use rizer_symbols::NodeName;

use crate::events::TimeoutStage;
use crate::options::AcceptDecision;

/// Errors returned by the `rizer-erldist-blocking` adapter.
#[derive(Debug)]
pub enum DistBlockingError {
    /// The EPMD `port_please` call failed.
    EpmdLookup {
        /// The underlying EPMD adapter error.
        source: rizer_epmd_blocking::EpmdBlockingError,
    },
    /// The EPMD registration call failed.
    EpmdRegister {
        /// The underlying EPMD adapter error.
        source: rizer_epmd_blocking::EpmdBlockingError,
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
    /// The peer uses an older dist protocol version than v0.1 supports.
    PeerVersionTooOld {
        /// The version the peer reported, if it could be parsed.
        peer_supports: Option<u16>,
    },
    /// The peer did not set a flag that v0.1 requires.
    MissingMandatoryFlag {
        /// The flag that was absent.
        flag: DFlag,
    },
    /// `Connection::send` failed to encode the outbound message.
    ///
    /// Returned by [`crate::DistConnection::send`] when the sans-io encode step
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
    /// The internal write buffer exceeded `TickConfig::max_pending_writes_bytes`.
    WriteBufferFull {
        /// Current number of bytes queued in the write buffer.
        pending_bytes: usize,
    },
    /// No inbound data was received within `TickConfig::net_ticktime`.
    PeerNotResponding,
    /// `TickConfig::tick_intensity` is outside the required `4..=1000` range,
    /// or backpressure thresholds are invalid.
    InvalidTickConfig {
        /// Human-readable explanation.
        reason: &'static str,
    },
    /// Attempted to use a `DistConnection` that has already been closed via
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
        peer: NodeName,
        /// The decision that caused the refusal.
        decision: AcceptDecision,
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

    /// The up_pending `wait_pending_resolver` closure returned an error;
    /// the handshake was aborted before challenge_ack was sent. The peer
    /// will observe the connection closing without an ack.
    WaitPendingRejected {
        /// The error returned by the resolver closure.
        source: std::io::Error,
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
            Self::Write { source } => write!(f, "socket write failed: {source}"),
            Self::Read { source } => write!(f, "socket read failed: {source}"),
            Self::Timeout { stage } => write!(f, "distribution {stage} timed out"),
            Self::ClosedDuringHandshake { reason } => {
                write!(f, "connection closed during handshake: {reason}")
            }
            Self::AuthFailed { stage } => {
                write!(f, "authentication failed at {stage} stage (bad cookie)")
            }
            Self::PeerVersionTooOld { peer_supports } => match peer_supports {
                Some(v) => {
                    write!(
                        f,
                        "peer supports dist version {v}; v0.1 requires v6 (OTP 23+)"
                    )
                }
                None => write!(
                    f,
                    "peer sent legacy 'n' packet (OTP 22 or earlier); requires OTP 23+"
                ),
            },
            Self::MissingMandatoryFlag { flag } => {
                write!(f, "peer is missing required capability flag {flag:?}")
            }
            Self::EncodeOnSend { source } => {
                write!(f, "message encode failed on send: {source}")
            }
            Self::DecodeAfterHandshake { source } => {
                write!(f, "distribution frame decode error: {source}")
            }
            Self::WriteBufferFull { pending_bytes } => write!(
                f,
                "write buffer full: {pending_bytes} bytes pending \
                 (exceeds max_pending_writes_bytes)"
            ),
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
            Self::AcceptRefused { peer, decision } => {
                write!(
                    f,
                    "accept predicate refused connection from {peer} ({decision:?})"
                )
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
            Self::WaitPendingRejected { source } => {
                write!(
                    f,
                    "wait_pending_resolver aborted the up_pending handshake: {source}"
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
            Self::Write { source } => Some(source),
            Self::Read { source } => Some(source),
            Self::EncodeOnSend { source } => Some(source),
            Self::DecodeAfterHandshake { source } => Some(source),
            Self::WaitPendingRejected { source } => Some(source),
            _ => None,
        }
    }
}
