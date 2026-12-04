//! Error type for the tokio TLS distribution adapter.

use std::net::IpAddr;

use thiserror::Error;

use crate::{AuthStage, CloseReason, DFlags, DistError};
use erly_symbols::NodeName;

use crate::tokio::TimeoutStage;
use crate::tokio::tls::config::{DynamicNameAdmissionError, VerifyError};

// Re-export AuthStage and CloseReason so callers can pattern-match variants
// without naming the codec crate directly.
pub use crate::{AuthStage as ReExportedAuthStage, CloseReason as ReExportedCloseReason};

/// Errors returned by the tokio TLS adapter ([`crate::tokio::tls`]).
#[derive(Debug, Error)]
pub enum TlsDistTokioError {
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
    /// `f_setopts_pre_nodeup` (`inet_tcp_dist.erl:110-116`); OTP shuts the
    /// connection down with `{f_setopts_pre_nodeup_failed, Error}` when it
    /// fails (`dist_util.erl:542`). Without it Nagle's algorithm adds up to
    /// 200 ms of latency to every tick and short control frame.
    ///
    /// Per-connection, not per-listener: on the acceptor path this leaves
    /// `accept` the way `PeerOutsideLocalSubnet` already does and the caller
    /// keeps accepting, which is OTP's scope too -- `?shutdown2` ends only
    /// the spawned `do_accept` process while `accept_loop` carries on
    /// (`inet_tcp_dist.erl:297-302,339`).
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
    /// `crate::blocking::tls::TlsDistBlockingError::Timeout`.
    #[error("distribution {stage} timed out")]
    Timeout {
        /// Which stage timed out.
        stage: TimeoutStage,
    },

    /// A socket I/O error or TLS protocol error surfaced during the TLS handshake.
    #[error("TLS handshake I/O failed: {0}")]
    TlsHandshakeIo(#[source] std::io::Error),

    /// The SNI hostname derived from the peer node name is not a valid TLS server name.
    #[error("invalid SNI hostname {hostname:?}")]
    InvalidSni {
        /// The hostname that failed SNI validation.
        hostname: String,
    },

    /// A cert verifier callback returned an error (or panicked).
    #[error("TLS certificate verification failed: {0}")]
    TlsCertVerification(#[source] VerifyError),

    /// The TLS configuration is invalid.
    #[error("TLS configuration error: {0}")]
    TlsConfiguration(#[source] crate::tokio::tls::config::ConfigError),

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

    /// The peer uses an older dist protocol version than this build supports.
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

    /// An invalid configuration was supplied.
    #[error("invalid configuration: {reason}")]
    InvalidConfig {
        /// Human-readable explanation.
        reason: &'static str,
    },

    /// Attempted to use a `TlsDistConnection` that has already been closed.
    #[error("connection is already closed")]
    Closed,

    /// A health-check reply did not match the expected shape.
    #[error("health check reply did not match expected shape")]
    HealthCheckMismatch,

    /// The accept predicate refused the incoming connection.
    #[error("accept predicate refused connection from {peer}")]
    AcceptRefused {
        /// The peer node name (best-effort parsed from the wire frame).
        peer: NodeName,
    },

    /// The peer IP is outside the listener's local subnet.
    ///
    /// Only produced when [`crate::tokio::tls::TlsAcceptOptions::check_ip`] is `true`.
    /// Mirrors OTP's `check_ip/2` in `inet_tcp_dist.erl:559-589`.
    #[error("peer IP {peer} is outside the listener's local subnet (check_ip)")]
    PeerOutsideLocalSubnet {
        /// The peer's IP address that was rejected.
        peer: IpAddr,
    },

    /// The acceptor reported `nok`.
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
    #[error("initiator replied 'false' to acceptor's 'alive' status")]
    PeerAbortedAlive,

    /// Unexpected reply to the `alive` status.
    #[error("unexpected reply to 'alive' status: expected 'true' or 'false', got {got:?}")]
    BadAliveReply {
        /// The raw bytes received.
        got: Vec<u8>,
    },

    /// The inbound `DFLAG_NAME_ME` peer was rejected: no `dynamic_name_assigner`
    /// is configured on `TlsAcceptOptions`, or the assigner returned `None`.
    ///
    /// OTP equivalent: the acceptor sends status `"snot_allowed"` and closes.
    /// Reference: `dist_util.erl:recv_name_new/1` dynamic-name arm
    /// (`dist_util.erl:784-790`), dispatched from `recv_name/1`
    /// (`dist_util.erl:741-749`).
    #[error(
        "dynamic-name peer rejected: no dynamic_name_assigner configured, \
         or assigner returned None"
    )]
    DynamicPeerNameNotAllowed,

    /// An internal state machine invariant was violated.
    ///
    /// This variant signals a bug in the adapter's handshake wiring: a
    /// `HandshakeEvent` variant that the current code path cannot produce
    /// reached an arm that should never fire. If this surfaces in production,
    /// file a bug with the `detail` string included. Mirrors
    /// `TlsDistBlockingError::InternalInvariant` in the blocking sibling.
    #[error("internal handshake invariant violated: {detail}")]
    InternalInvariant {
        /// Human-readable description of the violated invariant.
        detail: &'static str,
    },
}
