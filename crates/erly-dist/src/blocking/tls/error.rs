//! Error types for the blocking TLS adapter ([`crate::blocking::tls`]).

use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

pub use crate::blocking::{AuthStage, CloseReason, TimeoutStage};
pub use crate::{DFlags, DistError};

// ---------------------------------------------------------------------------
// VerifyError
// ---------------------------------------------------------------------------

/// Error returned by caller-supplied cert verifier callbacks.
///
/// Carries a human-readable `reason` and an optional typed `source`. OTP's
/// `verify_fun` returns `{fail, Reason}` with an arbitrary term
/// (`inet_tls_dist`), preserving structure; the `source` field is
/// the Rust analogue so a caller's typed verification cause survives the
/// error chain instead of being flattened to a string. Construct via
/// [`VerifyError::new`] (no cause) or [`VerifyError::with_source`] (typed
/// cause).
///
/// Also produced synthetically when a verifier panics: the panic payload is
/// not a typed `Error`, so it is rendered to a `String` and wrapped as
/// `"verifier panicked: ..."` via [`VerifyError::new`].
///
/// The `source` is held behind an `Arc` so `VerifyError` stays `Clone`: the
/// adapter recovers a `VerifyError` from the rustls error chain (see
/// `try_extract_verify_error`) by cloning the recovered value, and that clone
/// must carry the typed source forward rather than dropping it.
#[derive(Debug, Clone)]
pub struct VerifyError {
    /// Human-readable reason for the verification failure.
    pub reason: String,
    /// Optional typed cause, preserved through `Error::source`.
    source: Option<Arc<dyn std::error::Error + Send + Sync + 'static>>,
}

impl VerifyError {
    /// Construct a `VerifyError` with no typed source.
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            source: None,
        }
    }

    /// Construct a `VerifyError` carrying a typed source cause.
    ///
    /// The source is preserved through [`std::error::Error::source`] so
    /// callers can downcast back to the original error type.
    pub fn with_source(
        reason: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            reason: reason.into(),
            source: Some(Arc::new(source)),
        }
    }
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cert verification failed: {}", self.reason)
    }
}

impl std::error::Error for VerifyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|s| s as &(dyn std::error::Error + 'static))
    }
}

// ---------------------------------------------------------------------------
// ConfigError
// ---------------------------------------------------------------------------

