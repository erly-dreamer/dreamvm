//! Errors surfaced by the host-runtime adapter.

use erly_symbols::{NodeName, Pid as ErlPid};
use thiserror::Error;

/// An error from spawning or driving the supervised pg host.
#[derive(Debug, Error)]
pub enum HostRuntimeError {
    /// The VM identity domain has not entered a distributed incarnation yet.
    #[error("cannot start or drive a pg host while the VM identity is dormant")]
    IdentityDormant,

    /// The VM identity domain has permanently stopped.
    #[error("cannot start or drive a pg host after the VM identity became terminal")]
    IdentityTerminal,

    /// A pg host was offered to a different VM identity domain.
    #[error("pg host belongs to a different VM identity domain")]
    ForeignIdentityDomain,

    /// The VM restarted distribution after this pg host was created.
    ///
    /// The host owns erly mailboxes, monitor tables, and a registered scope
    /// process whose identities all belong to the bound incarnation. Reusing
    /// those structures under a new creation would silently make local
    /// identities stale, so callers must shut the old host down and create a
    /// new one.
    #[error(
        "pg host is bound to {bound_node}/{bound_creation}, but the VM identity is now \
         {current_node}/{current_creation}; recreate the pg host"
    )]
    IdentityIncarnationMismatch {
        /// Node name under which the host was created.
        bound_node: NodeName,
        /// Distribution creation under which the host was created.
        bound_creation: u32,
        /// Current VM node name.
        current_node: NodeName,
        /// Current VM distribution creation.
        current_creation: u32,
    },

    /// The erly `Node` backing the host failed to build.
    #[error("host node build failed: {reason}")]
    NodeBuild {
        /// The build failure detail.
        reason: String,
    },

    /// The host task has stopped: the command channel is closed or a reply
    /// oneshot was dropped before the task answered.
    ///
    /// Seen when a query is issued after the supervising process exited (which
    /// sends `Shutdown` and lets the task drop the erly node). The pg BIFs (C7)
    /// map this to the `pg` server-down behaviour.
    #[error("pg host task is gone")]
    HostGone,

    /// `PgHost` rejected a `join` / `leave` because the offending pid is not
    /// local to this node.
    ///
    /// Threads erly's typed `PgHostError::PidNotLocal` through with the
    /// offending pid in hand, so the pg BIF surface can build OTP's
    /// `error:{nolocal, Pid}` reason (the `ensure_local/1` check in OTP's
    /// `pg` module) rather than string-matching a flattened message. The
    /// offending pid is the one DREAM handed to the host, so the BIF can
    /// reconstruct the `{nolocal, Pid}` tuple exactly.
    #[error("pid {pid:?} is not local to this node")]
    PidNotLocal {
        /// The offending non-local pid.
        pid: ErlPid,
    },

    /// `PgHost` rejected an operation other than the locality check (e.g. a
    /// `leave` for a pid that is not a member). The string is the
    /// `erly_pg_host_tokio::PgHostError` display.
    #[error("pg host error: {reason}")]
    Host {
        /// The underlying host-error detail.
        reason: String,
    },
}
