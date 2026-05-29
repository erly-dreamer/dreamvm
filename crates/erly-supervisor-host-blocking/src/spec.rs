//! Child specification types for [`SupervisorHost`][crate::SupervisorHost].

use std::sync::Arc;

use erly_node_blocking::Node;
use erly_symbols::{Atom, Pid};

use crate::error::SupervisorHostError;

/// The function type used in [`ChildSpec::start_fn`].
///
/// Aliased to satisfy `clippy::type_complexity`.
pub type StartFn =
    Arc<dyn Fn(&mut Node) -> Result<Pid, SupervisorHostError> + Send + Sync + 'static>;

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
/// The value is informational for the blocking host; `supervisor` children
/// receive a `{shutdown, TimeoutMs}` reason before being killed,
/// while `worker` children receive the configured `shutdown`.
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
/// (`supervisor.erl:351`). The value is surfaced as the fourth element of
/// `which_children` entries (`supervisor.erl:1169-1180`) and, in OTP, is used
/// by the release-handler to decide whether a child must be suspended during
/// a code change.
///
/// OTP derives the default `[M]` from the start MFA's module
/// (`supervisor.erl:2182-2184`). `SupervisorHost` children start from an
/// opaque closure with no MFA, so the consumer states the modules explicitly;
/// there is no module name to derive a default from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modules {
    /// The explicit list of modules the child uses.
    List(Vec<Atom>),
    /// The child has a dynamic set of callback modules (e.g. a `gen_event`
    /// manager); OTP's atom `dynamic`.
    Dynamic,
}

/// Specification for a child process managed by [`SupervisorHost`][crate::SupervisorHost].
///
/// Mirrors OTP `supervisor:child_spec()`.
pub struct ChildSpec {
    /// Unique identifier for this child within the supervisor.
    pub id: Atom,

    /// Function that starts (or re-starts) the child process.
    ///
    /// The closure receives `&mut Node` and must allocate + subscribe a local
    /// pid (typically via `Node::spawn_local_named` or `Node::local_pid` +
    /// `Node::subscribe`) and return it. The supervisor calls this on every
    /// start and restart.
    ///
    /// Using `Arc<dyn Fn>` rather than `Box<dyn Fn>` means the spec can be
    /// cheaply cloned for re-starts (the supervisor clones the `Arc` before
    /// calling it so the borrow on `self.children` is released first).
    pub start_fn: StartFn,

    /// When the child should be restarted.
    pub restart_type: RestartType,

    /// How the child is terminated (exit signal and escalation behaviour).
    ///
    /// Maps to OTP's `#child.shutdown`. See [`Shutdown`].
    pub shutdown: Shutdown,

    /// Whether the child is a worker or a nested supervisor.
    pub child_type: ChildType,

    /// The modules the child uses; surfaced in `which_children`. See
    /// [`Modules`].
    pub modules: Modules,
}

impl std::fmt::Debug for ChildSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildSpec")
            .field("id", &self.id)
            .field("restart_type", &self.restart_type)
            .field("shutdown", &self.shutdown)
            .field("child_type", &self.child_type)
            .field("modules", &self.modules)
            .field("start_fn", &"<Arc<dyn Fn>>")
            .finish()
    }
}

/// Live state for a running child managed by the supervisor.
#[derive(Debug)]
pub(crate) struct ChildEntry {
    /// The child spec (defines restart behaviour, start_fn, etc.).
    pub spec: ChildSpec,
    /// The currently running pid, if the child is alive.
    pub pid: Option<Pid>,
}
