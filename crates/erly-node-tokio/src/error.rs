use erly_symbols::{Atom, NodeName, Pid};
use thiserror::Error;

/// Errors returned by [`crate::Node`] operations.
#[derive(Debug, Error)]
pub enum NodeError {
    /// Listener startup failed.
    #[error("listener startup failed on {addr}: {source}")]
    BindFailed {
        /// Address that was attempted.
        addr: std::net::SocketAddr,
        /// Underlying listener error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// A `NodeConfig` field violated an invariant.
    #[error("invalid config: {reason}")]
    InvalidConfig {
        /// Human-readable description of the violation.
        reason: String,
    },

    /// Pid is valid but belongs to a remote node.
    #[error("pid is not local: {pid:?}")]
    PidNotLocal {
        /// The foreign pid.
        pid: Pid,
    },

    /// Attempted to register a name that is already taken.
    #[error("name already registered: {name} -> {current:?}")]
    NameAlreadyRegistered {
        /// The contested name.
        name: Atom,
        /// The pid currently holding the name.
        current: Pid,
    },

    /// Attempted to unregister a name that is not registered.
    #[error("name not registered: {name}")]
    NameNotRegistered {
        /// The absent name.
        name: Atom,
    },

    /// Operation requires a connected peer that is not present.
    #[error("peer not connected: {node}")]
    PeerNotConnected {
        /// The absent peer.
        node: NodeName,
    },

    /// Outbound connection attempt failed.
    #[error("connect failed to {node}: {reason}")]
    ConnectFailed {
        /// The target peer.
        node: NodeName,
        /// Description of the failure.
        reason: String,
    },

    /// A message could not be dispatched (adapter send error).
    #[error("dispatch failed: {reason}")]
    DispatchFailed {
        /// Description of the failure.
        reason: String,
    },

    /// Dist handshake failed.
    #[error("handshake failed: {reason}")]
    HandshakeFailed {
        /// Description of the failure.
        reason: String,
    },

    /// Node has been shut down.
    #[error("node shut down")]
    Shutdown,

    /// The lock on the shared NodeCore was poisoned.
    #[error("node core lock poisoned")]
    LockPoisoned,
}
