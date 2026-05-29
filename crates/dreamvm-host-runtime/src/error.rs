//! Errors surfaced by the host-runtime adapter.

use erly_symbols::Pid as ErlPid;
use thiserror::Error;

/// An error from spawning or driving the supervised pg host.
#[derive(Debug, Error)]
pub enum HostRuntimeError {
    /// The node name passed to [`crate::PgHostHandle::spawn`] is not a valid
    /// Erlang node name.
    #[error("invalid host node name `{name}`: {reason}")]
    InvalidNodeName {
        /// The offending name.
        name: String,
        /// The parse failure detail.
        reason: String,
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
    /// `error:{nolocal, Pid}` reason (`pg.erl::ensure_local/1` lines 657-668)
    /// rather than string-matching a flattened message. The offending pid is
    /// the one DREAM handed to the host, so the BIF can reconstruct the
    /// `{nolocal, Pid}` tuple faithfully.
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
