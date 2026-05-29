//! Error types shared by the dist-pool crates.

use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// ConnectError
// ---------------------------------------------------------------------------

/// Error returned by the connector closure.
///
/// The pool calls `connector(&NodeName) -> Result<A, ConnectError>` each time
/// it needs to (re)connect a peer. The error carries the stringified
/// underlying detail; consumers needing the typed adapter error keep their
/// own copy in the closure's environment.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// The underlying adapter or network returned an error. The original
    /// typed error is stringified here; the closure environment is the
    /// right place for typed error handling.
    #[error("connect failed: {0}")]
    Underlying(String),
}

// ---------------------------------------------------------------------------
// PoolError
// ---------------------------------------------------------------------------

/// Errors returned by pool methods.
#[derive(Debug, thiserror::Error)]
pub enum PoolError {
    /// The named peer is not registered with this pool.
    #[error("no such peer: {node}")]
    NoSuchPeer {
        /// The node name that was looked up.
        node: NodeName,
    },

    /// The peer was registered and `Up` at lookup time but its actor exited
    /// before the operation could be delivered (the peer left between the
    /// internal lookup and the channel send).
    ///
    /// Distinct from [`PoolError::NoSuchPeer`] (the peer was never
    /// registered or was not `Up`): a caller observing `PeerExited` knows
    /// the peer was healthy when it looked, so the failure is churn, not a
    /// stale node name. Mirrors OTP, where a `gen_server:call` to a remote
    /// pid that dies mid-call surfaces a `nodedown` / `'EXIT'` reason
    /// distinct from a never-resolvable name.
    #[error("peer exited mid-call: {node}")]
    PeerExited {
        /// The node whose actor exited during the call.
        node: NodeName,
    },

    /// The connector returned an error while trying to establish the
    /// connection (surfaced by `get_or_connect`).
    #[error("connect error: {source}")]
    Connect {
        /// The underlying connect failure.
        #[source]
        source: ConnectError,
    },

    /// The internal deadline elapsed before the peer reached `Up` state
    /// (surfaced by `get_or_connect` when the connector's own timeout
    /// elapses or the reconnect policy gives up).
    #[error("timed out waiting for peer to come up")]
    Timeout,
}
