//! Error types for the erpc host.

/// Errors returned by [`ErpcHost`](crate::ErpcHost) operations.
///
/// Generic over the substrate's error `E` (the `NodeSubstrate::Error` type):
/// the blocking driver gets `ErpcHostError<NodeError>`; a foreign substrate
/// gets `ErpcHostError` parameterised by its own error. The typed substrate
/// error is preserved as the [`source`](std::error::Error::source) rather than
/// stringified, so callers can downcast or inspect it.
#[derive(Debug, thiserror::Error)]
pub enum ErpcHostError<E> {
    /// A substrate operation failed (spawn reply, exit signal delivery). The
    /// typed substrate error is the source.
    #[error("substrate error")]
    Substrate(#[source] E),
}
