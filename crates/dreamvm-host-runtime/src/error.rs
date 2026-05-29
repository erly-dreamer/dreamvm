//! Errors surfaced by the host-runtime adapter.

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

    /// `PgHost` rejected an operation (e.g. a non-local pid on `join`, or a
    /// `leave` for a pid that is not a member). The string is the
    /// `erly_pg_host_tokio::PgHostError` display.
    #[error("pg host error: {reason}")]
    Host {
        /// The underlying host-error detail.
        reason: String,
    },
}
