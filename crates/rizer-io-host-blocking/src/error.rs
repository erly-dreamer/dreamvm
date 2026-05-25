//! Error type for `rizer-io-host-blocking`.

/// Errors returned by [`IoHost`](crate::IoHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum IoHostError {
    /// A `Node` operation failed (pid allocation, mailbox, send).
    #[error("node error: {0}")]
    Node(#[from] rizer_node_blocking::NodeError),

    /// The group leader name (`group_leader`) is already registered.
    ///
    /// Only one `IoHost` can serve as group leader per node.
    #[error("group_leader name is already registered")]
    AlreadyRegistered,
}
