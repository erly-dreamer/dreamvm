//! Error type for `rizer-genserver-tokio`.

use thiserror::Error;

use rizer_node_tokio::NodeError;

/// Errors returned by [`spawn_genserver`][crate::spawn_genserver].
#[derive(Debug, Error)]
pub enum GenServerError {
    /// The node rejected the pid allocation or name registration.
    #[error("node error: {0}")]
    Node(#[from] NodeError),
    /// `AsyncGenServer::init` returned `Err(reason)`.
    ///
    /// The `reason` field is the term returned by `init`. It is not
    /// `Display`-formatted in the error message to avoid pulling in a term
    /// formatter; use `{reason:?}` when logging.
    #[error("init failed (reason term in field)")]
    InitFailed {
        /// The reason term returned by `init`.
        reason: rizer_etf::Term,
    },
}
