//! Error type for `erly-genserver-blocking`.

use thiserror::Error;

/// Errors returned by [`spawn_genserver`][crate::spawn_genserver].
///
/// Generic over the substrate's error `E` (`NodeSubstrate::Error`): the
/// blocking caller (`S = Node`) gets `GenServerError<NodeError>`; a foreign
/// substrate gets `GenServerError<its own error>`. The typed substrate error is
/// preserved as the source, not stringified (resilience: keep the typed source
/// chain).
#[derive(Debug, Error)]
pub enum GenServerError<E> {
    /// The substrate rejected the pid allocation or name registration.
    #[error("substrate error")]
    Substrate(#[source] E),
    /// `GenServer::init` returned `Err(reason)`.
    ///
    /// The `reason` field is the term returned by `init`. It is not
    /// `Display`-formatted in the error message to avoid pulling in a term
    /// formatter; use `{reason:?}` when logging.
    #[error("init failed (reason term in field)")]
    InitFailed {
        /// The reason term returned by `init`.
        reason: erly_etf::Term,
    },
}
