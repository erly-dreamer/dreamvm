//! Error type for the tokio distribution adapter.

use thiserror::Error;

use crate::{AuthStage, CloseReason, DFlags, DistError};
use erly_symbols::NodeName;

use crate::tokio::events::TimeoutStage;
use crate::tokio::options::AcceptDecision;
use crate::tokio::options::DynamicNameAdmissionError;
use crate::tokio::options::WaitPendingError;

/// Errors returned by the plaintext tokio adapter ([`crate::tokio`]).
#[derive(Debug, Error)]
pub enum DistTokioError {
    /// The EPMD `port_please` call failed.
    #[error("EPMD port lookup failed: {0}")]
    EpmdLookup(#[source] erly_epmd::tokio::EpmdTokioError),

    /// The EPMD registration call failed.
    #[error("EPMD registration failed: {0}")]
    EpmdRegister(#[source] erly_epmd::tokio::EpmdTokioError),

    /// The peer node is not registered with EPMD.
    #[error("peer node {name:?} is not registered with EPMD")]
    PeerNotRegistered {
        /// The full node name that was not found.
        name: String,
    },

    /// DNS resolution of the peer hostname failed.
    ///
    /// Distinct from [`Self::Connect`] which carries a resolved `SocketAddr`.
    /// Emitted when Tokio's hostname resolver returns an error or produces no
    /// IPv4 address before a TCP connection attempt is made.
    #[error("DNS resolution of {host}:{port} failed: {source}")]
    Resolve {
        /// The hostname that was queried.
        host: String,
        /// The port that was appended to the hostname for resolution.
        port: u16,
        /// The underlying resolver error.
        #[source]
        source: std::io::Error,
    },

    /// DNS resolution of the peer hostname exceeded `connect_timeout`.
    #[error("DNS resolution of {host}:{port} timed out")]
    ResolveTimeout {
        /// The hostname that was queried.
        host: String,
        /// The port that was appended to the hostname for resolution.
        port: u16,
    },

    /// TCP connect to the peer failed.
    #[error("TCP connect to {addr} failed: {source}")]
    Connect {
        /// The address that was attempted.
        addr: std::net::SocketAddr,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// TCP bind failed.
    #[error("TCP bind to {addr} failed: {source}")]
    Bind {
        /// The address that was attempted.
        addr: std::net::SocketAddr,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// TCP accept failed.
    #[error("TCP accept failed: {0}")]
    Accept(#[source] std::io::Error),

    /// Applying a mandatory socket option to a distribution socket failed.
    ///
    /// `{nodelay, true}` is in OTP's forced option set for distribution
    /// sockets (`inet_tcp_dist.erl:143`) and is re-applied per connection by
    /// `f_setopts_pre_nodeup` (`inet_tcp_dist.erl:110-115`); OTP shuts the
    /// connection down with `{f_setopts_pre_nodeup_failed, Error}` when it
    /// fails (`dist_util.erl:542`). Nagle on a dist socket coalesces small
    /// frames into the delayed-ACK window, which is a latency regression of
    /// three orders of magnitude on the small-message round trip -- not a
    /// degradation worth proceeding into silently.
    ///
    /// Distinct from [`Self::Connect`] and [`Self::Accept`]: the connection
    /// itself was established, only its configuration failed.
    ///
    /// `option` names which one, so the variant reads the same across the
    /// four dist adapters even though they do not apply the same set. The
    /// blocking adapters also report `"nonblocking"`; the tokio adapters
    /// report only `"nodelay"`, because tokio owns the socket's readiness
    /// mode and there is no `set_nonblocking` call for them to fail on.
    #[error("set_{option} failed on the distribution socket: {source}")]
    SocketOption {
        /// The option that could not be applied, currently always
        /// `"nodelay"`.
        option: &'static str,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A socket write failed.
    #[error("socket write failed: {0}")]
    Write(#[source] std::io::Error),

    /// A socket read failed.
    #[error("socket read failed: {0}")]
    Read(#[source] std::io::Error),

    /// A configured deadline elapsed at the given stage.
    ///
    /// Distinct from [`Self::Connect`] / [`Self::Read`] / [`Self::Write`],
    /// which carry a real `io::Error` from the transport. A deadline that
    /// elapses (via `tokio::time::timeout`) has no underlying I/O error; this
    /// variant surfaces it as a typed value so callers can distinguish a
    /// timeout from a broken pipe or connection reset. Mirrors
    /// `crate::blocking::DistBlockingError::Timeout`.
    #[error("distribution {stage} timed out")]
    Timeout {
        /// Which stage timed out.
        stage: TimeoutStage,
    },

    /// The connection was closed during the handshake.
    #[error("connection closed during handshake: {reason}")]
    ClosedDuringHandshake {
        /// The reason the connection closed.
        reason: CloseReason,
    },

    /// The original cookie source rejected selection before the challenge.
    #[error("distribution cookie selection failed: {source}")]
    CookieResolution {
        /// Typed failure without cookie data or construction-cookie fallback.
        #[source]
        source: crate::CookieResolverError,
    },

    /// Cookie digest mismatch; the peer used a different cookie.
    #[error("authentication failed at {stage} stage (bad cookie)")]
    AuthFailed {
        /// Which handshake stage produced the failure.
        stage: AuthStage,
    },

    /// The listener's cookie contains a codepoint above U+00FF and cannot be
    /// encoded as Latin-1, so no OTP-compatible digest exists for it.
    ///
    /// OTP's `dist_util.erl:gen_digest/2` digests one byte per cookie
    /// codepoint. [`bind`](crate::tokio::bind) and `bind_without_epmd` reject
    /// such a cookie before binding or registering with EPMD. Distinct from
    /// `AuthFailed`, a digest mismatch with the peer.
    #[error(
        "cookie contains codepoint U+{codepoint:04X} (> U+00FF); \
         dist cookies must be representable as Latin-1"
    )]
    CookieNotLatin1 {
        /// The first offending codepoint (above U+00FF).
        codepoint: u32,
    },

    /// The peer uses an older dist protocol version than this build supports.
    ///
    /// This is the version-frame gate only. Peers that support version 6
    /// but lack required capability flags fail as [`Self::MissingMandatoryFlags`].
    #[error(
        "peer supports dist version {peer_supports:?}; dist version 6 (OTP 23+) or newer is required"
    )]
    PeerVersionTooOld {
        /// The version the peer reported, if it could be parsed.
        peer_supports: Option<u16>,
    },

    /// The peer did not set one or more flags that this build requires.
    #[error("peer is missing required capability flags ({missing:?})")]
    MissingMandatoryFlags {
        /// The full set of absent mandatory bits.
        missing: DFlags,
    },

    /// `Connection::send` failed to encode the outbound message.
    #[error("message encode failed on send: {0}")]
    EncodeOnSend(#[source] DistError),

    /// `Connection::feed_bytes` returned a `BadFrame` event.
    #[error("distribution frame decode error: {0}")]
    DecodeAfterHandshake(#[source] DistError),

    /// Bytes were already queued in the write buffer when another message
    /// was offered. The send path refuses at the `max_pending_writes_bytes`
    /// watermark and while a prepared write is outstanding, so the count
    /// can sit below the watermark.
    #[error("write buffer full: {pending_bytes} bytes pending")]
    WriteBufferFull {
        /// Current number of bytes queued in the write buffer.
        pending_bytes: usize,
    },

    /// No inbound data was received within `net_ticktime`.
    #[error("peer not responding: no inbound data within net_ticktime")]
    PeerNotResponding,

    /// An invalid configuration was supplied.
    #[error("invalid configuration: {reason}")]
    InvalidConfig {
        /// Human-readable explanation.
        reason: &'static str,
    },

    /// Too many simultaneous handshakes are already in progress.
    #[error("too many pending handshakes (limit {limit})")]
    TooManyPendingHandshakes {
        /// The configured limit.
        limit: u32,
    },

    /// Attempted to use a `DistConnection` that has already been closed.
    #[error("connection is already closed")]
    Closed,

    /// The accept predicate refused the incoming connection.
    #[error("accept predicate refused connection from {peer:?} ({decision:?})")]
    AcceptRefused {
        /// The peer node name parsed from the wire frame, if available.
        peer: Option<NodeName>,
        /// The decision that caused the refusal.
        decision: AcceptDecision,
    },

    /// The up_pending resolver rejected the handoff.
    #[error("wait-pending resolver rejected the handshake: {source}")]
    WaitPendingRejected {
        /// The resolver error.
        source: WaitPendingError,
    },

    /// The acceptor reported `nok`: rejected due to conflicting pending connection.
    #[error("acceptor rejected connection with status 'nok'")]
    PeerStatusNok,

    /// The acceptor reported `not_allowed`.
    #[error("acceptor rejected connection with status 'not_allowed'")]
    PeerStatusNotAllowed,

    /// A handshake frame declared a length exceeding the correctness bound.
    #[error("handshake frame declared length {len} bytes; exceeds cap of {max} bytes")]
    HandshakeFrameTooLarge {
        /// The length declared in the frame's length prefix.
        len: usize,
        /// The maximum the state machine accepts.
        max: usize,
    },

    /// The acceptor reported status `alive` and we declined the takeover.
    #[error("acceptor reported existing connection alive; initiator declined takeover")]
    ConnectionAliveDeclined,

    /// The dynamic local identity proposed by the acceptor was rejected by
    /// the configured admission callback.
    #[error("dynamic local identity {name} with creation {creation} was rejected: {source}")]
    DynamicNameRejected {
        /// The proposed local node name.
        name: NodeName,
        /// The proposed local creation.
        creation: u32,
        /// The callback error.
        #[source]
        source: DynamicNameAdmissionError,
    },

    /// The initiator replied `false` to the acceptor's `alive` status.
    #[error("initiator replied 'false' to acceptor's 'alive' status (up_pending path aborted)")]
    PeerAbortedAlive,

    /// Unexpected reply to the `alive` status in the up_pending path.
    #[error("unexpected reply to 'alive' status: expected 'true' or 'false', got {got:?}")]
    BadAliveReply {
        /// The raw bytes received.
        got: Vec<u8>,
    },
}
