//! Error type for `erly-pg-host-tokio`.

use erly_etf::Term;
use erly_symbols::Pid;

/// Errors returned by [`PgHost`](crate::PgHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum PgHostError {
    /// A `Node` operation failed (pid allocation, mailbox, monitor).
    #[error("node error: {0}")]
    Node(#[from] erly_node_tokio::NodeError),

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
        /// The group term.
        group: Term,
    },

    /// A peer scope pid arriving in a `discover` / `local_data` / `update`
    /// message carried a node component that is not a valid node name.
    ///
    /// A well-formed peer pid always carries a parseable node name; this
    /// surfaces a malformed peer pid as a typed error rather than panicking
    /// (the protocol-crate resilience discipline: typed error on malformed
    /// peer input, never a coerced or fabricated value).
    #[error("peer scope pid {pid:?} carries an invalid node name")]
    PeerPidNotRemote {
        /// The offending peer pid.
        pid: Pid,
    },
}
