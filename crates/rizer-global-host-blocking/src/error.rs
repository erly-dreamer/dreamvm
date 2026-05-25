//! Error type for `rizer-global-host-blocking`.

use rizer_symbols::Atom;

/// Errors returned by [`GlobalHost`](crate::GlobalHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum GlobalHostError {
    /// A `Node` operation failed (pid allocation, send, etc.).
    #[error("node error: {0}")]
    Node(#[from] rizer_node_blocking::NodeError),

    /// `register_name` was called for a name that is already registered.
    ///
    /// Mirrors OTP `global:register_name/2` returning `{error, no}` when
    /// the name is already taken.
    ///
    /// Reference: `global.erl:1155-1164` (collision in `handle_call(trans_all, ...)`).
    #[error("global name already registered: {name:?}")]
    AlreadyRegistered {
        /// The conflicting name.
        name: Atom,
    },

    /// `unregister_name` or `send` was called for a name that is not registered.
    ///
    /// Mirrors OTP `global:unregister_name/1` being a no-op for unknown names
    /// (it returns `ok` even for unknown names; we surface an error so the
    /// caller can distinguish).
    #[error("global name not found: {name:?}")]
    NotRegistered {
        /// The name that was not found.
        name: Atom,
    },
}
