//! Error types shared by the dist-pool crates.

use erly_symbols::NodeName;

use crate::types::PeerState;

// ---------------------------------------------------------------------------
// ConnectError
// ---------------------------------------------------------------------------

/// Error returned by a connector closure.
///
/// The pool calls `connector(&NodeName) -> Result<A, ConnectError>` each
/// time it (re)connects a peer. The error carries the stringified
/// underlying detail; consumers that need the typed adapter error keep
/// their own copy in the closure's environment.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    /// The underlying adapter or network returned an error. The original
    /// typed error is stringified here; the closure environment is the
    /// right place to retain the typed error for inspection.
    #[error("connect failed: {0}")]
    Underlying(String),
}

// ---------------------------------------------------------------------------
// PoolError
// ---------------------------------------------------------------------------

/// Errors returned by pool methods.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PoolError {
    /// The named peer is not registered with this pool.
    #[error("no such peer: {node}")]
    NoSuchPeer {
        /// The node name that was looked up.
        node: NodeName,
    },

    /// The named peer is registered, but it is not currently `Up`.
    #[error("peer is not up: {node} ({state:?})")]
    PeerUnavailable {
        /// The node name that was looked up.
        node: NodeName,
        /// The peer state observed at lookup time.
        state: PeerState,
    },

    /// The peer was registered and `Up` at lookup time but its actor exited
    /// before the operation could be delivered (the peer left between the
    /// internal lookup and the channel send).
    ///
    /// Distinct from [`PoolError::NoSuchPeer`] and
    /// [`PoolError::PeerUnavailable`]: a caller observing `PeerExited`
    /// knows the peer was healthy when it looked, so the failure is churn,
    /// not a stale node name or a peer already in a down state.
    #[error("peer exited mid-call: {node}")]
    PeerExited {
        /// The node whose actor exited during the call.
        node: NodeName,
    },
}
