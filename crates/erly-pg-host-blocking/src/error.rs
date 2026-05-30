//! Error type for `erly-pg-host-blocking`.

use erly_symbols::Atom;

/// Errors returned by [`PgHost`](crate::PgHost) operations.
///
/// Generic over the substrate's error `E` (`NodeSubstrate::Error`, ADR 0034):
/// the blocking driver (`S = Node`) gets `PgHostError<NodeError>`; a foreign
/// substrate gets `PgHostError<its own error>`. The typed substrate error is
/// preserved as the source, not stringified (resilience: keep the typed source
/// chain).
#[derive(Debug, thiserror::Error)]
pub enum PgHostError<E> {
    /// The underlying substrate operation failed (spawn / monitor / demonitor).
    /// The typed substrate error is the source.
    #[error("substrate error")]
    Substrate(#[source] E),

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
