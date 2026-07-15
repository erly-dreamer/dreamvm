//! Off-VM access to a running DREAM VM.
//!
//! A [`Node`] lets Rust tasks and threads call, send to, inspect, and spawn VM
//! processes. Values cross the boundary through [`Encode`] and [`Decode`], and
//! asynchronous operations handle backpressure, timeouts, and cancellation.
//! The handle is cheap to clone and `Send`, so an application can share it
//! across Tokio tasks and OS threads.
//!
//! # The surface
//!
//! - [`Node::eval`] and [`Node::eval_blocking`] (with the `beam` feature) run
//!   `M:F(Args)` on a fresh, crash-isolated, BEAM-visible transient runner and
//!   decode the result. Both forms apply one caller deadline to ingress and
//!   execution, cancelling and killing the runner on expiry. The blocking form
//!   follows the shared blocking-method contract below.
//! - [`Node::compile_and_load`] and [`Node::compile_and_load_blocking`] compile
//!   a small Erlang source module with the compiler running inside this VM,
//!   then install it. Both forms have one timeout for the complete pipeline.
//! - [`Node::call`] and [`Node::call_blocking`] make a `gen_call` to an existing
//!   process using the OTP 24+ alias-form envelope. Local and remote calls
//!   monitor the exact server first and return [`CallError::ServerDown`] with
//!   its BEAM exit reason if it dies before replying.
//! - [`Node::multi_call`] and [`Node::multi_call_blocking`] apply one deadline
//!   to a fan-out and return an ordered [`MultiCallOutcome`] for every
//!   destination, including the full [`CallError`] for failures.
//! - [`Node::send`] is fire-and-forget `!` (a gen_server sees it as
//!   `handle_info`), while [`Node::cast`] wraps the payload in the standard
//!   `'$gen_cast'` envelope. The async call, cast, and send methods resolve a
//!   `{global, Name}` / `{via, Mod, Name}` destination via `Mod:whereis_name`
//!   eval. Their blocking counterparts cannot await that resolver, so those
//!   destinations stay a typed `NodeDestError::NeedsAsyncResolver` there.
//! - [`Node::spawn_gen_server`] launches a native gen_server and returns a
//!   VM-scoped [`ProcessHandle`].
//! - [`Node::intern_atom`] admits a runtime-selected atom name through this
//!   VM's atom policy. Fixed protocol names use [`Atom::known`].
//!
//! # Blocking methods
//!
//! Every `*_blocking` method can run on an ordinary OS thread or in
//! `tokio::task::spawn_blocking`. A direct call from a multi-thread Tokio task
//! enters `block_in_place`, allowing another worker to keep the executor
//! moving; prefer the async sibling because the rest of that task remains
//! paused. Tokio's current-thread runtime has no replacement worker, so a
//! direct call panics. Calls from a DREAM scheduler slot or fiber also panic;
//! use the async or fiber operation there.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::mpsc::Sender as StdSender;
use std::time::Duration;

use dreamvm_messaging::runtime::{ReplyTarget, into_scoped_reply_parts};
use dreamvm_messaging::{ReplyScopeError, ReplyTo, Request};
#[cfg(feature = "beam")]
use dreamvm_nif::BeamException;
#[cfg(feature = "beam")]
use dreamvm_nif::imports::{
    AsyncImportHost, BeamImportRegistration, BlockingImportHost, ImportError, raised_import_error,
};
use dreamvm_nif::{
    ConvError, Decode, Encode, OwnedTerm, TermBuilder, TermRef, encode_owned_to_term,
};
#[cfg(feature = "beam")]
use dreamvm_nif::{ExceptionClass, encode_to_term};
use dreamvm_node_substrate::{EvalDispatchError, EvalHandle, QueryError, QueryHandle, SendDest};
use dreamvm_process::CompletionSender;
pub use dreamvm_process::RegName as RegisteredNameOwner;
use dreamvm_sched::{
    ChildFactoryPanic, ChildSpawnError, Scheduler, SpawnChildFactory, SpawnChildLease,
    SpawnChildRequest,
};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as DreamPid, Ref as DreamRef, ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{GenServer, GenServerError};
use erly_supervisor_host_core::{ChildStatus, ChildType, Modules};
use erly_symbols::{Atom, Pid, Ref};
#[cfg(feature = "beam")]
use erly_symbols::{AtomError, Mfa};

use crate::gen_supervisor_host::{StartedSupervisor, SupervisorControl};
use crate::hibernate::{Hibernate, HibernateAfter};
use crate::home;
use crate::process_tier::{
    AckLatch, InitAck, ProcessSpec, ThreadTierPool, async_spawn_factory, resolve_link_parent,
    sync_spawn_factory, thread_spawn_factory,
};
use crate::spawn_gen_server;
use crate::supervisor_spec::{Child, SupervisorOperationError};
use crate::supervisor_spec::{SpecError, SupervisorSpec, SupervisorStartError};
use crate::typed_gen_server::{TypedGenServer, TypedHibernate};

#[derive(Clone, Copy)]
struct AsyncDeadline {
    started: tokio::time::Instant,
    timeout: Duration,
}

impl AsyncDeadline {
    fn new(timeout: Duration) -> Self {
        Self {
            started: tokio::time::Instant::now(),
            timeout,
        }
    }

    fn remaining(self) -> Duration {
        self.timeout.saturating_sub(self.started.elapsed())
    }

    async fn run<F: Future>(self, future: F) -> Option<F::Output> {
        let remaining = self.remaining();
        match tokio::time::Instant::now().checked_add(remaining) {
            Some(deadline) => tokio::time::timeout_at(deadline, future).await.ok(),
            None => Some(future.await),
        }
    }
}

#[derive(Clone, Copy)]
struct BlockingDeadline {
    started: std::time::Instant,
    timeout: Duration,
}

impl BlockingDeadline {
    fn new(timeout: Duration) -> Self {
        Self {
            started: std::time::Instant::now(),
            timeout,
        }
    }

    fn remaining(self) -> Duration {
        self.timeout.saturating_sub(self.started.elapsed())
    }

    fn expired(self) -> bool {
        self.started.elapsed() >= self.timeout
    }

    fn recv<T>(
        self,
        rx: &std::sync::mpsc::Receiver<T>,
    ) -> Result<T, std::sync::mpsc::RecvTimeoutError> {
        let remaining = self.remaining();
        if std::time::Instant::now().checked_add(remaining).is_some() {
            rx.recv_timeout(remaining)
        } else {
            rx.recv()
                .map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected)
        }
    }
}

/// Why an [`Node::eval`] did not produce a decoded value.
#[cfg(feature = "beam")]
#[derive(Debug)]
pub enum EvalError {
    /// The module name could not be represented as a BEAM atom.
    InvalidModuleName {
        /// The module name supplied by the caller.
        name: String,
        /// Why atom construction failed.
        source: AtomError,
    },
    /// The function name could not be represented as a BEAM atom.
    InvalidFunctionName {
        /// The function name supplied by the caller.
        name: String,
        /// Why atom construction failed.
        source: AtomError,
    },
    /// A typed MFA's arity did not match the supplied argument count.
    ArityMismatch {
        /// The target supplied by the caller.
        target: Mfa,
        /// The number of arguments supplied for this eval.
        argument_count: usize,
    },
    /// The eval could not be queued onto the VM's ingress lane (the VM is gone,
    /// or the non-blocking path found the bounded lane full).
    Dispatch(EvalDispatchError),
    /// The caller-supplied deadline elapsed while waiting for ingress or a
    /// reply. The runner has been cancelled (killed) if it started.
    Timeout,
    /// The MFA raised. Class, reason, and stacktrace are preserved as detached
    /// BEAM values.
    Raised(BeamException),
    /// The reply arrived but did not decode into the requested Rust type.
    Decode(ConvError),
    /// The VM reply did not have the protocol shape required by the operation.
    /// The complete unexpected reply is detached for inspection.
    InvalidReply(OwnedTerm),
    /// The reply channel closed with no value: the VM shut down mid-eval, or the
    /// eval was cancelled from elsewhere.
    Closed,
}

#[cfg(feature = "beam")]
impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidModuleName { name, source } => {
                write!(f, "invalid eval module name {name:?}: {source}")
            }
            Self::InvalidFunctionName { name, source } => {
                write!(f, "invalid eval function name {name:?}: {source}")
            }
            Self::ArityMismatch {
                target,
                argument_count,
            } => write!(
                f,
                "eval target {target} expects {} argument(s), received {argument_count}",
                target.arity
            ),
            Self::Dispatch(e) => write!(f, "eval dispatch failed: {e}"),
            Self::Timeout => write!(f, "eval timed out (runner cancelled)"),
            Self::Raised(exception) => write!(f, "eval raised {exception}"),
            Self::Decode(error) => write!(f, "eval reply decode failed: {error}"),
            Self::InvalidReply(reply) => write!(
                f,
                "invalid eval reply (expected a tagged eval result): {reply:?}"
            ),
            Self::Closed => write!(f, "eval reply channel closed with no value"),
        }
    }
}

#[cfg(feature = "beam")]
impl std::error::Error for EvalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidModuleName { source, .. } | Self::InvalidFunctionName { source, .. } => {
                Some(source)
            }
            Self::Dispatch(error) => Some(error),
            Self::Raised(exception) => Some(exception),
            Self::Decode(error) => Some(error),
            _ => None,
        }
    }
}

/// Why [`Node::compile_and_load`] could not install an Erlang module.
#[cfg(feature = "beam")]
#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    /// One stage could not run to completion in the VM.
    #[error("{stage} failed: {source}")]
    Eval {
        /// The compiler pipeline stage being evaluated.
        stage: &'static str,
        /// The underlying eval failure.
        #[source]
        source: EvalError,
    },
    /// `erl_scan:string/1` rejected the source text.
    #[error("Erlang scanner rejected the source: {reply:?}")]
    Scan {
        /// The scanner's detached error reply.
        reply: OwnedTerm,
    },
    /// `erl_parse:parse_form/1` rejected one source form.
    #[error("Erlang parser rejected a source form: {reply:?}")]
    Parse {
        /// The parser's detached error reply.
        reply: OwnedTerm,
    },
    /// `compile:forms/2` returned compiler diagnostics.
    #[error("Erlang compilation failed: {errors:?}")]
    Compiler {
        /// Compiler errors in OTP's native diagnostic shape.
        errors: OwnedTerm,
        /// Compiler warnings returned with the errors.
        warnings: OwnedTerm,
    },
    /// `erlang:load_module/2` rejected the compiled module.
    #[error("Erlang module loading failed: {reply:?}")]
    Load {
        /// The loader's detached error reply.
        reply: OwnedTerm,
    },
    /// A compiler stage returned a value outside its documented protocol.
    #[error("{stage} returned an unexpected value: {reply:?}")]
    Protocol {
        /// The stage whose result could not be decoded.
        stage: &'static str,
        /// The detached reply received from the VM.
        reply: OwnedTerm,
    },
}

/// A cloneable, `Send` handle into a running DREAM VM for off-VM callers.
#[derive(Clone)]
pub struct Node {
    eval: EvalHandle,
    query: QueryHandle,
    spawn_child: StdSender<SpawnChildRequest>,
    atom_table: Arc<dreamvm_atom_table::AtomTable>,
    thread_pool: Arc<ThreadTierPool>,
}

/// Stable identity for the VM-owned ingress shared by one node's handles.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VmScopeId(usize);

/// A canonical BEAM pid bound to the VM whose [`Node`] produced it.
///
/// Independent non-distributed VMs can mint equal canonical pid values. The
/// private VM scope prevents an off-VM caller from accidentally using one VM's
/// pid as a local address in another. Use [`Self::pid`] when the canonical pid
/// is needed for logging, encoding, or an in-VM protocol.
///
/// Equality and hashing include both the canonical pid and the identity of
/// that private VM scope. Clones compare equal, while equal pid values from
/// independent VMs remain distinct keys in maps and sets.
#[derive(Clone)]
pub struct ProcessHandle {
    node: Node,
    pid: Pid,
}

/// A running Rust-authored supervisor and its dynamic child controls.
///
/// The handle dereferences to [`ProcessHandle`], so calls, sends,
/// introspection, and pid access remain available. Child operations are
/// serialized by the supervisor's own drive task and retain the VM scope of
/// every returned process handle.
///
/// A state-changing operation is not rolled back when its future is dropped
/// after the supervisor accepts the command. Query the child snapshot when a
/// cancelled caller needs to learn the resulting state.
#[derive(Clone)]
pub struct SupervisorHandle {
    process: ProcessHandle,
    control: SupervisorControl,
}

/// The running state of one child in a [`SupervisorHandle::children`] snapshot.
#[derive(Debug, Clone)]
pub enum SupervisorChildStatus {
    /// The child is running under this VM-scoped handle.
    Running(ProcessHandle),
    /// An automatic restart is pending after a failed start.
    Restarting,
    /// The child specification is retained without a running process.
    Stopped,
}

/// One child returned by [`SupervisorHandle::children`].
#[derive(Debug, Clone)]
pub struct SupervisorChild {
    /// The child id from its specification.
    pub id: Atom,
    /// The child's current running state.
    pub status: SupervisorChildStatus,
    /// Whether the child is a worker or a nested supervisor.
    pub child_type: ChildType,
    /// The modules recorded in the child specification.
    pub modules: Modules,
}

/// Counts returned by [`SupervisorHandle::child_counts`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SupervisorChildCounts {
    /// Total retained child specifications.
    pub specs: usize,
    /// Retained worker specifications.
    pub workers: usize,
    /// Retained nested-supervisor specifications.
    pub supervisors: usize,
    /// Children that currently have a running process.
    pub active: usize,
}

impl SupervisorHandle {
    /// Borrow the underlying VM-scoped process handle.
    pub fn process(&self) -> &ProcessHandle {
        &self.process
    }

    /// Consume the supervisor handle and return its process handle.
    pub fn into_process(self) -> ProcessHandle {
        self.process
    }

    /// Add and start a child under this running supervisor.
    pub async fn start_child(
        &self,
        child: Child,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        let pid = self.control.start_child(child).await?;
        Ok(self.process.node.assume_pid_scope(pid))
    }

    /// Blocking twin of [`Self::start_child`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn start_child_blocking(
        &self,
        child: Child,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        crate::blocking::run(|| {
            let pid = self.control.start_child_blocking(child)?;
            Ok(self.process.node.assume_pid_scope(pid))
        })
    }

    /// Stop a child and wait until its shutdown policy has settled.
    ///
    /// Non-temporary child specifications remain registered and can be passed
    /// to [`Self::restart_child`] or [`Self::delete_child`].
    pub async fn terminate_child(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        self.control.terminate_child(id).await
    }

    /// Blocking twin of [`Self::terminate_child`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn terminate_child_blocking(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        crate::blocking::run(|| self.control.terminate_child_blocking(id))
    }

    /// Start a retained, stopped child specification again.
    pub async fn restart_child(&self, id: Atom) -> Result<ProcessHandle, SupervisorOperationError> {
        let pid = self.control.restart_child(id).await?;
        Ok(self.process.node.assume_pid_scope(pid))
    }

    /// Blocking twin of [`Self::restart_child`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn restart_child_blocking(
        &self,
        id: Atom,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        crate::blocking::run(|| {
            let pid = self.control.restart_child_blocking(id)?;
            Ok(self.process.node.assume_pid_scope(pid))
        })
    }

    /// Delete a stopped child specification.
    ///
    /// Use [`Self::terminate_child`] first when the child is still running.
    pub async fn delete_child(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        self.control.delete_child(id).await
    }

    /// Blocking twin of [`Self::delete_child`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn delete_child_blocking(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        crate::blocking::run(|| self.control.delete_child_blocking(id))
    }

    /// Read a consistent snapshot of the supervisor's children.
    pub async fn children(&self) -> Result<Vec<SupervisorChild>, SupervisorOperationError> {
        let children = self.control.children().await?;
        Ok(self.bind_children(children))
    }

    /// Blocking twin of [`Self::children`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn children_blocking(&self) -> Result<Vec<SupervisorChild>, SupervisorOperationError> {
        crate::blocking::run(|| {
            let children = self.control.children_blocking()?;
            Ok(self.bind_children(children))
        })
    }

    /// Count retained specifications and currently running children.
    pub async fn child_counts(&self) -> Result<SupervisorChildCounts, SupervisorOperationError> {
        let counts = self.control.child_counts().await?;
        Ok(SupervisorChildCounts {
            specs: counts.specs,
            workers: counts.workers,
            supervisors: counts.supervisors,
            active: counts.active,
        })
    }

    /// Blocking twin of [`Self::child_counts`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn child_counts_blocking(&self) -> Result<SupervisorChildCounts, SupervisorOperationError> {
        crate::blocking::run(|| {
            let counts = self.control.child_counts_blocking()?;
            Ok(SupervisorChildCounts {
                specs: counts.specs,
                workers: counts.workers,
                supervisors: counts.supervisors,
                active: counts.active,
            })
        })
    }

    fn bind_children(
        &self,
        children: Vec<erly_supervisor_host_core::WhichChild>,
    ) -> Vec<SupervisorChild> {
        children
            .into_iter()
            .map(|child| SupervisorChild {
                id: child.id,
                status: match child.status {
                    ChildStatus::Running(pid) => {
                        SupervisorChildStatus::Running(self.process.node.assume_pid_scope(pid))
                    }
                    ChildStatus::Restarting => SupervisorChildStatus::Restarting,
                    ChildStatus::NotRunning => SupervisorChildStatus::Stopped,
                },
                child_type: child.child_type,
                modules: child.modules,
            })
            .collect()
    }
}

