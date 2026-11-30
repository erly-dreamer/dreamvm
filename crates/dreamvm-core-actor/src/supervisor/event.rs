//! [`SupervisorEvent`]: the observability surface for [`SupervisorHost`][crate::supervisor::SupervisorHost].
//!
//! OTP's supervisor emits progress/error reports at a fixed set of call sites
//! in `supervisor.erl` via `report_progress` / `?report_error`. Host crates
//! do not log; they return events as data. Events are accumulated on
//! [`SupervisorHost`][crate::supervisor::SupervisorHost] and drained by the caller via
//! [`SupervisorHost::take_events`][crate::supervisor::SupervisorHost::take_events].
//!
//! ## OTP call sites
//!
//! | OTP site | Label | Variant |
//! |----------|-------|---------|
//! | `do_start_child` / `report_progress` (`supervisor.erl:1024,1028`) | `{supervisor,progress}` | `ChildStarted` |
//! | `do_restart` / `?report_error(child_terminated,...)` (`supervisor.erl:1427,1439,1442`) | `child_terminated` | `ChildTerminated` |
//! | `restart(one_for_one,...) / start_error` (`supervisor.erl:1538`) | `start_error` + `{try_again,_}` | `ChildStartError`, then `RestartRetryScheduled` |
//! | `restart(simple_one_for_one,...) / start_error` (`supervisor.erl:1524`) | same | `ChildStartError`, then `RestartRetryScheduled` |
//! | `restart/2` intensity exceeded (`supervisor.erl:1488`) | `shutdown, reached_max_restart_intensity` | `MaxRestartIntensityReached` |
//! | `do_terminate` / `?report_error(shutdown_error,...)` (`supervisor.erl:1593`) | `shutdown_error` | `ShutdownError` |
//! | `do_auto_shutdown` (`supervisor.erl:1446-1470`) | (no OTP log; supervisor exits `{shutdown,State}`) | `AutoShutdownTriggered` |
//! | `restart(one_for_one,...) / {ok, NState}` (`supervisor.erl:1531-1534`) | `{supervisor,progress}` (via `do_start_child`) | `ChildRestarted` |

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// An observable event emitted by [`SupervisorHost`][crate::supervisor::SupervisorHost].
///
/// Events mirror the `report_progress` / `?report_error` call sites in OTP's
/// `supervisor.erl`. The caller calls
/// [`SupervisorHost::take_events`][crate::supervisor::SupervisorHost::take_events] after
/// each drive step to drain the accumulated events.
///
/// ## Ordering
///
/// Events are pushed in causal order, but a restart spans separate driver
/// steps. A crash fed to
/// [`handle_event`][crate::supervisor::SupervisorHost::handle_event] pushes
/// `ChildTerminated` and queues the restart (for a group strategy, after the
/// siblings' shutdown completes, with any `ShutdownError`s). The restart's
/// outcome arrives later through
/// [`apply_start_outcome`][crate::supervisor::SupervisorHost::apply_start_outcome],
/// which pushes `ChildRestarted` on success or `ChildStartError` followed by
/// `RestartRetryScheduled` on failure. A retry started by
/// [`drive_retries`][crate::supervisor::SupervisorHost::drive_retries] reports
/// its outcome the same way.
///
/// ## No logging
///
/// The host crate itself does not log. The caller decides whether to log,
/// meter, or discard each event.
#[derive(Debug, Clone)]
pub enum SupervisorEvent {
    /// A child process was registered by a first start or an explicit
    /// `restart_child`.
    ///
    /// Corresponds to OTP `report_progress` (`supervisor.erl:1024,1028`) emitted
    /// from `do_start_child` on a successful start. Automatic restarts,
    /// including deferred retries, emit [`ChildRestarted`](Self::ChildRestarted).
    ChildStarted {
        /// The child's spec id.
        id: Atom,
        /// The newly allocated pid.
        pid: Pid,
    },

