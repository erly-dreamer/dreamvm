//! Error types for `erly-code-host-core`.

/// Errors returned by [`CodeHost`](crate::CodeHost) operations.
///
/// Generic over the substrate error `E` so the concrete bridge crates can
/// surface `NodeError` (blocking) or `NodeError` (tokio) without duplicating
/// the enum. Mirrors `erly_file_host_core::FileHostError`'s shape.
#[derive(Debug, thiserror::Error)]
pub enum CodeHostError<E: std::error::Error + Send + Sync + 'static> {
    /// A substrate operation failed (pid allocation, name registration, send,
    /// or gen_call reply).
    #[error("substrate error: {0}")]
    Substrate(#[from] E),

    /// The `code_server` name is already registered on this node.
    ///
    /// Only one [`CodeHost`](crate::CodeHost) per node is supported, matching
    /// OTP's single `code_server` process invariant.
    #[error("name 'code_server' is already registered on this node")]
    AlreadyRegistered,
}
