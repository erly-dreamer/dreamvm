//! Child specification types for [`SupervisorHost`][crate::SupervisorHost].

use std::sync::Arc;

use rizer_node_blocking::Node;
use rizer_symbols::{Atom, Pid};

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
/// while `worker` children receive the configured `shutdown_timeout_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildType {
    /// A regular worker process.
    Worker,
    /// A nested supervisor (receives shutdown-reason with timeout semantics).
    Supervisor,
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

    /// How long (in milliseconds) to wait for the child to shut down before
    /// sending a kill signal.
    ///
    /// `0` means the child is killed immediately without waiting.
    pub shutdown_timeout_ms: u64,

    /// Whether the child is a worker or a nested supervisor.
    pub child_type: ChildType,
}

impl std::fmt::Debug for ChildSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildSpec")
            .field("id", &self.id)
            .field("restart_type", &self.restart_type)
            .field("shutdown_timeout_ms", &self.shutdown_timeout_ms)
            .field("child_type", &self.child_type)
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