impl std::ops::Deref for SupervisorHandle {
    type Target = ProcessHandle;

    fn deref(&self) -> &Self::Target {
        &self.process
    }
}

impl std::fmt::Debug for SupervisorHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SupervisorHandle")
            .field(&self.process.pid)
            .finish()
    }
}

impl Encode for SupervisorHandle {
    fn encode(&self, builder: &mut TermBuilder) {
        self.process.encode(builder);
    }
}

/// Why an application-facing runtime-state read could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IntrospectionError {
    /// The process handle belongs to a different VM.
    #[error("process handle belongs to another VM")]
    ForeignProcessHandle,
    /// The VM stopped before its scheduler could answer.
    #[error(transparent)]
    SchedulerStopped(#[from] QueryError),
}

impl ProcessHandle {
    /// Borrow the canonical BEAM pid carried by this handle.
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// Consume the handle and return its canonical BEAM pid.
    pub fn into_pid(self) -> Pid {
        self.pid
    }

    /// Read this process's current BEAM-visible state.
    ///
    /// Returns `Ok(None)` when the process is no longer alive.
    pub async fn summary(
        &self,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, IntrospectionError> {
        self.node.process_summary(self).await
    }

    /// Blocking counterpart to [`Self::summary`].
    ///
    /// # Panics
    ///
    /// Follows [`Node::process_summary_blocking`]'s runtime-context contract.
    pub fn summary_blocking(
        &self,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, IntrospectionError> {
        self.node.process_summary_blocking(self)
    }

    /// Call this process and decode its typed reply.
    pub async fn call<R: Request>(&self, req: R, timeout: Duration) -> Result<R::Reply, CallError> {
        self.node.call(self, req, timeout).await
    }

    /// Blocking counterpart to [`Self::call`].
    ///
    /// # Panics
    ///
    /// Follows [`Node::call_blocking`]'s runtime-context contract.
    pub fn call_blocking<R: Request>(
        &self,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        self.node.call_blocking(self, req, timeout)
    }

    /// Send a message to this process without waiting for a reply.
    pub async fn send(&self, msg: impl Encode) -> Result<(), SendError> {
        self.node.send(self, msg).await
    }

    /// Blocking counterpart to [`Self::send`].
    ///
    /// # Panics
    ///
    /// Follows [`Node::send_blocking`]'s runtime-context contract.
    pub fn send_blocking(&self, msg: impl Encode) -> Result<(), SendError> {
        self.node.send_blocking(self, msg)
    }

    /// Cast a message to this process without waiting for a reply.
    ///
    /// A gen_server receives the encoded payload through `handle_cast`, unlike
    /// [`Self::send`], which delivers a bare message through `handle_info`.
    pub async fn cast(&self, msg: impl Encode) -> Result<(), SendError> {
        self.node.cast(self, msg).await
    }

    /// Blocking counterpart to [`Self::cast`].
    ///
    /// # Panics
    ///
    /// Follows [`Node::cast_blocking`]'s runtime-context contract.
    pub fn cast_blocking(&self, msg: impl Encode) -> Result<(), SendError> {
        self.node.cast_blocking(self, msg)
    }

    fn belongs_to(&self, node: &Node) -> bool {
        self.node.vm_scope_id() == node.vm_scope_id()
    }

    pub(crate) fn into_link_parent_pid(self, scope: VmScopeId) -> Result<Pid, SpawnError> {
        if self.node.vm_scope_id() == scope {
            Ok(self.pid)
        } else {
            Err(SpawnError::ForeignProcessHandle { pid: self.pid })
        }
    }
}

impl std::fmt::Debug for ProcessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ProcessHandle").field(&self.pid).finish()
    }
}

impl PartialEq for ProcessHandle {
    fn eq(&self, other: &Self) -> bool {
        self.pid == other.pid && self.belongs_to(&other.node)
    }
}

impl Eq for ProcessHandle {}

impl std::hash::Hash for ProcessHandle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.pid.hash(state);
        self.node.eval.vm_ingress_identity().hash(state);
    }
}

impl Encode for ProcessHandle {
    fn encode(&self, builder: &mut TermBuilder) {
        self.pid.encode(builder);
    }
}

/// Destinations accepted by off-VM [`Node`] calls and sends.
///
/// This mirrors the useful registered/global/via BEAM addressing forms while
/// requiring local or remote pids to arrive through a VM-scoped
/// [`ProcessHandle`]. It intentionally does not implement conversion from a raw
/// [`Pid`] or from `dreamvm_messaging::Dest`.
#[derive(Clone, Debug)]
pub enum NodeDest {
    /// A process bound to a specific VM handle.
    Process(ProcessHandle),
    /// A locally registered name.
    Name(Atom),
    /// A registered name on a specific node.
    #[cfg(feature = "beam")]
    NameOnNode(Atom, Atom),
    /// A name resolved through `global:whereis_name/1`.
    #[cfg(feature = "beam")]
    Global(OwnedTerm),
    /// A name resolved through `Module:whereis_name/1`.
    #[cfg(feature = "beam")]
    Via(Atom, OwnedTerm),
}

impl NodeDest {
    /// Address a process through `global:whereis_name/1`.
    #[cfg(feature = "beam")]
    pub fn global(name: impl Encode) -> Self {
        Self::Global(OwnedTerm::encode_owned(name))
    }

    /// Address a process through `module:whereis_name/1`.
    #[cfg(feature = "beam")]
    pub fn via(module: Atom, name: impl Encode) -> Self {
        Self::Via(module, OwnedTerm::encode_owned(name))
    }
}

/// One destination's result from [`Node::multi_call`] or
/// [`Node::multi_call_blocking`].
///
/// Multi-call returns one outcome per input destination, in the same order.
/// Keeping the [`CallError`] beside its destination lets callers distinguish
/// timeout, resolution, dispatch, shutdown, reply-shape, and decoding
/// failures. Server exits retain the same [`CallError::ServerDown`] reason as
/// an individual [`Node::call`], including remote exits and connection loss.
#[derive(Debug)]
pub struct MultiCallOutcome<T> {
    destination: NodeDest,
    result: Result<T, CallError>,
}

struct MultiCallSlot<T> {
    destination: NodeDest,
    result: Option<Result<T, CallError>>,
}

impl<T> MultiCallOutcome<T> {
    fn new(destination: NodeDest, result: Result<T, CallError>) -> Self {
        Self {
            destination,
            result,
        }
    }

    /// The destination this outcome belongs to.
    pub fn destination(&self) -> &NodeDest {
        &self.destination
    }

    /// Borrow the reply or its complete call failure.
    pub fn result(&self) -> Result<&T, &CallError> {
        self.result.as_ref()
    }

    /// Consume the outcome into its destination and reply result.
    pub fn into_parts(self) -> (NodeDest, Result<T, CallError>) {
        (self.destination, self.result)
    }
}

/// Convert an unambiguous host-side address into [`NodeDest`].
///
/// A raw canonical pid deliberately does not implement this trait:
///
/// ```compile_fail
/// use dreamvm_host_runtime::IntoNodeDest;
/// use erly_symbols::Pid;
///
/// fn require_scoped(_: impl IntoNodeDest) {}
/// fn cannot_route_raw_pid(pid: Pid) {
///     require_scoped(pid);
/// }
/// ```
pub trait IntoNodeDest {
    /// Produce the host-side destination.
    fn into_node_dest(self) -> NodeDest;
}

impl IntoNodeDest for NodeDest {
    fn into_node_dest(self) -> NodeDest {
        self
    }
}

impl IntoNodeDest for ProcessHandle {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::Process(self)
    }
}

impl IntoNodeDest for SupervisorHandle {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::Process(self.process)
    }
}

impl IntoNodeDest for Atom {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::Name(self)
    }
}

impl<T> IntoNodeDest for &T
where
    T: IntoNodeDest + Clone,
{
    fn into_node_dest(self) -> NodeDest {
        (*self).clone().into_node_dest()
    }
}

#[cfg(feature = "beam")]
impl IntoNodeDest for (Atom, Atom) {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::NameOnNode(self.0, self.1)
    }
}

#[cfg(feature = "beam")]
impl IntoNodeDest for (&Atom, &Atom) {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::NameOnNode(self.0.clone(), self.1.clone())
    }
}

mod sealed_process_home {
    pub trait Sealed {}

    impl Sealed for crate::home::AsyncTask {}
    impl Sealed for crate::home::Thread {}
    impl Sealed for crate::home::Fiber {}
}

/// Dispatches a typed [`ProcessSpec`] to its process home.
///
/// This trait is sealed and implemented by DREAM's three home types. Authors
/// select an implementation through a `ProcessSpec` constructor and normally
/// never name the trait directly.
#[doc(hidden)]
pub trait ProcessHome: sealed_process_home::Sealed + Sized {
    #[doc(hidden)]
    fn spawn_leased<'a>(
        node: &'a Node,
        spec: ProcessSpec<Self>,
    ) -> Pin<Box<dyn Future<Output = Result<SpawnChildLease, SpawnError>> + Send + 'a>>;

    #[doc(hidden)]
    fn spawn_leased_blocking(
        node: &Node,
        spec: ProcessSpec<Self>,
    ) -> Result<SpawnChildLease, SpawnError>;
}

impl Node {
    pub(crate) fn assemble(
        eval: EvalHandle,
        query: QueryHandle,
        spawn_child: StdSender<SpawnChildRequest>,
        atom_table: Arc<dreamvm_atom_table::AtomTable>,
        thread_pool: Arc<ThreadTierPool>,
    ) -> Self {
        Self {
            eval,
            query,
            spawn_child,
            atom_table,
            thread_pool,
        }
    }

    pub(crate) fn vm_scope_id(&self) -> VmScopeId {
        VmScopeId(self.eval.vm_ingress_identity() as usize)
    }

    /// Create or look up a dynamic atom in this VM.
    ///
    /// Use [`Atom::known`] for fixed protocol names. This method is for names
    /// discovered at runtime: it applies this VM's atom limit and reserves the
    /// process-wide immediate-term identity before returning the canonical
    /// atom.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_atom_table::AtomTableError`] when the name exceeds
    /// BEAM's 255-character limit, this VM has reached its configured atom
    /// limit, or all process-wide immediate atom identities are occupied.
    pub fn intern_atom(&self, name: &str) -> Result<Atom, dreamvm_atom_table::AtomTableError> {
        self.atom_table
            .intern(name)
            .map(|index| index.atom().clone())
    }

    /// Read one process's current BEAM-visible state.
    ///
    /// The handle must belong to this VM. `Ok(None)` means the process exited
    /// before the scheduler handled the query.
    pub async fn process_summary(
        &self,
        process: &ProcessHandle,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, IntrospectionError> {
        if !process.belongs_to(self) {
            return Err(IntrospectionError::ForeignProcessHandle);
        }
        self.query
            .process_summary(process.pid())
            .await
            .map_err(IntrospectionError::from)
    }

    /// Blocking counterpart to [`Self::process_summary`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn process_summary_blocking(
        &self,
        process: &ProcessHandle,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, IntrospectionError> {
        crate::blocking::run(|| {
            if !process.belongs_to(self) {
                return Err(IntrospectionError::ForeignProcessHandle);
            }
            self.query
                .process_summary_blocking(process.pid())
                .map_err(IntrospectionError::from)
        })
    }

    /// Read node-wide process memory totals.
    ///
    /// These totals cover VM-managed process heaps and mailbox lengths. They do
    /// not include Rust allocations, ETS storage, or binary carrier memory.
    pub async fn memory_stats(
        &self,
    ) -> Result<dreamvm_bif_traits::MemoryStats, IntrospectionError> {
        self.query.memory().await.map_err(IntrospectionError::from)
    }

    /// Blocking counterpart to [`Self::memory_stats`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn memory_stats_blocking(
        &self,
    ) -> Result<dreamvm_bif_traits::MemoryStats, IntrospectionError> {
        crate::blocking::run(|| {
            self.query
                .memory_blocking()
                .map_err(IntrospectionError::from)
        })
    }

    /// Assert that this node is the routing scope for a canonical pid.
    ///
    /// This does not look up the pid or check whether its process is local,
    /// alive, or reachable. It is an explicit assertion that calls and sends to
    /// this raw pid should be routed through this `Node`. Spawn APIs return an
    /// already-scoped [`ProcessHandle`], so ordinary code does not need this
    /// method.
    pub fn assume_pid_scope(&self, pid: Pid) -> ProcessHandle {
        ProcessHandle {
            node: self.clone(),
            pid,
        }
    }

    /// Answer a gen call after its [`ReplyTo`] has left the receiving process,
    /// waiting for VM ingress capacity.
    ///
    /// The capability must have been received by a process in this VM. Inside
    /// the receiving process, prefer its context's `reply` method so tracing
    /// and sender-sensitive behavior retain that process's identity.
    ///
    /// # Errors
    ///
    /// Returns [`DetachedReplyError::Scope`] when the capability was parsed
    /// from a raw term or belongs to another VM. A spent alias accepts and
    /// drops the late reply, matching OTP.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before VM ingress accepts the reply abandons it.
    /// After this method returns `Ok(())`, the reply is queued and cannot be
    /// recalled.
    pub async fn reply(
        &self,
        reply_to: ReplyTo,
        value: impl Encode,
    ) -> Result<(), DetachedReplyError> {
        let (target, msg) = into_scoped_reply_parts(reply_to, self.eval.reply_scope(), value)
            .map_err(DetachedReplyError::Scope)?;
        let dest = reply_target_to_send_dest(target, self.eval.node());
        self.eval
            .send(dest, OffHeapTerm::detach(&msg))
            .await
            .map_err(|_| DetachedReplyError::VmStopped)
    }

