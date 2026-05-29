//! Error type for `erly-global-host-blocking`.

use erly_symbols::{Atom, Pid};

/// Errors returned by [`GlobalHost`](crate::GlobalHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum GlobalHostError {
    /// A `Node` operation failed (pid allocation, send, etc.).
    #[error("node error: {0}")]
    Node(#[from] erly_node_blocking::NodeError),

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

    /// `register_name` was called for a pid that is already registered under
    /// a different name.
    ///
    /// OTP `global:register_name/2` performs a `check_dupname` before
    /// accepting a new registration (`global.erl:452-482`). The default
    /// `global_multi_name_action` is `error`, which causes registration to
    /// fail when the pid already owns a name. The `allow` escape hatch is a
    /// kernel-wide configuration option and is NOT modelled here.
    ///
    /// Reference: `global.erl:452-482` (`check_dupname`).
    #[error("pid {pid:?} already registered under name {name:?}")]
    PidAlreadyRegistered {
        /// The pid that is already registered.
        pid: Pid,
        /// The existing name the pid is registered under.
        name: Atom,
    },
}
