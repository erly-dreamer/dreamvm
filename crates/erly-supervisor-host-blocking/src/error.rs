//! Error type for `erly-supervisor-host-blocking`.

use thiserror::Error;

use erly_node_blocking::NodeError;
use erly_symbols::Atom;

/// Errors returned by [`SupervisorHost`][crate::SupervisorHost] operations.
#[derive(Debug, Error)]
pub enum SupervisorHostError {
    /// The underlying Node operation failed.
    #[error("node error: {0}")]
    Node(#[from] NodeError),

    /// A child with the given id is already registered.
    #[error("child already registered: {id}")]
    ChildAlreadyRegistered {
        /// The duplicate child id.
        id: Atom,
    },

    /// No child with the given id exists.
    #[error("child not found: {id}")]
    ChildNotFound {
        /// The id that was not found.
        id: Atom,
    },

    /// The child's `start_fn` returned an error on (re-)start.
    #[error("child start failed for '{id}'")]
    ChildStartFailed {
        /// The child id that failed to start.
        id: Atom,
        /// The wrapped error from the `start_fn`.
        #[source]
        source: Box<SupervisorHostError>,
    },

    /// Restart intensity exceeded: too many restarts in the configured window.
    ///
    /// Mirrors OTP supervisor's `{shutdown, {failed_to_start_child, Id, Reason}}`
    /// / `{reached_max_restart_intensity, ...}` exit for the supervisor process.
    #[error("restart intensity exceeded: more than {max_restarts} restarts in {max_seconds}s")]
    MaxRestartIntensityExceeded {
        /// The configured maximum restart count.
        max_restarts: u32,
        /// The configured window in seconds.
        max_seconds: u64,
    },

    /// `SimpleOneForOne` does not support named `start_child` (use the dynamic
    /// `start_dynamic_child` entry point instead).
    #[error("SimpleOneForOne supervisor: use start_dynamic_child, not start_child")]
    SimpleOneForOneRequiresDynamic,

    /// `terminate_child` was called by id on a `SimpleOneForOne` supervisor.
    ///
    /// OTP rejects a non-pid argument to `terminate_child/2` on a
    /// `simple_one_for_one` supervisor with `{error, simple_one_for_one}`
    /// (`supervisor.erl:1098-1101`); dynamic children must be terminated by
    /// pid, not by spec id.
    #[error("SimpleOneForOne supervisor: terminate_child requires a pid, not an id")]
    SimpleOneForOneTerminateByPid,
}
