//! Child specification types for [`SupervisorHost`][crate::SupervisorHost].

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use rizer_node_tokio::Node;
use rizer_symbols::{Atom, Pid};

use crate::error::SupervisorHostError;

/// Boxed async future returned by a `StartFn`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The function type used in [`ChildSpec::start_fn`].
///
/// The closure receives `&Node` and must allocate + subscribe a local pid
/// (typically via `Node::spawn_local_named` or `Node::spawn_local`) and return
/// it. The supervisor calls this on every start and restart.
///
/// `Arc<dyn Fn>` rather than `Box<dyn Fn>` so the spec can be cheaply cloned
/// for restarts (the supervisor clones the `Arc` before calling it).
pub type StartFn = Arc<
    dyn for<'a> Fn(&'a Node) -> BoxFuture<'a, Result<Pid, SupervisorHostError>>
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
    /// Restarted only on abnormal exit (reason other than `normal`, `shutdown`,
    /// or `{shutdown, _}`).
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

/// Specification for a child process managed by [`SupervisorHost`][crate::SupervisorHost].
///
/// Mirrors OTP `supervisor:child_spec()`.
pub struct ChildSpec {
    /// Unique identifier for this child within the supervisor.
    pub id: Atom,

    /// Async function that starts (or re-starts) the child process.
    pub start_fn: StartFn,

    /// When the child should be restarted.
    pub restart_type: RestartType,

    /// How long (in milliseconds) to wait for the child to shut down.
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

/// Live state for a running child.
#[derive(Debug)]
pub(crate) struct ChildEntry {
    pub spec: ChildSpec,
    pub pid: Option<Pid>,
}
