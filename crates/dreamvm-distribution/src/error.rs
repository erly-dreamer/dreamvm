//! Error types for the distribution client layer.

use thiserror::Error;

/// Distribution-layer error.
///
/// Wraps protocol errors from `erly-erldist-tokio` and `erly-epmd-tokio` plus
/// DREAM-specific routing errors that have no erly analogue.
#[derive(Debug, Error)]
pub enum DistError {
    /// The distribution handshake or connection failed.
    ///
    /// Wraps `erly_erldist_tokio::DistTokioError`.
    #[error("distribution connection error: {0}")]
    Connection(#[from] erly_erldist_tokio::DistTokioError),

    /// EPMD lookup failed (node not found or daemon unreachable).
    #[error("EPMD error: {0}")]
    Epmd(#[from] erly_epmd_tokio::EpmdTokioError),

    /// The target PID was not found in the local process table.
    ///
    /// Per BEAM semantics this is silent for outbound SEND (dead-pid sends are
    /// no-ops). The error variant is exposed so callers that need diagnostics
    /// can distinguish the case.
    ///
    /// OTP: `erts_dsig_send` returns `ERTS_DSIG_SEND_OK` even when the
    /// target is unknown; the send is a fire-and-forget.
    #[error("local pid not found in process table: {pid}")]
    LocalPidNotFound {
        /// Display of the target pid.
        pid: String,
    },

    /// A connection was requested to a node that is not yet connected, and
    /// DREAM is operating in client-only mode (no EPMD resolution available).
    #[error("no connection to node '{node}' and auto-connect not available")]
    NoConnection {
        /// The target node name.
        node: String,
    },

    /// The decoded control message carries a `to` pid that references a
    /// remote node; DREAM cannot route it locally.
    ///
    /// In a full cluster this would go through the node coordinator; at v0.3
    /// (single outbound connection, no relay) it surfaces as an error.
    #[error("cannot route message to remote pid on node '{node}'")]
    RemoteRoutingNotSupported {
        /// The node the pid belongs to.
        node: String,
    },

    /// An ETF term could not be converted to a DREAM `Term`.
    ///
    /// The distribution layer must translate `erly_etf::Term` representations
    /// (e.g. bignum, binary) into DREAM's subset. Unsupported shapes surface here
    /// rather than panicking.
    #[error("unsupported ETF term shape for conversion to DREAM Term: {reason}")]
    UnsupportedTermShape {
        /// Human-readable description of the unsupported shape.
        reason: &'static str,
    },
}