    /// Blocking counterpart to [`Self::reply`]. It waits for VM ingress
    /// capacity and returns once the reply is queued.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn reply_blocking(
        &self,
        reply_to: ReplyTo,
        value: impl Encode,
    ) -> Result<(), DetachedReplyError> {
        crate::blocking::run(|| {
            let (target, msg) = into_scoped_reply_parts(reply_to, self.eval.reply_scope(), value)
                .map_err(DetachedReplyError::Scope)?;
            let dest = reply_target_to_send_dest(target, self.eval.node());
            self.eval
                .send_blocking(dest, msg)
                .map_err(|_| DetachedReplyError::VmStopped)
        })
    }

    /// Run `module:function(args)` on a fresh crash-isolated runner and decode
    /// the result as `T`, completing the whole operation within `timeout`.
    ///
    /// Backpressure-aware: awaits ingress capacity before the eval is queued.
    /// One deadline covers that wait and runner execution. On timeout the
    /// request is reclaimed or the runner is cancelled (killed), and
    /// [`EvalError::Timeout`] is returned; a raise surfaces as
    /// [`EvalError::Raised`]. Module and function names are validated as BEAM
    /// atoms; invalid names return [`EvalError::InvalidModuleName`] or
    /// [`EvalError::InvalidFunctionName`] without dispatching a request.
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future unregisters its reply alias and cancels the
    /// transient runner.
    #[cfg(feature = "beam")]
    pub async fn eval<T: Decode, A: Encode>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        let outcome = self
            .eval_outcome(module, function, encode_args(args), timeout)
            .await?;
        T::decode(TermRef::new(&outcome)).map_err(EvalError::Decode)
    }

    /// Run a pre-built [`Mfa`] and decode the result as `T`.
    ///
    /// Use this form when the target is stored, parsed from configuration, or
    /// shared by several call sites. Its atoms are already canonical, so DREAM
    /// does not parse the module and function again. The MFA's arity must match
    /// `args.len()`.
    #[cfg(feature = "beam")]
    pub async fn eval_mfa<T: Decode, A: Encode>(
        &self,
        target: &Mfa,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        validate_mfa_arity(target, args.len())?;
        let outcome = self
            .eval_outcome_atoms(
                target.module.clone(),
                target.function.clone(),
                encode_args(args),
                timeout,
            )
            .await?;
        T::decode(TermRef::new(&outcome)).map_err(EvalError::Decode)
    }

    /// Evaluate an MFA with heterogeneous owned term arguments, awaiting the
    /// reply for at most `timeout`.
    ///
    /// This is the owned-term twin of [`Self::eval`]. Use it when one call has
    /// arguments of different shapes or when the result should remain an
    /// open-ended BEAM term. The method consumes the arguments and transfers
    /// their detached storage into the eval request.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::Raised`] when the target raises,
    /// [`EvalError::Timeout`] when the reply deadline expires, and otherwise
    /// preserves the same [`EvalError`] variants as [`Self::eval`]. The success
    /// value is returned as a detached [`OwnedTerm`] and is not decoded into a
    /// Rust protocol type.
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future unregisters its reply alias and cancels the
    /// transient runner, including while the request is waiting for ingress
    /// capacity.
    #[cfg(feature = "beam")]
    pub async fn eval_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        let args = args
            .into_iter()
            .map(|arg| OffHeapTerm::detach(&arg.into_raw()))
            .collect();
        self.eval_outcome(module, function, args, timeout)
            .await
            .map(|term| OwnedTerm::from_raw(&term))
    }

    /// Run a pre-built [`Mfa`] with heterogeneous owned term arguments.
    ///
    /// This combines [`Self::eval_mfa`]'s reusable typed target with
    /// [`Self::eval_terms`]'s open-ended argument and return values.
    #[cfg(feature = "beam")]
    pub async fn eval_terms_mfa(
        &self,
        target: &Mfa,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        validate_mfa_arity(target, args.len())?;
        let args = args
            .into_iter()
            .map(|arg| OffHeapTerm::detach(&arg.into_raw()))
            .collect();
        self.eval_outcome_atoms(
            target.module.clone(),
            target.function.clone(),
            args,
            timeout,
        )
        .await
        .map(|term| OwnedTerm::from_raw(&term))
    }

    /// The eval flow returning the raw success value (not decoded): mint alias,
    /// request and await under one deadline, then decode the tagged eval wire.
    /// Backs both [`Self::eval`] (which then decodes) and the
    /// `{global,_}`/`{via,_,_}` resolver (which inspects the outcome for a pid).
    /// Args are pre-built terms.
    #[cfg(feature = "beam")]
    async fn eval_outcome(
        &self,
        module: &str,
        function: &str,
        args: Vec<OffHeapTerm>,
        timeout: Duration,
    ) -> Result<Term, EvalError> {
        let (module, function) = eval_mfa_atoms(module, function)?;
        self.eval_outcome_atoms(module, function, args, timeout)
            .await
    }

    /// Eval after the callable identity has crossed the validation boundary.
    #[cfg(feature = "beam")]
    async fn eval_outcome_atoms(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<OffHeapTerm>,
        timeout: Duration,
    ) -> Result<Term, EvalError> {
        let deadline = AsyncDeadline::new(timeout);
        let alias = self.eval.mint_alias();
        let mut cancellation = self.eval.cancel_on_drop(alias.clone());
        let (sender, rx) = completion_channel();
        match deadline
            .run(
                self.eval
                    .request(alias.clone(), sender, module, function, args),
            )
            .await
        {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                cancellation.disarm();
                return Err(EvalError::Dispatch(error));
            }
            None => {
                cancellation.cancel();
                return Err(EvalError::Timeout);
            }
        }

        match deadline.run(rx).await {
            Some(Ok(reply)) => {
                cancellation.disarm();
                outcome_of(reply.as_term())
            }
            Some(Err(_closed)) => {
                cancellation.cancel();
                Err(EvalError::Closed)
            }
            None => {
                // The caller owns the timeout: unregister the alias and kill the
                // runner so an abandoned eval does not run forever.
                cancellation.cancel();
                Err(EvalError::Timeout)
            }
        }
    }

    /// The thread-tier twin of [`Self::eval`]: queue the eval and block the
    /// calling thread until the reply arrives, the VM closes the channel, or
    /// `timeout` elapses. One deadline covers argument encoding, non-blocking
    /// VM ingress, runner execution, and the reply wait. A timeout unregisters
    /// the reply alias and kills the transient runner.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    #[cfg(feature = "beam")]
    pub fn eval_blocking<T: Decode, A: Encode>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            self.eval_blocking_detached_terms(module, function, encode_args(args), deadline)
                .and_then(|term| T::decode(TermRef::new(&term)).map_err(EvalError::Decode))
        })
    }

    /// Run a pre-built [`Mfa`] synchronously and decode its result.
    ///
    /// This is the blocking counterpart to [`Self::eval_mfa`]. It has the same
    /// runtime-context contract as [`Self::eval_blocking`].
    #[cfg(feature = "beam")]
    pub fn eval_blocking_mfa<T: Decode, A: Encode>(
        &self,
        target: &Mfa,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError> {
        crate::blocking::run(|| {
            validate_mfa_arity(target, args.len())?;
            let deadline = BlockingDeadline::new(timeout);
            self.eval_blocking_detached_atoms(
                target.module.clone(),
                target.function.clone(),
                encode_args(args),
                deadline,
            )
            .and_then(|term| T::decode(TermRef::new(&term)).map_err(EvalError::Decode))
        })
    }

    /// Evaluate an MFA with heterogeneous owned term arguments.
    ///
    /// This is the blocking counterpart to [`Self::eval_terms`]. The generic
    /// [`Self::eval_blocking`] method is preferable when all arguments share a
    /// Rust type; use this form when one call needs already-built terms of
    /// different shapes, such as an abstract-forms list and a compiler options
    /// list.
    ///
    /// The arguments and result are detached [`OwnedTerm`] values, never bare
    /// VM term words. Crash classification and blocking behavior match
    /// [`Self::eval_blocking`].
    #[cfg(feature = "beam")]
    pub fn eval_blocking_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            let args = args
                .into_iter()
                .map(|arg| OffHeapTerm::detach(&arg.into_raw()))
                .collect();
            self.eval_blocking_detached_terms(module, function, args, deadline)
                .map(|term| OwnedTerm::from_raw(&term))
        })
    }

    /// Run a pre-built [`Mfa`] synchronously with heterogeneous terms.
    ///
    /// This is the blocking counterpart to [`Self::eval_terms_mfa`] and follows
    /// [`Self::eval_blocking`]'s runtime-context contract.
    #[cfg(feature = "beam")]
    pub fn eval_blocking_terms_mfa(
        &self,
        target: &Mfa,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        crate::blocking::run(|| {
            validate_mfa_arity(target, args.len())?;
            let deadline = BlockingDeadline::new(timeout);
            let args = args
                .into_iter()
                .map(|arg| OffHeapTerm::detach(&arg.into_raw()))
                .collect();
            self.eval_blocking_detached_atoms(
                target.module.clone(),
                target.function.clone(),
                args,
                deadline,
            )
            .map(|term| OwnedTerm::from_raw(&term))
        })
    }

    /// Raw-term implementation for [`Self::compile_and_load_blocking`] and
    /// [`Self::eval_blocking_terms`].
    #[cfg(feature = "beam")]
    fn eval_blocking_raw_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<OffHeapTerm>,
        deadline: BlockingDeadline,
    ) -> Result<Term, EvalError> {
        self.eval_blocking_detached_terms(module, function, args, deadline)
    }

    /// Execute a blocking eval after the arguments have crossed the ownership
    /// boundary. The public owned-term path can hand its storage over directly;
    /// raw internal callers detach before reaching this seam.
    #[cfg(feature = "beam")]
    fn eval_blocking_detached_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<OffHeapTerm>,
        deadline: BlockingDeadline,
    ) -> Result<Term, EvalError> {
        let (module, function) = eval_mfa_atoms(module, function)?;
        self.eval_blocking_detached_atoms(module, function, args, deadline)
    }

    /// Blocking eval after the callable identity has crossed validation.
    #[cfg(feature = "beam")]
    fn eval_blocking_detached_atoms(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<OffHeapTerm>,
        deadline: BlockingDeadline,
    ) -> Result<Term, EvalError> {
        let alias = self.eval.mint_alias();
        let mut cancellation = self.eval.cancel_on_drop(alias.clone());
        let (sender, rx) = blocking_completion_channel();
        if let Err(error) = self.eval.try_request(alias, sender, module, function, args) {
            cancellation.disarm();
            return Err(EvalError::Dispatch(error));
        }

        match deadline.recv(&rx) {
            Ok(reply) => {
                cancellation.disarm();
                outcome_of(reply.as_term())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                cancellation.cancel();
                Err(EvalError::Timeout)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                cancellation.cancel();
                Err(EvalError::Closed)
            }
        }
    }

    /// Run one compiler stage within the remaining compile timeout.
    #[cfg(feature = "beam")]
    async fn compile_eval(
        &self,
        stage: CompileStage,
        args: Vec<OffHeapTerm>,
        started: tokio::time::Instant,
        timeout: Duration,
    ) -> Result<OffHeapTerm, CompileError> {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(CompileError::Eval {
                stage: stage.label(),
                source: EvalError::Timeout,
            });
        }
        let (module, function) = stage.mfa();
        match tokio::time::timeout(
            remaining,
            self.eval_outcome(module, function, args, remaining),
        )
        .await
        {
            Ok(result) => result
                .map(|term| OffHeapTerm::detach(&term))
                .map_err(|source| CompileError::Eval {
                    stage: stage.label(),
                    source,
                }),
            Err(_elapsed) => Err(CompileError::Eval {
                stage: stage.label(),
                source: EvalError::Timeout,
            }),
        }
    }

    /// Compile Erlang source with the compiler modules loaded in this VM, load
    /// the result, and return its module name.
    ///
    /// The pipeline is `erl_scan:string/1` -> `erl_parse:parse_form/1` per
    /// form -> `compile:forms/2` -> `erlang:load_module/2`. The VM's code path
    /// must include the OTP `compiler` and `stdlib` modules. `timeout` covers the
    /// complete scan, parse, compile, and load pipeline, including waits for VM
    /// ingress. Once this returns, the module is available to [`Self::eval`] and
    /// BEAM processes.
    ///
    /// # Errors
    ///
    /// Returns [`CompileError::Compiler`] with OTP's detached error and warning
    /// terms when the source does not compile. Eval, scanner, parser, loader,
    /// and protocol failures retain the stage that produced them.
    ///
    /// This is not a replacement for `erlc` in a build. `compile:forms/2` has no
    /// `epp` file context, so filesystem includes are not resolved and the
    /// generated module has no source-named chunks.
    ///
    /// # Cancellation
    ///
    /// Dropping the future cancels the currently running compiler stage and
    /// unregisters its reply alias. Stages that already completed are not
    /// rolled back. In particular, cancellation can race with the final load:
    /// if `erlang:load_module/2` has already installed the module, dropping its
    /// reply does not unload it.
    #[cfg(feature = "beam")]
    pub async fn compile_and_load(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<String, CompileError> {
        let started = tokio::time::Instant::now();
        let chars = OffHeapTerm::detach(&compile_source_chars(src));
        let scanned = self
            .compile_eval(CompileStage::Scan, vec![chars], started, timeout)
            .await?;
        let tokens = OffHeapTerm::detach(&compile_scan_result(scanned.as_term())?);

        let form_tokens = compile_form_tokens(tokens.as_term())
            .into_iter()
            .map(|term| OffHeapTerm::detach(&term))
            .collect::<Vec<_>>();
        let mut forms = Vec::new();
        for form_tokens in form_tokens {
            let parsed = self
                .compile_eval(CompileStage::Parse, vec![form_tokens], started, timeout)
                .await?;
            forms.push(OffHeapTerm::detach(&compile_parse_result(
                parsed.as_term(),
            )?));
        }

        let compile_args = {
            let forms = forms.iter().map(|term| term.as_term().clone()).collect();
            compile_forms_args(forms)
                .into_iter()
                .map(|term| OffHeapTerm::detach(&term))
                .collect()
        };
        let compiled = self
            .compile_eval(CompileStage::Compile, compile_args, started, timeout)
            .await?;
        let (module, beam, name) = {
            let (module, beam, name) = compile_result(compiled.as_term())?;
            (
                OffHeapTerm::detach(&module),
                OffHeapTerm::detach(&beam),
                name,
            )
        };
        let loaded = self
            .compile_eval(CompileStage::Load, vec![module, beam], started, timeout)
            .await?;
        validate_loaded_module(loaded.as_term(), &name)?;
        Ok(name)
    }

    /// Blocking counterpart to [`Self::compile_and_load`] for an ordinary OS
    /// thread. One `timeout` covers the complete compiler pipeline. Timing out
    /// cancels the active runner but cannot roll back a stage that already
    /// completed, including a final module load.
    ///
    /// # Errors
    ///
    /// Returns the same structured [`CompileError`] variants as the async
    /// method. A full ingress lane is reported through [`CompileError::Eval`]
    /// because the blocking path does not wait for channel capacity.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    #[cfg(feature = "beam")]
    pub fn compile_and_load_blocking(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<String, CompileError> {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            let eval = |stage: CompileStage, args: Vec<Term>| {
                let (module, function) = stage.mfa();
                self.eval_blocking_raw_terms(
                    module,
                    function,
                    args.iter().map(OffHeapTerm::detach).collect(),
                    deadline,
                )
                .map_err(|source| CompileError::Eval {
                    stage: stage.label(),
                    source,
                })
            };

            let scanned = eval(CompileStage::Scan, vec![compile_source_chars(src)])?;
            let tokens = compile_scan_result(&scanned)?;
            let mut forms = Vec::new();
            for form_tokens in compile_form_tokens(&tokens) {
                let parsed = eval(CompileStage::Parse, vec![form_tokens])?;
                forms.push(compile_parse_result(&parsed)?);
            }
            let compiled = eval(CompileStage::Compile, compile_forms_args(forms))?;
            let (module, beam, name) = compile_result(&compiled)?;
            let loaded = eval(CompileStage::Load, vec![module, beam])?;
            validate_loaded_module(&loaded, &name)?;
            Ok(name)
        })
    }

    /// Call an existing process and decode its reply.
    ///
    /// Builds the OTP 24+ alias-form envelope `{'$gen_call', {From, [alias |
    /// Ref]}, Req}` and sends it to the resolved server; the reply routes back
    /// through the channel alias (the `reply_gen_call` local-alias route). One
    /// deadline covers global or via resolution, bounded VM ingress, and the
    /// reply wait. A resolver timeout retains its [`ResolveError`] context. A
    /// timeout after resolution unregisters the call alias, so a late reply is
    /// dropped. Local pids and names, remote pids, and remote `{Name, Node}`
    /// destinations establish a monitor before request delivery. An absent
    /// server reports `ServerDown(noproc)`, a server that exits mid-call retains
    /// its exact BEAM reason, and connection loss reports
    /// `ServerDown(noconnection)`. A process handle from another VM is rejected
    /// before dispatch.
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future unregisters its reply alias and monitor. A
    /// remote call also sends `DEMONITOR_P` after monitor establishment. A later
    /// reply is discarded.
    pub async fn call<R: Request>(
        &self,
        to: impl IntoNodeDest,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        let deadline = AsyncDeadline::new(timeout);
        let remaining = deadline.remaining();
        let dest = self
            .resolve_dest(to.into_node_dest(), remaining)
            .await
            .map_err(CallError::Resolve)?;
        self.dispatch_call(dest, encode_owned_to_term(req), deadline)
            .await
    }

    async fn call_encoded<T: Decode>(
        &self,
        to: NodeDest,
        req: Arc<OwnedTerm>,
        deadline: AsyncDeadline,
    ) -> Result<T, CallError> {
        let remaining = deadline.remaining();
        let dest = self
            .resolve_dest(to, remaining)
            .await
            .map_err(CallError::Resolve)?;
        self.dispatch_call(dest, req.borrow().raw().clone(), deadline)
            .await
    }

    fn dispatch_call<T: Decode>(
        &self,
        dest: SendDest,
        req: Term,
        deadline: AsyncDeadline,
    ) -> impl Future<Output = Result<T, CallError>> + Send {
        let eval = self.eval.clone();
        let alias = eval.mint_alias();
        let mut cancellation = eval.cancel_on_drop(alias.clone());
        let envelope = OffHeapTerm::detach(&build_gen_call_envelope(eval.caller(), &alias, req));
        let (sender, rx) = call_completion_channel();
        async move {
            match deadline
                .run(eval.request_call(alias.clone(), sender, dest, envelope))
                .await
            {
                Some(Ok(())) => {}
                Some(Err(error)) => {
                    cancellation.disarm();
                    return Err(CallError::Dispatch(error));
                }
                None => {
                    cancellation.cancel();
                    return Err(CallError::Timeout);
                }
            }

            match deadline.run(rx).await {
                Some(Ok(Ok(reply))) => {
                    cancellation.disarm();
                    decode_call_reply::<T>(reply.as_term())
                }
                Some(Ok(Err(reason))) => {
                    cancellation.disarm();
                    Err(CallError::ServerDown(OwnedTerm::from_raw(reason.as_term())))
                }
                Some(Err(_closed)) => {
                    cancellation.cancel();
                    Err(CallError::Closed)
                }
                None => {
                    cancellation.cancel();
                    Err(CallError::Timeout)
                }
            }
        }
    }

    /// The thread-tier twin of [`Self::call`]: block the calling thread until the
    /// reply arrives, the VM closes the reply channel, or `timeout` elapses.
    /// One deadline covers destination validation, request construction,
    /// non-blocking VM ingress, and the reply wait. A timeout unregisters the
    /// reply alias, so a late reply is dropped. Local and remote targets use the
    /// same monitored `ServerDown` contract as [`Self::call`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn call_blocking<R: Request>(
        &self,
        to: impl IntoNodeDest,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            let dest = self
                .resolve_dest_blocking(to.into_node_dest())
                .map_err(CallError::Destination)?;
            let alias = self.eval.mint_alias();
            let mut cancellation = self.eval.cancel_on_drop(alias.clone());
            let envelope =
                build_gen_call_envelope(self.eval.caller(), &alias, encode_owned_to_term(req));
            let (sender, rx) = blocking_call_completion_channel();
            if let Err(error) =
                self.eval
                    .try_request_call(alias, sender, dest, OffHeapTerm::detach(&envelope))
            {
                cancellation.disarm();
                return Err(CallError::Dispatch(error));
            }

            match deadline.recv(&rx) {
                Ok(Ok(reply)) => {
                    cancellation.disarm();
                    decode_call_reply::<R::Reply>(reply.as_term())
                }
                Ok(Err(reason)) => {
                    cancellation.disarm();
                    Err(CallError::ServerDown(OwnedTerm::from_raw(reason.as_term())))
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    cancellation.cancel();
                    Err(CallError::Timeout)
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    cancellation.cancel();
                    Err(CallError::Closed)
                }
            }
        })
    }

    /// Send the same request to every destination and gather the outcomes under
    /// one shared deadline.
    ///
    /// Each dest is called through the ordinary [`Self::call`] machinery (its
    /// own alias + reply route), and the calls are awaited concurrently against
    /// one `timeout`-derived deadline rather than independent deadlines. The
    /// returned [`MultiCallOutcome`] values stay in input order, regardless of
    /// completion order. Every failure retains the same [`CallError`] that
    /// an individual [`Self::call`] would return.
    ///
    /// `dests` may be any iterator of values accepted by [`IntoNodeDest`]. This
    /// includes borrowed process handles, names, and `NodeDest` values; callers
    /// do not need to allocate a `Vec<NodeDest>` first. DREAM encodes `req`
    /// once, then reuses that detached term for every destination. The request
    /// type therefore does not need to implement [`Clone`].
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future cancels each unfinished call and discards
    /// any later replies.
    pub async fn multi_call<R: Request>(
        &self,
        dests: impl IntoIterator<Item = impl IntoNodeDest>,
        req: R,
        timeout: Duration,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        let deadline = AsyncDeadline::new(timeout);
        let req = Arc::new(OwnedTerm::encode_owned(req));
        let calls = dests.into_iter().map(|dest| {
            let dest = dest.into_node_dest();
            let req = Arc::clone(&req);
            async move {
                let result = self
                    .call_encoded::<R::Reply>(dest.clone(), req, deadline)
                    .await;
                MultiCallOutcome::new(dest, result)
            }
        });

        futures_util::future::join_all(calls).await
    }

    /// The thread-tier twin of [`Self::multi_call`]: scatter the same `req` to
    /// every dest and gather the replies from the calling thread, bounded by a
    /// single shared `timeout`. It follows the same runtime-context contract as
    /// [`Self::call_blocking`].
    ///
    /// Runtime-free, mirroring `call_blocking`: it issues each request through
    /// the non-blocking ingress lane, then polls the reply channels against one
    /// deadline (the VM drives each reply from its own thread). A dest that does
    /// not reply by the deadline, whose call errors, or that needs the off-VM
    /// resolver (`{global,_}`/`{via,_,_}`) returns its full [`CallError`] in the
    /// corresponding outcome. Once the method returns, each unfinished reply
    /// alias has been unregistered and a late reply is discarded. Completed
    /// reply aliases finish normally and are not cancelled.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn multi_call_blocking<R: Request>(
        &self,
        dests: impl IntoIterator<Item = impl IntoNodeDest>,
        req: R,
        timeout: Duration,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        crate::blocking::run(|| self.multi_call_blocking_inner(dests, req, timeout))
    }

    fn multi_call_blocking_inner<R: Request>(
        &self,
        dests: impl IntoIterator<Item = impl IntoNodeDest>,
        req: R,
        timeout: Duration,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        use tokio::sync::oneshot::error::TryRecvError;

        let deadline = BlockingDeadline::new(timeout);
        let req = OwnedTerm::encode_owned(req);
        let mut outcomes: Vec<MultiCallSlot<R::Reply>> = dests
            .into_iter()
            .map(|destination| MultiCallSlot {
                destination: destination.into_node_dest(),
                result: None,
            })
            .collect();

        // Scatter: sync-resolve + non-blocking send per dest, keeping each dest
        // paired with its result slot and reply receiver.
        let mut pending = Vec::new();
        for (index, slot) in outcomes.iter_mut().enumerate() {
            if deadline.expired() {
                slot.result = Some(Err(CallError::Timeout));
                continue;
            }
            let send_dest = match self.resolve_dest_blocking(slot.destination.clone()) {
                Ok(send_dest) => send_dest,
                Err(error) => {
                    slot.result = Some(Err(CallError::Destination(error)));
                    continue;
                }
            };
            let alias = self.eval.mint_alias();
            let mut cancellation = self.eval.cancel_on_drop(alias.clone());
            let envelope =
                build_gen_call_envelope(self.eval.caller(), &alias, req.borrow().raw().clone());
            let (sender, rx) = call_completion_channel();
            match self.eval.try_request_call(
                alias,
                sender,
                send_dest,
                OffHeapTerm::detach(&envelope),
            ) {
                Ok(()) => pending.push((index, rx, cancellation)),
                Err(error) => {
                    cancellation.disarm();
                    slot.result = Some(Err(CallError::Dispatch(error)));
                }
            }
        }

        // Gather: poll every receiver against one deadline.
        while !pending.is_empty() {
            let mut still = Vec::with_capacity(pending.len());
            for (index, mut rx, mut cancellation) in pending.drain(..) {
                match rx.try_recv() {
                    Ok(Ok(term)) => {
                        cancellation.disarm();
                        outcomes[index].result =
                            Some(decode_call_reply::<R::Reply>(term.as_term()));
                    }
                    Ok(Err(reason)) => {
                        cancellation.disarm();
                        outcomes[index].result = Some(Err(CallError::ServerDown(
                            OwnedTerm::from_raw(reason.as_term()),
                        )));
                    }
                    Err(TryRecvError::Empty) => still.push((index, rx, cancellation)),
                    Err(TryRecvError::Closed) => {
                        cancellation.cancel();
                        outcomes[index].result = Some(Err(CallError::Closed));
                    }
                }
            }
            pending = still;
            if pending.is_empty() {
                break;
            }
            if deadline.expired() {
                for (index, _rx, mut cancellation) in pending.drain(..) {
                    cancellation.cancel();
                    outcomes[index].result = Some(Err(CallError::Timeout));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }

        outcomes
            .into_iter()
            .map(|slot| {
                MultiCallOutcome::new(
                    slot.destination,
                    slot.result
                        .expect("every multi-call destination has a terminal outcome"),
                )
            })
            .collect()
    }

    /// Send `msg` to `to` without waiting for a reply, awaiting ingress
    /// capacity. The fire-and-forget BEAM `!`: a bare send lands in the target's
    /// mailbox (a gen_server sees it as `handle_info`). `{global, _}` /
    /// `{via, _, _}` dests are resolved via `Mod:whereis_name` eval with the
    /// node's fixed resolver timeout.
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future before the send is accepted abandons the
    /// operation. Once it returns `Ok(())`, the message is queued and cannot be
    /// recalled.
    pub async fn send(&self, to: impl IntoNodeDest, msg: impl Encode) -> Result<(), SendError> {
        let term = OffHeapTerm::detach(&encode_owned_to_term(msg));
        self.send_encoded(to.into_node_dest(), term).await
    }

    async fn send_encoded(&self, to: NodeDest, term: OffHeapTerm) -> Result<(), SendError> {
        let dest = self
            .resolve_dest(to, Self::RESOLVE_TIMEOUT)
            .await
            .map_err(SendError::Resolve)?;
        self.eval
            .send(dest, term)
            .await
            .map_err(SendError::Dispatch)
    }

    /// Send `msg` synchronously, waiting only for VM ingress capacity. The
    /// message is fire-and-forget once queued.
    ///
    /// Process handles, local names, and `{Name, Node}` destinations are
    /// supported. Global and `via` names require the async resolver and return
    /// [`SendError::Destination`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn send_blocking(&self, to: impl IntoNodeDest, msg: impl Encode) -> Result<(), SendError> {
        let term = OffHeapTerm::detach(&encode_owned_to_term(msg));
        self.send_encoded_blocking(to.into_node_dest(), term)
    }

    fn send_encoded_blocking(&self, to: NodeDest, term: OffHeapTerm) -> Result<(), SendError> {
        crate::blocking::run(|| {
            let dest = self
                .resolve_dest_blocking(to)
                .map_err(SendError::Destination)?;
            self.eval
                .send_blocking(dest, term.into_term())
                .map_err(SendError::Dispatch)
        })
    }

    /// Cast `msg` to `to` without waiting for a reply, awaiting ingress
    /// capacity.
    ///
    /// DREAM sends the standard `{'$gen_cast', Msg}` envelope, so a gen_server
    /// receives the decoded payload through `handle_cast`. Like [`Self::send`],
    /// successful dispatch does not confirm that the destination is alive or
    /// that it handled the message.
    ///
    /// Global and `via` destinations use the same asynchronous resolver as
    /// [`Self::send`].
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future before the cast is accepted abandons the
    /// operation. Once it returns `Ok(())`, the message is queued and cannot be
    /// recalled.
    pub async fn cast(&self, to: impl IntoNodeDest, msg: impl Encode) -> Result<(), SendError> {
        let envelope = build_gen_cast_envelope(encode_owned_to_term(msg));
        self.send_encoded(to.into_node_dest(), OffHeapTerm::detach(&envelope))
            .await
    }

    /// Cast `msg` synchronously, waiting only for VM ingress capacity.
    ///
    /// Process handles, local names, and `{Name, Node}` destinations are
    /// supported. Global and `via` names require the async resolver and return
    /// [`SendError::Destination`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn cast_blocking(&self, to: impl IntoNodeDest, msg: impl Encode) -> Result<(), SendError> {
        let envelope = build_gen_cast_envelope(encode_owned_to_term(msg));
        self.send_encoded_blocking(to.into_node_dest(), OffHeapTerm::detach(&envelope))
    }

    /// The default bound on a `{global,_}`/`{via,_,_}` resolver eval for a
    /// `Node::send` (which carries no timeout of its own).
    const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

    /// Resolve a [`NodeDest`] to a [`SendDest`]. Process handles, names, and
    /// `{Name,Node}` map
    /// directly; `{global, Name}` / `{via, Mod, Name}` resolve to a pid via
    /// `global:whereis_name(Name)` / `Mod:whereis_name(Name)` eval (the off-VM
    /// resolver -- resolution IS eval by definition). A registry that returns a
    /// non-pid (`undefined`) is a resolution failure.
    async fn resolve_dest(
        &self,
        dest: NodeDest,
        timeout: Duration,
    ) -> Result<SendDest, ResolveError> {
        #[cfg(not(feature = "beam"))]
        let _ = timeout;
        match dest {
            NodeDest::Process(handle) => {
                if !handle.belongs_to(self) {
                    return Err(ResolveError::ForeignProcessHandle {
                        pid: handle.into_pid(),
                    });
                }
                Ok(pid_to_send_dest(handle.into_pid(), self.eval.node()))
            }
            NodeDest::Name(name) => Ok(SendDest::LocalName(name)),
            #[cfg(feature = "beam")]
            NodeDest::NameOnNode(name, node) => Ok(name_to_send_dest(name, node, self.eval.node())),
            #[cfg(feature = "beam")]
            NodeDest::Global(name) => self.resolve_whereis("global", &name, timeout).await,
            #[cfg(feature = "beam")]
            NodeDest::Via(module, name) => {
                self.resolve_whereis(module.as_str(), &name, timeout).await
            }
        }
    }

    fn resolve_dest_blocking(&self, dest: NodeDest) -> Result<SendDest, NodeDestError> {
        match dest {
            NodeDest::Process(handle) => {
                if !handle.belongs_to(self) {
                    return Err(NodeDestError::ForeignProcessHandle {
                        pid: handle.into_pid(),
                    });
                }
                Ok(pid_to_send_dest(handle.into_pid(), self.eval.node()))
            }
            NodeDest::Name(name) => Ok(SendDest::LocalName(name)),
            #[cfg(feature = "beam")]
            NodeDest::NameOnNode(name, node) => Ok(name_to_send_dest(name, node, self.eval.node())),
            #[cfg(feature = "beam")]
            NodeDest::Global(_) | NodeDest::Via(_, _) => Err(NodeDestError::NeedsAsyncResolver),
        }
    }

    /// Eval `module:whereis_name(Name)` and map its pid result by locality.
    #[cfg(feature = "beam")]
    async fn resolve_whereis(
        &self,
        module: &str,
        name: &OwnedTerm,
        timeout: Duration,
    ) -> Result<SendDest, ResolveError> {
        let outcome = self
            .eval_outcome(
                module,
                "whereis_name",
                vec![name.clone().into_off_heap()],
                timeout,
            )
            .await
            .map_err(|source| ResolveError::Eval {
                module: module.to_owned(),
                source,
            })?;
        match outcome.view() {
            ReprView::Pid(pid) => Ok(pid_to_send_dest(pid.inner().clone(), self.eval.node())),
            _ => Err(ResolveError::NotPid {
                module: module.to_owned(),
                returned: OwnedTerm::from_raw(&outcome),
            }),
        }
    }

    /// Start a raw or typed Rust service from a reusable specification.
    ///
    /// The specification carries registration, hibernation, construction, and
    /// pending-work policy. The returned handle remains bound to this VM.
    ///
    /// # Cancellation
    ///
    /// Cancelling the future before it returns reaps any service process the
    /// scheduler created for this request.
    pub async fn spawn_service(
        &self,
        spec: crate::ServiceSpec,
    ) -> Result<ProcessHandle, SpawnError> {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            spec.start(scheduler, &tokio::runtime::Handle::current())
        });
        let lease = self.run_spawn_factory(factory).await?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    /// Blocking twin of [`Self::spawn_service`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_service_blocking(
        &self,
        spec: crate::ServiceSpec,
    ) -> Result<ProcessHandle, SpawnError> {
        crate::blocking::run(|| {
            let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
                spec.start(scheduler, &tokio::runtime::Handle::current())
            });
            let lease = self.run_spawn_factory_blocking(factory)?;
            Ok(self.assume_pid_scope(lease.claim()))
        })
    }

    /// Spawn an anonymous native Rust gen_server `G` and return a VM-scoped
    /// [`ProcessHandle`]. Construction runs on the scheduler thread; the
    /// service drive task uses the VM's runtime.
    /// # Cancellation
    ///
    /// Cancelling the future before it returns reaps any child the scheduler
    /// created for this request.
    pub async fn spawn_gen_server<G>(&self, init_args: EtfTerm) -> Result<ProcessHandle, SpawnError>
    where
        G: GenServer + 'static,
    {
        self.spawn_gen_server_with_registration::<G>(None, init_args)
            .await
    }

    /// Blocking twin of [`Self::spawn_gen_server`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_gen_server_blocking<G>(
        &self,
        init_args: EtfTerm,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: GenServer + 'static,
    {
        crate::blocking::run(|| {
            self.spawn_gen_server_with_registration_blocking::<G>(None, init_args)
        })
    }

    /// Spawn a native Rust gen_server `G` registered under `name`.
    pub async fn spawn_named_gen_server<G>(
        &self,
        name: Atom,
        init_args: EtfTerm,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: GenServer + 'static,
    {
        self.spawn_gen_server_with_registration::<G>(Some(name), init_args)
            .await
    }

    /// Blocking twin of [`Self::spawn_named_gen_server`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_named_gen_server_blocking<G>(
        &self,
        name: Atom,
        init_args: EtfTerm,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: GenServer + 'static,
    {
        crate::blocking::run(|| {
            self.spawn_gen_server_with_registration_blocking::<G>(Some(name), init_args)
        })
    }

    /// Spawn an anonymous raw [`Hibernate`] service.
    ///
    /// This is the compacting twin of [`Self::spawn_gen_server`]. Callback
    /// messages and replies remain `EtfTerm`; use
    /// [`Self::spawn_hibernating_typed_gen_server`] for codec-driven protocols.
    /// `hibernate_after` controls idle compaction, while callback hibernate
    /// replies compact immediately.
    ///
    /// # Cancellation
    ///
    /// Cancelling the future before it returns reaps any child the scheduler
    /// created for this request.
    pub async fn spawn_hibernating_gen_server<G>(
        &self,
        init_args: EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: Hibernate,
    {
        self.spawn_hibernating_gen_server_with_registration::<G>(None, init_args, hibernate_after)
            .await
    }

    /// Blocking twin of [`Self::spawn_hibernating_gen_server`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_hibernating_gen_server_blocking<G>(
        &self,
        init_args: EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: Hibernate,
    {
        crate::blocking::run(|| {
            self.spawn_hibernating_gen_server_with_registration_blocking::<G>(
                None,
                init_args,
                hibernate_after,
            )
        })
    }

    /// Spawn a raw [`Hibernate`] service registered under `name`.
    pub async fn spawn_named_hibernating_gen_server<G>(
        &self,
        name: Atom,
        init_args: EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: Hibernate,
    {
        self.spawn_hibernating_gen_server_with_registration::<G>(
            Some(name),
            init_args,
            hibernate_after,
        )
        .await
    }

    /// Blocking twin of [`Self::spawn_named_hibernating_gen_server`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_named_hibernating_gen_server_blocking<G>(
        &self,
        name: Atom,
        init_args: EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: Hibernate,
    {
        crate::blocking::run(|| {
            self.spawn_hibernating_gen_server_with_registration_blocking::<G>(
                Some(name),
                init_args,
                hibernate_after,
            )
        })
    }

    /// Spawn a [`TypedGenServer`] whose callbacks receive decoded protocol
    /// values. The caller constructs the service with ordinary Rust values
    /// before spawning it.
    ///
    /// # Cancellation
    ///
    /// Cancelling the future before it returns reaps any child the scheduler
    /// created for this request.
    pub async fn spawn_typed_gen_server<T>(&self, service: T) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedGenServer,
    {
        self.spawn_typed_gen_server_with_registration(None, service)
            .await
    }

    /// Blocking twin of [`Self::spawn_typed_gen_server`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_typed_gen_server_blocking<T>(
        &self,
        service: T,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedGenServer,
    {
        crate::blocking::run(|| {
            self.spawn_typed_gen_server_with_registration_blocking(None, service)
        })
    }

    /// Spawn a typed service registered under `name`.
    pub async fn spawn_named_typed_gen_server<T>(
        &self,
        name: Atom,
        service: T,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedGenServer,
    {
        self.spawn_typed_gen_server_with_registration(Some(name), service)
            .await
    }

    /// Blocking twin of [`Self::spawn_named_typed_gen_server`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_named_typed_gen_server_blocking<T>(
        &self,
        name: Atom,
        service: T,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedGenServer,
    {
        crate::blocking::run(|| {
            self.spawn_typed_gen_server_with_registration_blocking(Some(name), service)
        })
    }

    /// Spawn a typed service that can compact its state while hibernating.
    ///
    /// `hibernate_after` controls hibernation after idle time. Returning
    /// [`TypedCallReply::ReplyHibernate`](crate::TypedCallReply::ReplyHibernate)
    /// or [`TypedAction::Hibernate`](crate::TypedAction::Hibernate) from a
    /// callback hibernates immediately, even when the idle policy is
    /// [`HibernateAfter::Never`].
    ///
    /// # Cancellation
    ///
    /// Cancelling the future before it returns reaps any child the scheduler
    /// created for this request.
    pub async fn spawn_hibernating_typed_gen_server<T>(
        &self,
        service: T,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedHibernate,
    {
        self.spawn_hibernating_typed_gen_server_with_registration(None, service, hibernate_after)
            .await
    }

    /// Blocking twin of [`Self::spawn_hibernating_typed_gen_server`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_hibernating_typed_gen_server_blocking<T>(
        &self,
        service: T,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedHibernate,
    {
        crate::blocking::run(|| {
            self.spawn_hibernating_typed_gen_server_with_registration_blocking(
                None,
                service,
                hibernate_after,
            )
        })
    }

    /// Spawn a hibernating typed service registered under `name`.
    pub async fn spawn_named_hibernating_typed_gen_server<T>(
        &self,
        name: Atom,
        service: T,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedHibernate,
    {
        self.spawn_hibernating_typed_gen_server_with_registration(
            Some(name),
            service,
            hibernate_after,
        )
        .await
    }

    /// Blocking twin of [`Self::spawn_named_hibernating_typed_gen_server`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_named_hibernating_typed_gen_server_blocking<T>(
        &self,
        name: Atom,
        service: T,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedHibernate,
    {
        crate::blocking::run(|| {
            self.spawn_hibernating_typed_gen_server_with_registration_blocking(
                Some(name),
                service,
                hibernate_after,
            )
        })
    }

    async fn spawn_gen_server_with_registration<G>(
        &self,
        registration: Option<Atom>,
        init_args: EtfTerm,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: GenServer + 'static,
    {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            match registration {
                Some(name) => spawn_gen_server::<G>(
                    scheduler,
                    name,
                    init_args,
                    &tokio::runtime::Handle::current(),
                ),
                None => crate::gen_server_host::spawn_anonymous_gen_server::<G>(
                    scheduler,
                    init_args,
                    &tokio::runtime::Handle::current(),
                ),
            }
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        let lease = self.run_spawn_factory(factory).await?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    fn spawn_gen_server_with_registration_blocking<G>(
        &self,
        registration: Option<Atom>,
        init_args: EtfTerm,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: GenServer + 'static,
    {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            match registration {
                Some(name) => spawn_gen_server::<G>(
                    scheduler,
                    name,
                    init_args,
                    &tokio::runtime::Handle::current(),
                ),
                None => crate::gen_server_host::spawn_anonymous_gen_server::<G>(
                    scheduler,
                    init_args,
                    &tokio::runtime::Handle::current(),
                ),
            }
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        let lease = self.run_spawn_factory_blocking(factory)?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    async fn spawn_hibernating_gen_server_with_registration<G>(
        &self,
        registration: Option<Atom>,
        init_args: EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: Hibernate,
    {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            match registration {
                Some(name) => crate::spawn_hibernating_gen_server::<G>(
                    scheduler,
                    name,
                    init_args,
                    &tokio::runtime::Handle::current(),
                    hibernate_after,
                ),
                None => crate::gen_server_host::spawn_anonymous_hibernating_gen_server::<G>(
                    scheduler,
                    init_args,
                    &tokio::runtime::Handle::current(),
                    hibernate_after,
                ),
            }
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        let lease = self.run_spawn_factory(factory).await?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    fn spawn_hibernating_gen_server_with_registration_blocking<G>(
        &self,
        registration: Option<Atom>,
        init_args: EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        G: Hibernate,
    {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            match registration {
                Some(name) => crate::spawn_hibernating_gen_server::<G>(
                    scheduler,
                    name,
                    init_args,
                    &tokio::runtime::Handle::current(),
                    hibernate_after,
                ),
                None => crate::gen_server_host::spawn_anonymous_hibernating_gen_server::<G>(
                    scheduler,
                    init_args,
                    &tokio::runtime::Handle::current(),
                    hibernate_after,
                ),
            }
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        let lease = self.run_spawn_factory_blocking(factory)?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    async fn spawn_typed_gen_server_with_registration<T>(
        &self,
        registration: Option<Atom>,
        service: T,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedGenServer,
    {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            match registration {
                Some(name) => crate::spawn_typed_gen_server(
                    scheduler,
                    name,
                    service,
                    &tokio::runtime::Handle::current(),
                ),
                None => crate::typed_gen_server::spawn_anonymous_typed_gen_server(
                    scheduler,
                    service,
                    &tokio::runtime::Handle::current(),
                ),
            }
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        let lease = self.run_spawn_factory(factory).await?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    fn spawn_typed_gen_server_with_registration_blocking<T>(
        &self,
        registration: Option<Atom>,
        service: T,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedGenServer,
    {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            match registration {
                Some(name) => crate::spawn_typed_gen_server(
                    scheduler,
                    name,
                    service,
                    &tokio::runtime::Handle::current(),
                ),
                None => crate::typed_gen_server::spawn_anonymous_typed_gen_server(
                    scheduler,
                    service,
                    &tokio::runtime::Handle::current(),
                ),
            }
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        let lease = self.run_spawn_factory_blocking(factory)?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    async fn spawn_hibernating_typed_gen_server_with_registration<T>(
        &self,
        registration: Option<Atom>,
        service: T,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedHibernate,
    {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            match registration {
                Some(name) => crate::spawn_hibernating_typed_gen_server(
                    scheduler,
                    name,
                    service,
                    &tokio::runtime::Handle::current(),
                    hibernate_after,
                ),
                None => crate::typed_gen_server::spawn_anonymous_hibernating_typed_gen_server(
                    scheduler,
                    service,
                    &tokio::runtime::Handle::current(),
                    hibernate_after,
                ),
            }
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        let lease = self.run_spawn_factory(factory).await?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    fn spawn_hibernating_typed_gen_server_with_registration_blocking<T>(
        &self,
        registration: Option<Atom>,
        service: T,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedHibernate,
    {
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = registration.as_ref()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            match registration {
                Some(name) => crate::spawn_hibernating_typed_gen_server(
                    scheduler,
                    name,
                    service,
                    &tokio::runtime::Handle::current(),
                    hibernate_after,
                ),
                None => crate::typed_gen_server::spawn_anonymous_hibernating_typed_gen_server(
                    scheduler,
                    service,
                    &tokio::runtime::Handle::current(),
                    hibernate_after,
                ),
            }
            .map_err(|error| -> ChildSpawnError { Box::new(error) })
        });
        let lease = self.run_spawn_factory_blocking(factory)?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    async fn run_spawn_factory(
        &self,
        factory: SpawnChildFactory,
    ) -> Result<SpawnChildLease, SpawnError> {
        let (request, reply) = SpawnChildRequest::new_async(factory);
        self.spawn_child
            .send(request)
            .map_err(|_| SpawnError::VmStopped)?;
        reply
            .await
            .map_err(|_| SpawnError::AcknowledgementLost)?
            .map_err(map_gen_server_spawn_error)
    }

    fn run_spawn_factory_blocking(
        &self,
        factory: SpawnChildFactory,
    ) -> Result<SpawnChildLease, SpawnError> {
        let (request, reply) = SpawnChildRequest::new_blocking(factory);
        self.spawn_child
            .send(request)
            .map_err(|_| SpawnError::VmStopped)?;
        reply
            .recv()
            .map_err(|_| SpawnError::AcknowledgementLost)?
            .map_err(map_gen_server_spawn_error)
    }

    /// Start a Rust-authored supervision tree in this VM.
    ///
    /// The supervisor and every child receive ordinary BEAM pids. A
    /// [`Child::process`](crate::Child::process) factory creates a fresh
    /// [`ProcessSpec`] for the initial start and each restart, while thread
    /// children share this node's configured thread ceiling. The returned
    /// [`SupervisorHandle`] adds dynamic child operations and child snapshots
    /// while retaining the ordinary process-handle API.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError`] when the tree is invalid, its registered name is
    /// already taken, an initial child fails to initialize, or the VM stops
    /// during the start request. Runtime failures retain their typed source
    /// chain through [`SupervisorStartError`].
    ///
    /// # Cancellation
    ///
    /// Cancelling the future before the initial tree is ready reaps the
    /// unclaimed supervisor. Its normal teardown owns any children already
    /// started beneath it.
    pub async fn spawn_supervisor(
        &self,
        spec: SupervisorSpec,
    ) -> Result<SupervisorHandle, SpecError> {
        spec.validate()?;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<StartedSupervisor>();
        let thread_pool = Arc::clone(&self.thread_pool);
        let scope = self.vm_scope_id();
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = spec.name()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            let started = spec
                .start_with_thread_pool(
                    scheduler,
                    &tokio::runtime::Handle::current(),
                    thread_pool,
                    scope,
                )
                .map_err(|error| -> ChildSpawnError { Box::new(error) })?;
            let pid = started.pid().clone();
            // The pid must still reach the spawn request so a cancelled caller
            // leaves an armed cleanup lease behind.
            let _ = started_tx.send(started);
            Ok(pid)
        });
        let (request, reply) = SpawnChildRequest::new_async(factory);
        self.spawn_child
            .send(request)
            .map_err(|_| SpecError::StartFailed {
                source: SupervisorStartError::Process {
                    source: SpawnError::VmStopped,
                },
            })?;
        let lease = reply
            .await
            .map_err(|_| SpecError::StartFailed {
                source: SupervisorStartError::Process {
                    source: SpawnError::AcknowledgementLost,
                },
            })?
            .map_err(map_supervisor_spawn_error)?;
        let started = started_rx.await.map_err(|_| SpecError::StartFailed {
            source: SupervisorStartError::Process {
                source: SpawnError::AcknowledgementLost,
            },
        })?;
        let (pid, control) = started
            .wait_async()
            .await
            .map_err(|source| SpecError::StartFailed { source })?;
        debug_assert_eq!(&pid, lease.pid());
        Ok(SupervisorHandle {
            process: self.assume_pid_scope(lease.claim()),
            control: control.expect("SupervisorSpec starts install dynamic child control"),
        })
    }

    /// Blocking twin of [`Self::spawn_supervisor`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_supervisor_blocking(
        &self,
        spec: SupervisorSpec,
    ) -> Result<SupervisorHandle, SpecError> {
        crate::blocking::run(|| {
            self.spawn_supervisor_leased_blocking(spec)
                .map(|(lease, control)| SupervisorHandle {
                    process: self.assume_pid_scope(lease.claim()),
                    control,
                })
        })
    }

    fn spawn_supervisor_leased_blocking(
        &self,
        spec: SupervisorSpec,
    ) -> Result<(SpawnChildLease, SupervisorControl), SpecError> {
        spec.validate()?;
        let (started_tx, started_rx) = std::sync::mpsc::channel::<StartedSupervisor>();
        let thread_pool = Arc::clone(&self.thread_pool);
        let scope = self.vm_scope_id();
        let factory: SpawnChildFactory = Box::new(move |scheduler: &mut Scheduler| {
            if let Some(name) = spec.name()
                && let Some(error) = registered_name_collision(scheduler, name)
            {
                return Err(Box::new(error));
            }
            let started = spec
                .start_with_thread_pool(
                    scheduler,
                    &tokio::runtime::Handle::current(),
                    thread_pool,
                    scope,
                )
                .map_err(|error| -> ChildSpawnError { Box::new(error) })?;
            let pid = started.pid().clone();
            let _ = started_tx.send(started);
            Ok(pid)
        });
        let (request, reply_rx) = SpawnChildRequest::new_blocking(factory);
        self.spawn_child
            .send(request)
            .map_err(|_| SpecError::StartFailed {
                source: SupervisorStartError::Process {
                    source: SpawnError::VmStopped,
                },
            })?;
        let lease = reply_rx
            .recv()
            .map_err(|_| SpecError::StartFailed {
                source: SupervisorStartError::Process {
                    source: SpawnError::AcknowledgementLost,
                },
            })?
            .map_err(map_supervisor_spawn_error)?;
        let started = started_rx.recv().map_err(|_| SpecError::StartFailed {
            source: SupervisorStartError::Process {
                source: SpawnError::AcknowledgementLost,
            },
        })?;
        let (pid, control) = started
            .wait()
            .map_err(|source| SpecError::StartFailed { source })?;
        debug_assert_eq!(&pid, lease.pid());
        Ok((
            lease,
            control.expect("SupervisorSpec starts install dynamic child control"),
        ))
    }

    /// Spawn a typed native process spec in its selected home.
    ///
    /// The constructor chooses the home at compile time: [`ProcessSpec::fiber`]
    /// runs on a VM-owned stack, [`ProcessSpec::async_task`] on Tokio, and
    /// [`ProcessSpec::thread`] on the bounded OS-thread pool. The caller does
    /// not repeat that choice here, so a spec cannot be sent to the wrong home.
    ///
    /// The future returns after the process body acknowledges initialization,
    /// bounded by the spec's `init_timeout` when configured.
    ///
    /// # Cancellation
    ///
    /// Cancelling the future while it is queued or waiting for initialization
    /// reaps the unclaimed child.
    pub async fn spawn_process<H: ProcessHome>(
        &self,
        spec: ProcessSpec<H>,
    ) -> Result<ProcessHandle, SpawnError> {
        let lease = H::spawn_leased(self, spec).await?;
        Ok(self.assume_pid_scope(lease.claim()))
    }

    /// Blocking twin of [`Self::spawn_process`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_process_blocking<H: ProcessHome>(
        &self,
        spec: ProcessSpec<H>,
    ) -> Result<ProcessHandle, SpawnError> {
        crate::blocking::run(|| {
            H::spawn_leased_blocking(self, spec).map(|lease| self.assume_pid_scope(lease.claim()))
        })
    }

    /// Push a built spawn factory through [`SpawnChildRequest`] and block for
    /// the minted pid (the fast half of a tier spawn: the factory
    /// returns the pid immediately, never blocking on init).
    fn run_process_spawn_factory_blocking(
        &self,
        factory: SpawnChildFactory,
    ) -> Result<SpawnChildLease, SpawnError> {
        let (request, reply_rx) = SpawnChildRequest::new_blocking(factory);
        self.spawn_child
            .send(request)
            .map_err(|_| SpawnError::VmStopped)?;
        reply_rx
            .recv()
            .map_err(|_| SpawnError::AcknowledgementLost)?
            .map_err(map_spawn_error)
    }

    async fn run_process_spawn_factory(
        &self,
        factory: SpawnChildFactory,
    ) -> Result<SpawnChildLease, SpawnError> {
        let (request, reply) = SpawnChildRequest::new_async(factory);
        self.spawn_child
            .send(request)
            .map_err(|_| SpawnError::VmStopped)?;
        reply
            .await
            .map_err(|_| SpawnError::AcknowledgementLost)?
            .map_err(map_spawn_error)
    }

    async fn await_init_async(
        &self,
        lease: SpawnChildLease,
        ack_rx: tokio::sync::oneshot::Receiver<InitAck>,
        init_timeout: Option<Duration>,
    ) -> Result<SpawnChildLease, SpawnError> {
        let ack = match init_timeout {
            None => ack_rx.await.map_err(|_| SpawnError::AcknowledgementLost)?,
            Some(duration) => match tokio::time::timeout(duration, ack_rx).await {
                Ok(Ok(ack)) => ack,
                Ok(Err(_)) => return Err(SpawnError::AcknowledgementLost),
                Err(_) => return Err(SpawnError::InitTimeout { timeout: duration }),
            },
        };
        match ack {
            InitAck::Ready => Ok(lease),
            InitAck::Failed(reason) => Err(SpawnError::InitFailed { reason }),
        }
    }

    /// Block on the init handshake while retaining cleanup ownership.
    fn await_init_blocking(
        &self,
        lease: SpawnChildLease,
        ack_rx: std::sync::mpsc::Receiver<InitAck>,
        init_timeout: Option<Duration>,
    ) -> Result<SpawnChildLease, SpawnError> {
        let ack = match init_timeout {
            None => ack_rx.recv().map_err(|_| SpawnError::AcknowledgementLost)?,
            Some(dur) => match ack_rx.recv_timeout(dur) {
                Ok(ack) => ack,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(SpawnError::InitTimeout { timeout: dur });
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(SpawnError::AcknowledgementLost);
                }
            },
        };
        match ack {
            InitAck::Ready => Ok(lease),
            InitAck::Failed(reason) => Err(SpawnError::InitFailed { reason }),
        }
    }
}

impl ProcessHome for home::AsyncTask {
    fn spawn_leased<'a>(
        node: &'a Node,
        spec: ProcessSpec<Self>,
    ) -> Pin<Box<dyn Future<Output = Result<SpawnChildLease, SpawnError>> + Send + 'a>> {
        Box::pin(async move {
            let ProcessSpec {
                registration,
                home,
                link_to_parent,
                trap_exit,
                init_timeout,
                pending_work_limits,
            } = spec;
            let link_to_parent = resolve_link_parent(node.vm_scope_id(), link_to_parent)?;
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            let factory = async_spawn_factory(
                home.body,
                registration,
                link_to_parent,
                trap_exit,
                AckLatch::new_async(ack_tx),
                pending_work_limits,
            );
            let lease = node.run_process_spawn_factory(factory).await?;
            node.await_init_async(lease, ack_rx, init_timeout).await
        })
    }

    fn spawn_leased_blocking(
        node: &Node,
        spec: ProcessSpec<Self>,
    ) -> Result<SpawnChildLease, SpawnError> {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = spec;
        let link_to_parent = resolve_link_parent(node.vm_scope_id(), link_to_parent)?;
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let factory = async_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            latch,
            pending_work_limits,
        );
        let lease = node.run_process_spawn_factory_blocking(factory)?;
        node.await_init_blocking(lease, ack_rx, init_timeout)
    }
}

impl ProcessHome for home::Thread {
    fn spawn_leased<'a>(
        node: &'a Node,
        spec: ProcessSpec<Self>,
    ) -> Pin<Box<dyn Future<Output = Result<SpawnChildLease, SpawnError>> + Send + 'a>> {
        Box::pin(async move {
            let ProcessSpec {
                registration,
                home,
                link_to_parent,
                trap_exit,
                init_timeout,
                pending_work_limits,
            } = spec;
            let link_to_parent = resolve_link_parent(node.vm_scope_id(), link_to_parent)?;
            let permit =
                node.thread_pool
                    .try_acquire()
                    .ok_or_else(|| SpawnError::ThreadPoolSaturated {
                        ceiling: node.thread_pool.ceiling(),
                    })?;
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            let factory = thread_spawn_factory(
                home.body,
                registration,
                link_to_parent,
                trap_exit,
                AckLatch::new_async(ack_tx),
                permit,
                pending_work_limits,
            );
            let lease = node.run_process_spawn_factory(factory).await?;
            node.await_init_async(lease, ack_rx, init_timeout).await
        })
    }

    fn spawn_leased_blocking(
        node: &Node,
        spec: ProcessSpec<Self>,
    ) -> Result<SpawnChildLease, SpawnError> {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = spec;
        let link_to_parent = resolve_link_parent(node.vm_scope_id(), link_to_parent)?;
        let permit =
            node.thread_pool
                .try_acquire()
                .ok_or_else(|| SpawnError::ThreadPoolSaturated {
                    ceiling: node.thread_pool.ceiling(),
                })?;
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let factory = thread_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            latch,
            permit,
            pending_work_limits,
        );
        let lease = node.run_process_spawn_factory_blocking(factory)?;
        node.await_init_blocking(lease, ack_rx, init_timeout)
    }
}

impl ProcessHome for home::Fiber {
    fn spawn_leased<'a>(
        node: &'a Node,
        spec: ProcessSpec<Self>,
    ) -> Pin<Box<dyn Future<Output = Result<SpawnChildLease, SpawnError>> + Send + 'a>> {
        Box::pin(async move {
            let ProcessSpec {
                registration,
                home,
                link_to_parent,
                trap_exit,
                init_timeout,
                pending_work_limits,
            } = spec;
            let link_to_parent = resolve_link_parent(node.vm_scope_id(), link_to_parent)?;
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            let stack_bytes = home
                .stack_bytes
                .unwrap_or(dreamvm_fiber::DEFAULT_STACK_BYTES);
            let factory = sync_spawn_factory(
                home.body,
                registration,
                link_to_parent,
                trap_exit,
                stack_bytes,
                AckLatch::new_async(ack_tx),
                pending_work_limits,
            )?;
            let lease = node.run_process_spawn_factory(factory).await?;
            node.await_init_async(lease, ack_rx, init_timeout).await
        })
    }

    fn spawn_leased_blocking(
        node: &Node,
        spec: ProcessSpec<Self>,
    ) -> Result<SpawnChildLease, SpawnError> {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = spec;
        let link_to_parent = resolve_link_parent(node.vm_scope_id(), link_to_parent)?;
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let stack_bytes = home
            .stack_bytes
            .unwrap_or(dreamvm_fiber::DEFAULT_STACK_BYTES);
        let factory = sync_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            stack_bytes,
            latch,
            pending_work_limits,
        )?;
        let lease = node.run_process_spawn_factory_blocking(factory)?;
        node.await_init_blocking(lease, ack_rx, init_timeout)
    }
}

/// Lower the two reply-capability target forms to the scheduler's routing type.
fn reply_target_to_send_dest(target: ReplyTarget, local_node: &Atom) -> SendDest {
    match target {
        ReplyTarget::Pid(pid) => pid_to_send_dest(pid, local_node),
        ReplyTarget::Alias(alias) => {
            if alias.node() == local_node {
                SendDest::LocalAliasRef { alias_ref: alias }
            } else {
                SendDest::AliasRef {
                    peer_node: alias.node().clone(),
                    alias_ref: alias,
                }
            }
        }
    }
}

fn map_supervisor_spawn_error(error: ChildSpawnError) -> SpecError {
    let error = match error.downcast::<SpecError>() {
        Ok(error) => return *error,
        Err(error) => error,
    };
    let source = match error.downcast::<SupervisorStartError>() {
        Ok(source) => *source,
        Err(source) => SupervisorStartError::Process {
            source: map_spawn_error(source),
        },
    };
    SpecError::StartFailed { source }
}

/// Why a Rust service or receive-loop process could not be spawned.
#[derive(Debug)]
pub enum SpawnError {
    /// The VM stopped accepting child-spawn requests.
    VmStopped,
    /// A requested registered name already belongs to a live process or port.
    AlreadyStarted {
        /// The name requested by the failed spawn.
        name: Atom,
        /// The process or port which retained the name.
        existing: RegisteredNameOwner,
    },
    /// A service constructor or process body rejected initialization.
    InitFailed {
        /// The exact detached DREAM reason, suitable for decoding or relaying.
        reason: OwnedTerm,
    },
    /// A process body exceeded its configured initialization deadline.
    InitTimeout {
        /// The exact timeout configured on the process specification.
        timeout: Duration,
    },
    /// A scheduler or initialization reply sender disappeared before replying.
    AcknowledgementLost,
    /// The bounded OS-thread home has no free admission permit.
    ThreadPoolSaturated {
        /// The configured maximum number of concurrent thread-home processes.
        ceiling: usize,
    },
    /// The VM has reached its configured process-count limit.
    ProcessLimitReached,
    /// A requested link parent belongs to another VM.
    ForeignProcessHandle {
        /// The canonical pid carried by the foreign handle.
        pid: Pid,
    },
    /// The OS rejected creation of a process-home thread.
    ThreadCreation {
        /// The original operating-system error.
        source: std::io::Error,
    },
    /// The OS rejected allocation of a fiber's coroutine stack.
    FiberStackAllocation {
        /// The original stack allocation error.
        source: std::io::Error,
    },
    /// A child factory panicked before it produced a live process.
    FactoryPanicked {
        /// The bounded panic payload captured at the scheduler boundary.
        message: String,
    },
    /// A custom factory or lower runtime returned an otherwise opaque error.
    Other {
        /// The original typed error, retained for downcasting and diagnostics.
        source: ChildSpawnError,
    },
}

pub(crate) fn map_spawn_error(error: ChildSpawnError) -> SpawnError {
    let error = match error.downcast::<SpawnError>() {
        Ok(error) => return *error,
        Err(error) => error,
    };
    let error = match error.downcast::<ChildFactoryPanic>() {
        Ok(error) => {
            return SpawnError::FactoryPanicked {
                message: error.message().to_owned(),
            };
        }
        Err(error) => error,
    };
    match error.downcast::<GenServerError<dreamvm_node_substrate::SubstrateError>>() {
        Ok(error) => match *error {
            GenServerError::InitFailed { reason } => {
                let reason = dreamvm_etf::etf_to_dream_unindexed(&reason)
                    .expect("gen_server startup reasons are representable DREAM terms");
                SpawnError::InitFailed {
                    reason: OwnedTerm::from_raw(&reason),
                }
            }
            GenServerError::Substrate(
                dreamvm_node_substrate::SubstrateError::ProcessLimitReached,
            ) => SpawnError::ProcessLimitReached,
            other => SpawnError::Other {
                source: Box::new(other),
            },
        },
        Err(source) => SpawnError::Other { source },
    }
}

fn map_gen_server_spawn_error(error: ChildSpawnError) -> SpawnError {
    map_spawn_error(error)
}

pub(crate) fn registered_name_collision(scheduler: &Scheduler, name: &Atom) -> Option<SpawnError> {
    let name_index = AtomIndex::pack(name.clone(), 0, 0);
    scheduler
        .process_table()
        .whereis_name(&name_index)
        .map(|existing| SpawnError::AlreadyStarted {
            name: name.clone(),
            existing,
        })
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VmStopped => write!(f, "the VM stopped during process startup"),
            Self::AlreadyStarted { name, existing } => {
                write!(
                    f,
                    "name `{}` is already owned by {existing:?}",
                    name.as_str()
                )
            }
            Self::InitFailed { reason } => {
                write!(f, "process initialization failed: {reason:?}")
            }
            Self::InitTimeout { timeout } => {
                write!(f, "process initialization exceeded {timeout:?}")
            }
            Self::AcknowledgementLost => {
                write!(f, "the process startup acknowledgement was lost")
            }
            Self::ThreadPoolSaturated { ceiling } => {
                write!(f, "the thread process pool is full (ceiling {ceiling})")
            }
            Self::ProcessLimitReached => write!(f, "the VM process limit has been reached"),
            Self::ForeignProcessHandle { pid } => {
                write!(f, "link parent {pid:?} belongs to another VM")
            }
            Self::ThreadCreation { source } => {
                write!(f, "the process thread could not be created: {source}")
            }
            Self::FiberStackAllocation { source } => {
                write!(f, "the fiber stack could not be allocated: {source}")
            }
            Self::FactoryPanicked { message } => {
                write!(f, "the process factory panicked: {message}")
            }
            Self::Other { source } => write!(f, "process startup failed: {source}"),
        }
    }
}

impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ThreadCreation { source } | Self::FiberStackAllocation { source } => Some(source),
            Self::Other { source } => Some(source.as_ref()),
            Self::VmStopped
            | Self::AlreadyStarted { .. }
            | Self::InitFailed { .. }
            | Self::InitTimeout { .. }
            | Self::AcknowledgementLost
            | Self::ThreadPoolSaturated { .. }
            | Self::ProcessLimitReached
            | Self::ForeignProcessHandle { .. }
            | Self::FactoryPanicked { .. } => None,
        }
    }
}

