//! Error type for `rizer-net-kernel-host-blocking`.

/// Errors returned by [`NetKernelHost`](crate::NetKernelHost) operations.
///
/// At v0.1 the host is purely a classifier; no fallible operations are
/// exposed. The error type exists for forward-compatibility with the
/// deferred custom-reply path.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NetKernelHostError {
    /// A `Node` operation failed.
    #[error("node error: {0}")]
    Node(#[from] rizer_node_blocking::NodeError),
}
