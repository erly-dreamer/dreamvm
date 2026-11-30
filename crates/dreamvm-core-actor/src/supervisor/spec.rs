//! Child specification metadata for [`SupervisorHost`][crate::supervisor::SupervisorHost].
//!
//! This is the **metadata-only** child spec the substrate-generic host keeps.
//! The code that starts a child lives with the driver, which feeds the
//! resulting pids in through
//! [`SupervisorHost::register_started_child`](crate::supervisor::SupervisorHost::register_started_child)
//! and [`SupervisorHost::apply_start_result`](crate::supervisor::SupervisorHost::apply_start_result).
//! Keeping the starter out lets the host stay runtime-neutral: a driver may
//! start children synchronously or asynchronously.

use erly_symbols::Ref;
use erly_symbols::{Atom, Pid};

/// The restart type for a child process.
///
/// Maps to OTP `supervisor:restart()`: `permanent | transient | temporary`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartType {
    /// Always restarted regardless of exit reason.
    Permanent,
    /// Restarted only on abnormal exit (reason other than `normal` or
    /// `shutdown` or `{shutdown, _}`).
    Transient,
    /// Never restarted; the spec is removed when the child exits.
    Temporary,
}

/// Whether a child is a `worker` or a `supervisor`.
///
/// Maps to OTP `supervisor:child_type()`: `worker | supervisor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildType {
    /// A regular worker process.
    Worker,
    /// A nested supervisor (receives shutdown-reason with timeout semantics).
    Supervisor,
}

/// How a child process must be terminated.
///
/// Maps to OTP `supervisor:shutdown()`: `brutal_kill | timeout()` where
/// `timeout() = infinity | non_neg_integer()` (`supervisor.erl:354`).
///
/// OTP's `shutdown/1` (`supervisor.erl:1609-1657`) uses this to choose the
/// exit signal and the escalation behaviour:
///
/// - [`Shutdown::BrutalKill`] sends `exit(Pid, kill)` immediately.
/// - [`Shutdown::Timeout`] sends `exit(Pid, shutdown)`, waits up to the given
///   duration for the child to die, then escalates to `exit(Pid, kill)`.
/// - [`Shutdown::Infinity`] sends `exit(Pid, shutdown)` and waits without a
///   deadline (the canonical default for `supervisor` children).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shutdown {
    /// Send `exit(Pid, kill)` immediately, no `shutdown` grace period.
    BrutalKill,
    /// Send `exit(Pid, shutdown)`, wait up to this many milliseconds, then
    /// escalate to `exit(Pid, kill)`.
    Timeout(u64),
    /// Send `exit(Pid, shutdown)` and wait indefinitely for the child to die.
    Infinity,
}

/// The set of modules a child uses.
///
/// Maps to OTP `supervisor:modules()`: `[module()] | dynamic`
/// (`supervisor.erl:351`). Surfaced as the fourth element of
/// `which_children` entries (`supervisor.erl:1169-1180`).
///
/// OTP derives a default `[M]` from the start MFA's module when `modules` is
/// omitted (`supervisor.erl:2182-2184`). `SupervisorHost` children start from
/// an opaque `start_fn` closure with no MFA, so OTP's automatic `[M]`
/// derivation cannot apply. The caller must supply `modules` explicitly on
/// every `ChildSpec`.
///
/// **Choosing the right variant for closure children:**
///
/// - Use [`Modules::Dynamic`] when the child's module set is not statically
///   known -- this is what OTP uses for any closure-started child whose
///   implementation modules cannot be named at spec construction time.
///   If you are unsure, `Dynamic` is the correct default.
/// - Use [`Modules::List`] only when you know the exact module(s) the child
///   uses and want the release-handler to be able to suspend/resume it during
///   a hot-code upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modules {
    /// The explicit list of modules the child uses.
    List(Vec<Atom>),
    /// The child has a dynamic or opaque set of callback modules (OTP atom
    /// `dynamic`). The default for closure-started children, matching OTP.
    Dynamic,
}

/// Specification metadata for a child process managed by
/// [`SupervisorHost`][crate::supervisor::SupervisorHost].
///
/// Mirrors OTP `supervisor:child_spec()` **minus** the start MFA: the code
/// that starts the child lives with the driver. Cloneable so a driver can
/// keep its own copy alongside that starter.
#[derive(Debug, Clone)]
pub struct ChildSpec {
    /// Unique identifier for this child within the supervisor.
    pub id: Atom,

    /// When the child should be restarted.
    pub restart_type: RestartType,

    /// How the child is terminated (exit signal and escalation behaviour).
    pub shutdown: Shutdown,

    /// Whether the child is a worker or a nested supervisor.
    pub child_type: ChildType,

    /// The modules the child uses; surfaced in `which_children`.
    pub modules: Modules,

    /// Whether this child is *significant* for the supervisor's
    /// [`AutoShutdown`](crate::supervisor::AutoShutdown) policy (OTP 24+'s `significant`
    /// child-spec flag, `supervisor.erl:461`). Defaults to `false`.
    ///
    /// A significant child contributes to automatic self-shutdown: under
    /// `AnySignificant` the supervisor stops when any significant child
    /// terminates without restart; under `AllSignificant` when the last
    /// significant child does.
    ///
    /// OTP enforces two combinations (`supervisor.erl:2207-2210`), checked at
    /// `start_child` / `start_dynamic_child`:
    ///
    /// - `significant: true` with `auto_shutdown: Never` is rejected (a
    ///   significant child is meaningless if the supervisor never auto-shuts).
    /// - `significant: true` with `restart_type: Permanent` is rejected (a
    ///   permanent child is always restarted, so it can never *trigger* a
    ///   shutdown).
    ///
    /// **Effectively dead on `SimpleOneForOne`.** OTP rejects
    /// `auto_shutdown: any_significant | all_significant` outright on
    /// `simple_one_for_one` (`supervisor.erl:2080-2083`), so the policy
    /// stays `Never`, and `significant: true` against `Never` is rejected
    /// per the rule above. A `SimpleOneForOne` shared spec can therefore
    /// never carry `significant: true`; leave it `false`.
    pub significant: bool,
}

/// A child spec together with the state of its process (internal).
#[derive(Debug)]
pub(crate) struct ChildEntry {
    /// The child spec metadata (defines restart behaviour, id, etc.).
    pub spec: ChildSpec,
    /// Whether the child has a process, and the monitor watching it.
    pub state: ChildState,
}

/// The process state of a [`ChildEntry`].
#[derive(Debug)]
pub(crate) enum ChildState {
    /// The child runs as `pid`, watched by the supervisor's monitor `mon_ref`.
    Running {
        /// The child's pid.
        pid: Pid,
        /// The monitor the supervisor holds on `pid`.
        mon_ref: Ref,
    },
    /// A (re-)start failed and a retry is pending (OTP's `{restarting, _}`
    /// child-record state). The child is retried by
    /// [`SupervisorHost::drive_retries`](crate::supervisor::SupervisorHost::drive_retries).
    Restarting,
    /// The child has no process and no retry is pending (OTP's `undefined`).
    Stopped,
}

impl ChildEntry {
    pub fn pid(&self) -> Option<&Pid> {
        match &self.state {
            ChildState::Running { pid, .. } => Some(pid),
            ChildState::Restarting | ChildState::Stopped => None,
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, ChildState::Running { .. })
    }

    pub fn is_restarting(&self) -> bool {
        matches!(self.state, ChildState::Restarting)
    }
}
