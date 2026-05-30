//! [`FileHostError`]: typed errors for the file-server host.
//!
//! Filesystem errors are *not* here -- they become `{error, Posix}` reply
//! terms at the protocol boundary (errors-as-values). Only substrate-operation
//! failures (register, reply_gen_call) surface as `FileHostError`.

/// Errors surfaced by [`FileHost`](crate::FileHost) operations.
///
/// Filesystem failures map to `{error, PosixAtom}` reply terms and are
/// never lifted into this type. Only substrate-layer failures (a failed
/// `register` or `reply_gen_call`) surface here, keeping the protocol
/// boundary clean.
#[derive(Debug, thiserror::Error)]
pub enum FileHostError<E> {
    /// A substrate operation failed (register, reply_gen_call, spawn_local).
    #[error("substrate error: {0}")]
    Substrate(#[source] E),
}
