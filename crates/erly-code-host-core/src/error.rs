//! [`CodeHostError`]: typed errors for the `code_server` host.
//!
//! Protocol-level "miss" outcomes are *not* here -- they become reply terms
//! at the protocol boundary (`error` for an unknown module, `false` for an
//! `is_loaded` miss). Only substrate-operation failures (pid allocation, name
//! registration, send, gen_call reply) surface as `CodeHostError`.

/// Errors returned by [`CodeHost`](crate::CodeHost) operations.
///
/// Generic over the substrate error `E` so the concrete bridge crates can
/// surface `NodeError` (blocking) or `NodeError` (tokio) without duplicating
/// the enum. Mirrors `erly_file_host_core::FileHostError`'s shape.
#[derive(Debug, thiserror::Error)]
pub enum CodeHostError<E: std::error::Error + Send + Sync + 'static> {
    /// A substrate operation failed (pid allocation, name registration, send,
    /// or gen_call reply).
    ///
    /// Consumers wanting to distinguish "code_server already registered" from
    /// other failures pattern-match on the substrate's typed error -- for the
    /// shipped nodes, `NodeError::NameAlreadyRegistered { name, .. }` with
    /// `name == code_server_atom()`.
    #[error("substrate error: {0}")]
    Substrate(#[from] E),
}
