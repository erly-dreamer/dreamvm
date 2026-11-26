//! Error type for [`crate::genserver`].

use thiserror::Error;

/// Errors returned by [`spawn_genserver`][crate::genserver::spawn_genserver].
///
/// `E` is the substrate's error type. Include [`std::error::Error::source`]
/// in diagnostics for a substrate failure, or match [`Self::InitFailed`] to
/// report the initialization callback's reason term.
#[derive(Debug, Error)]
pub enum GenServerError<E> {
    /// The substrate rejected the pid allocation or name registration.
    #[error("failed to allocate or register the GenServer process")]
    Substrate(#[source] E),
    /// `GenServer::init` returned `Err(reason)`.
    ///
    /// Use `{reason:?}` to include the callback's term in a diagnostic.
    #[error("GenServer initialization callback failed")]
    InitFailed {
        /// The reason term returned by `init`.
        reason: erly_etf::Term,
    },
}
