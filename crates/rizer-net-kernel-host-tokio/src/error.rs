//! Error type for `rizer-net-kernel-host-tokio`.

/// Errors returned by [`NetKernelHost`](crate::NetKernelHost) operations.
///
/// At v0.1 the active surface is empty; the error type is defined for
/// forward-compatibility with the deferred Mode B/C query-response path.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NetKernelHostError {
    /// A `Node` operation failed.
    #[error("node error: {0}")]
    Node(#[from] rizer_node_tokio::NodeError),
}