/// Why a `{global, _}` or `{via, _, _}` destination could not be resolved.
#[derive(Debug)]
pub enum ResolveError {
    /// A process handle belongs to another VM.
    ForeignProcessHandle {
        /// The canonical pid carried by the rejected handle.
        pid: Pid,
    },
    /// Calling the destination registry's `whereis_name/1` failed.
    #[cfg(feature = "beam")]
    Eval {
        /// Registry module (`global` or the requested `via` module).
        module: String,
        /// The eval failure.
        source: EvalError,
    },
    /// The registry returned a value other than a pid.
    #[cfg(feature = "beam")]
    NotPid {
        /// Registry module (`global` or the requested `via` module).
        module: String,
        /// The complete value returned by the registry.
        returned: OwnedTerm,
    },
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignProcessHandle { pid } => {
                write!(f, "process handle for {pid:?} belongs to another VM")
            }
            #[cfg(feature = "beam")]
            Self::Eval { module, source } => {
                write!(f, "{module}:whereis_name/1 failed: {source}")
            }
            #[cfg(feature = "beam")]
            Self::NotPid { module, returned } => {
                write!(
                    f,
                    "{module}:whereis_name/1 returned {returned:?}, not a pid"
                )
            }
        }
    }
}

impl std::error::Error for ResolveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(feature = "beam")]
            Self::Eval { source, .. } => Some(source),
            Self::ForeignProcessHandle { .. } => None,
            #[cfg(feature = "beam")]
            Self::NotPid { .. } => None,
        }
    }
}

