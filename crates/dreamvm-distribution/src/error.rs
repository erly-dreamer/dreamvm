//! Error types for the distribution wire, TLS, and QUIC configuration layer.

use erly_symbols::NodeName;
use thiserror::Error;

/// Distribution wire, TLS, and QUIC configuration error.
#[derive(Debug, Error)]
pub enum DistError {
    /// The cookie authority cannot supply a protocol cookie.
    #[error("distribution cookie resolution failed: {0}")]
    CookieResolution(#[from] erly_dist::CookieResolverError),

    /// A plaintext distribution handshake or connection failed.
    #[error("distribution connection error: {0}")]
    Connection(#[from] erly_dist::tokio::DistTokioError),

    /// A TLS distribution connection or handshake failed.
    #[cfg(feature = "dist-tls")]
    #[error("TLS distribution connection error: {0}")]
    Tls(#[from] erly_dist::tokio::tls::TlsDistTokioError),

    /// A multi-stream QUIC distribution connection or handshake failed.
    #[cfg(feature = "dist-quic")]
    #[error("QUIC distribution connection error: {0}")]
    Quic(#[from] erly_dist::tokio::quic::QuicDistError),

    /// The TLS configuration (cert / key / CA PEM material) could not be loaded.
    #[error("TLS configuration error for {path}: {reason}")]
    TlsConfig {
        /// The PEM path that failed to load.
        path: String,
        /// Human-readable reason.
        reason: String,
    },

    /// EPMD lookup or registration failed.
    #[error("EPMD error: {0}")]
    Epmd(#[from] erly_epmd::tokio::EpmdTokioError),

    /// A relationship or exit control claimed a source owned by a different
    /// distribution peer.
    #[error(
        "distribution {opcode} source belongs to '{actual}', but frame arrived from '{expected}'"
    )]
    PeerSourceMismatch {
        /// Distribution operation whose source is connection-bound.
        opcode: &'static str,
        /// Authenticated peer node of the carrying connection.
        expected: NodeName,
        /// Node claimed by the control field.
        actual: NodeName,
    },
}

#[cfg(feature = "dist-tls")]
impl From<erly_dist::tokio::tls::ConfigError> for DistError {
    fn from(err: erly_dist::tokio::tls::ConfigError) -> Self {
        match err {
            erly_dist::tokio::tls::ConfigError::Io { path, source } => Self::TlsConfig {
                path: path.display().to_string(),
                reason: source.to_string(),
            },
            erly_dist::tokio::tls::ConfigError::InvalidPem { path, reason } => Self::TlsConfig {
                path: path.display().to_string(),
                reason,
            },
            erly_dist::tokio::tls::ConfigError::NoCertsInChain { path } => Self::TlsConfig {
                path: path.display().to_string(),
                reason: "no certificates found in PEM".to_owned(),
            },
            other => Self::TlsConfig {
                path: "<tls-config>".to_owned(),
                reason: other.to_string(),
            },
        }
    }
}
