//! Error types for `erly-erpc-host-tokio`.

/// Errors returned by [`ErpcHost`](crate::ErpcHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum ErpcHostError {
    /// A `Node` operation failed.
    #[error("node error: {0}")]
    Node(#[from] erly_node_tokio::NodeError),

    /// The task runtime is shut down.
    #[error("erpc host task runtime is shut down")]
    RuntimeShutdown,
}
