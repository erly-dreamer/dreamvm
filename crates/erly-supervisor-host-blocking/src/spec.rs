//! Child specification types for [`SupervisorHost`][crate::SupervisorHost].

use std::sync::Arc;

use erly_node_substrate::NodeSubstrate;
use erly_symbols::{Atom, Pid};

use crate::error::SupervisorHostError;

/// The function type used in [`ChildSpec::start_fn`].
///
/// Generic over the substrate `S` (`NodeSubstrate`, ADR 0034): the closure
/// spawns the child on whatever substrate hosts the supervisor (the blocking
/// `Node`, the tokio node, or a foreign cooperative scheduler). Aliased to
/// satisfy `clippy::type_complexity`.
pub type StartFn<S> = Arc<
    dyn Fn(&mut S) -> Result<Pid, SupervisorHostError<<S as NodeSubstrate>::Error>>
        + Send
        + Sync
        + 'static,
>;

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
/// OTP derives a default `[M]` from the start MFA's module when `modules` is
/// omitted (`supervisor.erl:2182-2184`). `SupervisorHost` children start from
/// an opaque `start_fn` closure with no MFA, so OTP's automatic `[M]`
/// derivation cannot apply. The consumer must supply `modules` explicitly on
/// every `ChildSpec`.
///
/// **Choosing the right variant for closure children:**
///
/// - Use [`Modules::Dynamic`] when the child's module set is not statically
///   known -- this is the OTP-faithful choice for any closure-started child
///   whose implementation modules cannot be named at spec construction time.
///   OTP uses `dynamic` for `gen_event` managers and `supervisor_bridge`
///   children for exactly this reason. If you are unsure, `Dynamic` is the
///   correct default.
/// - Use [`Modules::List`] only when you know the exact module(s) the child
///   uses and want the release-handler to be able to suspend/resume it during
///   a hot-code upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modules {
    /// The explicit list of modules the child uses.
    ///
    /// Supply this when the implementation module(s) are statically known and
    /// you want the release-handler to be able to act on them.
    List(Vec<Atom>),
    /// The child has a dynamic or opaque set of callback modules.
    ///
    /// This is OTP's atom `dynamic`. Use it for closure-started children
    /// whose module set is not statically known, `gen_event` managers, and
    /// any child where the implementation modules cannot be enumerated at
    /// spec construction time.
    Dynamic,
}

/// Specification for a child process managed by [`SupervisorHost`][crate::SupervisorHost].
///
/// Mirrors OTP `supervisor:child_spec()`. Generic over the substrate `S`
/// (`NodeSubstrate`, ADR 0034) because [`ChildSpec::start_fn`] spawns the child
/// on it.
pub struct ChildSpec<S: NodeSubstrate> {
    /// Unique identifier for this child within the supervisor.
    pub id: Atom,

    /// Function that starts (or re-starts) the child process.
    ///
    /// The closure receives `&mut S` (the substrate) and must allocate +
    /// subscribe a local pid (typically via `spawn_local_named`) and return it.
    /// The supervisor calls this on every start and restart.
    ///
    /// Using `Arc<dyn Fn>` rather than `Box<dyn Fn>` means the spec can be
    /// cheaply cloned for re-starts (the supervisor clones the `Arc` before
    /// calling it so the borrow on `self.children` is released first).
    pub start_fn: StartFn<S>,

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

    /// Whether this child is *significant* for the supervisor's
    /// [`AutoShutdown`][crate::AutoShutdown] policy (OTP 24+'s `significant`
    /// child-spec flag, `supervisor.erl:464`). Defaults to `false`.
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
    pub significant: bool,
}

impl<S: NodeSubstrate> std::fmt::Debug for ChildSpec<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildSpec")
            .field("id", &self.id)
            .field("restart_type", &self.restart_type)
            .field("shutdown", &self.shutdown)
            .field("child_type", &self.child_type)
            .field("modules", &self.modules)
            .field("significant", &self.significant)
            .field("start_fn", &"<Arc<dyn Fn>>")
            .finish()
    }
}

/// Live state for a running child managed by the supervisor.
#[derive(Debug)]
pub(crate) struct ChildEntry<S: NodeSubstrate> {
    /// The child spec (defines restart behaviour, start_fn, etc.).
    pub spec: ChildSpec<S>,
    /// The currently running pid, if the child is alive.
    pub pid: Option<Pid>,
    /// `true` when a (re-)start failed and a deferred `try_again_restart` is
    /// pending for this child (OTP's `{restarting, _}` child-record state,
    /// `supervisor.erl:1556-1561`). The pid is `None` while restarting; the
    /// child is retried on the next [`SupervisorHost::drive_retries`] tick.
    pub restarting: bool,
}
