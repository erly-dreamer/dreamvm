//! Error types for the per-node coordinator.

use thiserror::Error;

/// Errors from `DreamNode` operations.
///
/// Distinct from `dreamvm_distribution::DistError` (transport layer) and
/// `erly_node_tokio::NodeError` (erly peer-connection layer). This type covers
/// coordinator-level failures: name resolution, routing, and lifecycle.
#[derive(Debug, Error)]
pub enum NodeCoordError {
    /// The coordinator failed to start because the node name is invalid.
    #[error("invalid node name '{name}': {reason}")]
    InvalidNodeName {
        /// The node name string that was rejected.
        name: String,
        /// Description of the parse or validation failure.
        reason: String,
    },

    /// A connection to the given peer could not be established.
    #[error("connect to '{peer}' failed: {reason}")]
    ConnectFailed {
        /// The peer node name.
        peer: String,
        /// The underlying error description.
        reason: String,
    },

    /// Attempted to route a message to a peer node for which there is no
    /// active connection.
    ///
    /// Per OTP SEND semantics, outbound sends to dead/unknown peers are
    /// silently dropped at the BEAM level.  This error surfaces for callers
    /// that need to distinguish the case (e.g., RPC initiators).
    #[error("no active connection to peer '{peer}'")]
    NoConnection {
        /// The target peer node name.
        peer: String,
    },

    /// The target registered name is not known to the local coordinator.
    ///
    /// OTP: `net_kernel` returns `{error, not_registered}` for REG_SEND to
    /// unknown names (`lib/kernel/src/net_kernel.erl`).
    #[error("registered name not found: {name}")]
    NameNotFound {
        /// The name that was looked up.
        name: String,
    },

    /// The registered name is already claimed by a live process.
    ///
    /// OTP: `net_kernel` rejects duplicate registration with `{error,
    /// already_registered}`.
    #[error("name '{name}' is already registered")]
    NameAlreadyRegistered {
        /// The contested name.
        name: String,
    },

    /// A distribution transport error propagated up from `DistClient`.
    #[error("distribution transport error: {0}")]
    Transport(#[from] dreamvm_distribution::DistError),
}