/// Error produced by the `tls_config_*_from_pem_files` /
/// `tls_config_*_from_pem_bytes` configuration helpers.
#[derive(Debug)]
pub enum ConfigError {
    /// File I/O failed reading a PEM file.
    Io {
        /// Path that caused the failure.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// The PEM data at `path` could not be parsed.
    InvalidPem {
        /// Path that caused the failure.
        path: PathBuf,
        /// Typed PEM parser error.
        source: rustls_pki_types::pem::Error,
    },
    /// The PEM file exists and is valid PEM but contains no certificates.
    NoCertsInChain {
        /// Path that was parsed.
        path: PathBuf,
    },
    /// The PEM bytes supplied in memory could not be parsed.
    InvalidPemBytes {
        /// Human-readable label for the source (e.g. `"ca"`, `"cert"`, `"key"`).
        label: &'static str,
        /// Typed PEM parser error.
        source: rustls_pki_types::pem::Error,
    },
    /// The PEM bytes supplied in memory are valid PEM but contain no certificates.
    NoCertsInBytes {
        /// Human-readable label for the source (e.g. `"ca"`, `"cert"`).
        label: &'static str,
    },
    /// rustls's WebPki verifier builder rejected the configured root store
    /// (no anchors, invalid CRL).
    VerifierBuild {
        /// Underlying rustls verifier-builder error.
        source: rustls::server::VerifierBuilderError,
    },
    /// rustls rejected the TLS configuration (e.g., unsupported private key
    /// type, inconsistent cert chain).
    TlsConfig {
        /// Underlying rustls error.
        source: rustls::Error,
    },
    /// A TLS policy combination the builder cannot honour: an empty
    /// `allowed_versions` list, or `require_ocsp_staple` under an
    /// unauthenticated mode where no verifier runs to enforce it.
    InvalidPolicy {
        /// What the configuration requested and why the builder rejected it.
        reason: &'static str,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "I/O error reading {}: {source}", path.display())
            }
            Self::InvalidPem { path, source } => {
                write!(f, "invalid PEM at {}: {source}", path.display())
            }
            Self::NoCertsInChain { path } => {
                write!(f, "no certificates found in {}", path.display())
            }
            Self::InvalidPemBytes { label, source } => {
                write!(f, "invalid PEM in {label} bytes: {source}")
            }
            Self::NoCertsInBytes { label } => {
                write!(f, "no certificates found in {label} bytes")
            }
            Self::VerifierBuild { source } => {
                write!(f, "rustls WebPki verifier build failed: {source}")
            }
            Self::TlsConfig { source } => {
                write!(f, "rustls configuration error: {source}")
            }
            Self::InvalidPolicy { reason } => {
                write!(f, "invalid TLS policy configuration: {reason}")
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::InvalidPem { source, .. } => Some(source),
            Self::InvalidPemBytes { source, .. } => Some(source),
            Self::VerifierBuild { source } => Some(source),
            Self::TlsConfig { source } => Some(source),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// TlsDistBlockingError
// ---------------------------------------------------------------------------

/// Errors produced by the blocking TLS adapter's entry points.
#[derive(Debug)]
pub enum TlsDistBlockingError {
    /// The EPMD `port_please` call failed.
    EpmdLookup {
        /// Underlying EPMD adapter error.
        source: erly_epmd::blocking::EpmdBlockingError,
    },
    /// The peer node is not registered with EPMD.
    PeerNotRegistered {
        /// The full node name that was not found.
        name: String,
    },
    /// DNS / address resolution failed for the peer host.
    Resolve {
        /// Hostname that failed to resolve.
        host: String,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// DNS resolved but no address matched the requested address family.
    NoAddress {
        /// Hostname that was resolved.
        host: String,
        /// Address-family filter that was applied.
        family: erly_epmd::blocking::AddressFamily,
    },
    /// TCP connect to the peer failed.
    Connect {
        /// Address that was attempted.
        addr: SocketAddr,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// TCP bind failed.
    Bind {
        /// Address that was attempted.
        addr: SocketAddr,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// TCP accept failed.
    Accept {
        /// Underlying I/O error.
        source: io::Error,
    },
    /// Writing to the TLS stream failed.
    Write {
        /// Underlying I/O error.
        source: io::Error,
    },
    /// Reading from the TLS stream failed.
    Read {
        /// Underlying I/O error.
        source: io::Error,
    },
    /// A timeout occurred at the given stage.
    Timeout {
        /// Which stage timed out.
        stage: TimeoutStage,
    },
    /// The TLS handshake failed at the rustls protocol layer (cert
    /// rejection, version mismatch, alert).
    TlsHandshake {
        /// Underlying rustls error.
        source: rustls::Error,
    },
    /// A socket I/O error or TLS protocol error surfaced by rustls's
    /// `complete_io` during the TLS handshake. Carried separately from
    /// [`TlsDistBlockingError::TlsHandshake`] so the typed `io::Error`
    /// remains pattern-matchable rather than collapsed into a string.
    ///
    /// rustls wraps protocol-level errors (bad certificate, alert, record
    /// framing violations) as `io::Error::new(InvalidData, rustls_error)`.
    /// The inner `rustls::Error` is reachable by downcasting the value
    /// returned by `get_ref()`:
    /// `io_error.get_ref()?.downcast_ref::<rustls::Error>()`. Socket-level
    /// errors (broken pipe, connection reset, unexpected EOF) surface
    /// identically through this variant.
    TlsHandshakeIo {
        /// Underlying I/O error from `complete_io` during the TLS
        /// handshake. May carry a `rustls::Error` wrapped as
        /// `io::Error::new(InvalidData, ...)`.
        source: io::Error,
    },
    /// The SNI hostname derived from the peer node name is not a valid TLS
    /// server name. rustls's `ServerName` accepts DNS names and IP
    /// addresses (a raw-IP host is carried as an IP identity; rustls just
    /// omits the wire SNI extension for it), so this fires when the host
    /// portion is neither; for example a name containing characters
    /// outside the DNS grammar. Set `server_name_override` to bypass the
    /// derived name.
    InvalidSni {
        /// The hostname that failed to parse.
        hostname: String,
    },
    /// Applying a mandatory socket option to a distribution socket failed.
    ///
    /// Distinct from [`TlsDistBlockingError::Connect`] and
    /// [`TlsDistBlockingError::Accept`]: socket-option errors are not
    /// connection-lifecycle errors.
    ///
    /// Both options this covers are load-bearing, so neither is discarded:
    ///
    /// - `nodelay` is in OTP's forced option set for distribution sockets
    ///   (`inet_tcp_dist.erl:143`, re-applied per connection by
    ///   `f_setopts_pre_nodeup` at `inet_tcp_dist.erl:110-116`); OTP shuts the
    ///   connection down with `{f_setopts_pre_nodeup_failed, Error}` when it
    ///   fails (`dist_util.erl:542`).
    /// - `nonblocking` is the mode the shared steady-state driver is written
    ///   against (`crate::blocking::BlockingTransport`). The TCP socket
    ///   under the TLS record layer carries the flag.
    /// - `wakeup` allocates the wakeup descriptor pair the driver's `select`
    ///   loop watches; without it the adapter cannot be constructed.
    SocketOption {
        /// The option that could not be applied: `"nodelay"`, `"nonblocking"`,
        /// or `"wakeup"`.
        option: &'static str,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// A cert verifier callback returned an error (or panicked).
    TlsCertVerification {
        /// The verifier error (may be a synthetic panic representation).
        source: VerifyError,
    },
    /// The `TlsConfig` or `TlsServerConfig` is invalid.
    TlsConfiguration {
        /// The configuration error.
        source: ConfigError,
    },
    /// The peer closed the connection mid-handshake.
    ClosedDuringHandshake {
        /// The reason the connection closed.
        reason: CloseReason,
    },
    /// A dist handshake frame declared a length exceeding the correctness
    /// bound. Raised by the acceptor adapter before the declared body is
    /// allocated or read: the length prefix is peer-controlled and the cap
    /// must hold before any allocation, not only inside the state machine
    /// that receives the assembled frame. Mirrors the plaintext
    /// `DistBlockingError::HandshakeFrameTooLarge` and the tokio TLS
    /// sibling's variant of the same name.
    HandshakeFrameTooLarge {
        /// The length declared in the frame's length prefix.
        len: usize,
        /// The maximum the state machine accepts.
        max: usize,
    },
    /// The acceptor reported `not_allowed`: this node is not permitted to
    /// connect (e.g. the acceptor declined a dynamic-name request, or an
    /// explicit deny policy).
    ///
    /// Surface of `DistError::PeerStatusNotAllowed` at the TLS blocking adapter
    /// boundary. Mirrors `DistBlockingError::PeerStatusNotAllowed` in the
    /// plaintext sibling. OTP's `dist_util` raises
    /// `{recv_status_failed, not_allowed}` on the initiator.
    PeerStatusNotAllowed,
    /// Cookie digest mismatch; the peer used a different cookie.
    AuthFailed {
        /// Which handshake stage produced the failure.
        stage: AuthStage,
    },
    /// The listener's cookie contains a codepoint above U+00FF and cannot be
    /// encoded as Latin-1, so no OTP-compatible digest exists for it.
    ///
    /// OTP's `dist_util.erl:gen_digest/2` digests one byte per cookie
    /// codepoint. [`TlsListener::bind`](crate::blocking::tls::TlsListener::bind)
    /// rejects such a cookie before binding. Mirrors the plaintext
    /// `DistBlockingError::CookieNotLatin1`; distinct from `AuthFailed`, a
    /// digest mismatch with the peer.
    CookieNotLatin1 {
        /// The first offending codepoint (above U+00FF).
        codepoint: u32,
    },
    /// The peer uses an older dist protocol version than is supported.
    PeerVersionTooOld {
        /// The version the peer reported, if it could be parsed.
        peer_supports: Option<u16>,
    },
    /// The peer did not set one or more required capability flags.
    ///
    /// `missing` is the bitwise AND of `DFLAG_DIST_MANDATORY` with the
    /// complement of the peer's expanded flag set, i.e. every mandatory bit
    /// the peer failed to set after `expand_mandatory_25_flag` normalisation.
    /// Check individual bits against [`crate::DFlag`] variants or inspect
    /// the raw bitmask for unnamed legacy bits.
    MissingMandatoryFlags {
        /// The full set of absent mandatory bits (named and legacy).
        missing: DFlags,
    },
    /// `Connection::send` failed to encode the outbound message.
    EncodeOnSend {
        /// Underlying state-machine error.
        source: DistError,
    },
    /// The `Connection::feed_bytes` call returned a `BadFrame` event.
    DecodeAfterHandshake {
        /// Underlying state-machine error.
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
    /// A health-check reply did not match the expected shape.
    HealthCheckMismatch,
    /// Attempted to use a `TlsDistConnection` that has already been closed.
    Closed,
    /// The peer's IP address is outside the listener's local subnet.
    ///
    /// Only produced when [`crate::blocking::tls::TlsAcceptOptions::check_ip`] is `true`.
    /// Mirrors OTP's `check_ip/1` in `inet_tls_dist`.
    PeerOutsideLocalSubnet {
        /// The peer IP that was rejected.
        peer: IpAddr,
    },
    /// An internal state machine invariant was violated.
    ///
    /// This variant signals a bug in the adapter's handshake wiring: a
    /// `HandshakeEvent` variant that the current code path cannot produce
    /// reached an arm that should never fire. If this surfaces in production,
    /// file a bug with the `detail` string included.
    InternalInvariant {
        /// Human-readable description of the violated invariant.
        detail: &'static str,
    },
    /// An inbound dynamic-name peer (`DFLAG_NAME_ME`) was rejected because no
    /// `dynamic_name_assigner` is configured on `TlsAcceptOptions`, or the
    /// assigner returned `None`.
    ///
    /// The acceptor sends a `not_allowed` status frame before returning this
    /// error. Mirrors `DistBlockingError::PeerStatusNotAllowed` in the
    /// plaintext adapter.
    ///
    /// Reference: `dist_util.erl` recv_name, DFLAG_NAME_ME handling.
    DynamicPeerNameNotAllowed,
}

impl fmt::Display for TlsDistBlockingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EpmdLookup { source } => {
                write!(f, "EPMD port lookup failed: {source}")
            }
            Self::PeerNotRegistered { name } => {
                write!(f, "peer node {name:?} is not registered with EPMD")
            }
            Self::Resolve { host, source } => {
                write!(f, "DNS resolution failed for {host:?}: {source}")
            }
            Self::NoAddress { host, family } => {
                write!(
                    f,
                    "no {family} address found for {host:?} after DNS resolution"
                )
            }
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
            Self::TlsHandshake { source } => {
                write!(f, "TLS handshake failed: {source}")
            }
            Self::TlsHandshakeIo { source } => {
                // Distinguish TLS protocol errors from socket-level I/O failures.
                // rustls wraps protocol-level errors (bad cert, alert, framing)
                // as io::Error::new(InvalidData, rustls::Error). Walk the source
                // chain and prefer "protocol error" phrasing when the inner error
                // is a rustls::Error, so operators debugging cert alerts don't
                // waste time investigating network connectivity.
                if source
                    .get_ref()
                    .and_then(|r| r.downcast_ref::<rustls::Error>())
                    .is_some()
                {
                    write!(f, "TLS handshake protocol error: {source}")
                } else {
                    write!(f, "TLS handshake socket I/O failed: {source}")
                }
            }
            Self::InvalidSni { hostname } => {
                write!(f, "invalid SNI hostname {hostname:?}")
            }
            Self::SocketOption { option, source } => {
                write!(
                    f,
                    "set_{option} failed on the distribution socket: {source}"
                )
            }
            Self::TlsCertVerification { source } => {
                write!(f, "TLS certificate verification failed: {}", source.reason)
            }
            Self::TlsConfiguration { source } => {
                write!(f, "TLS configuration error: {source}")
            }
            Self::ClosedDuringHandshake { reason } => {
                write!(f, "connection closed during handshake: {reason}")
            }
            Self::HandshakeFrameTooLarge { len, max } => {
                write!(
                    f,
                    "handshake frame declared length {len} bytes; exceeds cap of {max} bytes"
                )
            }
            Self::PeerStatusNotAllowed => {
                write!(f, "acceptor rejected connection with status 'not_allowed'")
            }
            Self::AuthFailed { stage } => {
                write!(f, "authentication failed at {stage} stage (bad cookie)")
            }
            Self::CookieNotLatin1 { codepoint } => write!(
                f,
                "cookie contains codepoint U+{codepoint:04X} (> U+00FF); \
                 dist cookies must be representable as Latin-1"
            ),
            Self::PeerVersionTooOld { peer_supports } => match peer_supports {
                Some(v) => write!(
                    f,
                    "peer supports dist version {v}; dist version 6 (OTP 23+) or \
                     newer is required"
                ),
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
            Self::HealthCheckMismatch => {
                write!(f, "health check reply did not match expected shape")
            }
            Self::Closed => write!(f, "connection is already closed"),
            Self::PeerOutsideLocalSubnet { peer } => {
                write!(
                    f,
                    "peer IP {peer} is outside the listener's local subnet (check_ip)"
                )
            }
            Self::InternalInvariant { detail } => {
                write!(f, "internal handshake invariant violated: {detail}")
            }
            Self::DynamicPeerNameNotAllowed => {
                write!(
                    f,
                    "dynamic-name peer (DFLAG_NAME_ME) rejected: \
                     no dynamic_name_assigner configured or assigner returned None"
                )
            }
        }
    }
}

impl From<crate::blocking::DriverError> for TlsDistBlockingError {
    fn from(e: crate::blocking::DriverError) -> Self {
        use crate::blocking::DriverError;
        match e {
            DriverError::Read { source } => Self::Read { source },
            DriverError::Write { source } => Self::Write { source },
            DriverError::Timeout { stage } => Self::Timeout { stage },
            DriverError::EncodeOnSend { source } => Self::EncodeOnSend { source },
            DriverError::DecodeAfterHandshake { source } => Self::DecodeAfterHandshake { source },
            DriverError::WriteBufferFull { pending_bytes } => {
                Self::WriteBufferFull { pending_bytes }
            }
            DriverError::PeerNotResponding => Self::PeerNotResponding,
            DriverError::HealthCheckMismatch => Self::HealthCheckMismatch,
            DriverError::Closed => Self::Closed,
        }
    }
}

impl std::error::Error for TlsDistBlockingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EpmdLookup { source } => Some(source),
            Self::Resolve { source, .. } => Some(source),
            Self::Connect { source, .. } => Some(source),
            Self::Bind { source, .. } => Some(source),
            Self::Accept { source } => Some(source),
            Self::Write { source } => Some(source),
            Self::Read { source } => Some(source),
            Self::TlsHandshake { source } => Some(source),
            Self::TlsHandshakeIo { source } => Some(source),
            Self::TlsCertVerification { source } => Some(source),
            Self::TlsConfiguration { source } => Some(source),
            Self::EncodeOnSend { source } => Some(source),
            Self::DecodeAfterHandshake { source } => Some(source),
            Self::SocketOption { source, .. } => Some(source),
            _ => None,
        }
    }
}
