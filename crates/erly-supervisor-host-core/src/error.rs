//! Error type for `erly-supervisor-host-core`.

use thiserror::Error;

use erly_symbols::Atom;

/// Error returned by a bridge start function before the host adds child-id
/// context via [`SupervisorHostError::ChildStartFailed`].
pub type StartError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Errors returned by [`SupervisorHost`][crate::SupervisorHost] operations.
///
/// Generic over the substrate's error `E` (`NodeSubstrate::Error`, ADR 0034):
/// the blocking bridge specialises this to `SupervisorHostError<NodeError>`;
/// a foreign substrate gets `SupervisorHostError<its own error>`. The typed
/// substrate error is preserved as the source, not stringified (resilience:
/// keep the typed source chain).
#[derive(Debug, Error)]
pub enum SupervisorHostError<E> {
    /// The underlying substrate operation failed (spawn / monitor / exit /
    /// register). The typed substrate error is the source.
    #[error("substrate error")]
    Substrate(#[source] E),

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

    /// The child's `start_fn` returned an error on (re-)start. Surfaced by the
    /// bridge layer to the core via
    /// [`SupervisorHost::apply_start_result`](crate::SupervisorHost::apply_start_result);
    /// the core re-emits it on the synchronous initial-start path
    /// (`start_child` / `start_dynamic_child`) when the very first start fails.
    #[error("child start failed for '{id}'")]
    ChildStartFailed {
        /// The child id that failed to start.
        id: Atom,
        /// The wrapped error from the `start_fn`.
        #[source]
        source: StartError,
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
    /// `start_child` / `start_dynamic_child` / `request_terminate_child` /
    /// `drive_retries` require the supervisor to be idle
    /// (`!has_pending_termination()`): a termination in progress holds the
    /// in-flight state whose `children` indices and deferred completion would
    /// be corrupted by a concurrent spawn / restart, and
    /// `request_terminate_child` would silently clobber the in-flight sequence.
    /// A bridge's blocking driver upholds this automatically (its
    /// `terminate_child` / `handle_mailbox_event` pump each sequence to
    /// completion before returning); a foreign driver must drive the in-flight
    /// termination to completion (feed the awaited DOWNs into `handle_event`
    /// and drain `next_pending_start`) before issuing the next mutating call.
    #[error("operation rejected: a child-termination sequence is in flight")]
    TerminationInProgress,

    /// The supervisor's `auto_shutdown` policy was triggered: a significant
    /// child terminated (without restart) and the policy condition was met.
    ///
    /// Mirrors OTP `do_auto_shutdown/2`'s `{shutdown, State}` result, which
    /// makes the supervisor `gen_server` return `{stop, shutdown, State}`
    /// (`supervisor.erl:1291-1292`, `1446-1470`). On this error the consumer
    /// should tear down the supervisor (terminate its remaining children).
    #[error("auto_shutdown triggered: a significant child terminated")]
    AutoShutdownTriggered,

    /// A restart was queued for a child whose start closure is no longer in the
    /// bridge's starter map.
    ///
    /// This is an invariant violation: the bridge inserts a starter entry on
    /// every successful `start_child` / `start_dynamic_child` call and removes
    /// entries only during `reconcile_starters` (after a child is removed from
    /// core). If the invariant holds, `drain_pending_starts` always finds a
    /// starter for every pending restart; if the entry is absent the state
    /// machine cannot safely continue, so the supervisor surfaces this error
    /// instead of panicking.
    #[error(
        "erly-supervisor-host bridge invariant violated: core queued a restart \
         for child '{child_id}' but no starter is registered. This indicates \
         the bridge's starters map fell out of sync with core state -- likely \
         a bridge bug (drain_pending_starts / reconcile_starters), not a \
         consumer error"
    )]
    MissingStarter {
        /// The child id whose starter was expected but not found.
        child_id: Atom,
    },

    /// The supervisor's own mailbox died (the supervisor pid received a
    /// non-trapped exit signal, or its subscription was otherwise torn down).
    ///
    /// OTP semantics: a supervisor that receives a kill signal stops, and its
    /// children become orphans of *its* supervisor (or of the application
    /// master) -- since this host runs as a single supervisor on a user-owned
    /// substrate, "orphan" means "the children's pids are still alive but no
    /// longer monitored by this host." On this error the consumer should
    /// inspect [`SupervisorHost::which_children`](crate::SupervisorHost::which_children)
    /// for the surviving pids and decide whether to terminate them.
    ///
    /// Surfaced by the bridges when a `MailboxEvent::Killed` arrives via
    /// `handle_mailbox_event` (the by-design.md "Killed-vs-Exit on the
    /// substrate seam" rule prevents the event from being misrouted as
    /// `Exit`), or when the bridge's blocking `drive_pending` / async drive
    /// loop hits a Killed / Closed mailbox mid-await.
    #[error("supervisor terminated: own mailbox died")]
    SupervisorTerminated {
        /// The exit reason carried by the kill signal (or a synthetic
        /// `killed` term if the supervisor's mailbox closed without an
        /// explicit reason).
        reason: erly_etf::Term,
    },
}