/// Why a destination cannot be used by a blocking [`Node`] operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeDestError {
    /// The process handle was created by another VM's `Node`.
    ForeignProcessHandle {
        /// The canonical pid carried by the rejected handle.
        pid: Pid,
    },
    /// Global and via names require the async resolver.
    #[cfg(feature = "beam")]
    NeedsAsyncResolver,
}

impl std::fmt::Display for NodeDestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignProcessHandle { pid } => {
                write!(f, "process handle for {pid:?} belongs to another VM")
            }
            #[cfg(feature = "beam")]
            Self::NeedsAsyncResolver => f.write_str("destination requires the async resolver"),
        }
    }
}

impl std::error::Error for NodeDestError {}

/// Why a [`Node::call`] did not produce a decoded reply.
#[derive(Debug)]
pub enum CallError {
    /// The call could not be queued onto the VM's ingress lane.
    Dispatch(EvalDispatchError),
    /// The deadline elapsed during ingress or the reply wait. The alias is
    /// unregistered, so a late reply is dropped. Resolver timeouts retain their
    /// [`ResolveError`] context in [`Self::Resolve`].
    Timeout,
    /// The monitored server exited before replying. Carries the exact BEAM
    /// monitor reason (`noproc` for an absent local pid or name).
    ServerDown(OwnedTerm),
    /// The reply channel closed with no value (the VM shut down mid-call).
    Closed,
    /// The reply did not decode into the requested reply type.
    Decode(ConvError),
    /// The reply did not have the `{Tag, Reply}` gen-call shape. The complete
    /// unexpected reply is detached for inspection.
    InvalidReply(OwnedTerm),
    /// A destination could not be resolved to a pid. With `beam`, this also
    /// covers failed `global` and `via` lookups.
    Resolve(ResolveError),
    /// The destination cannot be used by the blocking path.
    Destination(NodeDestError),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dispatch(e) => write!(f, "call dispatch failed: {e}"),
            Self::Timeout => write!(f, "call timed out"),
            Self::ServerDown(reason) => write!(f, "call server exited: {reason:?}"),
            Self::Closed => write!(f, "call reply channel closed with no value"),
            Self::Decode(error) => write!(f, "call reply decode failed: {error}"),
            Self::InvalidReply(reply) => {
                write!(f, "invalid call reply (expected {{Tag, Reply}}): {reply:?}")
            }
            Self::Resolve(error) => write!(f, "call destination resolution failed: {error}"),
            Self::Destination(e) => write!(f, "call destination invalid: {e}"),
        }
    }
}

