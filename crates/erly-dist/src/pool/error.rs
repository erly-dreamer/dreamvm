//! Error types shared by the dist-pool crates.

use std::fmt;
use std::sync::Arc;

use erly_symbols::NodeName;

use crate::pool::types::PeerState;

// ---------------------------------------------------------------------------
// ConnectError
// ---------------------------------------------------------------------------

/// Error returned by a connector closure.
///
/// The pool calls `connector(&NodeName) -> Result<A, ConnectError>` each
/// time it (re)connects a peer. The typed source is retained in an [`Arc`]
/// so reconnect events and peer snapshots can remain cloneable.
#[derive(Debug, Clone)]
pub struct ConnectError {
    source: Arc<dyn std::error::Error + Send + Sync + 'static>,
}

impl ConnectError {
    /// Wrap a typed connector, network, handshake, or liveness-probe error.
    pub fn new<E>(source: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self {
            source: Arc::new(source),
        }
    }

    /// Construct a connector error when no richer typed source exists.
    ///
    /// Real adapter and network errors should use [`ConnectError::new`].
    pub fn message(message: impl Into<String>) -> Self {
        Self::new(ConnectMessage(message.into()))
    }

    /// Borrow the typed source for inspection or downcasting.
    pub fn source_ref(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
        self.source.as_ref()
    }
}

#[derive(Debug)]
struct ConnectMessage(String);

impl fmt::Display for ConnectMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for ConnectMessage {}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "connect failed: {}", self.source)
    }
}

impl std::error::Error for ConnectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

// ---------------------------------------------------------------------------
// PoolError
// ---------------------------------------------------------------------------

/// Errors returned by pool methods.
#[derive(Debug, Clone, thiserror::Error)]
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
