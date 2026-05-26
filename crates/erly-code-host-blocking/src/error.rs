//! Error types for `erly-code-host-blocking`.

/// Errors returned by [`CodeHost`](crate::CodeHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum CodeHostError {
    /// A `Node` operation failed (pid allocation, name registration, reply).
    #[error("node error: {0}")]
    Node(#[from] erly_node_blocking::NodeError),

    /// The `code_server` name is already registered on this node.
    ///
    /// Only one `CodeHost` per node is supported (matching OTP's single
    /// `code_server` process invariant).
    #[error("name 'code_server' is already registered on this node")]
    AlreadyRegistered,
}