impl std::error::Error for CallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dispatch(error) => Some(error),
            Self::Decode(error) => Some(error),
            Self::Resolve(error) => Some(error),
            Self::Destination(error) => Some(error),
            _ => None,
        }
    }
}

/// Why a detached [`Node::reply`] could not be queued.
#[derive(Debug)]
pub enum DetachedReplyError {
    /// The reply capability was parsed from a raw term or belongs to another
    /// VM.
    Scope(ReplyScopeError),
    /// The VM stopped accepting external work before the reply was queued.
    VmStopped,
}

impl std::fmt::Display for DetachedReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Scope(error) => error.fmt(f),
            Self::VmStopped => f.write_str("VM stopped before the detached reply was queued"),
        }
    }
}

impl std::error::Error for DetachedReplyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Scope(error) => Some(error),
            Self::VmStopped => None,
        }
    }
}

/// Why a [`Node::send`] or [`Node::cast`] could not be delivered.
#[derive(Debug)]
pub enum SendError {
    /// The send could not be queued onto the VM's ingress lane.
    Dispatch(EvalDispatchError),
    /// A destination could not be resolved to a pid.
    Resolve(ResolveError),
    /// The blocking path was given a destination that needs async resolution,
    /// or a process handle belonging to another VM.
    Destination(NodeDestError),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dispatch(e) => write!(f, "send dispatch failed: {e}"),
            Self::Resolve(error) => write!(f, "send destination resolution failed: {error}"),
            Self::Destination(error) => write!(f, "send destination invalid: {error}"),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dispatch(error) => Some(error),
            Self::Resolve(error) => Some(error),
            Self::Destination(error) => Some(error),
        }
    }
}

