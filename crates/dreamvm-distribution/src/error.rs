//! Error types for the distribution wire and TLS configuration layer.

use erly_symbols::NodeName;
use thiserror::Error;

/// Distribution wire and TLS configuration error.
#[derive(Debug, Error)]
pub enum DistError {
    /// The cookie authority cannot supply a protocol cookie.
    #[error("distribution cookie resolution failed: {0}")]
    CookieResolution(#[from] erly_erldist::CookieResolverError),

    /// A plaintext distribution handshake or connection failed.
    #[error("distribution connection error: {0}")]
    Connection(#[from] erly_erldist_tokio::DistTokioError),

    /// A TLS distribution connection or handshake failed.
    #[error("TLS distribution connection error: {0}")]
    Tls(#[from] erly_erldist_tls_tokio::TlsDistTokioError),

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
    Epmd(#[from] erly_epmd_tokio::EpmdTokioError),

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
