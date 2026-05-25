//! Error type for `rizer-pg-host-blocking`.

use rizer_symbols::Atom;

/// Errors returned by [`PgHost`](crate::PgHost) operations.
///
/// All operations that can fail (join, leave, members queries) return this
/// type. The `Node` variant wraps underlying node-level failures; other
/// variants are host-logic errors that do not require a node interaction.
#[derive(Debug, thiserror::Error)]
pub enum PgHostError {
    /// A `Node` operation failed (pid allocation, mailbox, monitor).
    #[error("node error: {0}")]
    Node(#[from] rizer_node_blocking::NodeError),

    /// A pid passed to `join` or `leave` is not local to this node.
    ///
    /// OTP's pg enforces `node(Pid) =:= node()` at the call site
    /// (`pg.erl::ensure_local/1`). We enforce the same.
    #[error("pid is not local to this node")]
    PidNotLocal,

    /// `leave` was called for a pid that is not a member of the group.
    ///
    /// Mirrors OTP `pg:leave/3` returning `not_joined`.
    #[error("pid is not a member of group {group:?}")]
    NotJoined {
        /// The group name.
        group: Atom,
    },
}
