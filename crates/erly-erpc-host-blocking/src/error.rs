//! Error types for `erly-erpc-host-blocking`.

/// Errors returned by [`ErpcHost`](crate::ErpcHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum ErpcHostError {
    /// A `Node` operation failed (pid allocation, exit signal delivery).
    #[error("node error: {0}")]
    Node(#[from] erly_node_blocking::NodeError),

    /// The thread pool is shut down; the host can no longer accept requests.
    #[error("erpc host thread pool is shut down")]
    PoolShutdown,
}
