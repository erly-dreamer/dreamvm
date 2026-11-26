//! Typed error hierarchy for the QUIC adapter ([`crate::tokio::quic`]).

use std::io;
use std::net::SocketAddr;

use crate::tokio::tls::{ConfigError, VerifyError};
use crate::tokio::{DynamicNameAdmissionError, TimeoutStage};
use crate::{AuthStage, CloseReason, CookieResolverError, DFlags, DistError};
use erly_epmd::tokio::EpmdTokioError;
use erly_symbols::NodeName;

/// Errors produced by the multi-stream QUIC Erlang distribution transport.
#[derive(Debug, thiserror::Error)]
pub enum QuicDistError {
    /// Invalid transport, keepalive, or backpressure configuration.
    #[error("invalid QUIC distribution configuration: {reason}")]
    InvalidConfig {
        /// Human-readable description of the violated configuration invariant.
        reason: &'static str,
    },

    /// Loading PEM material or constructing the `rustls` configuration failed.
    #[error("TLS configuration error: {0}")]
    TlsConfiguration(#[source] ConfigError),

    /// Converting the `rustls` config into a QUIC TLS-1.3 crypto configuration failed.
    #[error("QUIC TLS 1.3 cipher-suite configuration failed: {0}")]
    QuicCryptoConfig(#[source] quinn::crypto::rustls::NoInitialCipherSuite),

    /// Peer X.509 certificate chain or CN/SAN node-name verification failed.
    #[error("TLS certificate verification failed: {0}")]
    TlsCertVerification(#[source] VerifyError),

    /// EPMD lookup (`port_please`) failed.
    #[error("EPMD lookup failed: {0}")]
    EpmdLookup(#[source] EpmdTokioError),

    /// EPMD registration (`alive2`) failed.
    #[error("EPMD registration failed: {0}")]
    EpmdRegister(#[source] EpmdTokioError),

    /// Target node name was not registered in EPMD.
    #[error("peer node {name:?} is not registered with EPMD")]
    PeerNotRegistered {
        /// Unregistered node name string.
        name: String,
    },

    /// Async hostname resolution failed.
    #[error("failed to resolve {host}:{port}: {source}")]
    Resolve {
        /// Hostname that failed resolution.
        host: String,
        /// Target UDP port.
        port: u16,
        /// Underlying OS resolver error.
        #[source]
        source: io::Error,
    },

    /// Async hostname resolution timed out.
    #[error("timed out resolving {host}:{port}")]
    ResolveTimeout {
        /// Hostname being resolved.
        host: String,
        /// Target UDP port.
        port: u16,
    },

    /// Binding a local UDP socket for a QUIC endpoint failed.
    #[error("failed to bind QUIC UDP endpoint at {addr}: {source}")]
    EndpointBind {
        /// Requested bind address.
        addr: SocketAddr,
        /// Underlying socket bind error.
        #[source]
        source: io::Error,
    },

    /// Rebinding a live QUIC endpoint to a new local UDP socket failed.
    #[error("failed to rebind QUIC endpoint UDP socket: {0}")]
    EndpointRebind(#[source] io::Error),

    /// Initiating a QUIC connection failed before packet exchange started.
    #[error("failed to initiate QUIC connection to {addr}: {source}")]
    Connect {
        /// Target UDP socket address.
        addr: SocketAddr,
        /// Underlying `quinn` connect error.
        #[source]
        source: quinn::ConnectError,
    },

    /// QUIC connection-level failure (TLS alert, idle timeout, transport close).
    #[error("QUIC connection error: {0}")]
    Connection(#[from] quinn::ConnectionError),

    /// Writing to a QUIC stream failed.
    #[error("QUIC stream write error: {0}")]
    Write(#[from] quinn::WriteError),

    /// Reading from a QUIC stream failed.
    #[error("QUIC stream read error: {0}")]
    Read(#[from] quinn::ReadError),

    /// Reading a fixed-size header or frame from a QUIC stream hit early EOF or error.
    #[error("QUIC stream exact-read error: {0}")]
    ReadExact(#[from] quinn::ReadExactError),

    /// Finishing an already-closed QUIC send stream failed.
    #[error("QUIC send stream already closed: {0}")]
    ClosedStream(#[from] quinn::ClosedStream),

    /// Operation exceeded its configured stage deadline.
    #[error("QUIC distribution operation timed out during {stage}")]
    Timeout {
        /// Stage whose deadline expired.
        stage: TimeoutStage,
    },

    /// Sans-io distribution codec error.
    #[error("distribution protocol error: {0}")]
    Dist(#[from] DistError),

    /// Distribution handshake closed cleanly or was rejected by the peer.
    #[error("distribution handshake closed: {reason:?}")]
    ClosedDuringHandshake {
        /// Handshake close reason reported by the dist handshake.
        reason: CloseReason,
    },

    /// Distribution handshake authentication failed at `stage`.
    #[error("distribution authentication failed at {stage:?}")]
    AuthFailed {
        /// Authentication stage where digest verification failed.
        stage: AuthStage,
    },

    /// Peer did not advertise all mandatory OTP 26+ distribution flags.
    #[error("peer missing mandatory distribution flags: {missing:?}")]
    MissingMandatoryFlags {
        /// Missing flag bits.
        missing: DFlags,
    },

    /// Peer distribution handshake version is older than OTP 23+.
    #[error("peer handshake version too old (peer_supports={peer_supports:?})")]
    PeerVersionTooOld {
        /// Optional protocol version advertised by the peer.
        peer_supports: Option<u16>,
    },

    /// Peer closed Stream 0 before completing the distribution handshake.
    #[error("peer closed QUIC control stream before completing distribution handshake")]
    HandshakeUnexpectedEof,

    /// Simultaneous connection status `"alive"` was declined per `AliveResolution::Decline`.
    #[error("simultaneous distribution connection declined (`alive` status)")]
    ConnectionAliveDeclined,

    /// Inbound `DFLAG_NAME_ME` peer rejected because no `DynamicNameAssigner` was configured.
    #[error("dynamic peer node name (`DFLAG_NAME_ME`) is not allowed on this listener")]
    DynamicPeerNameNotAllowed,

    /// Acceptor-proposed dynamic local identity rejected by `DynamicNameAdmission`.
    #[error("dynamic local name {name} (creation {creation}) rejected: {source}")]
    DynamicNameRejected {
        /// Proposed node name.
        name: NodeName,
        /// Proposed creation counter.
        creation: u32,
        /// Caller-supplied admission rejection error.
        #[source]
        source: DynamicNameAdmissionError,
    },

    /// Inbound per-peer cookie resolver failed.
    #[error("inbound cookie resolution failed: {source}")]
    CookieResolution {
        /// Underlying cookie resolver error.
        #[source]
        source: CookieResolverError,
    },

    /// Target node host could not be formatted as a valid TLS SNI server name.
    #[error("invalid TLS SNI server name {hostname:?}")]
    InvalidSni {
        /// Invalid host string.
        hostname: String,
    },

    /// Acceptor required a client certificate (`MutualAuth`), but the peer presented none.
    #[error("peer did not present a TLS client certificate in mutual-auth mode")]
    MissingPeerCertificate,

    /// Peer violated the multi-stream `inet_quic_dist` framing contract.
    #[error("QUIC distribution framing violation: {reason}")]
    ProtocolViolation {
        /// Diagnostic description of the framing violation.
        reason: String,
    },

    /// Operation attempted on an already-closed `QuicDistConnection`.
    #[error("QUIC distribution connection is closed")]
    Closed,
}
