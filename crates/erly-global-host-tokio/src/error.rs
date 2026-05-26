//! Error type for `erly-global-host-tokio`.

use erly_symbols::Atom;

/// Errors returned by [`GlobalHost`](crate::GlobalHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum GlobalHostError {
    /// A `Node` operation failed.
    #[error("node error: {0}")]
    Node(#[from] erly_node_tokio::NodeError),

    /// `register_name` was called for a name that is already registered.
    ///
    /// Mirrors OTP `global:register_name/2` returning `{error, no}` when the
    /// name is already taken.
    #[error("global name already registered: {name:?}")]
    AlreadyRegistered {
        /// The conflicting name.
        name: Atom,
    },

    /// `unregister_name` or `send` was called for a name that is not registered.
    #[error("global name not found: {name:?}")]
    NotRegistered {
        /// The name that was not found.
        name: Atom,
    },
}
