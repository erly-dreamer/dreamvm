//! Error types for `erly-code-host-tokio`.

/// Errors returned by [`CodeHost`](crate::CodeHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum CodeHostError {
    /// A `Node` operation failed.
    #[error("node error: {0}")]
    Node(#[from] erly_node_tokio::NodeError),

    /// The `code_server` name is already registered on this node.
    #[error("name 'code_server' is already registered on this node")]
    AlreadyRegistered,
}