/// Classify a pid for the local mailbox or distribution path.
fn pid_to_send_dest(pid: Pid, local_node: &Atom) -> SendDest {
    if pid.node() == local_node {
        SendDest::LocalPid(pid)
    } else {
        SendDest::RemotePid(pid)
    }
}

/// Classify a registered name for the local registry or distribution path.
#[cfg(feature = "beam")]
fn name_to_send_dest(name: Atom, node: Atom, local_node: &Atom) -> SendDest {
    if &node == local_node {
        SendDest::LocalName(name)
    } else {
        SendDest::RemoteName { node, name }
    }
}

/// Build the OTP 24+ alias-form `'$gen_call'` envelope:
/// `{'$gen_call', {From, [alias | Ref]}, Req}`. The caller detaches the complete
/// envelope once for its hop to the scheduler thread. `From` is the synthetic
/// off-VM caller pid; the `[alias | Ref]` tag carries the reply route (the same
/// `Ref` the caller registered as a channel alias).
fn build_gen_call_envelope(caller: &Pid, alias: &Ref, req: Term) -> Term {
    let gen_call = Term::atom_indexed(AtomIndex::pack(Atom::known("$gen_call"), 0, 0));
    let alias_tag = Term::cons(
        Term::atom_indexed(AtomIndex::pack(Atom::known("alias"), 0, 0)),
        Term::reference(DreamRef::new(alias.clone())),
    );
    let from = Term::tuple(vec![Term::pid(DreamPid::new(caller.clone())), alias_tag]);
    Term::tuple(vec![gen_call, from, req])
}

/// Build the standard `{'$gen_cast', Msg}` envelope. The caller detaches the
/// complete envelope once before it crosses the scheduler ingress boundary.
fn build_gen_cast_envelope(msg: Term) -> Term {
    Term::tuple2(
        Term::atom_indexed(AtomIndex::pack(Atom::known("$gen_cast"), 0, 0)),
        msg,
    )
}

/// Decode a `{Tag, Reply}` gen_call reply into `T`.
fn decode_call_reply<T: Decode>(msg: &Term) -> Result<T, CallError> {
    let reply = match msg.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
        _ => return Err(CallError::InvalidReply(OwnedTerm::from_raw(msg))),
    };
    T::decode(TermRef::new(&reply)).map_err(CallError::Decode)
}

/// Validate a dynamic eval target before it reaches the VM ingress lane.
#[cfg(feature = "beam")]
fn eval_mfa_atoms(module: &str, function: &str) -> Result<(Atom, Atom), EvalError> {
    let module = module
        .parse::<Atom>()
        .map_err(|source| EvalError::InvalidModuleName {
            name: module.to_owned(),
            source,
        })?;
    let function = function
        .parse::<Atom>()
        .map_err(|source| EvalError::InvalidFunctionName {
            name: function.to_owned(),
            source,
        })?;
    Ok((module, function))
}

#[cfg(feature = "beam")]
fn validate_mfa_arity(target: &Mfa, argument_count: usize) -> Result<(), EvalError> {
    if u64::from(target.arity) == argument_count as u64 {
        Ok(())
    } else {
        Err(EvalError::ArityMismatch {
            target: target.clone(),
            argument_count,
        })
    }
}

/// Is `t` the atom `name`?
#[cfg(feature = "beam")]
fn is_atom(t: &Term, name: &str) -> bool {
    matches!(t.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == name)
}

/// Walk a proper list into its elements. An improper tail (or a non-list) ends
/// the walk: callers here are reading OTP-produced lists, so a malformed tail
/// means the reply was not the shape we asked for, and the caller's own
/// `{Tag, ..}` check is what reports that.
#[cfg(feature = "beam")]
fn cons_iter(list: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = list.clone();
    while let dreamvm_term::ReprView::Cons(head, tail) = cur.view() {
        out.push(head.clone());
        let next = tail.clone();
        cur = next;
    }
    out
}

#[cfg(feature = "beam")]
#[derive(Clone, Copy)]
enum CompileStage {
    Scan,
    Parse,
    Compile,
    Load,
}

#[cfg(feature = "beam")]
impl CompileStage {
    fn label(self) -> &'static str {
        match self {
            Self::Scan => "erl_scan:string/1",
            Self::Parse => "erl_parse:parse_form/1",
            Self::Compile => "compile:forms/2",
            Self::Load => "erlang:load_module/2",
        }
    }

    fn mfa(self) -> (&'static str, &'static str) {
        match self {
            Self::Scan => ("erl_scan", "string"),
            Self::Parse => ("erl_parse", "parse_form"),
            Self::Compile => ("compile", "forms"),
            Self::Load => ("erlang", "load_module"),
        }
    }
}

#[cfg(feature = "beam")]
fn compile_list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

#[cfg(feature = "beam")]
fn compile_source_chars(source: &str) -> Term {
    // erl_scan:string/1 accepts an Erlang string: a list of codepoints.
    compile_list(source.chars().map(|ch| Term::int(ch as i64)).collect())
}

#[cfg(feature = "beam")]
fn compile_tagged_value(reply: &Term, tag: &str, index: usize) -> Option<Term> {
    reply
        .as_tuple()
        .filter(|elements| elements.first().is_some_and(|head| is_atom(head, tag)))
        .and_then(|elements| elements.get(index).cloned())
}

#[cfg(feature = "beam")]
fn compile_protocol_error(stage: &'static str, reply: &Term) -> CompileError {
    CompileError::Protocol {
        stage,
        reply: OwnedTerm::from_raw(reply),
    }
}

#[cfg(feature = "beam")]
fn compile_scan_result(reply: &Term) -> Result<Term, CompileError> {
    if let Some(tokens) = compile_tagged_value(reply, "ok", 1) {
        return Ok(tokens);
    }
    if compile_tagged_value(reply, "error", 1).is_some() {
        return Err(CompileError::Scan {
            reply: OwnedTerm::from_raw(reply),
        });
    }
    Err(compile_protocol_error("erl_scan:string/1", reply))
}

#[cfg(feature = "beam")]
fn compile_parse_result(reply: &Term) -> Result<Term, CompileError> {
    if let Some(form) = compile_tagged_value(reply, "ok", 1) {
        return Ok(form);
    }
    if compile_tagged_value(reply, "error", 1).is_some() {
        return Err(CompileError::Parse {
            reply: OwnedTerm::from_raw(reply),
        });
    }
    Err(compile_protocol_error("erl_parse:parse_form/1", reply))
}

#[cfg(feature = "beam")]
fn compile_form_tokens(tokens: &Term) -> Vec<Term> {
    let mut forms = Vec::new();
    let mut current = Vec::new();
    for token in cons_iter(tokens) {
        let is_dot = token
            .as_tuple()
            .and_then(|elements| elements.first().cloned())
            .is_some_and(|head| is_atom(&head, "dot"));
        current.push(token);
        if is_dot {
            forms.push(compile_list(std::mem::take(&mut current)));
        }
    }
    forms
}

#[cfg(feature = "beam")]
fn compile_forms_args(forms: Vec<Term>) -> Vec<Term> {
    let options = compile_list(vec![
        Term::atom(Atom::known("binary")),
        Term::atom(Atom::known("return_errors")),
    ]);
    vec![compile_list(forms), options]
}

#[cfg(feature = "beam")]
fn compile_result(reply: &Term) -> Result<(Term, Term, String), CompileError> {
    if let (Some(module), Some(beam)) = (
        compile_tagged_value(reply, "ok", 1),
        compile_tagged_value(reply, "ok", 2),
    ) {
        let ReprView::Atom(atom) = module.view() else {
            return Err(compile_protocol_error("compile:forms/2", reply));
        };
        let name = atom.atom().as_str().to_owned();
        return Ok((module, beam, name));
    }

    if let (Some(errors), Some(warnings)) = (
        compile_tagged_value(reply, "error", 1),
        compile_tagged_value(reply, "error", 2),
    ) {
        return Err(CompileError::Compiler {
            errors: OwnedTerm::from_raw(&errors),
            warnings: OwnedTerm::from_raw(&warnings),
        });
    }

    Err(compile_protocol_error("compile:forms/2", reply))
}