    /// A child process exited and will be restarted (the restart decision was
    /// `restart`, not `no_restart`).
    ///
    /// Corresponds to OTP `?report_error(child_terminated, Reason, ...)` emitted
    /// from `do_restart` for `permanent` / `transient` children that exited with
    /// an abnormal reason (`supervisor.erl:1427,1439,1442`). OTP does NOT emit
    /// this for `normal` / `shutdown` / `{shutdown,_}` exits of transient or
    /// temporary children (they silently enter `do_auto_shutdown`). This variant
    /// is produced only when a restart will be attempted.
    ChildTerminated {
        /// The child's spec id.
        id: Atom,
        /// The pid that exited.
        pid: Pid,
        /// The exit reason delivered via the monitor DOWN.
        reason: Term,
    },

    /// A child process was successfully restarted automatically, after a
    /// crash or a deferred retry.
    ///
    /// Corresponds to OTP `report_progress` emitted via `do_start_child` on the
    /// restart path (`supervisor.erl:1531-1534` for `one_for_one`; analogous
    /// paths for group strategies).
    ///
    /// This variant is distinct from `ChildStarted` so the caller can identify
    /// restart events without tracking start/terminated pairs themselves.
    ChildRestarted {
        /// The child's spec id.
        id: Atom,
        /// The fresh pid.
        pid: Pid,
    },

    /// The child's starter failed during an automatic (re-)start attempt.
    ///
    /// Corresponds to OTP `?report_error(start_error, Error, ...)` emitted from
    /// the `restart/2` clause for `one_for_one` (`supervisor.erl:1538`), the
    /// `simple_one_for_one` clause (`supervisor.erl:1524`), and
    /// `start_children` during a group restart (`supervisor.erl:1013`).
    ///
    /// It is always followed by [`RestartRetryScheduled`].
    ///
    /// [`RestartRetryScheduled`]: SupervisorEvent::RestartRetryScheduled
    ChildStartError {
        /// The child's spec id.
        id: Atom,
        /// The starter's failure reason (OTP's `Error` in `{error, Error}`).
        reason: Term,
    },

    /// The child entered the `Restarting` state pending a deferred retry.
    ///
    /// Corresponds to OTP setting the child pid to `{restarting, _}` and casting
    /// `{try_again_restart, Id}` to self (`supervisor.erl:1539`, `1524`). This
    /// event follows `ChildStartError`.
    ///
    /// The caller should call
    /// [`has_pending_retries`][crate::supervisor::SupervisorHost::has_pending_retries] and
    /// [`drive_retries`][crate::supervisor::SupervisorHost::drive_retries] on subsequent
    /// loop ticks to advance the retry.
    RestartRetryScheduled {
        /// The child's spec id.
        id: Atom,
    },

    /// A child the supervisor shut down exited with an unexpected reason.
    ///
    /// The expected reason is `killed` for a `BrutalKill` child and `shutdown`
    /// for any other; a non-permanent child may also exit `normal`, `shutdown`
    /// or `{shutdown, _}`. Any other reason in the child's DOWN produces this
    /// event, including `killed` from a `Timeout` child escalated to `kill`.
    ///
    /// Corresponds to OTP `?report_error(shutdown_error, OtherReason, ...)` in
    /// `do_terminate/2` (`supervisor.erl:1593`), reported when `shutdown/1`
    /// returns `{error, OtherReason}`.
    ShutdownError {
        /// The child's spec id.
        id: Atom,
        /// The pid that exited unexpectedly.
        pid: Pid,
        /// The actual exit reason delivered via the monitor DOWN.
        reason: Term,
    },

    /// The `auto_shutdown` condition was met: a significant child terminated
    /// without restart and the policy (`AnySignificant` or `AllSignificant`)
    /// decided the supervisor should self-terminate.
    ///
    /// OTP does not emit a `report_error` for `auto_shutdown`; the supervisor
    /// simply returns `{shutdown, State}` from `gen_server`. This event is pushed
    /// immediately before the `Err(SupervisorHostError::AutoShutdownTriggered)`
    /// is returned to the caller so the caller can observe it even if they
    /// match only on `Ok(())`.
    AutoShutdownTriggered {
        /// The id of the significant child whose termination triggered the policy.
        trigger_id: Atom,
    },

    /// Restart intensity was exceeded.
    ///
    /// Corresponds to OTP `?report_error(shutdown, reached_max_restart_intensity,
    /// Child, ...)` at `supervisor.erl:1488`. This event is pushed immediately
    /// before the `Err(SupervisorHostError::MaxRestartIntensityExceeded)` is
    /// returned to the caller.
    MaxRestartIntensityReached,
}
