//! Error types for `rizer-dist-pool-blocking`.

use rizer_symbols::NodeName;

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

/// Errors returned by [`Pool`](crate::Pool) methods.
#[derive(Debug, thiserror::Error)]
pub enum PoolError {
    /// The named peer is not registered with this pool.
    #[error("no such peer: {node}")]
    NoSuchPeer {
        /// The node name that was looked up.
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
