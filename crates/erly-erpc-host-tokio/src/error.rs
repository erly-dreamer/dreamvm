//! Error types for `erly-erpc-host-tokio`.

/// Errors returned by [`ErpcHost`](crate::ErpcHost) operations.
///
/// Generic over the substrate's error `E` (`NodeSubstrate::Error`, ADR 0034):
/// the tokio driver (`S = NodeSubstrateGuard`) gets
/// `ErpcHostError<NodeError>`; a foreign substrate gets
/// `ErpcHostError<its own error>`. The typed substrate error is preserved as
/// the source, not stringified (resilience: keep the typed source chain).
#[derive(Debug, thiserror::Error)]
pub enum ErpcHostError<E> {
    /// A substrate operation failed (spawn reply, exit signal delivery). The
    /// typed substrate error is the source.
    #[error("substrate error")]
    Substrate(#[source] E),

    /// The task runtime is shut down; the host can no longer accept requests.
    #[error("erpc host task runtime is shut down")]
    RuntimeShutdown,
}