#[cfg(feature = "beam")]
fn validate_loaded_module(reply: &Term, expected: &str) -> Result<(), CompileError> {
    if let Some(module) = compile_tagged_value(reply, "module", 1) {
        if matches!(module.view(), ReprView::Atom(atom) if atom.atom().as_str() == expected) {
            return Ok(());
        }
        return Err(compile_protocol_error("erlang:load_module/2", reply));
    }
    if compile_tagged_value(reply, "error", 1).is_some() {
        return Err(CompileError::Load {
            reply: OwnedTerm::from_raw(reply),
        });
    }
    Err(compile_protocol_error("erlang:load_module/2", reply))
}

/// Blocking typed imports use the same isolated runner as
/// [`Node::eval_blocking`].
#[cfg(feature = "beam")]
impl BlockingImportHost for Node {
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        args: &[Term],
        timeout: Duration,
    ) -> Result<Term, ImportError> {
        crate::blocking::run(|| {
            // Detach the wrapper-built arg terms off-heap before handing them to the
            // scheduler thread (the boundary-detach discipline).
            let detached: Vec<OffHeapTerm> = args.iter().map(OffHeapTerm::detach).collect();
            let deadline = BlockingDeadline::new(timeout);
            self.eval_blocking_detached_terms(reg.module, reg.function, detached, deadline)
                .map_err(|error| eval_error_to_import(error, reg))
        })
    }
}

/// Asynchronous typed imports use the same timeout and cancellation contract
/// as [`Node::eval`].
#[cfg(feature = "beam")]
impl AsyncImportHost for Node {
    fn invoke_import_async(
        &self,
        reg: &'static BeamImportRegistration,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> impl Future<Output = Result<OwnedTerm, ImportError>> + Send + '_ {
        let detached: Vec<OffHeapTerm> = args
            .into_iter()
            .map(|arg| {
                let raw = arg.into_raw();
                OffHeapTerm::detach(&raw)
            })
            .collect();
        async move {
            self.eval_outcome(reg.module, reg.function, detached, timeout)
                .await
                .map(|term| OwnedTerm::from_raw(&term))
                .map_err(|error| eval_error_to_import(error, reg))
        }
    }
}

/// Map a `Node` eval failure onto the import boundary. An `error:undef` whose
/// first stack frame names the registered target is the stale-import case;
/// deeper undef exceptions remain the callee's own failure.
#[cfg(feature = "beam")]
fn eval_error_to_import(e: EvalError, reg: &BeamImportRegistration) -> ImportError {
    match e {
        EvalError::Timeout => ImportError::Timeout,
        EvalError::Raised(exception) => raised_import_error(exception, reg),
        EvalError::Dispatch(source) => ImportError::Dispatch {
            source: Box::new(source),
        },
        error @ (EvalError::InvalidModuleName { .. }
        | EvalError::InvalidFunctionName { .. }
        | EvalError::ArityMismatch { .. }) => ImportError::Dispatch {
            source: Box::new(error),
        },
        EvalError::Closed => ImportError::Closed,
        EvalError::Decode(error) => ImportError::Decode(error),
        EvalError::InvalidReply(reply) => ImportError::InvalidReply(reply),
    }
}

/// Encode each arg through the codec and DETACH it off-heap, so the resulting
/// terms are heap-independent and safe to hand to the scheduler thread under the
/// arena flip (the boundary-detach discipline; a no-op-shaped clone under the
/// default build).
#[cfg(feature = "beam")]
fn encode_args<A: Encode>(args: &[A]) -> Vec<OffHeapTerm> {
    args.iter()
        .map(|a| OffHeapTerm::detach(&encode_to_term(a)))
        .collect()
}

/// Decode the internal eval wire: `{Ref, {return, Value}}` or
/// `{Ref, {raise, Class, Reason, Stacktrace}}`.
#[cfg(feature = "beam")]
fn completion_channel() -> (
    CompletionSender,
    tokio::sync::oneshot::Receiver<OffHeapTerm>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let sender = CompletionSender::new(move |term| {
        let _ = tx.send(term);
    });
    (sender, rx)
}

#[cfg(feature = "beam")]
fn blocking_completion_channel() -> (CompletionSender, std::sync::mpsc::Receiver<OffHeapTerm>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let sender = CompletionSender::new(move |term| {
        let _ = tx.send(term);
    });
    (sender, rx)
}

type CallCompletion = Result<OffHeapTerm, OffHeapTerm>;

fn call_completion_channel() -> (
    CompletionSender,
    tokio::sync::oneshot::Receiver<CallCompletion>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let sender = CompletionSender::new_monitored(move |completion| {
        let _ = tx.send(completion);
    });
    (sender, rx)
}

fn blocking_call_completion_channel()
-> (CompletionSender, std::sync::mpsc::Receiver<CallCompletion>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let sender = CompletionSender::new_monitored(move |completion| {
        let _ = tx.send(completion);
    });
    (sender, rx)
}

#[cfg(feature = "beam")]
fn outcome_of(reply: &Term) -> Result<Term, EvalError> {
    let ReprView::Tuple(outer) = reply.view() else {
        return Err(invalid_eval_reply(reply));
    };
    if outer.len() != 2 {
        return Err(invalid_eval_reply(reply));
    }
    let ReprView::Tuple(wire) = outer[1].view() else {
        return Err(invalid_eval_reply(reply));
    };
    match wire {
        [tag, value] if is_atom(tag, "return") => Ok(value.clone()),
        [tag, class, reason, stacktrace] if is_atom(tag, "raise") => {
            let class = match class.view() {
                ReprView::Atom(atom) => match atom.atom().as_str() {
                    "error" => ExceptionClass::Error,
                    "exit" => ExceptionClass::Exit,
                    "throw" => ExceptionClass::Throw,
                    _ => return Err(invalid_eval_reply(reply)),
                },
                _ => return Err(invalid_eval_reply(reply)),
            };
            Err(EvalError::Raised(BeamException {
                class,
                reason: OwnedTerm::from_raw(reason),
                stacktrace: OwnedTerm::from_raw(stacktrace),
            }))
        }
        _ => Err(invalid_eval_reply(reply)),
    }
}

#[cfg(feature = "beam")]
fn invalid_eval_reply(reply: &Term) -> EvalError {
    EvalError::InvalidReply(OwnedTerm::from_raw(reply))
}

#[cfg(test)]
mod error_contract_tests {
    use super::*;

    #[test]
    fn malformed_call_reply_retains_the_complete_term() {
        let malformed = Term::tuple(vec![Term::int(41)]);

        let error = decode_call_reply::<i64>(&malformed).expect_err("one-tuple is not a reply");
        let CallError::InvalidReply(returned) = error else {
            panic!("expected an invalid-reply error");
        };

        assert_eq!(returned, OwnedTerm::from_raw(&malformed));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn malformed_eval_and_import_replies_retain_the_complete_term() {
        let malformed = Term::atom(Atom::known("unexpected_reply"));
        let error = outcome_of(&malformed).expect_err("an atom is not an eval envelope");
        let EvalError::InvalidReply(returned) = error else {
            panic!("expected an invalid eval reply");
        };
        assert_eq!(returned, OwnedTerm::from_raw(&malformed));

        let registration = BeamImportRegistration {
            module: "sample",
            function: "run",
            arity: 0,
            inline: false,
        };
        let error = eval_error_to_import(EvalError::InvalidReply(returned.clone()), &registration);
        let ImportError::InvalidReply(import_reply) = error else {
            panic!("expected an invalid import reply");
        };
        assert_eq!(import_reply, returned);
    }
}

#[cfg(test)]
mod destination_tests {
    use super::*;

    fn atom(value: &str) -> Atom {
        Atom::from_utf8(value.as_bytes()).expect("valid atom")
    }

    fn pid(node: &str, id: u32) -> Pid {
        Pid::new(atom(node), id, 0, 1)
    }

    #[test]
    fn pid_destination_uses_locality() {
        let local_node = atom("dream@127.0.0.1");
        let local = pid(local_node.as_str(), 1);
        let remote = pid("peer@127.0.0.1", 2);

        assert_eq!(
            pid_to_send_dest(local.clone(), &local_node),
            SendDest::LocalPid(local)
        );
        assert_eq!(
            pid_to_send_dest(remote.clone(), &local_node),
            SendDest::RemotePid(remote)
        );
    }

    #[test]
    #[cfg(feature = "beam")]
    fn named_destination_uses_locality() {
        let local_node = atom("dream@127.0.0.1");
        let service = atom("service");
        let remote_node = atom("peer@127.0.0.1");

        assert_eq!(
            name_to_send_dest(service.clone(), local_node.clone(), &local_node),
            SendDest::LocalName(service.clone())
        );
        assert_eq!(
            name_to_send_dest(service.clone(), remote_node.clone(), &local_node),
            SendDest::RemoteName {
                node: remote_node,
                name: service,
            }
        );
    }
}

#[cfg(test)]
mod detached_reply_tests {
    use super::*;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_messaging::{Delivery, KernelMask, ReplyScope, classify_with_kernel_scoped};
    use dreamvm_node_substrate::{EvalHandle, EvalPending, HostOp, QueryHandle};

    fn fixture() -> (
        Node,
        tokio::sync::mpsc::Sender<HostOp>,
        tokio::sync::mpsc::Receiver<HostOp>,
        ReplyScope,
        Pid,
    ) {
        let node_name = Atom::known("reply_test@localhost");
        let caller = Pid::new(node_name.clone(), 1, 0, 0);
        let target = Pid::new(node_name.clone(), 2, 0, 0);
        let scope = ReplyScope::new();
        let (ingress, ingress_rx) = tokio::sync::mpsc::channel(1);
        let (cleanup, _cleanup_rx) = std::sync::mpsc::channel();
        let eval = EvalHandle::new(
            ingress.clone(),
            cleanup,
            EvalPending::default(),
            node_name,
            caller,
            Arc::new(tokio::sync::Notify::new()),
            scope.clone(),
        );
        let (query, _query_rx) = std::sync::mpsc::channel();
        let (spawn_child, _spawn_child_rx) = std::sync::mpsc::channel();
        let node = Node::assemble(
            eval,
            QueryHandle::new(query),
            spawn_child,
            Arc::new(AtomTable::default()),
            ThreadTierPool::new(1),
        );
        (node, ingress, ingress_rx, scope, target)
    }

    fn reply_to(scope: Option<&ReplyScope>, target: &Pid, tag: u32) -> ReplyTo {
        let reference = Ref::new(target.node().clone(), 0, &[tag]).expect("valid reply ref");
        let from = Term::tuple2(
            Term::pid(DreamPid::new(target.clone())),
            Term::reference(DreamRef::new(reference)),
        );
        let envelope = Term::tuple3(Term::atom(Atom::known("$gen_call")), from, Term::int(0));
        let delivery = match scope {
            Some(scope) => classify_with_kernel_scoped::<i64>(
                OwnedTerm::from_raw(&envelope),
                KernelMask::EMPTY,
                scope,
            ),
            None => dreamvm_messaging::classify::<i64>(OwnedTerm::from_raw(&envelope)),
        };
        let Delivery::Call { from, .. } = delivery else {
            panic!("valid gen-call envelope must classify as a call");
        };
        from
    }

    fn fill_ingress(ingress: &tokio::sync::mpsc::Sender<HostOp>) {
        ingress
            .try_send(HostOp::Unregister {
                name: Atom::known("filler"),
            })
            .expect("one-slot ingress accepts filler");
    }

    fn assert_reply_op(op: HostOp, target: &Pid, value: i64) {
        let HostOp::Send { dest, msg, .. } = op else {
            panic!("expected reply send op, got {op:?}");
        };
        assert_eq!(dest, SendDest::LocalPid(target.clone()));
        let msg = msg.into_term();
        let ReprView::Tuple(fields) = msg.view() else {
            panic!("reply is a tagged tuple");
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[1].as_int(), Some(value));
    }

    #[tokio::test]
    async fn async_reply_waits_for_ingress_capacity() {
        let (node, ingress, mut ingress_rx, scope, target) = fixture();
        fill_ingress(&ingress);
        let mut reply = Box::pin(node.reply(reply_to(Some(&scope), &target, 1), 42_i64));

        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut reply)
                .await
                .is_err(),
            "a full ingress lane must keep the reply pending"
        );
        assert!(matches!(
            ingress_rx.recv().await,
            Some(HostOp::Unregister { .. })
        ));
        reply.await.expect("reply queues after capacity opens");
        assert_reply_op(
            ingress_rx.recv().await.expect("reply reaches ingress"),
            &target,
            42,
        );
    }

    #[tokio::test]
    async fn cancelling_reply_before_ingress_acceptance_does_not_queue_it() {
        let (node, ingress, mut ingress_rx, scope, target) = fixture();
        fill_ingress(&ingress);
        let mut reply = Box::pin(node.reply(reply_to(Some(&scope), &target, 2), 42_i64));

        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut reply)
                .await
                .is_err()
        );
        drop(reply);
        assert!(matches!(
            ingress_rx.recv().await,
            Some(HostOp::Unregister { .. })
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), ingress_rx.recv())
                .await
                .is_err(),
            "a cancelled reply must not appear when capacity opens"
        );
    }

    #[tokio::test]
    async fn reply_scope_and_stopped_vm_failures_remain_typed() {
        let (node, _ingress, ingress_rx, scope, target) = fixture();
        let foreign = ReplyScope::new();
        assert!(matches!(
            node.reply(reply_to(Some(&foreign), &target, 3), 1_i64)
                .await,
            Err(DetachedReplyError::Scope(ReplyScopeError::ForeignVm))
        ));
        assert!(matches!(
            node.reply(reply_to(None, &target, 4), 1_i64).await,
            Err(DetachedReplyError::Scope(ReplyScopeError::Unbound))
        ));

        drop(ingress_rx);
        assert!(matches!(
            node.reply(reply_to(Some(&scope), &target, 5), 1_i64).await,
            Err(DetachedReplyError::VmStopped)
        ));
    }

    #[test]
    fn blocking_reply_waits_for_capacity_and_uses_the_same_route() {
        let (node, ingress, mut ingress_rx, scope, target) = fixture();
        fill_ingress(&ingress);
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let expected = target.clone();
        std::thread::spawn(move || {
            let result = node.reply_blocking(reply_to(Some(&scope), &expected, 6), 42_i64);
            result_tx.send(result).expect("report blocking result");
        });

        assert!(
            matches!(
                result_rx.recv_timeout(Duration::from_millis(20)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ),
            "blocking reply must wait while ingress is full"
        );
        assert!(matches!(
            ingress_rx.blocking_recv(),
            Some(HostOp::Unregister { .. })
        ));
        result_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("blocking reply completes")
            .expect("blocking reply queues");
        assert_reply_op(
            ingress_rx.blocking_recv().expect("reply reaches ingress"),
            &target,
            42,
        );
    }

    #[test]
    fn blocking_reply_rejects_current_thread_runtime_and_fiber_context() {
        let (node, _ingress, _ingress_rx, scope, target) = fixture();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime
                .block_on(async { node.reply_blocking(reply_to(Some(&scope), &target, 7), 1_i64) })
        }));
        assert!(outcome.is_err(), "current-thread Tokio must not block");

        dreamvm_fiber::channel::install_scoped(dreamvm_fiber::Resume::Start, scope.clone());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            node.reply_blocking(reply_to(Some(&scope), &target, 8), 1_i64)
        }));
        dreamvm_fiber::channel::take_down();
        assert!(
            outcome.is_err(),
            "a DREAM fiber must not block its scheduler"
        );
    }
}
