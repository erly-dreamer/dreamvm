//! Error types for `erly-pg-host-core`.

use erly_etf::Term;
use erly_symbols::Pid;

/// Errors returned by [`PgHost`](crate::PgHost) operations.
///
/// Generic over the substrate error `E` (`NodeSubstrate::Error`, ADR 0034):
/// the blocking driver gets `PgHostError<NodeError>`; a foreign substrate gets
/// `PgHostError<its own error>`. The typed substrate error is preserved as the
/// source, not stringified (resilience: keep the typed source chain).
///
/// Mirrors `erly_pg_host_blocking::PgHostError`'s generic shape, extended
/// with the `PeerPidNotRemote` variant carried over from the tokio crate for
/// peer-broadcast operation.
#[derive(Debug, thiserror::Error)]
pub enum PgHostError<E: std::error::Error + Send + Sync + 'static> {
    /// The underlying substrate operation failed (spawn / register / send /
    /// monitor / demonitor). The typed substrate error is the source.
    #[error("substrate error: {0}")]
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
        /// The group term. OTP `group() :: term()` (`pg.erl:168`).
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
