//! Error type for [`crate::supervisor`].

use thiserror::Error;

use erly_symbols::Atom;

/// Errors returned by [`SupervisorHost`][crate::supervisor::SupervisorHost] operations.
///
/// Generic over the substrate's error `E` (`NodeSubstrate::Error`). The typed
/// substrate error is preserved as the source, not stringified, so callers
/// can downcast through the standard error source chain.
#[derive(Debug, Error)]
pub enum SupervisorHostError<E> {
    /// A substrate operation failed. The typed substrate error is the source.
    #[error("substrate {operation} failed")]
    Substrate {
        /// The failed [`NodeSubstrate`](crate::substrate::NodeSubstrate)
        /// operation: `spawn`, `monitor`, or `exit`.
        operation: &'static str,
        /// The substrate's error.
        #[source]
        source: E,
    },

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

    /// A child exists and still has a live process.
    #[error("child is running: {id}")]
    ChildRunning {
        /// The running child's id.
        id: Atom,
    },

    /// A child exists but is already waiting for a restart attempt.
    #[error("child is restarting: {id}")]
    ChildRestarting {
        /// The restarting child's id.
        id: Atom,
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

    /// A `SimpleOneForOne` supervisor starts children only through its shared
    /// spec: use `validate_for_dynamic_start` and
    /// `register_dynamic_started_child`.
    #[error("SimpleOneForOne supervisor: children start through the dynamic entry points")]
    SimpleOneForOneRequiresDynamic,

    /// `terminate_child` was called by id on a `SimpleOneForOne` supervisor.
    ///
    /// OTP rejects a non-pid argument to `terminate_child/2` on a
    /// `simple_one_for_one` supervisor with `{error, simple_one_for_one}`
    /// (`supervisor.erl:1098-1101`); dynamic children must be terminated by
    /// pid, not by spec id.
    #[error("SimpleOneForOne supervisor: terminate_child requires a pid, not an id")]
    SimpleOneForOneTerminateByPid,

    /// An id-based operation that OTP does not support for a
    /// `SimpleOneForOne` supervisor.
    #[error("SimpleOneForOne supervisor does not support {operation} by id")]
    SimpleOneForOneUnsupported {
        /// The rejected operation.
        operation: &'static str,
    },

    /// A child spec or supervisor-flag combination is invalid.
    ///
    /// Mirrors OTP's `{bad_combination, ...}` / `{bad_start_spec, ...}` throws
    /// from `validSignificant/3` and `validAutoShutdownForStrategy/2`
    /// (`supervisor.erl:2080-2083`, `2207-2210`): a significant child under
    /// `AutoShutdown::Never` or with a `Permanent` restart type, or
    /// `AnySignificant` / `AllSignificant` on a `SimpleOneForOne` supervisor.
    #[error("invalid child spec / supervisor flag combination: {reason}")]
    InvalidChildSpec {
        /// Human-readable description of the rejected combination.
        reason: &'static str,
    },

    /// A mutating operation was called while a child-termination sequence was
    /// still in flight.
    ///
    /// Validation, publication, termination, restart, deletion, start-outcome
    /// and retry calls require the supervisor to be idle
    /// ([`has_pending_termination` == false][crate::supervisor::SupervisorHost::has_pending_termination]):
    /// a termination in progress holds in-flight state whose child indices and
    /// deferred completion a concurrent start or restart would corrupt. A
    /// driver finishes the in-flight termination first by feeding the awaited
    /// `MonitorDown` events into
    /// [`handle_event`][crate::supervisor::SupervisorHost::handle_event].
    #[error("operation rejected: a child-termination sequence is in flight")]
    TerminationInProgress,

    /// The supervisor's `auto_shutdown` policy was triggered: a significant
    /// child terminated (without restart) and the policy condition was met.
    ///
    /// Mirrors OTP `do_auto_shutdown/2`'s `{shutdown, State}` result, which
    /// makes the supervisor `gen_server` return `{stop, shutdown, State}`
    /// (`supervisor.erl:1291-1292`, `1446-1470`). On this error the caller
    /// should tear down the supervisor (terminate its remaining children).
    #[error("auto_shutdown triggered: a significant child terminated")]
    AutoShutdownTriggered,

    /// A start outcome named a child index with no outstanding start: the
    /// child was removed or terminated after
    /// [`next_pending_start`](crate::supervisor::SupervisorHost::next_pending_start)
    /// issued it. The caller retires any process it started for it.
    #[error("no start is outstanding for child index {idx}")]
    StartNotOutstanding {
        /// The index the outcome named.
        idx: usize,
    },
}
