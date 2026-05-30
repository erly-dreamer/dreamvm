//! Error types for `erly-io-host-core`.

/// Errors returned by [`IoHost`](crate::IoHost) operations.
///
/// Generic over the substrate error `E` (`NodeSubstrate::Error`, ADR 0034):
/// the blocking bridge gets `IoHostError<NodeError>`; a foreign substrate gets
/// `IoHostError<its own error>`. The typed substrate error is preserved as the
/// source, not stringified (resilience: keep the typed source chain).
#[derive(Debug, thiserror::Error)]
pub enum IoHostError<E: std::error::Error + Send + Sync + 'static> {
    /// A substrate operation failed (pid allocation, name registration, or
    /// send). The typed substrate error is the source.
    #[error("substrate error: {0}")]
    Substrate(#[from] E),

    /// The `group_leader` name is already registered on this node.
    ///
    /// Only one [`IoHost`](crate::IoHost) per node is supported; OTP expects
    /// a single group-leader pid per node (the `group_leader` name
    /// registration is a discovery convenience, not a routing mechanism).
    #[error("name 'group_leader' is already registered on this node")]
    AlreadyRegistered,
}
