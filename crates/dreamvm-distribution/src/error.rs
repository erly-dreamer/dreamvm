//! Error types for the distribution client layer.

use erly_symbols::NodeName;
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

    /// A TLS distribution connection or handshake failed.
    ///
    /// Wraps `erly_erldist_tls_tokio::TlsDistTokioError`. A peer presenting no
    /// certificate, or one not chaining to the configured CA, surfaces here as
    /// a TLS-handshake / cert-verification failure -- the mutual-TLS node-auth
    /// rejection. OTP: `inet_tls_dist` aborts the connection in
    /// `ssl:handshake/2` before the dist handshake begins.
    #[error("TLS distribution connection error: {0}")]
    Tls(#[from] erly_erldist_tls_tokio::TlsDistTokioError),

    /// The TLS configuration (cert / key / CA PEM material) could not be loaded.
    ///
    /// Raised when a configured PEM file is missing, unreadable, or contains no
    /// usable certificate / key. Surfaced at `connect`/`bind` time so a
    /// misconfiguration fails loudly rather than at the first handshake.
    #[error("TLS configuration error for {path}: {reason}")]
    TlsConfig {
        /// The PEM path that failed to load.
        path: String,
        /// Human-readable reason.
        reason: String,
    },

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
        node: NodeName,
    },

    /// The decoded control message carries a `to` pid that references a
    /// remote node; DREAM cannot route it locally.
    ///
    /// Relaying belongs to the node coordinator; a single connection cannot
    /// route this target locally, so it surfaces as an error.
    #[error("cannot route message to remote pid on node '{node}'")]
    RemoteRoutingNotSupported {
        /// The node the pid belongs to.
        node: NodeName,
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

    /// A peer node attempted to intern more atoms than the local table allows.
    ///
    /// Raised when `AtomTableError::CapExceeded` occurs during distribution
    /// frame decoding -- a misbehaving or malicious peer could otherwise exhaust
    /// the atom table by sending frames containing many novel atom names.
    ///
    /// The distribution receive loop should close the connection cleanly when
    /// it sees this error, emitting a `tracing::warn!` with the peer name before
    /// doing so. This prevents a single flooded peer from bringing down the VM.
    ///
    /// OTP reference: `erts/emulator/beam/external.c` `erts_atom_put` returns
    /// `THE_NON_VALUE` when the atom table is full; the dist frame decoder
    /// propagates that as a decode error and the distribution controller
    /// (`erts_dist_command/3`) tears down the connection.
    #[error("atom table cap exceeded during distribution frame decoding (cap: {cap})")]
    AtomCapExceeded {
        /// The atom table capacity that was hit.
        cap: usize,
    },
}
