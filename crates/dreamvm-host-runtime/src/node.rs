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
//!   `'$gen_cast'` envelope. Call, cast, and send methods resolve a
//!   `{global, Name}` / `{via, Mod, Name}` destination via `Mod:whereis_name`
//!   eval in both their async and blocking forms.
//! - [`Node::spawn_service`] launches a raw or typed Rust service from a
//!   reusable specification and returns a VM-scoped [`ProcessHandle`].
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
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use dreamvm_messaging::runtime::ReplyTarget;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_messaging::runtime::into_scoped_node_reply_source;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_messaging::runtime::into_scoped_reply_parts;
use dreamvm_messaging::{ReplyScopeError, ReplyTo, Request};
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
use dreamvm_nif::ExceptionClass;
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
use dreamvm_nif::encode_to_term;
#[cfg(feature = "beam")]
use dreamvm_nif::imports::{
    AsyncImportHost, BeamImportRegistration, BlockingImportHost, ImportError, raised_import_error,
};
use dreamvm_nif::{BeamException, ConvError, Decode, Encode, OwnedTerm};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::{
    OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeRejection, OwnedDecodeSession,
    SelectedDecodeProgress, SelectedEncodeContext, SelectedEncodeSource, SelectedNodeId,
    SelectedNodeKind, SelectedSemanticTermDocument, SelectedSemanticTermDocumentSource,
    SelectedTermDocument,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::{TermBuilder, TermRef, encode_owned_to_term};
use dreamvm_node_substrate::{EvalDispatchError, EvalHandle, QueryHandle, SendDest};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::{
    OffVmCallSource, SelectedHostSendSource, SelectedOffVmCallRecipe,
    SelectedOffVmCallRecipeSealFailure,
};
use dreamvm_process::CompletionSender;
pub use dreamvm_process::RegName as RegisteredNameOwner;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::SelectedEvalCompletion;
use dreamvm_sched::{
    ActiveChildReceipt as ChildReceipt, ChildFactoryPanic, ChildPlan, ChildReadyClaim,
    ChildReceipt as PendingChildReceipt, ChildRequestSendError, ChildSpawnError,
    ProcessLinkWitness, SpawnChildRequest,
};
#[cfg(feature = "beam")]
use dreamvm_sched::{ResidentChildSpawner, ResidentRuntime};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTermRolePath;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{AtomIndex, OffHeapTerm, ReprView, Term};
use dreamvm_term::{
    Pid as DreamPid, Ref as DreamRef, TermTransferError, next_ref_counter, ref_counter_words,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_genserver_core::GenServerError;
use erly_supervisor_host_core::{ChildStatus, ChildType, Modules};
#[cfg(test)]
use erly_symbols::Ref;
use erly_symbols::{Atom, AtomError, Mfa, NodeName, Pid};

use crate::gen_supervisor_host::{
    ChildFactory, ReadyProcess, StartedChild, SupervisorChildren, SupervisorControl,
};
use crate::home;
use crate::process_tier::{
    AckLatch, InitAck, ProcessSpec, ThreadTierPool, async_spawn_factory, resolve_link_parent,
    sync_spawn_factory, thread_spawn_factory,
};
use crate::supervisor_spec::{Child, SupervisorOperationError};
use crate::supervisor_spec::{SpecError, SupervisorSpec, SupervisorStartError};
use crate::typed_gen_server::TypedGenServer;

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

    /// Drive a future from an ordinary thread until it completes or this
    /// deadline expires. The future's waker unparks this thread, so this does
    /// not need a Tokio runtime and does not poll on a fixed interval.
    fn run<F: Future>(self, future: F) -> Option<F::Output> {
        struct ThreadWake(std::thread::Thread);

        impl Wake for ThreadWake {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }

            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }

        let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);

        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                return Some(output);
            }
            let remaining = self.remaining();
            if remaining.is_zero() {
                return None;
            }
            std::thread::park_timeout(remaining);
        }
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

/// Why a BEAM evaluation did not produce a decoded value.
///
/// The error vocabulary remains available in native-only builds so
/// [`ResolveError`], [`CallError`], and [`SendError`] keep one public shape
/// when Cargo unifies the additive `beam` feature elsewhere in a dependency
/// graph. Native-only runtimes do not produce this error.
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
    /// The VM stopped before the operation completed.
    VmStopped,
    /// The caller-supplied deadline elapsed while waiting for ingress or a
    /// reply. The runner has been cancelled (killed) if it started.
    Timeout,
    /// Selected argument/result construction exhausted its bounded workspace.
    #[cfg(feature = "term-heap-kernel-migration")]
    EncodingUnavailable,
    /// The MFA raised. Class, reason, and stacktrace are preserved as detached
    /// BEAM values.
    Raised(BeamException),
    /// The reply arrived but did not decode into the requested Rust type.
    Decode(ConvError),
    /// The VM reply did not have the protocol shape required by the operation.
    /// The complete unexpected reply is detached for inspection.
    InvalidReply(OwnedTerm),
}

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
            Self::VmStopped => f.write_str("VM stopped before eval completed"),
            Self::Timeout => write!(f, "eval timed out (runner cancelled)"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::EncodingUnavailable => f.write_str("eval encoding workspace unavailable"),
            Self::Raised(exception) => write!(f, "eval raised {exception}"),
            Self::Decode(error) => write!(f, "eval reply decode failed: {error}"),
            Self::InvalidReply(reply) => write!(
                f,
                "invalid eval reply (expected a tagged eval result): {reply:?}"
            ),
        }
    }
}

impl std::error::Error for EvalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidModuleName { source, .. } | Self::InvalidFunctionName { source, .. } => {
                Some(source)
            }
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
///
/// Equality and hashing identify the VM-owned ingress behind the handle.
/// Clones compare equal, while handles for independent VMs remain distinct
/// even when those VMs use the same BEAM node name.
#[derive(Clone)]
pub struct Node {
    eval: EvalHandle,
    query: QueryHandle,
    spawn_child: Arc<ChildSpawnLane>,
    atom_table: Arc<dreamvm_atom_table::AtomTable>,
    thread_pool: Arc<ThreadTierPool>,
    runtime: Option<tokio::runtime::Handle>,
}

#[derive(Clone)]
enum ChildSpawnLane {
    External(dreamvm_sched::ChildRequestSender),
    #[cfg(feature = "beam")]
    Resident(ResidentChildSpawner),
}

impl ChildSpawnLane {
    fn send(&self, request: SpawnChildRequest) -> Result<(), ChildRequestSendError> {
        match self {
            Self::External(sender) => sender
                .send(request)
                .map_err(|_| ChildRequestSendError::SchedulerGone),
            #[cfg(feature = "beam")]
            Self::Resident(sender) => sender.send(request),
        }
    }
}

/// Why [`Node::intern_atom`] could not create or find a dynamic atom.
#[derive(Debug)]
pub enum AtomInternError {
    /// The VM stopped accepting external work before atom interning began.
    VmStopped,
    /// The VM's atom policy rejected the name or could not reserve an atom
    /// identity.
    Rejected {
        /// The atom-table failure that rejected the operation.
        source: dreamvm_atom_table::AtomTableError,
    },
}

/// Why [`Node::make_ref`] could not mint a VM-owned reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceMintError {
    /// The VM stopped accepting external work before the reference was minted.
    #[error("VM stopped before a reference could be minted")]
    VmStopped,
}

impl std::fmt::Display for AtomInternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VmStopped => f.write_str("VM stopped before atom interning began"),
            Self::Rejected { source } => write!(f, "dynamic atom rejected: {source}"),
        }
    }
}

impl std::error::Error for AtomInternError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Rejected { source } => Some(source),
            Self::VmStopped => None,
        }
    }
}

impl From<dreamvm_atom_table::AtomTableError> for AtomInternError {
    fn from(source: dreamvm_atom_table::AtomTableError) -> Self {
        Self::Rejected { source }
    }
}

/// Stable identity for one VM, shared by its node and process handles.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct VmScopeId(dreamvm_term::VmIdentityDomain);

/// A process identity bound to the VM whose [`Node`] produced it.
///
/// Independent non-distributed VMs can mint equal canonical pid projections.
/// The retained DREAM pid prevents an off-VM caller from accidentally using
/// one VM's pid as a local address in another. Use [`Self::erly_pid`] only when
/// a protocol or diagnostic explicitly needs a canonical BEAM value.
///
/// Equality and hashing include the exact pid and the identity of that private
/// VM scope. Clones compare equal, while equal canonical projections from
/// independent VMs remain distinct keys in maps and sets.
///
/// This is a scoped address, not an owning join handle. Dropping it does not
/// stop the process; [`Self::wait`] observes process exit through a monitor.
/// A handle returned by a successful DREAM spawn also retains private proof of
/// that live generation and may authorize [`ProcessSpec::link_to_parent`]. A
/// handle imported with [`Node::try_assume_pid_scope`] remains address-only and
/// cannot authorize a spawn-time lifecycle link.
#[derive(Clone)]
pub struct ProcessHandle {
    node: Node,
    identity: DreamPid,
    link_witness: Option<Arc<ProcessLinkWitness>>,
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

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node")
            .field("name", &self.name().as_str())
            .finish_non_exhaustive()
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.eval
            .vm_identity_domain()
            .same_vm(other.eval.vm_identity_domain())
    }
}

impl Eq for Node {}

impl std::hash::Hash for Node {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(self.eval.vm_identity_domain(), state);
    }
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
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::Stopped`] if the supervisor's drive
    /// task is gone. Returns [`SupervisorOperationError::InvalidChildSpec`]
    /// when `child`'s shutdown configuration is invalid or, for a nested
    /// supervisor child, when its own spec fails validation. Returns
    /// [`SupervisorOperationError::AlreadyPresent`] when `child`'s id is
    /// already registered, and [`SupervisorOperationError::TerminationInProgress`]
    /// while another child's termination is still in flight. Returns
    /// [`SupervisorOperationError::StartFailed`] when the child's factory or
    /// initialization fails. [`SupervisorOperationError::Runtime`] carries any
    /// other rejection from the supervisor core.
    ///
    /// # Cancellation
    ///
    /// The supervisor owns the new child, so dropping the future after the
    /// drive task accepts the request does not retract it: the child is still
    /// started under the supervisor. Dropping earlier abandons the request.
    pub async fn start_child(
        &self,
        child: Child,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        let ready = self.control.start_child(child).await?;
        Ok(self.process.node.scope_ready_process(ready))
    }

    /// Blocking twin of [`Self::start_child`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SupervisorOperationError`] variants as
    /// [`Self::start_child`].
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
            let ready = self.control.start_child_blocking(child)?;
            Ok(self.process.node.scope_ready_process(ready))
        })
    }

    /// Stop a child and wait until its shutdown policy has settled.
    ///
    /// Non-temporary child specifications remain registered and can be passed
    /// to [`Self::restart_child`] or [`Self::delete_child`].
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::Stopped`] if the supervisor's drive
    /// task is gone, [`SupervisorOperationError::NotFound`] when `id` is not a
    /// registered child, and [`SupervisorOperationError::TerminationInProgress`]
    /// when another child termination is already in flight.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after the drive task accepts the request does not
    /// retract it: the child is still stopped. Dropping earlier abandons the
    /// request and leaves the child running.
    pub async fn terminate_child(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        self.control.terminate_child(id).await
    }

    /// Blocking twin of [`Self::terminate_child`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SupervisorOperationError`] variants as
    /// [`Self::terminate_child`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn terminate_child_blocking(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        crate::blocking::run(|| self.control.terminate_child_blocking(id))
    }

    /// Start a retained, stopped child specification again.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::Stopped`] if the supervisor's drive
    /// task is gone, [`SupervisorOperationError::NotFound`] when `id` is not a
    /// registered child, [`SupervisorOperationError::Running`] when the child
    /// already has a live process, and [`SupervisorOperationError::Restarting`]
    /// when it is already in the automatic restart state machine. Returns
    /// [`SupervisorOperationError::StartFailed`] when the retained factory
    /// fails to produce a new process.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after the drive task accepts the request does not
    /// retract it: the child is still restarted under the supervisor. Dropping
    /// earlier abandons the request.
    pub async fn restart_child(&self, id: Atom) -> Result<ProcessHandle, SupervisorOperationError> {
        let ready = self.control.restart_child(id).await?;
        Ok(self.process.node.scope_ready_process(ready))
    }

    /// Blocking twin of [`Self::restart_child`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SupervisorOperationError`] variants as
    /// [`Self::restart_child`].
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
            let ready = self.control.restart_child_blocking(id)?;
            Ok(self.process.node.scope_ready_process(ready))
        })
    }

    /// Delete a stopped child specification.
    ///
    /// Use [`Self::terminate_child`] first when the child is still running.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::Stopped`] if the supervisor's drive
    /// task is gone, [`SupervisorOperationError::NotFound`] when `id` is not a
    /// registered child, [`SupervisorOperationError::Running`] when the child
    /// still has a live process, and [`SupervisorOperationError::Restarting`]
    /// when it is mid-restart.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after the drive task accepts the request does not
    /// retract it: the specification is still deleted. Dropping earlier
    /// abandons the request.
    pub async fn delete_child(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        self.control.delete_child(id).await
    }

    /// Blocking twin of [`Self::delete_child`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SupervisorOperationError`] variants as
    /// [`Self::delete_child`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn delete_child_blocking(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        crate::blocking::run(|| self.control.delete_child_blocking(id))
    }

    /// Read a consistent snapshot of the supervisor's children.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::Stopped`] if the supervisor's drive
    /// task is gone; that is the only failure this read can produce.
    ///
    /// # Cancellation
    ///
    /// Dropping the future only abandons the snapshot; it does not change
    /// supervisor state.
    pub async fn children(&self) -> Result<Vec<SupervisorChild>, SupervisorOperationError> {
        let children = self.control.children().await?;
        Ok(self.bind_children(children))
    }

    /// Blocking twin of [`Self::children`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SupervisorOperationError`] variant as
    /// [`Self::children`].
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
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::Stopped`] if the supervisor's drive
    /// task is gone; that is the only failure this read can produce.
    ///
    /// # Cancellation
    ///
    /// Dropping the future only abandons the snapshot; it does not change
    /// supervisor state.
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
    /// # Errors
    ///
    /// Returns the same [`SupervisorOperationError`] variant as
    /// [`Self::child_counts`].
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

    fn bind_children(&self, snapshot: SupervisorChildren) -> Vec<SupervisorChild> {
        let SupervisorChildren {
            children,
            link_witnesses,
        } = snapshot;
        children
            .into_iter()
            .map(|child| SupervisorChild {
                id: child.id,
                status: match child.status {
                    ChildStatus::Running(pid) => {
                        let link_witness = link_witnesses
                            .get(&pid)
                            .cloned()
                            .expect("a running supervisor child retains its ready witness");
                        let identity = self
                            .process
                            .node
                            .eval
                            .vm_identity_domain()
                            .classify_pid(pid, None)
                            .expect("a reported supervisor child PID belongs to this VM");
                        SupervisorChildStatus::Running(
                            self.process
                                .node
                                .scope_exact_identity(identity, link_witness),
                        )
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
            .field(&self.process.identity)
            .finish()
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Encode for SupervisorHandle {
    fn encode(&self, builder: &mut TermBuilder) {
        self.process.encode(builder);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Encode for SupervisorHandle {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        self.process.encode_selected(context)
    }
}

/// Why an application-facing runtime-state read could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IntrospectionError {
    /// The VM stopped before its scheduler could answer.
    #[error("VM stopped before introspection completed")]
    VmStopped,
}

impl ProcessHandle {
    /// Borrow this handle's provenance-preserving process identity.
    pub fn pid(&self) -> &DreamPid {
        &self.identity
    }

    /// Project the current canonical BEAM pid for a protocol or diagnostic.
    ///
    /// `erly` names the foundation crates DREAM builds on, which is a detail a
    /// user of the SDK has no reason to know. Prefer [`beam_pid`](Self::beam_pid),
    /// which says what the value is; this spelling is kept for existing callers
    /// and is a candidate for removal at 1.0.
    pub fn erly_pid(&self) -> Pid {
        self.identity.to_erly()
    }

    /// Project the current canonical BEAM pid for a protocol or diagnostic.
    ///
    /// Use this where a protocol needs the ordinary pid other BEAM code sees.
    /// [`pid`](Self::pid) keeps this handle's VM provenance and is the right
    /// choice everywhere else.
    pub fn beam_pid(&self) -> Pid {
        self.identity.to_erly()
    }

    /// Consume this handle and project its current canonical BEAM pid.
    pub fn into_erly_pid(self) -> Pid {
        self.identity.to_erly()
    }

    /// Read this process's current BEAM-visible state.
    ///
    /// Returns `Ok(None)` when the process is no longer alive.
    ///
    /// # Errors
    ///
    /// Returns [`IntrospectionError::VmStopped`] if the VM stops accepting
    /// external work before the scheduler answers; that is the only failure
    /// this read can produce.
    ///
    /// # Cancellation
    ///
    /// Dropping the future only abandons the snapshot; it does not change
    /// process or VM state.
    pub async fn summary(
        &self,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, IntrospectionError> {
        self.node
            .query
            .process_summary(&self.identity)
            .await
            .map_err(|_| IntrospectionError::VmStopped)
    }

    /// Blocking counterpart to [`Self::summary`].
    ///
    /// # Errors
    ///
    /// Returns the same [`IntrospectionError`] variant as [`Self::summary`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn summary_blocking(
        &self,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, IntrospectionError> {
        crate::blocking::run(|| {
            self.node
                .query
                .process_summary_blocking(&self.identity)
                .map_err(|_| IntrospectionError::VmStopped)
        })
    }

    /// Wait until this process exits and return its exact BEAM monitor reason.
    ///
    /// This handle is a scoped address, not an owning join handle. If the
    /// process has already exited before the monitor is registered, the result
    /// is `noproc`; a monitor registered first observes the process's later
    /// reason. Use [`Self::wait_timeout`] when the wait needs a deadline.
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::VmStopped`] if the VM stops accepting external
    /// work while minting the monitor alias, registering the monitor, or
    /// waiting for the reply. Returns
    /// [`WaitError::UnexpectedCompletion`] when the monitor-only reply route
    /// receives an ordinary completion instead of a `DOWN`.
    ///
    /// # Cancellation
    ///
    /// Dropping this future unregisters its monitor and does not stop the
    /// target process.
    pub async fn wait(&self) -> Result<OwnedTerm, WaitError> {
        let eval = self.node.eval.clone();
        let alias = eval.mint_alias().map_err(|_| WaitError::VmStopped)?;
        let mut cancellation = eval.cancel_on_drop(alias.clone());
        let (sender, rx) = monitored_completion_channel();
        if eval
            .request_wait(alias, sender, self.identity.clone())
            .await
            .is_err()
        {
            cancellation.disarm();
            return Err(WaitError::VmStopped);
        }
        match rx.await {
            #[cfg(feature = "term-heap-kernel-migration")]
            Ok(Err(reason)) => {
                cancellation.disarm();
                Ok(reason)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Ok(Err(reason)) => {
                cancellation.disarm();
                Ok(OwnedTerm::from_raw(reason.as_term()))
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Ok(Ok(completion)) => {
                cancellation.disarm();
                Err(WaitError::UnexpectedCompletion(completion))
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Ok(Ok(completion)) => {
                cancellation.disarm();
                Err(WaitError::UnexpectedCompletion(OwnedTerm::from_raw(
                    completion.as_term(),
                )))
            }
            Err(_) => {
                cancellation.cancel();
                Err(WaitError::VmStopped)
            }
        }
    }

    /// Wait for this process to exit, bounded by one async deadline.
    ///
    /// The deadline covers monitor registration and the exit wait. A timeout
    /// unregisters the monitor and does not stop the target process.
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::Timeout`] once `timeout` elapses, and otherwise
    /// the same [`WaitError`] variants as [`Self::wait`]
    /// ([`WaitError::VmStopped`], [`WaitError::UnexpectedCompletion`]).
    ///
    /// # Cancellation
    ///
    /// Dropping this future unregisters its monitor and does not stop the
    /// target process, matching [`Self::wait`].
    pub async fn wait_timeout(&self, timeout: Duration) -> Result<OwnedTerm, WaitError> {
        match AsyncDeadline::new(timeout).run(self.wait()).await {
            Some(result) => result,
            None => Err(WaitError::Timeout),
        }
    }

    /// Blocking counterpart to [`Self::wait`].
    ///
    /// # Errors
    ///
    /// Returns the same [`WaitError`] variants as [`Self::wait`]
    /// ([`WaitError::VmStopped`], [`WaitError::UnexpectedCompletion`]).
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn wait_blocking(&self) -> Result<OwnedTerm, WaitError> {
        crate::blocking::run(|| {
            let eval = self.node.eval.clone();
            let alias = eval.mint_alias().map_err(|_| WaitError::VmStopped)?;
            let mut cancellation = eval.cancel_on_drop(alias.clone());
            let (sender, rx) = blocking_monitored_completion_channel();
            if eval
                .request_wait_blocking(alias, sender, self.identity.clone())
                .is_err()
            {
                cancellation.disarm();
                return Err(WaitError::VmStopped);
            }
            match rx.recv() {
                #[cfg(feature = "term-heap-kernel-migration")]
                Ok(Err(reason)) => {
                    cancellation.disarm();
                    Ok(reason)
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Ok(Err(reason)) => {
                    cancellation.disarm();
                    Ok(OwnedTerm::from_raw(reason.as_term()))
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                Ok(Ok(completion)) => {
                    cancellation.disarm();
                    Err(WaitError::UnexpectedCompletion(completion))
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Ok(Ok(completion)) => {
                    cancellation.disarm();
                    Err(WaitError::UnexpectedCompletion(OwnedTerm::from_raw(
                        completion.as_term(),
                    )))
                }
                Err(_) => {
                    cancellation.cancel();
                    Err(WaitError::VmStopped)
                }
            }
        })
    }

    /// Wait for this process to exit, bounded by one blocking deadline.
    ///
    /// The deadline covers both monitor registration and the exit wait. A
    /// timeout unregisters the monitor and does not stop the target process.
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::Timeout`] once `timeout` elapses, and otherwise
    /// the same [`WaitError`] variants as [`Self::wait`]
    /// ([`WaitError::VmStopped`], [`WaitError::UnexpectedCompletion`]).
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn wait_timeout_blocking(&self, timeout: Duration) -> Result<OwnedTerm, WaitError> {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            let eval = self.node.eval.clone();
            let alias = eval.mint_alias().map_err(|_| WaitError::VmStopped)?;
            let mut cancellation = eval.cancel_on_drop(alias.clone());
            let (sender, rx) = blocking_monitored_completion_channel();
            match deadline.run(eval.request_wait(alias, sender, self.identity.clone())) {
                Some(Ok(())) => {}
                Some(Err(_stopped)) => {
                    cancellation.disarm();
                    return Err(WaitError::VmStopped);
                }
                None => {
                    cancellation.cancel();
                    return Err(WaitError::Timeout);
                }
            }
            match deadline.recv(&rx) {
                #[cfg(feature = "term-heap-kernel-migration")]
                Ok(Err(reason)) => {
                    cancellation.disarm();
                    Ok(reason)
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Ok(Err(reason)) => {
                    cancellation.disarm();
                    Ok(OwnedTerm::from_raw(reason.as_term()))
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                Ok(Ok(completion)) => {
                    cancellation.disarm();
                    Err(WaitError::UnexpectedCompletion(completion))
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Ok(Ok(completion)) => {
                    cancellation.disarm();
                    Err(WaitError::UnexpectedCompletion(OwnedTerm::from_raw(
                        completion.as_term(),
                    )))
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    cancellation.cancel();
                    Err(WaitError::Timeout)
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    cancellation.cancel();
                    Err(WaitError::VmStopped)
                }
            }
        })
    }

    /// Call this process and decode its typed reply within `timeout`.
    ///
    /// # Errors
    ///
    /// The destination is this handle's own process, so resolution always
    /// succeeds: [`CallError::Resolve`] and [`CallError::Destination`] cannot
    /// occur here. Returns [`CallError::VmStopped`] if the VM stops accepting
    /// external work, [`CallError::Timeout`] once `timeout` elapses,
    /// [`CallError::ServerDown`] with the exact BEAM monitor reason if the
    /// process exits before replying, [`CallError::InvalidReply`] when the
    /// reply is not the `{Tag, Reply}` gen-call shape, and
    /// [`CallError::Decode`] when a shaped reply does not decode into
    /// `R::Reply`.
    ///
    /// # Cancellation
    ///
    /// Dropping this future unregisters its reply alias and monitor. A late
    /// reply is discarded; the target process keeps running.
    pub async fn call<R: Request + Send + 'static>(
        &self,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        self.node.call(self, req, timeout).await
    }

    /// Blocking counterpart to [`Self::call`].
    ///
    /// # Errors
    ///
    /// Returns the same [`CallError`] variants as [`Self::call`].
    ///
    /// # Panics
    ///
    /// Follows [`Node::call_blocking`]'s runtime-context contract.
    pub fn call_blocking<R: Request + Send + 'static>(
        &self,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        self.node.call_blocking(self, req, timeout)
    }

    /// Send a message to this process without waiting for a reply.
    ///
    /// # Errors
    ///
    /// The destination is this handle's own process, so
    /// [`SendError::Resolve`] and [`SendError::Destination`] cannot occur
    /// here. Returns [`SendError::VmStopped`] if the VM stops accepting
    /// external work before the send is queued, and [`SendError::Transfer`]
    /// if `msg` encodes an identity that cannot safely enter this VM.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before VM ingress accepts the send abandons it.
    /// After `Ok(())`, the message is queued and cannot be recalled.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send(&self, msg: impl Encode) -> Result<(), SendError> {
        self.node.send(self, msg).await
    }

    /// Selected counterpart that moves one thread-safe semantic value to this
    /// process without constructing a term in the forwarding handle.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn send<T>(&self, msg: T) -> Result<(), SendError>
    where
        T: Encode + Send + 'static,
    {
        self.node.send(self, msg).await
    }

    /// Consume and send an already detached term without encoding it again.
    ///
    /// Use this when work on another task or thread retained an [`OwnedTerm`]
    /// for later delivery. On `Ok(())`, the VM owns the queued message and it
    /// cannot be recalled. On cancellation before ingress or on `Err`, the
    /// consumed owner is dropped and cannot be recovered.
    ///
    /// # Errors
    ///
    /// The destination is this handle's own process, so
    /// [`SendError::Resolve`] and [`SendError::Destination`] cannot occur
    /// here. Returns [`SendError::VmStopped`] if the VM stops accepting
    /// external work before the send is queued, and [`SendError::Transfer`]
    /// when `msg` carries an identity that cannot safely enter this VM.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before VM ingress accepts the send abandons it and
    /// drops the message. After `Ok(())`, the message is queued.
    pub async fn send_owned(&self, msg: OwnedTerm) -> Result<(), SendError> {
        self.node.send_owned(self, msg).await
    }

    /// Blocking counterpart to [`Self::send`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SendError`] variants as [`Self::send`].
    ///
    /// # Panics
    ///
    /// Follows [`Node::send_blocking`]'s runtime-context contract.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send_blocking(&self, msg: impl Encode) -> Result<(), SendError> {
        self.node.send_blocking(self, msg)
    }

    /// Selected blocking counterpart that moves one thread-safe semantic
    /// value to this process without constructing a term in the forwarding
    /// handle.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_blocking<T>(&self, msg: T) -> Result<(), SendError>
    where
        T: Encode + Send + 'static,
    {
        self.node.send_blocking(self, msg)
    }

    /// Blocking counterpart to [`Self::send_owned`].
    ///
    /// The consumed message is dropped on `Err`; after `Ok(())`, ownership has
    /// moved into the VM's ingress queue.
    ///
    /// # Errors
    ///
    /// Returns the same [`SendError`] variants as [`Self::send_owned`].
    ///
    /// # Panics
    ///
    /// Follows [`Node::send_owned_blocking`]'s runtime-context contract.
    pub fn send_owned_blocking(&self, msg: OwnedTerm) -> Result<(), SendError> {
        self.node.send_owned_blocking(self, msg)
    }

    /// Cast a message to this process without waiting for a reply.
    ///
    /// A gen_server receives the encoded payload through `handle_cast`, unlike
    /// [`Self::send`], which delivers a bare message through `handle_info`.
    ///
    /// # Errors
    ///
    /// The destination is this handle's own process, so
    /// [`SendError::Resolve`] and [`SendError::Destination`] cannot occur
    /// here. Returns [`SendError::VmStopped`] if the VM stops accepting
    /// external work before the cast is queued, and [`SendError::Transfer`]
    /// if `msg` encodes an identity that cannot safely enter this VM.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before VM ingress accepts the cast abandons it.
    /// After `Ok(())`, the cast is queued and cannot be recalled.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn cast(&self, msg: impl Encode) -> Result<(), SendError> {
        self.node.cast(self, msg).await
    }

    /// Selected counterpart that moves one thread-safe semantic value to this
    /// process and leaves gen-cast envelope construction to [`Node`].
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn cast<T>(&self, msg: T) -> Result<(), SendError>
    where
        T: Encode + Send + 'static,
    {
        self.node.cast(self, msg).await
    }

    /// Blocking counterpart to [`Self::cast`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SendError`] variants as [`Self::cast`].
    ///
    /// # Panics
    ///
    /// Follows [`Node::cast_blocking`]'s runtime-context contract.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn cast_blocking(&self, msg: impl Encode) -> Result<(), SendError> {
        self.node.cast_blocking(self, msg)
    }

    /// Selected blocking counterpart that moves one thread-safe semantic
    /// value to this process and leaves gen-cast envelope construction to
    /// [`Node`].
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn cast_blocking<T>(&self, msg: T) -> Result<(), SendError>
    where
        T: Encode + Send + 'static,
    {
        self.node.cast_blocking(self, msg)
    }

    fn belongs_to(&self, node: &Node) -> bool {
        self.node.vm_scope_id() == node.vm_scope_id()
    }

    pub(crate) fn into_link_witness(
        self,
        scope: &VmScopeId,
    ) -> Result<ProcessLinkWitness, SpawnError> {
        if &self.node.vm_scope_id() == scope {
            self.link_witness
                .map(Arc::unwrap_or_clone)
                .ok_or(SpawnError::UnverifiedProcessHandle {
                    pid: self.identity.to_erly(),
                })
        } else {
            Err(SpawnError::ForeignProcessHandle {
                pid: self.identity.to_erly(),
            })
        }
    }
}

impl std::fmt::Debug for ProcessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ProcessHandle")
            .field(&self.identity)
            .finish()
    }
}

impl PartialEq for ProcessHandle {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity && self.belongs_to(&other.node)
    }
}

impl Eq for ProcessHandle {}

impl std::hash::Hash for ProcessHandle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.identity.hash(state);
        self.node.hash(state);
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Encode for ProcessHandle {
    fn encode(&self, builder: &mut TermBuilder) {
        self.identity.encode(builder);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Encode for ProcessHandle {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        self.identity.encode_selected(context)
    }
}

/// A destination accepted by off-VM [`Node`] calls and sends.
///
/// Process destinations retain their VM-scoped [`ProcessHandle`], while local
/// names retain their canonical [`Atom`]. BEAM-capable builds add named-node,
/// `global`, and `via` constructors and matching inspection accessors. Default
/// builds accept arbitrary [`Encode`] values for registry names. The selected
/// migration build accepts a source-free `SelectedSemanticTermDocument`
/// instead, with [`Atom`] conversion as the common convenience. The
/// representation is private so enabling an additive Cargo feature cannot
/// invalidate an application's exhaustive match.
///
/// Equality and hashing follow the complete address. In particular, process
/// destinations include the handle's private VM scope, so equal canonical pid
/// values from independent VMs remain distinct keys. `global` and `via` names
/// use exact BEAM-value equality and hashing, independent of the selected
/// semantic document's physical layout.
///
/// A raw canonical [`Pid`] and `dreamvm_messaging::Dest` deliberately do not
/// convert into this type because neither carries the VM scope required for
/// safe host-side routing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NodeDest(NodeDestRepr);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum NodeDestRepr {
    Process(ProcessHandle),
    LocalName(Atom),
    #[cfg(feature = "beam")]
    NameOnNode(Atom, NodeName),
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    Global(OwnedTerm),
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    Global(SelectedSemanticTermDocument),
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    Via(Atom, OwnedTerm),
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    Via(Atom, SelectedSemanticTermDocument),
}

impl NodeDest {
    /// Address a process through the VM scope retained by its handle.
    #[must_use]
    pub fn process(process: ProcessHandle) -> Self {
        Self(NodeDestRepr::Process(process))
    }

    /// Address a process through a name registered on this VM.
    #[must_use]
    pub fn local_name(name: Atom) -> Self {
        Self(NodeDestRepr::LocalName(name))
    }

    /// Address a registered name on one named node.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn name_on_node(name: Atom, node: NodeName) -> Self {
        Self(NodeDestRepr::NameOnNode(name, node))
    }

    /// Address a process through `global:whereis_name/1`.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    #[must_use]
    pub fn global(name: impl Encode) -> Self {
        Self(NodeDestRepr::Global(OwnedTerm::encode_owned(name)))
    }

    /// Address a process through `global:whereis_name/1` with one source-free
    /// selected semantic name.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[must_use]
    pub fn global(name: impl Into<SelectedSemanticTermDocument>) -> Self {
        Self(NodeDestRepr::Global(name.into()))
    }

    /// Address a process through `module:whereis_name/1`.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    #[must_use]
    pub fn via(module: Atom, name: impl Encode) -> Self {
        Self(NodeDestRepr::Via(module, OwnedTerm::encode_owned(name)))
    }

    /// Address a process through `module:whereis_name/1` with one source-free
    /// selected semantic name.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[must_use]
    pub fn via(module: Atom, name: impl Into<SelectedSemanticTermDocument>) -> Self {
        Self(NodeDestRepr::Via(module, name.into()))
    }

    /// Borrow the VM-scoped process handle, when this is a process address.
    #[must_use]
    pub fn as_process(&self) -> Option<&ProcessHandle> {
        match &self.0 {
            NodeDestRepr::Process(process) => Some(process),
            _ => None,
        }
    }

    /// Borrow the registered name, when this is a local-name address.
    #[must_use]
    pub fn as_local_name(&self) -> Option<&Atom> {
        match &self.0 {
            NodeDestRepr::LocalName(name) => Some(name),
            _ => None,
        }
    }

    /// Borrow the registered name and node, when this is a named-node address.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn as_name_on_node(&self) -> Option<(&Atom, &NodeName)> {
        match &self.0 {
            NodeDestRepr::NameOnNode(name, node) => Some((name, node)),
            _ => None,
        }
    }

    /// Borrow the encoded name, when this is a `global` address.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    #[must_use]
    pub fn as_global(&self) -> Option<&OwnedTerm> {
        match &self.0 {
            NodeDestRepr::Global(name) => Some(name),
            _ => None,
        }
    }

    /// Borrow the source-free name, when this is a selected `global` address.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[must_use]
    pub fn as_global(&self) -> Option<&SelectedSemanticTermDocument> {
        match &self.0 {
            NodeDestRepr::Global(name) => Some(name),
            _ => None,
        }
    }

    /// Borrow the registry module and encoded name, when this is a `via`
    /// address.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    #[must_use]
    pub fn as_via(&self) -> Option<(&Atom, &OwnedTerm)> {
        match &self.0 {
            NodeDestRepr::Via(module, name) => Some((module, name)),
            _ => None,
        }
    }

    /// Borrow the registry module and source-free name, when this is a
    /// selected `via` address.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[must_use]
    pub fn as_via(&self) -> Option<(&Atom, &SelectedSemanticTermDocument)> {
        match &self.0 {
            NodeDestRepr::Via(module, name) => Some((module, name)),
            _ => None,
        }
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
    ///
    /// # Errors
    ///
    /// Returns the exact [`CallError`] this destination's call attempt
    /// produced -- any variant [`Node::call`] can return, since
    /// [`Node::multi_call`] dispatches each destination through the same
    /// per-destination call machinery.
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
        NodeDest::process(self)
    }
}

impl IntoNodeDest for SupervisorHandle {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::process(self.process)
    }
}

impl IntoNodeDest for Atom {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::local_name(self)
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
impl IntoNodeDest for (Atom, NodeName) {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::name_on_node(self.0, self.1)
    }
}

#[cfg(feature = "beam")]
impl IntoNodeDest for (&Atom, &NodeName) {
    fn into_node_dest(self) -> NodeDest {
        NodeDest::name_on_node(self.0.clone(), self.1.clone())
    }
}

mod sealed_process_home {
    use std::sync::Arc;

    use crate::gen_supervisor_host::ChildFactory;
    use crate::node::VmScopeId;
    use crate::process_tier::{ProcessSpec, ThreadTierPool};

    pub trait Sealed: Sized {
        fn supervised_factory(
            make_spec: Arc<dyn Fn() -> ProcessSpec<Self> + Send + Sync>,
            thread_pool: Arc<ThreadTierPool>,
            scope: VmScopeId,
        ) -> ChildFactory;
    }

    impl Sealed for crate::home::AsyncTask {
        fn supervised_factory(
            make_spec: Arc<dyn Fn() -> ProcessSpec<Self> + Send + Sync>,
            thread_pool: Arc<ThreadTierPool>,
            scope: VmScopeId,
        ) -> ChildFactory {
            crate::process_tier::async_supervised_factory(make_spec, thread_pool, scope)
        }
    }

    impl Sealed for crate::home::Thread {
        fn supervised_factory(
            make_spec: Arc<dyn Fn() -> ProcessSpec<Self> + Send + Sync>,
            thread_pool: Arc<ThreadTierPool>,
            scope: VmScopeId,
        ) -> ChildFactory {
            crate::process_tier::thread_supervised_factory(make_spec, thread_pool, scope)
        }
    }

    impl Sealed for crate::home::Fiber {
        fn supervised_factory(
            make_spec: Arc<dyn Fn() -> ProcessSpec<Self> + Send + Sync>,
            thread_pool: Arc<ThreadTierPool>,
            scope: VmScopeId,
        ) -> ChildFactory {
            crate::process_tier::fiber_supervised_factory(make_spec, thread_pool, scope)
        }
    }
}

/// A supported execution home for a [`ProcessSpec`].
///
/// This trait is sealed and implemented by the async-task, bounded-thread, and
/// scheduler-fiber homes. Constructors infer the home for ordinary code. Name
/// this bound only when a generic helper accepts more than one kind of process
/// spec; applications cannot add execution homes by implementing it.
pub trait ProcessHome: sealed_process_home::Sealed + Sized + 'static {
    #[doc(hidden)]
    fn spawn_leased<'a>(
        node: &'a Node,
        spec: ProcessSpec<Self>,
    ) -> Pin<Box<dyn Future<Output = Result<ChildReceipt, SpawnError>> + Send + 'a>>;

    #[doc(hidden)]
    fn spawn_leased_blocking(
        node: &Node,
        spec: ProcessSpec<Self>,
    ) -> Result<ChildReceipt, SpawnError>;
}

pub(crate) fn supervised_process_factory<H: ProcessHome>(
    make_spec: Arc<dyn Fn() -> ProcessSpec<H> + Send + Sync>,
    thread_pool: Arc<ThreadTierPool>,
    scope: VmScopeId,
) -> ChildFactory {
    <H as sealed_process_home::Sealed>::supervised_factory(make_spec, thread_pool, scope)
}

impl Node {
    pub(crate) fn assemble(
        eval: EvalHandle,
        query: QueryHandle,
        spawn_child: dreamvm_sched::ChildRequestSender,
        atom_table: Arc<dreamvm_atom_table::AtomTable>,
        thread_pool: Arc<ThreadTierPool>,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Self {
        Self {
            eval,
            query,
            spawn_child: Arc::new(ChildSpawnLane::External(spawn_child)),
            atom_table,
            thread_pool,
            runtime,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn assemble_resident(
        runtime: &ResidentRuntime,
        thread_pool: Arc<ThreadTierPool>,
    ) -> Self {
        Self {
            eval: runtime.eval_handle(),
            query: runtime.query_handle(),
            spawn_child: Arc::new(ChildSpawnLane::Resident(runtime.child_spawner())),
            atom_table: runtime.atom_table(),
            thread_pool,
            runtime: runtime.runtime_handle(),
        }
    }

    fn runtime_handle(&self) -> Result<tokio::runtime::Handle, SpawnError> {
        self.runtime.clone().ok_or(SpawnError::VmStopped)
    }

    pub(crate) fn vm_scope_id(&self) -> VmScopeId {
        VmScopeId(self.eval.vm_identity_domain().clone())
    }

    /// Return this VM's current BEAM node name.
    ///
    /// An ordinary local VM reports `nonode@nohost`. When embedded
    /// distribution is configured, the handle reports the canonical name as
    /// soon as startup completes. The returned [`NodeName`] is an inexpensive,
    /// owned clone and remains valid after the VM stops.
    #[must_use]
    pub fn name(&self) -> NodeName {
        self.eval.live_node()
    }

    /// Create or look up a dynamic atom in this VM.
    ///
    /// Use [`Atom::known`] for fixed protocol names. This method is for names
    /// discovered at runtime: it applies this VM's atom limit and reserves the
    /// process-wide immediate-term identity before returning the canonical
    /// atom. As with other `Node` operations, a call racing with shutdown may
    /// finish if the VM was still accepting external work when the call began.
    /// Once that ingress closes, this method rejects the call without touching
    /// the atom table.
    ///
    /// # Errors
    ///
    /// Returns [`AtomInternError::VmStopped`] after the VM stops accepting
    /// external work. [`AtomInternError::Rejected`] retains the typed
    /// [`dreamvm_atom_table::AtomTableError`] when the name exceeds BEAM's
    /// 255-character limit, this VM has reached its configured atom limit, or
    /// all process-wide immediate atom identities are occupied.
    pub fn intern_atom(&self, name: &str) -> Result<Atom, AtomInternError> {
        if self.eval.vm_ingress_is_closed() {
            return Err(AtomInternError::VmStopped);
        }
        self.atom_table
            .intern(name)
            .map(|index| index.atom().clone())
            .map_err(AtomInternError::from)
    }

    /// Mint a fresh BEAM reference owned by this VM.
    ///
    /// The returned [`DreamRef`] retains this VM's identity provenance and can
    /// be cloned across tasks or threads. It implements [`Encode`], so pass it
    /// directly to typed send APIs or include it in a typed call request. This
    /// method uses the same process-wide reference counter as monitors, timers,
    /// and `erlang:make_ref/0`.
    ///
    /// # Errors
    ///
    /// Returns [`ReferenceMintError::VmStopped`] after the VM stops accepting
    /// external work or its identity domain reaches terminal teardown. A call
    /// racing shutdown may still succeed while both remain active.
    ///
    /// # Panics
    ///
    /// Panics if the process-wide reference counter is exhausted, or if the
    /// identity domain rejects the canonical ordinary-reference words generated
    /// from that counter. Either condition is an internal identity invariant
    /// failure.
    pub fn make_ref(&self) -> Result<DreamRef, ReferenceMintError> {
        if self.eval.vm_ingress_is_closed() {
            return Err(ReferenceMintError::VmStopped);
        }
        let counter = next_ref_counter();
        let words = ref_counter_words(counter);
        match self.eval.vm_identity_domain().mint_ref(words) {
            Ok(reference) => Ok(reference),
            Err(dreamvm_term::VmIdentityError::Terminal) => Err(ReferenceMintError::VmStopped),
            Err(error) => panic!("canonical fresh reference rejected: {error}"),
        }
    }

    /// Read node-wide process memory totals.
    ///
    /// These totals cover VM-managed process heaps and mailbox lengths. They do
    /// not include Rust allocations, ETS storage, or binary carrier memory.
    ///
    /// # Errors
    ///
    /// Returns [`IntrospectionError::VmStopped`] if the VM stops accepting
    /// external work before the scheduler answers; that is the only failure
    /// this read can produce.
    ///
    /// # Cancellation
    ///
    /// Dropping the future only abandons the snapshot; it does not change
    /// process or VM state.
    pub async fn memory_stats(
        &self,
    ) -> Result<dreamvm_bif_traits::MemoryStats, IntrospectionError> {
        self.query
            .memory()
            .await
            .map_err(|_| IntrospectionError::VmStopped)
    }

    /// Blocking counterpart to [`Self::memory_stats`].
    ///
    /// # Errors
    ///
    /// Returns the same [`IntrospectionError`] variant as
    /// [`Self::memory_stats`].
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
                .map_err(|_| IntrospectionError::VmStopped)
        })
    }

    /// Bind a canonical pid to this node's routing scope.
    ///
    /// This does not look up the pid or check whether its process is alive or
    /// reachable. It explicitly imports the raw pid into this node's identity
    /// domain so calls and sends are routed through this `Node`. It does not
    /// mint the live-generation proof required by
    /// [`ProcessSpec::link_to_parent`]. Spawn APIs return an already-scoped
    /// [`ProcessHandle`], so ordinary code does not need this method.
    ///
    /// A pid on another node imports as an external identity. A canonical pid
    /// that names this node's current incarnation must satisfy the VM's local
    /// identity bounds; invalid current-local fields return an explicit
    /// classification error instead of being silently downgraded to external.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_term::IdentityClassificationError::Terminal`] if
    /// this VM's identity domain has reached final teardown, and
    /// [`dreamvm_term::IdentityClassificationError::PidNumberOutOfRange`] when
    /// `pid` names this node's current incarnation but its process number
    /// exceeds OTP's internal 28-bit bound.
    pub fn try_assume_pid_scope(
        &self,
        pid: Pid,
    ) -> Result<ProcessHandle, dreamvm_term::IdentityClassificationError> {
        let identity = self.eval.vm_identity_domain().classify_pid(pid, None)?;
        Ok(self.scope_identity(identity))
    }

    pub(crate) fn scope_identity(&self, identity: DreamPid) -> ProcessHandle {
        ProcessHandle {
            node: self.clone(),
            identity,
            link_witness: None,
        }
    }

    pub(crate) fn scope_ready_claim(
        &self,
        claim: ChildReadyClaim,
    ) -> Result<ProcessHandle, dreamvm_sched::ChildReadyError> {
        let (identity, link_witness) = claim.consume_with_link_witness()?;
        Ok(self.scope_exact_identity(identity, link_witness))
    }

    fn scope_ready_process(&self, ready: ReadyProcess) -> ProcessHandle {
        self.scope_exact_identity(ready.pid, ready.link_witness)
    }

    fn scope_exact_identity(
        &self,
        identity: DreamPid,
        link_witness: ProcessLinkWitness,
    ) -> ProcessHandle {
        ProcessHandle {
            node: self.clone(),
            identity,
            link_witness: Some(Arc::new(link_witness)),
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn reply(
        &self,
        reply_to: ReplyTo,
        value: impl Encode,
    ) -> Result<(), DetachedReplyError> {
        let (target, msg) = into_scoped_reply_parts(reply_to, self.eval.reply_scope(), value)
            .map_err(DetachedReplyError::Scope)?;
        let dest = reply_target_to_send_dest(target, self.eval.vm_identity_domain());
        self.eval
            .send(dest, OffHeapTerm::detach(&msg))
            .await
            .map_err(|_| DetachedReplyError::VmStopped)
    }

    /// Selected counterpart to [`Self::reply`] retaining the complete reply
    /// source until scheduler-local preparation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn reply<T>(&self, reply_to: ReplyTo, value: T) -> Result<(), DetachedReplyError>
    where
        T: Encode + Send + 'static,
    {
        let (target, source) =
            into_scoped_node_reply_source(reply_to, self.eval.reply_scope(), value).map_err(
                |failure| {
                    let dreamvm_messaging::SelectedNodeReplySourceFailure {
                        capability,
                        value,
                        error,
                    } = failure;
                    drop((capability, value));
                    DetachedReplyError::Scope(error)
                },
            )?;
        let dest = reply_target_to_send_dest(target, self.eval.vm_identity_domain());
        self.eval
            .send(dest, SelectedHostSendSource::from_reply_source(source))
            .await
            .map_err(|_| DetachedReplyError::VmStopped)
    }

    /// Blocking counterpart to [`Self::reply`]. It waits for VM ingress
    /// capacity and returns once the reply is queued.
    ///
    /// # Errors
    ///
    /// Returns the same [`DetachedReplyError`] variants as [`Self::reply`]:
    /// [`DetachedReplyError::Scope`] when `reply_to` was parsed from a raw
    /// term or belongs to another VM, and [`DetachedReplyError::VmStopped`]
    /// if the VM stops accepting external work before the reply is queued.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn reply_blocking(
        &self,
        reply_to: ReplyTo,
        value: impl Encode,
    ) -> Result<(), DetachedReplyError> {
        crate::blocking::run(|| {
            let (target, msg) = into_scoped_reply_parts(reply_to, self.eval.reply_scope(), value)
                .map_err(DetachedReplyError::Scope)?;
            let dest = reply_target_to_send_dest(target, self.eval.vm_identity_domain());
            self.eval
                .send_blocking(dest, OffHeapTerm::detach(&msg))
                .map_err(|_| DetachedReplyError::VmStopped)
        })
    }

    /// Selected blocking counterpart to [`Self::reply`].
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn reply_blocking<T>(&self, reply_to: ReplyTo, value: T) -> Result<(), DetachedReplyError>
    where
        T: Encode + Send + 'static,
    {
        crate::blocking::run(|| {
            let (target, source) =
                into_scoped_node_reply_source(reply_to, self.eval.reply_scope(), value).map_err(
                    |failure| {
                        let dreamvm_messaging::SelectedNodeReplySourceFailure {
                            capability,
                            value,
                            error,
                        } = failure;
                        drop((capability, value));
                        DetachedReplyError::Scope(error)
                    },
                )?;
            let dest = reply_target_to_send_dest(target, self.eval.vm_identity_domain());
            self.eval
                .send_blocking(dest, SelectedHostSendSource::from_reply_source(source))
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
    /// # Errors
    ///
    /// Returns [`EvalError::InvalidModuleName`] or
    /// [`EvalError::InvalidFunctionName`] when `module` or `function` cannot
    /// parse as a BEAM atom. Returns [`EvalError::VmStopped`] if the VM stops
    /// accepting external work, [`EvalError::Timeout`] once `timeout`
    /// elapses, and [`EvalError::Raised`] when the target raises. Returns
    /// [`EvalError::InvalidReply`] when the runner's reply does not have the
    /// tagged eval-result shape, and [`EvalError::Decode`] when a successful
    /// value does not decode into `T`.
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future unregisters its reply alias and cancels the
    /// transient runner.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    /// Selected owned-source counterpart to [`Self::eval`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub async fn eval<T, A>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError>
    where
        T: Decode,
        A: Encode + Clone + Send + 'static,
    {
        let outcome = self
            .eval_outcome(module, function, encode_args(args), timeout)
            .await?;
        decode_eval_owned(outcome)
    }

    /// Run a pre-built [`Mfa`] and decode the result as `T`.
    ///
    /// Use this form when the target is stored, parsed from configuration, or
    /// shared by several call sites. Its atoms are already canonical, so DREAM
    /// does not parse the module and function again. The MFA's arity must match
    /// `args.len()`.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ArityMismatch`] when `args.len()` does not match
    /// `target.arity`, without dispatching a request. Otherwise returns the
    /// same [`EvalError`] variants as [`Self::eval`], except
    /// [`EvalError::InvalidModuleName`] and [`EvalError::InvalidFunctionName`]
    /// cannot occur here since `target`'s atoms are already canonical.
    ///
    /// # Cancellation
    ///
    /// Has the same cancellation contract as [`Self::eval`]: dropping the
    /// returned future unregisters its reply alias and cancels the transient
    /// runner, including while the request is waiting for ingress capacity.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    /// Selected owned-source counterpart to [`Self::eval_mfa`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub async fn eval_mfa<T, A>(
        &self,
        target: &Mfa,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError>
    where
        T: Decode,
        A: Encode + Clone + Send + 'static,
    {
        validate_mfa_arity(target, args.len())?;
        let outcome = self
            .eval_outcome_atoms(
                target.module.clone(),
                target.function.clone(),
                encode_args(args),
                timeout,
            )
            .await?;
        decode_eval_owned(outcome)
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
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    /// Selected exact-owner counterpart to [`Self::eval_terms`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub async fn eval_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        let args = args
            .into_iter()
            .map(SelectedEncodeSource::from_owned)
            .collect();
        self.eval_outcome(module, function, args, timeout).await
    }

    /// Run a pre-built [`Mfa`] with heterogeneous owned term arguments.
    ///
    /// This combines [`Self::eval_mfa`]'s reusable typed target with
    /// [`Self::eval_terms`]'s open-ended argument and return values.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ArityMismatch`] when `args.len()` does not match
    /// `target.arity`, without dispatching a request. Otherwise preserves the
    /// same [`EvalError`] variants as [`Self::eval_terms`]: the success value
    /// is returned as a detached [`OwnedTerm`], so [`EvalError::Decode`] is
    /// not produced, and `target`'s atoms are already canonical, so
    /// [`EvalError::InvalidModuleName`] / [`EvalError::InvalidFunctionName`]
    /// cannot occur here.
    ///
    /// # Cancellation
    ///
    /// Has the same cancellation contract as [`Self::eval`]: dropping the
    /// returned future unregisters its reply alias and cancels the transient
    /// runner, including while the request is waiting for ingress capacity.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    /// Selected exact-owner counterpart to [`Self::eval_terms_mfa`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub async fn eval_terms_mfa(
        &self,
        target: &Mfa,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        validate_mfa_arity(target, args.len())?;
        let args = args
            .into_iter()
            .map(SelectedEncodeSource::from_owned)
            .collect();
        self.eval_outcome_atoms(
            target.module.clone(),
            target.function.clone(),
            args,
            timeout,
        )
        .await
    }

    /// The eval flow returning the raw success value (not decoded): mint alias,
    /// request and await under one deadline, then decode the tagged eval wire.
    /// Backs both [`Self::eval`] (which then decodes) and the
    /// `{global,_}`/`{via,_,_}` resolver (which inspects the outcome for a pid).
    /// Args are pre-built terms.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    async fn eval_outcome(
        &self,
        module: &str,
        function: &str,
        args: Vec<SelectedEncodeSource>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        let (module, function) = eval_mfa_atoms(module, function)?;
        self.eval_outcome_atoms(module, function, args, timeout)
            .await
    }

    /// Eval after the callable identity has crossed the validation boundary.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    async fn eval_outcome_atoms(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<OffHeapTerm>,
        timeout: Duration,
    ) -> Result<Term, EvalError> {
        let deadline = AsyncDeadline::new(timeout);
        let alias = self.eval.mint_alias().map_err(|_| EvalError::VmStopped)?;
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
            Some(Err(_stopped)) => {
                cancellation.disarm();
                return Err(EvalError::VmStopped);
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
                Err(EvalError::VmStopped)
            }
            None => {
                // The caller owns the timeout: unregister the alias and kill the
                // runner so an abandoned eval does not run forever.
                cancellation.cancel();
                Err(EvalError::Timeout)
            }
        }
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    async fn eval_outcome_atoms(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<SelectedEncodeSource>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        let deadline = AsyncDeadline::new(timeout);
        let alias = self.eval.mint_alias().map_err(|_| EvalError::VmStopped)?;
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
            Some(Err(_stopped)) => {
                cancellation.disarm();
                return Err(EvalError::VmStopped);
            }
            None => {
                cancellation.cancel();
                return Err(EvalError::Timeout);
            }
        }

        match deadline.run(rx).await {
            Some(Ok(completion)) => {
                cancellation.disarm();
                selected_eval_outcome(completion)
            }
            Some(Err(_closed)) => {
                cancellation.cancel();
                Err(EvalError::VmStopped)
            }
            None => {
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
    /// # Errors
    ///
    /// Returns the same [`EvalError`] variants as [`Self::eval`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    /// Selected owned-source counterpart to [`Self::eval_blocking`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub fn eval_blocking<T, A>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError>
    where
        T: Decode,
        A: Encode + Clone + Send + 'static,
    {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            self.eval_blocking_owned_terms(module, function, encode_args(args), deadline)
                .and_then(decode_eval_owned)
        })
    }

    /// Run a pre-built [`Mfa`] synchronously and decode its result.
    ///
    /// This is the blocking counterpart to [`Self::eval_mfa`]. It has the same
    /// runtime-context contract as [`Self::eval_blocking`].
    ///
    /// # Errors
    ///
    /// Returns the same [`EvalError`] variants as [`Self::eval_mfa`].
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub fn eval_mfa_blocking<T: Decode, A: Encode>(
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

    /// Selected owned-source counterpart to [`Self::eval_mfa_blocking`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub fn eval_mfa_blocking<T, A>(
        &self,
        target: &Mfa,
        args: &[A],
        timeout: Duration,
    ) -> Result<T, EvalError>
    where
        T: Decode,
        A: Encode + Clone + Send + 'static,
    {
        crate::blocking::run(|| {
            validate_mfa_arity(target, args.len())?;
            let deadline = BlockingDeadline::new(timeout);
            self.eval_blocking_owned_atoms(
                target.module.clone(),
                target.function.clone(),
                encode_args(args),
                deadline,
            )
            .and_then(decode_eval_owned)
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
    ///
    /// # Errors
    ///
    /// Preserves the same [`EvalError`] variants as [`Self::eval_terms`]: the
    /// success value is returned as a detached [`OwnedTerm`], so
    /// [`EvalError::Decode`] is not produced.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub fn eval_terms_blocking(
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

    /// Selected exact-owner counterpart to [`Self::eval_terms_blocking`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub fn eval_terms_blocking(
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
                .map(SelectedEncodeSource::from_owned)
                .collect();
            self.eval_blocking_owned_terms(module, function, args, deadline)
        })
    }

    /// Evaluate a BEAM function from heterogeneous selected encode sources.
    ///
    /// Each source is sealed and installed by the destination scheduler. The
    /// result remains an exact detached owner for callers that need to inspect
    /// its term shape before choosing a Rust decode type.
    ///
    /// # Errors
    ///
    /// Returns the same [`EvalError`] variants as [`Self::eval_blocking`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub fn eval_selected_sources_blocking(
        &self,
        module: &str,
        function: &str,
        args: Vec<SelectedEncodeSource>,
        timeout: Duration,
    ) -> Result<OwnedTerm, EvalError> {
        crate::blocking::run(|| {
            self.eval_blocking_owned_terms(
                module,
                function,
                args,
                BlockingDeadline::new(timeout),
            )
        })
    }

    /// Run a pre-built [`Mfa`] synchronously with heterogeneous terms.
    ///
    /// This is the blocking counterpart to [`Self::eval_terms_mfa`] and follows
    /// [`Self::eval_blocking`]'s runtime-context contract.
    ///
    /// # Errors
    ///
    /// Returns the same [`EvalError`] variants as [`Self::eval_terms_mfa`].
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub fn eval_terms_mfa_blocking(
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

    /// Selected exact-owner counterpart to [`Self::eval_terms_mfa_blocking`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub fn eval_terms_mfa_blocking(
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
                .map(SelectedEncodeSource::from_owned)
                .collect();
            self.eval_blocking_owned_atoms(
                target.module.clone(),
                target.function.clone(),
                args,
                deadline,
            )
        })
    }

    /// Raw-term implementation for [`Self::compile_and_load_blocking`] and
    /// [`Self::eval_terms_blocking`].
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn eval_blocking_owned_terms(
        &self,
        module: &str,
        function: &str,
        args: Vec<SelectedEncodeSource>,
        deadline: BlockingDeadline,
    ) -> Result<OwnedTerm, EvalError> {
        let (module, function) = eval_mfa_atoms(module, function)?;
        self.eval_blocking_owned_atoms(module, function, args, deadline)
    }

    /// Blocking eval after the callable identity has crossed validation.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    fn eval_blocking_detached_atoms(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<OffHeapTerm>,
        deadline: BlockingDeadline,
    ) -> Result<Term, EvalError> {
        let alias = self.eval.mint_alias().map_err(|_| EvalError::VmStopped)?;
        let mut cancellation = self.eval.cancel_on_drop(alias.clone());
        let (sender, rx) = blocking_completion_channel();
        match deadline.run(self.eval.request(alias, sender, module, function, args)) {
            Some(Ok(())) => {}
            Some(Err(_stopped)) => {
                cancellation.disarm();
                return Err(EvalError::VmStopped);
            }
            None => {
                cancellation.cancel();
                return Err(EvalError::Timeout);
            }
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
                Err(EvalError::VmStopped)
            }
        }
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn eval_blocking_owned_atoms(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<SelectedEncodeSource>,
        deadline: BlockingDeadline,
    ) -> Result<OwnedTerm, EvalError> {
        let alias = self.eval.mint_alias().map_err(|_| EvalError::VmStopped)?;
        let mut cancellation = self.eval.cancel_on_drop(alias.clone());
        let (sender, rx) = blocking_completion_channel();
        match deadline.run(self.eval.request(alias, sender, module, function, args)) {
            Some(Ok(())) => {}
            Some(Err(_stopped)) => {
                cancellation.disarm();
                return Err(EvalError::VmStopped);
            }
            None => {
                cancellation.cancel();
                return Err(EvalError::Timeout);
            }
        }

        match deadline.recv(&rx) {
            Ok(completion) => {
                cancellation.disarm();
                selected_eval_outcome(completion)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                cancellation.cancel();
                Err(EvalError::Timeout)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                cancellation.cancel();
                Err(EvalError::VmStopped)
            }
        }
    }

    /// Run one compiler stage within the remaining compile timeout.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    async fn compile_eval(
        &self,
        stage: CompileStage,
        args: Vec<SelectedEncodeSource>,
        started: tokio::time::Instant,
        timeout: Duration,
    ) -> Result<OwnedTerm, CompileError> {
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
            Ok(result) => result.map_err(|source| CompileError::Eval {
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
    /// the result, and return its canonical module [`Atom`].
    ///
    /// The pipeline is `erl_scan:string/1` -> `erl_parse:parse_form/1` per
    /// form -> `compile:forms/2` -> `erlang:load_module/2`. The VM's code path
    /// must include the OTP `compiler` and `stdlib` modules. `timeout` covers the
    /// complete scan, parse, compile, and load pipeline, including waits for VM
    /// ingress. Once this returns, the module is available to [`Self::eval`] and
    /// BEAM processes. The returned identity comes from the compiler result and
    /// can be moved directly into [`Mfa::new`]; use [`Atom::as_str`] when an
    /// ordinary Rust string slice is needed.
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
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub async fn compile_and_load(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<Atom, CompileError> {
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

    /// Selected exact-owner counterpart to [`Self::compile_and_load`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub async fn compile_and_load(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<Atom, CompileError> {
        let started = tokio::time::Instant::now();
        let chars = src.chars().map(|ch| ch as i64).collect::<Vec<_>>();
        let scanned = self
            .compile_eval(
                CompileStage::Scan,
                vec![SelectedEncodeSource::from_owned(chars)],
                started,
                timeout,
            )
            .await?;
        let tokens = selected_compile_tagged_value(scanned, "ok", 1, CompileReplyKind::Scan)?;
        let form_tokens = selected_compile_form_tokens(tokens)?;

        let mut forms = Vec::new();
        forms
            .try_reserve_exact(form_tokens.len())
            .map_err(|_| CompileError::Eval {
                stage: CompileStage::Parse.label(),
                source: EvalError::EncodingUnavailable,
            })?;
        for tokens in form_tokens {
            let parsed = self
                .compile_eval(
                    CompileStage::Parse,
                    vec![SelectedEncodeSource::from_owned(tokens)],
                    started,
                    timeout,
                )
                .await?;
            forms.push(selected_compile_tagged_value(
                parsed,
                "ok",
                1,
                CompileReplyKind::Parse,
            )?);
        }

        let compiled = self
            .compile_eval(
                CompileStage::Compile,
                vec![
                    SelectedEncodeSource::from_owned(forms),
                    SelectedEncodeSource::from_owned(vec![
                        Atom::known("binary"),
                        Atom::known("return_errors"),
                    ]),
                ],
                started,
                timeout,
            )
            .await?;
        let (module, beam, name) = selected_compile_result(compiled)?;
        let loaded = self
            .compile_eval(
                CompileStage::Load,
                vec![
                    SelectedEncodeSource::from_owned(module),
                    SelectedEncodeSource::from_owned(beam),
                ],
                started,
                timeout,
            )
            .await?;
        selected_validate_loaded_module(loaded, &name)?;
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
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub fn compile_and_load_blocking(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<Atom, CompileError> {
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

    /// Selected exact-owner counterpart to [`Self::compile_and_load_blocking`].
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub fn compile_and_load_blocking(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<Atom, CompileError> {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            let eval = |stage: CompileStage, args: Vec<SelectedEncodeSource>| {
                let (module, function) = stage.mfa();
                self.eval_blocking_owned_terms(module, function, args, deadline)
                    .map_err(|source| CompileError::Eval {
                        stage: stage.label(),
                        source,
                    })
            };

            let chars = src.chars().map(|ch| ch as i64).collect::<Vec<_>>();
            let scanned = eval(
                CompileStage::Scan,
                vec![SelectedEncodeSource::from_owned(chars)],
            )?;
            let tokens = selected_compile_tagged_value(scanned, "ok", 1, CompileReplyKind::Scan)?;
            let form_tokens = selected_compile_form_tokens(tokens)?;
            let mut forms = Vec::new();
            forms
                .try_reserve_exact(form_tokens.len())
                .map_err(|_| CompileError::Eval {
                    stage: CompileStage::Parse.label(),
                    source: EvalError::EncodingUnavailable,
                })?;
            for tokens in form_tokens {
                let parsed = eval(
                    CompileStage::Parse,
                    vec![SelectedEncodeSource::from_owned(tokens)],
                )?;
                forms.push(selected_compile_tagged_value(
                    parsed,
                    "ok",
                    1,
                    CompileReplyKind::Parse,
                )?);
            }
            let compiled = eval(
                CompileStage::Compile,
                vec![
                    SelectedEncodeSource::from_owned(forms),
                    SelectedEncodeSource::from_owned(vec![
                        Atom::known("binary"),
                        Atom::known("return_errors"),
                    ]),
                ],
            )?;
            let (module, beam, name) = selected_compile_result(compiled)?;
            let loaded = eval(
                CompileStage::Load,
                vec![
                    SelectedEncodeSource::from_owned(module),
                    SelectedEncodeSource::from_owned(beam),
                ],
            )?;
            selected_validate_loaded_module(loaded, &name)?;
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
    ///
    /// # Errors
    ///
    /// Returns [`CallError::Resolve`] when a `global` or `via` destination's
    /// registry lookup fails or returns a non-pid, and
    /// [`CallError::Destination`] when `to` is a process handle from another
    /// VM. Returns [`CallError::VmStopped`] if the VM stops accepting
    /// external work, [`CallError::Timeout`] once `timeout` elapses,
    /// [`CallError::ServerDown`] with the exact BEAM monitor reason if the
    /// resolved server exits before replying, [`CallError::InvalidReply`]
    /// when the reply is not the `{Tag, Reply}` gen-call shape, and
    /// [`CallError::Decode`] when a shaped reply does not decode into
    /// `R::Reply`.
    pub async fn call<R: Request + Send + 'static>(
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
            .map_err(call_resolution_error)?;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let request = encode_owned_to_term(req);
        #[cfg(feature = "term-heap-kernel-migration")]
        let request = req;
        self.dispatch_call(dest, request, deadline).await
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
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
            .map_err(call_resolution_error)?;
        let request = req.borrow().raw().clone();
        self.dispatch_call(dest, request, deadline).await
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch_call<T: Decode>(
        &self,
        dest: SendDest,
        req: Term,
        deadline: AsyncDeadline,
    ) -> impl Future<Output = Result<T, CallError>> + Send {
        let eval = self.eval.clone();
        let prepared = eval
            .mint_alias()
            .map_err(|_| CallError::VmStopped)
            .map(|alias| {
                let cancellation = eval.cancel_on_drop(alias.clone());
                let envelope =
                    OffHeapTerm::detach(&build_gen_call_envelope(eval.caller(), &alias, req));
                let (sender, rx) = monitored_completion_channel();
                (alias, cancellation, envelope, sender, rx)
            });
        async move {
            let (alias, mut cancellation, envelope, sender, rx) = prepared?;
            match deadline
                .run(eval.request_call(alias.clone(), sender, dest, envelope))
                .await
            {
                Some(Ok(())) => {}
                Some(Err(_stopped)) => {
                    cancellation.disarm();
                    return Err(CallError::VmStopped);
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
                    Err(CallError::VmStopped)
                }
                None => {
                    cancellation.cancel();
                    Err(CallError::Timeout)
                }
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn dispatch_call<T: Decode, R: Encode + Send + 'static>(
        &self,
        dest: SendDest,
        req: R,
        deadline: AsyncDeadline,
    ) -> impl Future<Output = Result<T, CallError>> + Send {
        let eval = self.eval.clone();
        let prepared = eval
            .mint_alias()
            .map_err(|_| CallError::VmStopped)
            .and_then(|alias| {
                let envelope = build_selected_gen_call_envelope(eval.caller(), &alias, req)?;
                let cancellation = eval.cancel_on_drop(alias.clone());
                let (sender, rx) = monitored_completion_channel();
                Ok((alias, cancellation, envelope, sender, rx))
            });
        async move {
            let (alias, mut cancellation, envelope, sender, rx) = prepared?;
            match deadline
                .run(eval.request_call(alias.clone(), sender, dest, envelope))
                .await
            {
                Some(Ok(())) => {}
                Some(Err(_stopped)) => {
                    cancellation.disarm();
                    return Err(CallError::VmStopped);
                }
                None => {
                    cancellation.cancel();
                    return Err(CallError::Timeout);
                }
            }

            match deadline.run(rx).await {
                Some(Ok(Ok(reply))) => {
                    cancellation.disarm();
                    decode_selected_call_reply::<T>(reply)
                }
                Some(Ok(Err(reason))) => {
                    cancellation.disarm();
                    Err(CallError::ServerDown(reason))
                }
                Some(Err(_closed)) => {
                    cancellation.cancel();
                    Err(CallError::VmStopped)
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
    /// One deadline covers destination resolution, request construction,
    /// VM ingress, and the reply wait. A timeout unregisters the
    /// reply alias, so a late reply is dropped. Local and remote targets use the
    /// same monitored `ServerDown` contract as [`Self::call`].
    ///
    /// # Errors
    ///
    /// Returns the same [`CallError`] variants as [`Self::call`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn call_blocking<R: Request + Send + 'static>(
        &self,
        to: impl IntoNodeDest,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            let dest = self
                .resolve_dest_blocking(to.into_node_dest(), deadline)
                .map_err(call_resolution_error)?;
            let alias = self.eval.mint_alias().map_err(|_| CallError::VmStopped)?;
            let mut cancellation = self.eval.cancel_on_drop(alias.clone());
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let envelope = OffHeapTerm::detach(&build_gen_call_envelope(
                self.eval.caller(),
                &alias,
                encode_owned_to_term(req),
            ));
            #[cfg(feature = "term-heap-kernel-migration")]
            let envelope = build_selected_gen_call_envelope(self.eval.caller(), &alias, req)?;
            let (sender, rx) = blocking_monitored_completion_channel();
            match deadline.run(self.eval.request_call(alias, sender, dest, envelope)) {
                Some(Ok(())) => {}
                Some(Err(_stopped)) => {
                    cancellation.disarm();
                    return Err(CallError::VmStopped);
                }
                None => {
                    cancellation.cancel();
                    return Err(CallError::Timeout);
                }
            }

            match deadline.recv(&rx) {
                Ok(Ok(reply)) => {
                    cancellation.disarm();
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        decode_call_reply::<R::Reply>(reply.as_term())
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        decode_selected_call_reply::<R::Reply>(reply)
                    }
                }
                Ok(Err(reason)) => {
                    cancellation.disarm();
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        Err(CallError::ServerDown(OwnedTerm::from_raw(reason.as_term())))
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        Err(CallError::ServerDown(reason))
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    cancellation.cancel();
                    Err(CallError::Timeout)
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    cancellation.cancel();
                    Err(CallError::VmStopped)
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
    pub async fn multi_call<R: Request + Send + Sync + 'static>(
        &self,
        dests: impl IntoIterator<Item = impl IntoNodeDest>,
        req: R,
        timeout: Duration,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        let deadline = AsyncDeadline::new(timeout);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let req = Arc::new(OwnedTerm::encode_owned(req));
        #[cfg(feature = "term-heap-kernel-migration")]
        let req = Arc::new(req);
        let calls = dests.into_iter().map(|dest| {
            let dest = dest.into_node_dest();
            let req = Arc::clone(&req);
            async move {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let result = self
                    .call_encoded::<R::Reply>(dest.clone(), req, deadline)
                    .await;
                #[cfg(feature = "term-heap-kernel-migration")]
                let result = match self
                    .resolve_dest(dest.clone(), deadline.remaining())
                    .await
                    .map_err(call_resolution_error)
                {
                    Ok(resolved) => {
                        self.dispatch_call::<R::Reply, _>(
                            resolved,
                            SelectedSharedEncode(req),
                            deadline,
                        )
                        .await
                    }
                    Err(error) => Err(error),
                };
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
    /// Runtime-free, mirroring `call_blocking`: it waits for ingress capacity,
    /// then gathers indexed completions through one channel against one
    /// deadline (the VM drives each reply from its own thread). Global and
    /// `via` lookup runs through the blocking BEAM runner and spends that same
    /// deadline. A destination that does not reply or whose lookup or call
    /// fails returns its full [`CallError`] in the corresponding outcome. Once
    /// the method returns, each unfinished reply alias has been unregistered
    /// and a late reply is discarded. Completed reply aliases finish normally
    /// and are not cancelled.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn multi_call_blocking<R: Request + Send + Sync + 'static>(
        &self,
        dests: impl IntoIterator<Item = impl IntoNodeDest>,
        req: R,
        timeout: Duration,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        crate::blocking::run(|| self.multi_call_blocking_inner(dests, req, timeout))
    }

    fn multi_call_blocking_inner<R: Request + Send + Sync + 'static>(
        &self,
        dests: impl IntoIterator<Item = impl IntoNodeDest>,
        req: R,
        timeout: Duration,
    ) -> Vec<MultiCallOutcome<R::Reply>> {
        let deadline = BlockingDeadline::new(timeout);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let req = OwnedTerm::encode_owned(req);
        #[cfg(feature = "term-heap-kernel-migration")]
        let req = Arc::new(req);
        let mut outcomes: Vec<MultiCallSlot<R::Reply>> = dests
            .into_iter()
            .map(|destination| MultiCallSlot {
                destination: destination.into_node_dest(),
                result: None,
            })
            .collect();

        let (completion_tx, completion_rx) =
            std::sync::mpsc::channel::<(usize, MonitoredCompletion)>();
        let mut cancellations = Vec::with_capacity(outcomes.len());
        cancellations.resize_with(outcomes.len(), || None);
        let mut pending = 0usize;

        // Scatter: sync-resolve and admit each call under the shared deadline.
        // Every completion carries its input index into one gather channel.
        for (index, slot) in outcomes.iter_mut().enumerate() {
            if deadline.expired() {
                slot.result = Some(Err(CallError::Timeout));
                continue;
            }
            let send_dest = match self.resolve_dest_blocking(slot.destination.clone(), deadline) {
                Ok(send_dest) => send_dest,
                Err(error) => {
                    slot.result = Some(Err(call_resolution_error(error)));
                    continue;
                }
            };
            let alias = match self.eval.mint_alias() {
                Ok(alias) => alias,
                Err(_) => {
                    slot.result = Some(Err(CallError::VmStopped));
                    continue;
                }
            };
            let mut cancellation = self.eval.cancel_on_drop(alias.clone());
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let envelope = OffHeapTerm::detach(&build_gen_call_envelope(
                self.eval.caller(),
                &alias,
                req.borrow().raw().clone(),
            ));
            #[cfg(feature = "term-heap-kernel-migration")]
            let envelope = match build_selected_gen_call_envelope(
                self.eval.caller(),
                &alias,
                SelectedSharedEncode(Arc::clone(&req)),
            ) {
                Ok(envelope) => envelope,
                Err(error) => {
                    cancellation.disarm();
                    slot.result = Some(Err(error));
                    continue;
                }
            };
            let indexed_tx = completion_tx.clone();
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let sender = CompletionSender::new_monitored(move |completion| {
                let _ = indexed_tx.send((index, completion));
            });
            #[cfg(feature = "term-heap-kernel-migration")]
            let sender = CompletionSender::new_monitored_owned(move |completion| {
                let _ = indexed_tx.send((index, completion));
            });
            match deadline.run(self.eval.request_call(alias, sender, send_dest, envelope)) {
                Some(Ok(())) => {
                    cancellations[index] = Some(cancellation);
                    pending += 1;
                }
                Some(Err(_stopped)) => {
                    cancellation.disarm();
                    slot.result = Some(Err(CallError::VmStopped));
                }
                None => {
                    cancellation.cancel();
                    slot.result = Some(Err(CallError::Timeout));
                }
            }
        }
        drop(completion_tx);

        // Gather: each terminal completion is O(1), regardless of fan-out.
        while pending > 0 {
            match deadline.recv(&completion_rx) {
                Ok((index, completion)) => {
                    let Some(mut cancellation) = cancellations[index].take() else {
                        continue;
                    };
                    cancellation.disarm();
                    outcomes[index].result = Some(match completion {
                        Ok(term) => {
                            #[cfg(not(feature = "term-heap-kernel-migration"))]
                            {
                                decode_call_reply::<R::Reply>(term.as_term())
                            }
                            #[cfg(feature = "term-heap-kernel-migration")]
                            {
                                decode_selected_call_reply::<R::Reply>(term)
                            }
                        }
                        Err(reason) => {
                            #[cfg(not(feature = "term-heap-kernel-migration"))]
                            {
                                Err(CallError::ServerDown(OwnedTerm::from_raw(reason.as_term())))
                            }
                            #[cfg(feature = "term-heap-kernel-migration")]
                            {
                                Err(CallError::ServerDown(reason))
                            }
                        }
                    });
                    pending -= 1;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    for (index, cancellation) in cancellations.iter_mut().enumerate() {
                        if let Some(mut cancellation) = cancellation.take() {
                            cancellation.cancel();
                            outcomes[index].result = Some(Err(CallError::Timeout));
                        }
                    }
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    for (index, cancellation) in cancellations.iter_mut().enumerate() {
                        if let Some(mut cancellation) = cancellation.take() {
                            cancellation.cancel();
                            outcomes[index].result = Some(Err(CallError::VmStopped));
                        }
                    }
                    break;
                }
            }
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
    /// `{via, _, _}` dests are resolved via `Mod:whereis_name` eval with a
    /// five-second lookup bound. That bound does not cover the later wait for
    /// VM ingress capacity.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::Resolve`] when a `global` or `via` destination's
    /// registry lookup fails or returns a non-pid, and
    /// [`SendError::Destination`] when `to` is a process handle from another
    /// VM. Returns [`SendError::VmStopped`] if the VM stops accepting
    /// external work before the send is queued, and [`SendError::Transfer`]
    /// if `msg` encodes an identity that cannot safely enter this VM.
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future before the send is accepted abandons the
    /// operation. Once it returns `Ok(())`, the message is queued and cannot be
    /// recalled.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send(&self, to: impl IntoNodeDest, msg: impl Encode) -> Result<(), SendError> {
        let term = OffHeapTerm::detach(&encode_owned_to_term(msg));
        self.send_encoded(to.into_node_dest(), term).await
    }

    /// Selected counterpart to [`Self::send`] retaining the Rust value until
    /// the scheduler prepares its bounded semantic build plan.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn send<T>(&self, to: impl IntoNodeDest, msg: T) -> Result<(), SendError>
    where
        T: Encode + Send + 'static,
    {
        self.send_source(to.into_node_dest(), SelectedHostSendSource::from_typed(msg))
            .await
    }

    /// Consume and send an already detached term without encoding it again.
    ///
    /// This is the direct path for a value retained across a task, thread, or
    /// suspension. Destination resolution and VM-identity admission are the
    /// same as [`Self::send`]. Same-VM resource and binary owners remain shared;
    /// identities that cannot safely enter this VM return
    /// [`SendError::Transfer`] before the operation is queued.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::Resolve`] when a `global` or `via` destination's
    /// registry lookup fails or returns a non-pid, [`SendError::Destination`]
    /// when `to` is a process handle from another VM,
    /// [`SendError::VmStopped`] if the VM stops accepting external work
    /// before the send is queued, and [`SendError::Transfer`] when `message`
    /// carries an identity that cannot safely enter this VM.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before VM ingress accepts the send abandons it and
    /// drops the consumed message. After `Ok(())`, the VM owns the queued
    /// message and it cannot be recalled.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_owned(
        &self,
        to: impl IntoNodeDest,
        message: OwnedTerm,
    ) -> Result<(), SendError> {
        self.send_encoded(to.into_node_dest(), message.into_off_heap())
            .await
    }

    /// Selected counterpart to [`Self::send_owned`] retaining the immutable
    /// owner as the semantic source's sole owned role.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn send_owned(
        &self,
        to: impl IntoNodeDest,
        message: OwnedTerm,
    ) -> Result<(), SendError> {
        self.send_source(
            to.into_node_dest(),
            SelectedHostSendSource::from_typed(message),
        )
        .await
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    async fn send_encoded(&self, to: NodeDest, term: OffHeapTerm) -> Result<(), SendError> {
        let dest = self
            .resolve_dest(to, Self::RESOLVE_TIMEOUT)
            .await
            .map_err(send_resolution_error)?;
        self.eval
            .send(dest, term)
            .await
            .map_err(send_dispatch_error)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    async fn send_source(
        &self,
        to: NodeDest,
        source: SelectedHostSendSource,
    ) -> Result<(), SendError> {
        let dest = self
            .resolve_dest(to, Self::RESOLVE_TIMEOUT)
            .await
            .map_err(send_resolution_error)?;
        self.eval
            .send(dest, source)
            .await
            .map_err(send_dispatch_error)
    }

    /// Send `msg` synchronously, waiting only for VM ingress capacity. The
    /// message is fire-and-forget once queued.
    ///
    /// Global and `via` names use the same five-second registry lookup bound as
    /// [`Self::send`]. That bound covers only `whereis_name/1`; after lookup,
    /// this method waits normally for VM ingress capacity.
    ///
    /// # Errors
    ///
    /// Returns the same [`SendError`] variants as [`Self::send`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send_blocking(&self, to: impl IntoNodeDest, msg: impl Encode) -> Result<(), SendError> {
        let term = OffHeapTerm::detach(&encode_owned_to_term(msg));
        self.send_encoded_blocking(to.into_node_dest(), term)
    }

    /// Selected blocking counterpart to [`Self::send`].
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_blocking<T>(&self, to: impl IntoNodeDest, msg: T) -> Result<(), SendError>
    where
        T: Encode + Send + 'static,
    {
        self.send_source_blocking(to.into_node_dest(), SelectedHostSendSource::from_typed(msg))
    }

    /// Blocking counterpart to [`Self::send_owned`].
    ///
    /// It consumes the detached owner and waits only for destination
    /// resolution and VM ingress capacity. The message is dropped on `Err`;
    /// after `Ok(())`, it is queued and cannot be recalled.
    ///
    /// # Errors
    ///
    /// Returns the same [`SendError`] variants as [`Self::send_owned`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send_owned_blocking(
        &self,
        to: impl IntoNodeDest,
        message: OwnedTerm,
    ) -> Result<(), SendError> {
        self.send_encoded_blocking(to.into_node_dest(), message.into_off_heap())
    }

    /// Selected blocking counterpart to [`Self::send_owned`].
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_owned_blocking(
        &self,
        to: impl IntoNodeDest,
        message: OwnedTerm,
    ) -> Result<(), SendError> {
        self.send_source_blocking(
            to.into_node_dest(),
            SelectedHostSendSource::from_typed(message),
        )
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn send_encoded_blocking(&self, to: NodeDest, term: OffHeapTerm) -> Result<(), SendError> {
        crate::blocking::run(|| {
            let dest = self
                .resolve_dest_blocking(to, BlockingDeadline::new(Self::RESOLVE_TIMEOUT))
                .map_err(send_resolution_error)?;
            self.eval
                .send_blocking(dest, term)
                .map_err(send_dispatch_error)
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn send_source_blocking(
        &self,
        to: NodeDest,
        source: SelectedHostSendSource,
    ) -> Result<(), SendError> {
        crate::blocking::run(|| {
            let dest = self
                .resolve_dest_blocking(to, BlockingDeadline::new(Self::RESOLVE_TIMEOUT))
                .map_err(send_resolution_error)?;
            self.eval
                .send_blocking(dest, source)
                .map_err(send_dispatch_error)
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
    /// Global and `via` destinations use the same five-second registry lookup
    /// bound as [`Self::send`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SendError`] variants as [`Self::send`]:
    /// [`SendError::Resolve`], [`SendError::Destination`],
    /// [`SendError::VmStopped`], and [`SendError::Transfer`] when `msg`
    /// encodes an identity that cannot safely enter this VM.
    ///
    /// # Cancellation
    ///
    /// Dropping the returned future before the cast is accepted abandons the
    /// operation. Once it returns `Ok(())`, the message is queued and cannot be
    /// recalled.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn cast(&self, to: impl IntoNodeDest, msg: impl Encode) -> Result<(), SendError> {
        let envelope = build_gen_cast_envelope(encode_owned_to_term(msg));
        self.send_encoded(to.into_node_dest(), OffHeapTerm::detach(&envelope))
            .await
    }

    /// Selected counterpart to [`Self::cast`] retaining a typed gen-cast
    /// envelope until scheduler-local plan preparation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn cast<T>(&self, to: impl IntoNodeDest, msg: T) -> Result<(), SendError>
    where
        T: Encode + Send + 'static,
    {
        self.send_source(
            to.into_node_dest(),
            SelectedHostSendSource::from_typed(SelectedGenCastEnvelope { request: msg }),
        )
        .await
    }

    /// Cast `msg` synchronously, waiting only for VM ingress capacity.
    ///
    /// Global and `via` names use the same five-second registry lookup bound as
    /// [`Self::cast`]. That bound covers only `whereis_name/1`; after lookup,
    /// this method waits normally for VM ingress capacity.
    ///
    /// # Errors
    ///
    /// Returns the same [`SendError`] variants as [`Self::cast`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn cast_blocking(&self, to: impl IntoNodeDest, msg: impl Encode) -> Result<(), SendError> {
        let envelope = build_gen_cast_envelope(encode_owned_to_term(msg));
        self.send_encoded_blocking(to.into_node_dest(), OffHeapTerm::detach(&envelope))
    }

    /// Selected blocking counterpart to [`Self::cast`].
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn cast_blocking<T>(&self, to: impl IntoNodeDest, msg: T) -> Result<(), SendError>
    where
        T: Encode + Send + 'static,
    {
        self.send_source_blocking(
            to.into_node_dest(),
            SelectedHostSendSource::from_typed(SelectedGenCastEnvelope { request: msg }),
        )
    }

    /// The default bound on a `{global,_}`/`{via,_,_}` resolver eval for sends
    /// and casts, which carry no timeout of their own.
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
    ) -> Result<SendDest, ResolveDestError> {
        #[cfg(not(feature = "beam"))]
        let _ = timeout;
        match dest.0 {
            NodeDestRepr::Process(handle) => {
                if !handle.belongs_to(self) {
                    return Err(ResolveDestError::Destination(
                        NodeDestError::ForeignProcessHandle {
                            pid: handle.into_erly_pid(),
                        },
                    ));
                }
                Ok(pid_to_send_dest(
                    handle.identity,
                    self.eval.vm_identity_domain(),
                ))
            }
            NodeDestRepr::LocalName(name) => Ok(SendDest::LocalName(name)),
            #[cfg(feature = "beam")]
            NodeDestRepr::NameOnNode(name, node) => Ok(name_to_send_dest(
                name,
                node,
                &self.eval.node(),
                &self.name(),
            )),
            #[cfg(feature = "beam")]
            NodeDestRepr::Global(name) => {
                self.resolve_whereis(Atom::known("global"), &name, timeout)
                    .await
            }
            #[cfg(feature = "beam")]
            NodeDestRepr::Via(module, name) => self.resolve_whereis(module, &name, timeout).await,
        }
    }

    fn resolve_dest_blocking(
        &self,
        dest: NodeDest,
        _deadline: BlockingDeadline,
    ) -> Result<SendDest, ResolveDestError> {
        match dest.0 {
            NodeDestRepr::Process(handle) => {
                if !handle.belongs_to(self) {
                    return Err(ResolveDestError::Destination(
                        NodeDestError::ForeignProcessHandle {
                            pid: handle.into_erly_pid(),
                        },
                    ));
                }
                Ok(pid_to_send_dest(
                    handle.identity,
                    self.eval.vm_identity_domain(),
                ))
            }
            NodeDestRepr::LocalName(name) => Ok(SendDest::LocalName(name)),
            #[cfg(feature = "beam")]
            NodeDestRepr::NameOnNode(name, node) => Ok(name_to_send_dest(
                name,
                node,
                &self.eval.node(),
                &self.name(),
            )),
            #[cfg(feature = "beam")]
            NodeDestRepr::Global(name) => {
                self.resolve_whereis_blocking(Atom::known("global"), &name, _deadline)
            }
            #[cfg(feature = "beam")]
            NodeDestRepr::Via(module, name) => {
                self.resolve_whereis_blocking(module, &name, _deadline)
            }
        }
    }

    /// Eval `module:whereis_name(Name)` and map its pid result by locality.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    async fn resolve_whereis(
        &self,
        module: Atom,
        name: &OwnedTerm,
        timeout: Duration,
    ) -> Result<SendDest, ResolveDestError> {
        let registry = module.clone();
        let outcome = self
            .eval_outcome_atoms(
                module,
                Atom::known("whereis_name"),
                vec![name.clone().into_off_heap()],
                timeout,
            )
            .await
            .map_err(|source| {
                if matches!(source, EvalError::VmStopped) {
                    ResolveDestError::VmStopped
                } else {
                    ResolveDestError::Resolve(ResolveError::Eval {
                        module: registry.clone(),
                        source,
                    })
                }
            })?;
        match outcome.view() {
            ReprView::Pid(pid) => Ok(pid_to_send_dest(
                pid.clone(),
                self.eval.vm_identity_domain(),
            )),
            _ => Err(ResolveDestError::Resolve(ResolveError::NotPid {
                module: registry,
                returned: OwnedTerm::from_raw(&outcome),
            })),
        }
    }

    /// Eval `module:whereis_name(Name)` with one selected semantic name and
    /// decode its result without borrowing a process-resident term.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    async fn resolve_whereis(
        &self,
        module: Atom,
        name: &SelectedSemanticTermDocument,
        timeout: Duration,
    ) -> Result<SendDest, ResolveDestError> {
        let registry = module.clone();
        let outcome = self
            .eval_outcome_atoms(
                module,
                Atom::known("whereis_name"),
                vec![SelectedEncodeSource::from_owned(name.clone())],
                timeout,
            )
            .await
            .map_err(|source| {
                if matches!(source, EvalError::VmStopped) {
                    ResolveDestError::VmStopped
                } else {
                    ResolveDestError::Resolve(ResolveError::Eval {
                        module: registry.clone(),
                        source,
                    })
                }
            })?;
        selected_resolved_pid(registry, outcome, self.eval.vm_identity_domain())
    }

    /// Blocking counterpart to [`Self::resolve_whereis`], sharing the caller's
    /// deadline instead of creating a second timeout window.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    fn resolve_whereis_blocking(
        &self,
        module: Atom,
        name: &OwnedTerm,
        deadline: BlockingDeadline,
    ) -> Result<SendDest, ResolveDestError> {
        let registry = module.clone();
        let outcome = self
            .eval_blocking_detached_atoms(
                module,
                Atom::known("whereis_name"),
                vec![name.clone().into_off_heap()],
                deadline,
            )
            .map_err(|source| {
                if matches!(source, EvalError::VmStopped) {
                    ResolveDestError::VmStopped
                } else {
                    ResolveDestError::Resolve(ResolveError::Eval {
                        module: registry.clone(),
                        source,
                    })
                }
            })?;
        match outcome.view() {
            ReprView::Pid(pid) => Ok(pid_to_send_dest(
                pid.clone(),
                self.eval.vm_identity_domain(),
            )),
            _ => Err(ResolveDestError::Resolve(ResolveError::NotPid {
                module: registry,
                returned: OwnedTerm::from_raw(&outcome),
            })),
        }
    }

    /// Selected blocking counterpart to [`Self::resolve_whereis`], sharing
    /// the caller's deadline and retaining one exact result owner.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn resolve_whereis_blocking(
        &self,
        module: Atom,
        name: &SelectedSemanticTermDocument,
        deadline: BlockingDeadline,
    ) -> Result<SendDest, ResolveDestError> {
        let registry = module.clone();
        let outcome = self
            .eval_blocking_owned_atoms(
                module,
                Atom::known("whereis_name"),
                vec![SelectedEncodeSource::from_owned(name.clone())],
                deadline,
            )
            .map_err(|source| {
                if matches!(source, EvalError::VmStopped) {
                    ResolveDestError::VmStopped
                } else {
                    ResolveDestError::Resolve(ResolveError::Eval {
                        module: registry.clone(),
                        source,
                    })
                }
            })?;
        selected_resolved_pid(registry, outcome, self.eval.vm_identity_domain())
    }

    /// Start a raw or typed Rust service from a reusable specification.
    ///
    /// The specification carries registration, hibernation, construction, and
    /// pending-work policy. The returned handle remains bound to this VM.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError::VmStopped`] if the VM's spawn channel is gone or
    /// closes before replying. Forwards the scheduler's rejection of the spawn
    /// request as [`SpawnError::AlreadyStarted`] when `spec`'s registered name
    /// is already taken, or as [`SpawnError::ThreadPoolSaturated`],
    /// [`SpawnError::ProcessLimitReached`], [`SpawnError::ForeignProcessHandle`],
    /// [`SpawnError::ThreadCreation`], or [`SpawnError::FiberStackAllocation`]
    /// depending on why the scheduler could not create the process; a panic
    /// inside `spec`'s factory surfaces as [`SpawnError::FactoryPanicked`].
    /// After the process starts, returns [`SpawnError::InitInterrupted`] if
    /// its initialization channel closes before reporting,
    /// [`SpawnError::InitTimeout`] if `spec`'s configured init timeout elapses
    /// first, and [`SpawnError::InitFailed`] with the constructor's exact
    /// rejection reason when it declines to start.
    ///
    /// # Cancellation
    ///
    /// Cancelling the future before it returns reaps any service process the
    /// scheduler created for this request.
    pub async fn spawn_service(
        &self,
        spec: crate::ServiceSpec,
    ) -> Result<ProcessHandle, SpawnError> {
        let planned = spec.start(&self.runtime_handle()?);
        let (plan, started_rx) = planned.into_parts();
        let receipt = self.run_child_plan(plan).await?;
        let started = started_rx.await.map_err(|_| SpawnError::InitInterrupted)?;
        let receipt = self.await_service_initialization(receipt, started).await?;
        let claim = receipt
            .finish_ready_claim()
            .await
            .map_err(map_ready_error)?;
        self.scope_ready_claim(claim).map_err(map_ready_error)
    }

    /// Blocking twin of [`Self::spawn_service`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SpawnError`] variants as [`Self::spawn_service`].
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
            let planned = spec.start(&self.runtime_handle()?);
            let (plan, started_rx) = planned.into_parts();
            let receipt = self.run_child_plan_blocking(plan)?;
            let started = started_rx
                .blocking_recv()
                .map_err(|_| SpawnError::InitInterrupted)?;
            let receipt = self.await_service_initialization_blocking(receipt, started)?;
            let claim = receipt
                .finish_ready_claim_blocking()
                .map_err(map_ready_error)?;
            self.scope_ready_claim(claim).map_err(map_ready_error)
        })
    }

    /// Start one already-constructed typed service.
    ///
    /// Unlike [`Self::spawn_service`], this consumes a move-only
    /// [`ServiceStart`](crate::ServiceStart) and cannot be reused for a restart.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError::VmStopped`] if the VM's spawn channel is gone or
    /// closes before replying, [`SpawnError::AlreadyStarted`] when `start`'s
    /// registered name is already taken, [`SpawnError::ProcessLimitReached`]
    /// when the VM has reached its configured process-count limit, and
    /// [`SpawnError::InitFailed`] with the constructor's exact rejection
    /// reason when it declines to start. `start`'s constructor runs
    /// synchronously inside the spawn request, so
    /// [`SpawnError::InitTimeout`] and [`SpawnError::InitInterrupted`] cannot
    /// occur here, and it never touches the OS-thread pool or a fiber's
    /// coroutine stack, so [`SpawnError::ThreadPoolSaturated`],
    /// [`SpawnError::ThreadCreation`], and [`SpawnError::FiberStackAllocation`]
    /// cannot occur either.
    ///
    /// # Cancellation
    ///
    /// Cancelling the future before it returns reaps any service process the
    /// scheduler created for this request.
    pub async fn spawn_service_once(
        &self,
        start: crate::ServiceStart,
    ) -> Result<ProcessHandle, SpawnError> {
        let planned = start.start(&self.runtime_handle()?);
        let (plan, started_rx) = planned.into_parts();
        let receipt = self.run_child_plan(plan).await?;
        let started = started_rx.await.map_err(|_| SpawnError::InitInterrupted)?;
        let receipt = self.await_service_initialization(receipt, started).await?;
        let claim = receipt
            .finish_ready_claim()
            .await
            .map_err(map_ready_error)?;
        self.scope_ready_claim(claim).map_err(map_ready_error)
    }

    /// Blocking twin of [`Self::spawn_service_once`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SpawnError`] variants as [`Self::spawn_service_once`].
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while this call runs.
    pub fn spawn_service_once_blocking(
        &self,
        start: crate::ServiceStart,
    ) -> Result<ProcessHandle, SpawnError> {
        crate::blocking::run(|| {
            let planned = start.start(&self.runtime_handle()?);
            let (plan, started_rx) = planned.into_parts();
            let receipt = self.run_child_plan_blocking(plan)?;
            let started = started_rx
                .blocking_recv()
                .map_err(|_| SpawnError::InitInterrupted)?;
            let receipt = self.await_service_initialization_blocking(receipt, started)?;
            let claim = receipt
                .finish_ready_claim_blocking()
                .map_err(map_ready_error)?;
            self.scope_ready_claim(claim).map_err(map_ready_error)
        })
    }

    /// Spawn an already-constructed typed service as an anonymous process.
    ///
    /// Prefer [`ServiceSpec::typed`](crate::ServiceSpec::typed) for reusable or
    /// supervised state, or [`ServiceStart::typed`](crate::ServiceStart::typed)
    /// when a preconstructed value needs registration or pending-work policy.
    ///
    /// # Errors
    ///
    /// Returns the same [`SpawnError`] variants as [`Self::spawn_service_once`],
    /// which this method wraps.
    ///
    /// # Cancellation
    ///
    /// Cancelling the future before it returns reaps any child the scheduler
    /// created for this request.
    pub async fn spawn_typed_gen_server<T>(&self, service: T) -> Result<ProcessHandle, SpawnError>
    where
        T: TypedGenServer,
    {
        self.spawn_service_once(crate::ServiceStart::typed(service))
            .await
    }

    /// Blocking twin of [`Self::spawn_typed_gen_server`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SpawnError`] variants as
    /// [`Self::spawn_typed_gen_server`].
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
        self.spawn_service_once_blocking(crate::ServiceStart::typed(service))
    }

    async fn run_child_plan(&self, plan: ChildPlan) -> Result<ChildReceipt, SpawnError> {
        let (request, reply) = SpawnChildRequest::new_async(plan);
        self.spawn_child
            .send(request)
            .map_err(|_| SpawnError::VmStopped)?;
        let receipt: PendingChildReceipt = reply
            .await
            .map_err(|_| SpawnError::VmStopped)?
            .map_err(map_gen_server_spawn_error)?;
        receipt.activate().await.map_err(map_ready_error)
    }

    fn run_child_plan_blocking(&self, plan: ChildPlan) -> Result<ChildReceipt, SpawnError> {
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        self.spawn_child
            .send(request)
            .map_err(|_| SpawnError::VmStopped)?;
        let receipt: PendingChildReceipt = reply
            .recv()
            .map_err(|_| SpawnError::VmStopped)?
            .map_err(map_gen_server_spawn_error)?;
        receipt.activate_blocking().map_err(map_ready_error)
    }

    async fn await_service_initialization(
        &self,
        receipt: ChildReceipt,
        started: StartedChild,
    ) -> Result<ChildReceipt, SpawnError> {
        debug_assert_eq!(receipt.pid(), started.pid());
        match started.into_process_initialization() {
            None => Ok(receipt),
            Some((ack, timeout)) => self.await_init_async(receipt, ack, timeout).await,
        }
    }

    fn await_service_initialization_blocking(
        &self,
        receipt: ChildReceipt,
        started: StartedChild,
    ) -> Result<ChildReceipt, SpawnError> {
        debug_assert_eq!(receipt.pid(), started.pid());
        let Some((ack, timeout)) = started.into_process_initialization() else {
            return Ok(receipt);
        };
        let ack = match timeout {
            None => ack
                .blocking_recv()
                .map_err(|_| SpawnError::InitInterrupted)?,
            Some(duration) => match BlockingDeadline::new(duration).run(ack) {
                Some(Ok(ack)) => ack,
                Some(Err(_)) => return Err(SpawnError::InitInterrupted),
                None => return Err(SpawnError::InitTimeout { timeout: duration }),
            },
        };
        match ack {
            InitAck::Ready => Ok(receipt),
            InitAck::Failed {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                reason,
                cleanup,
            } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    if let Some(cleanup) = cleanup {
                        cleanup.wait_blocking();
                    }
                    Err(SpawnError::InitFailed { reason })
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let cleanup = cleanup.ok_or(SpawnError::InitInterrupted)?;
                    let reason = cleanup
                        .wait_reason_blocking()
                        .map_err(|_| SpawnError::InitInterrupted)?;
                    Err(SpawnError::InitFailed { reason })
                }
            }
            InitAck::FactoryPanicked { message, cleanup } => {
                if let Some(cleanup) = cleanup {
                    cleanup.wait_blocking();
                }
                Err(SpawnError::FactoryPanicked { message })
            }
        }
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
    /// # Panics
    ///
    /// Panics if the started supervisor comes back without its dynamic child
    /// control. Every start through this method installs one internally, so
    /// the panic is not reachable through this public API; it guards the
    /// invariant that a returned [`SupervisorHandle`] never exists without
    /// live child control.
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
        let thread_pool = Arc::clone(&self.thread_pool);
        let scope = self.vm_scope_id();
        let planned = spec.plan_top_level_with_thread_pool(
            &self
                .runtime_handle()
                .map_err(|source| SpecError::StartFailed {
                    source: SupervisorStartError::Process { source },
                })?,
            thread_pool,
            scope,
        )?;
        let (plan, started_rx) = planned.into_parts();
        let receipt = self
            .run_child_plan(plan)
            .await
            .map_err(|source| SpecError::StartFailed {
                source: SupervisorStartError::Process { source },
            })?;
        let started = started_rx.await.map_err(|_| SpecError::StartFailed {
            source: SupervisorStartError::Process {
                source: SpawnError::InitInterrupted,
            },
        })?;
        let (pid, control) = started
            .wait_async()
            .await
            .map_err(|source| SpecError::StartFailed { source })?;
        debug_assert_eq!(&pid, receipt.pid());
        let ready_claim =
            receipt
                .finish_ready_claim()
                .await
                .map_err(|error| SpecError::StartFailed {
                    source: SupervisorStartError::Process {
                        source: map_ready_error(error),
                    },
                })?;
        debug_assert_eq!(&pid, ready_claim.pid());
        let process =
            self.scope_ready_claim(ready_claim)
                .map_err(|error| SpecError::StartFailed {
                    source: SupervisorStartError::Process {
                        source: map_ready_error(error),
                    },
                })?;
        Ok(SupervisorHandle {
            process,
            control: control.expect("SupervisorSpec starts install dynamic child control"),
        })
    }

    /// Blocking twin of [`Self::spawn_supervisor`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SpecError`] variants as [`Self::spawn_supervisor`].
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
            let (receipt, control) = self.spawn_supervisor_leased_blocking(spec)?;
            let claim = receipt
                .finish_ready_claim_blocking()
                .map_err(map_ready_error)
                .map_err(|source| SpecError::StartFailed {
                    source: SupervisorStartError::Process { source },
                })?;
            let process = self
                .scope_ready_claim(claim)
                .map_err(map_ready_error)
                .map_err(|source| SpecError::StartFailed {
                    source: SupervisorStartError::Process { source },
                })?;
            Ok(SupervisorHandle { process, control })
        })
    }

    fn spawn_supervisor_leased_blocking(
        &self,
        spec: SupervisorSpec,
    ) -> Result<(ChildReceipt, SupervisorControl), SpecError> {
        spec.validate()?;
        let thread_pool = Arc::clone(&self.thread_pool);
        let scope = self.vm_scope_id();
        let planned = spec.plan_top_level_with_thread_pool(
            &self
                .runtime_handle()
                .map_err(|source| SpecError::StartFailed {
                    source: SupervisorStartError::Process { source },
                })?,
            thread_pool,
            scope,
        )?;
        let (plan, started_rx) = planned.into_parts();
        let receipt =
            self.run_child_plan_blocking(plan)
                .map_err(|source| SpecError::StartFailed {
                    source: SupervisorStartError::Process { source },
                })?;
        let started = started_rx
            .blocking_recv()
            .map_err(|_| SpecError::StartFailed {
                source: SupervisorStartError::Process {
                    source: SpawnError::InitInterrupted,
                },
            })?;
        let (pid, control) = started
            .wait()
            .map_err(|source| SpecError::StartFailed { source })?;
        debug_assert_eq!(&pid, receipt.pid());
        Ok((
            receipt,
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
    /// # Errors
    ///
    /// Returns [`SpawnError::VmStopped`] if the VM's spawn channel is gone or
    /// closes before replying, [`SpawnError::ForeignProcessHandle`] when
    /// `spec`'s link parent belongs to another VM, and
    /// [`SpawnError::UnverifiedProcessHandle`] when it came from a raw PID.
    /// [`SpawnError::LinkParentGone`] means that exact parent stopped after
    /// admission but before the ready link committed. Forwards the scheduler's
    /// rejection of the spawn request as [`SpawnError::AlreadyStarted`] when
    /// `spec`'s registered name is already taken, or
    /// [`SpawnError::ProcessLimitReached`] when the VM has reached its
    /// configured process-count limit; a panic in the process body surfaces
    /// as [`SpawnError::FactoryPanicked`]. [`ProcessSpec::thread`] specs
    /// additionally return [`SpawnError::ThreadPoolSaturated`] when the
    /// bounded OS-thread home has no free admission permit, or
    /// [`SpawnError::ThreadCreation`] when the OS rejects creating the
    /// thread. [`ProcessSpec::fiber`] specs additionally return
    /// [`SpawnError::FiberStackAllocation`] when the OS rejects allocating
    /// the fiber's coroutine stack. After the process starts, returns
    /// [`SpawnError::InitInterrupted`] if its initialization channel closes
    /// before reporting, [`SpawnError::InitTimeout`] if `spec`'s configured
    /// `init_timeout` elapses first, and [`SpawnError::InitFailed`] with the
    /// process body's exact rejection reason when it declines to start.
    ///
    /// # Cancellation
    ///
    /// Cancelling the future while it is queued or waiting for initialization
    /// reaps the unclaimed child.
    pub async fn spawn_process<H: ProcessHome>(
        &self,
        spec: ProcessSpec<H>,
    ) -> Result<ProcessHandle, SpawnError> {
        let receipt = H::spawn_leased(self, spec).await?;
        let claim = receipt
            .finish_ready_claim()
            .await
            .map_err(map_ready_error)?;
        self.scope_ready_claim(claim).map_err(map_ready_error)
    }

    /// Blocking twin of [`Self::spawn_process`].
    ///
    /// # Errors
    ///
    /// Returns the same [`SpawnError`] variants as [`Self::spawn_process`].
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
            let receipt = H::spawn_leased_blocking(self, spec)?;
            let claim = receipt
                .finish_ready_claim_blocking()
                .map_err(map_ready_error)?;
            self.scope_ready_claim(claim).map_err(map_ready_error)
        })
    }

    /// Push a built spawn factory through [`SpawnChildRequest`] and block for
    /// the minted pid (the fast half of a tier spawn: the factory
    /// returns the pid immediately, never blocking on init).
    fn run_process_child_plan_blocking(&self, plan: ChildPlan) -> Result<ChildReceipt, SpawnError> {
        let (request, reply_rx) = SpawnChildRequest::new_blocking(plan);
        self.spawn_child
            .send(request)
            .map_err(|_| SpawnError::VmStopped)?;
        let receipt: PendingChildReceipt = reply_rx
            .recv()
            .map_err(|_| SpawnError::VmStopped)?
            .map_err(map_spawn_error)?;
        receipt.activate_blocking().map_err(map_ready_error)
    }

    async fn run_process_child_plan(&self, plan: ChildPlan) -> Result<ChildReceipt, SpawnError> {
        let (request, reply) = SpawnChildRequest::new_async(plan);
        self.spawn_child
            .send(request)
            .map_err(|_| SpawnError::VmStopped)?;
        let receipt: PendingChildReceipt = reply
            .await
            .map_err(|_| SpawnError::VmStopped)?
            .map_err(map_spawn_error)?;
        receipt.activate().await.map_err(map_ready_error)
    }

    async fn await_init_async(
        &self,
        receipt: ChildReceipt,
        ack_rx: tokio::sync::oneshot::Receiver<InitAck>,
        init_timeout: Option<Duration>,
    ) -> Result<ChildReceipt, SpawnError> {
        let ack = match init_timeout {
            None => ack_rx.await.map_err(|_| SpawnError::InitInterrupted)?,
            Some(duration) => match tokio::time::timeout(duration, ack_rx).await {
                Ok(Ok(ack)) => ack,
                Ok(Err(_)) => return Err(SpawnError::InitInterrupted),
                Err(_) => return Err(SpawnError::InitTimeout { timeout: duration }),
            },
        };
        match ack {
            InitAck::Ready => Ok(receipt),
            InitAck::Failed {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                reason,
                cleanup,
            } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    if let Some(cleanup) = cleanup {
                        cleanup.wait().await;
                    }
                    Err(SpawnError::InitFailed { reason })
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let cleanup = cleanup.ok_or(SpawnError::InitInterrupted)?;
                    let reason = cleanup
                        .wait_reason()
                        .await
                        .map_err(|_| SpawnError::InitInterrupted)?;
                    Err(SpawnError::InitFailed { reason })
                }
            }
            InitAck::FactoryPanicked { message, cleanup } => {
                if let Some(cleanup) = cleanup {
                    cleanup.wait().await;
                }
                Err(SpawnError::FactoryPanicked { message })
            }
        }
    }

    /// Block on the init handshake while retaining cleanup ownership.
    fn await_init_blocking(
        &self,
        receipt: ChildReceipt,
        ack_rx: std::sync::mpsc::Receiver<InitAck>,
        init_timeout: Option<Duration>,
    ) -> Result<ChildReceipt, SpawnError> {
        let ack = match init_timeout {
            None => ack_rx.recv().map_err(|_| SpawnError::InitInterrupted)?,
            Some(dur) => match ack_rx.recv_timeout(dur) {
                Ok(ack) => ack,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(SpawnError::InitTimeout { timeout: dur });
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(SpawnError::InitInterrupted);
                }
            },
        };
        match ack {
            InitAck::Ready => Ok(receipt),
            InitAck::Failed {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                reason,
                cleanup,
            } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    if let Some(cleanup) = cleanup {
                        cleanup.wait_blocking();
                    }
                    Err(SpawnError::InitFailed { reason })
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let cleanup = cleanup.ok_or(SpawnError::InitInterrupted)?;
                    let reason = cleanup
                        .wait_reason_blocking()
                        .map_err(|_| SpawnError::InitInterrupted)?;
                    Err(SpawnError::InitFailed { reason })
                }
            }
            InitAck::FactoryPanicked { message, cleanup } => {
                if let Some(cleanup) = cleanup {
                    cleanup.wait_blocking();
                }
                Err(SpawnError::FactoryPanicked { message })
            }
        }
    }
}

impl ProcessHome for home::AsyncTask {
    fn spawn_leased<'a>(
        node: &'a Node,
        spec: ProcessSpec<Self>,
    ) -> Pin<Box<dyn Future<Output = Result<ChildReceipt, SpawnError>> + Send + 'a>> {
        Box::pin(async move {
            let ProcessSpec {
                registration,
                home,
                link_to_parent,
                trap_exit,
                init_timeout,
                pending_work_limits,
            } = spec;
            let link_to_parent = resolve_link_parent(&node.vm_scope_id(), link_to_parent)?;
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            let plan = async_spawn_factory(
                home.body,
                registration,
                link_to_parent,
                trap_exit,
                AckLatch::new_async(ack_tx),
                pending_work_limits,
            );
            let receipt = node.run_process_child_plan(plan).await?;
            node.await_init_async(receipt, ack_rx, init_timeout).await
        })
    }

    fn spawn_leased_blocking(
        node: &Node,
        spec: ProcessSpec<Self>,
    ) -> Result<ChildReceipt, SpawnError> {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = spec;
        let link_to_parent = resolve_link_parent(&node.vm_scope_id(), link_to_parent)?;
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let plan = async_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            latch,
            pending_work_limits,
        );
        let receipt = node.run_process_child_plan_blocking(plan)?;
        node.await_init_blocking(receipt, ack_rx, init_timeout)
    }
}

impl ProcessHome for home::Thread {
    fn spawn_leased<'a>(
        node: &'a Node,
        spec: ProcessSpec<Self>,
    ) -> Pin<Box<dyn Future<Output = Result<ChildReceipt, SpawnError>> + Send + 'a>> {
        Box::pin(async move {
            let ProcessSpec {
                registration,
                home,
                link_to_parent,
                trap_exit,
                init_timeout,
                pending_work_limits,
            } = spec;
            let link_to_parent = resolve_link_parent(&node.vm_scope_id(), link_to_parent)?;
            let permit =
                node.thread_pool
                    .try_acquire()
                    .ok_or_else(|| SpawnError::ThreadPoolSaturated {
                        ceiling: node.thread_pool.ceiling(),
                    })?;
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            let plan = thread_spawn_factory(
                home.body,
                registration,
                link_to_parent,
                trap_exit,
                AckLatch::new_async(ack_tx),
                permit,
                pending_work_limits,
            );
            let receipt = node.run_process_child_plan(plan).await?;
            node.await_init_async(receipt, ack_rx, init_timeout).await
        })
    }

    fn spawn_leased_blocking(
        node: &Node,
        spec: ProcessSpec<Self>,
    ) -> Result<ChildReceipt, SpawnError> {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = spec;
        let link_to_parent = resolve_link_parent(&node.vm_scope_id(), link_to_parent)?;
        let permit =
            node.thread_pool
                .try_acquire()
                .ok_or_else(|| SpawnError::ThreadPoolSaturated {
                    ceiling: node.thread_pool.ceiling(),
                })?;
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let plan = thread_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            latch,
            permit,
            pending_work_limits,
        );
        let receipt = node.run_process_child_plan_blocking(plan)?;
        node.await_init_blocking(receipt, ack_rx, init_timeout)
    }
}

impl ProcessHome for home::Fiber {
    fn spawn_leased<'a>(
        node: &'a Node,
        spec: ProcessSpec<Self>,
    ) -> Pin<Box<dyn Future<Output = Result<ChildReceipt, SpawnError>> + Send + 'a>> {
        Box::pin(async move {
            let ProcessSpec {
                registration,
                home,
                link_to_parent,
                trap_exit,
                init_timeout,
                pending_work_limits,
            } = spec;
            let link_to_parent = resolve_link_parent(&node.vm_scope_id(), link_to_parent)?;
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            let stack_bytes = home
                .stack_bytes
                .unwrap_or(dreamvm_fiber::DEFAULT_STACK_BYTES);
            let plan = sync_spawn_factory(
                home.body,
                registration,
                link_to_parent,
                trap_exit,
                stack_bytes,
                AckLatch::new_async(ack_tx),
                pending_work_limits,
            )?;
            let receipt = node.run_process_child_plan(plan).await?;
            node.await_init_async(receipt, ack_rx, init_timeout).await
        })
    }

    fn spawn_leased_blocking(
        node: &Node,
        spec: ProcessSpec<Self>,
    ) -> Result<ChildReceipt, SpawnError> {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = spec;
        let link_to_parent = resolve_link_parent(&node.vm_scope_id(), link_to_parent)?;
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<InitAck>();
        let latch = AckLatch::new(ack_tx);
        let stack_bytes = home
            .stack_bytes
            .unwrap_or(dreamvm_fiber::DEFAULT_STACK_BYTES);
        let plan = sync_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            stack_bytes,
            latch,
            pending_work_limits,
        )?;
        let receipt = node.run_process_child_plan_blocking(plan)?;
        node.await_init_blocking(receipt, ack_rx, init_timeout)
    }
}

/// Lower the two reply-capability target forms to the scheduler's routing type.
fn reply_target_to_send_dest(
    target: ReplyTarget,
    identity_domain: &dreamvm_term::VmIdentityDomain,
) -> SendDest {
    match target {
        ReplyTarget::Pid(pid) => pid_to_send_dest(pid, identity_domain),
        ReplyTarget::Alias(alias) => {
            if alias.local_parts(identity_domain).is_some() {
                SendDest::LocalAliasRef { alias_ref: alias }
            } else {
                SendDest::AliasRef { alias_ref: alias }
            }
        }
    }
}

/// Why a Rust service or receive-loop process could not be spawned.
#[derive(Debug)]
pub enum SpawnError {
    /// The VM stopped before the scheduler could complete the spawn request.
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
    /// A service or process body exceeded its configured initialization deadline.
    InitTimeout {
        /// The exact timeout configured on the process specification.
        timeout: Duration,
    },
    /// An accepted startup ended before initialization reported either
    /// readiness or a typed failure.
    InitInterrupted,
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
    /// A PID-imported handle has no live-generation proof for spawn linking.
    UnverifiedProcessHandle {
        /// The canonical pid carried by the address-only handle.
        pid: Pid,
    },
    /// The exact requested link parent stopped before startup committed.
    LinkParentGone,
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
    let error = match error.downcast::<dreamvm_sched::ChildAdmissionError>() {
        Ok(error) => {
            return match *error {
                dreamvm_sched::ChildAdmissionError::ProcessLimit => SpawnError::ProcessLimitReached,
                dreamvm_sched::ChildAdmissionError::VmStopped => SpawnError::VmStopped,
                dreamvm_sched::ChildAdmissionError::Name {
                    name,
                    reason: dreamvm_process::NameRegError::NameAlreadyRegistered,
                    existing: Some(existing),
                } => SpawnError::AlreadyStarted { name, existing },
                dreamvm_sched::ChildAdmissionError::RequesterGone
                | dreamvm_sched::ChildAdmissionError::LinkFailed => SpawnError::LinkParentGone,
                other => SpawnError::Other {
                    source: Box::new(other),
                },
            };
        }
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    return match error.downcast::<GenServerError<dreamvm_node_substrate::SubstrateError>>() {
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
    };
    #[cfg(feature = "term-heap-kernel-migration")]
    SpawnError::Other { source: error }
}

fn map_ready_error(error: dreamvm_sched::ChildReadyError) -> SpawnError {
    match error {
        dreamvm_sched::ChildReadyError::SchedulerGone => SpawnError::VmStopped,
        dreamvm_sched::ChildReadyError::LinkFailed => SpawnError::LinkParentGone,
        dreamvm_sched::ChildReadyError::StaleGeneration
        | dreamvm_sched::ChildReadyError::ActivationFailed
        | dreamvm_sched::ChildReadyError::AdmissionIncomplete
        | dreamvm_sched::ChildReadyError::DeliveryFailed
        | dreamvm_sched::ChildReadyError::StartupTerminated => SpawnError::InitInterrupted,
    }
}

fn map_gen_server_spawn_error(error: ChildSpawnError) -> SpawnError {
    map_spawn_error(error)
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VmStopped => write!(f, "the VM stopped during process startup"),
            Self::AlreadyStarted { name, existing } => {
                let owner = match existing {
                    RegisteredNameOwner::Pid(pid) => format!("process {pid}"),
                    RegisteredNameOwner::Port(port) => format!("port {port:?}"),
                };
                write!(
                    f,
                    "name `{}` is already registered to {owner}; unregister it first \
                     or spawn under a different name",
                    name.as_str()
                )
            }
            Self::InitFailed { reason } => {
                write!(f, "process initialization failed: {reason:?}")
            }
            Self::InitTimeout { timeout } => {
                write!(f, "process initialization exceeded {timeout:?}")
            }
            Self::InitInterrupted => {
                write!(
                    f,
                    "process initialization ended before reporting an outcome"
                )
            }
            Self::ThreadPoolSaturated { ceiling } => {
                write!(
                    f,
                    "the thread process pool is full (ceiling {ceiling}); raise it with \
                     `VmConfig::thread_ceiling`, or use an async process if the work \
                     does not need to block"
                )
            }
            Self::ProcessLimitReached => write!(
                f,
                "the VM process limit has been reached; raise it with \
                 `VmConfig::process_limit`"
            ),
            Self::ForeignProcessHandle { pid } => {
                write!(f, "link parent {pid:?} belongs to another VM")
            }
            Self::UnverifiedProcessHandle { pid } => write!(
                f,
                "link parent {pid:?} is an address-only handle without live-generation proof"
            ),
            Self::LinkParentGone => {
                write!(
                    f,
                    "the exact link parent stopped before process startup committed"
                )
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
            | Self::InitInterrupted
            | Self::ThreadPoolSaturated { .. }
            | Self::ProcessLimitReached
            | Self::ForeignProcessHandle { .. }
            | Self::UnverifiedProcessHandle { .. }
            | Self::LinkParentGone
            | Self::FactoryPanicked { .. } => None,
        }
    }
}

/// Why a `{global, _}` or `{via, _, _}` destination could not be resolved.
///
/// Native-only runtimes do not perform these lookups, but the type remains
/// available so call and send error matching is unchanged when Cargo unifies
/// the additive `beam` feature.
#[derive(Debug)]
pub enum ResolveError {
    /// Calling the destination registry's `whereis_name/1` failed.
    Eval {
        /// Canonical registry module (`global` or the requested `via` module).
        module: Atom,
        /// The eval failure.
        source: EvalError,
    },
    /// The registry returned a value other than a pid.
    NotPid {
        /// Canonical registry module (`global` or the requested `via` module).
        module: Atom,
        /// The complete value returned by the registry.
        returned: OwnedTerm,
    },
    /// Selected result projection or capacity preparation failed before the
    /// registry result could be classified.
    #[cfg(feature = "term-heap-kernel-migration")]
    ResultUnavailable {
        /// Canonical registry module (`global` or the requested `via` module).
        module: Atom,
        /// The exact unconsumed registry result.
        returned: OwnedTerm,
    },
    /// The successfully decoded selected registry result raised an incident
    /// while its final owner was retired.
    #[cfg(feature = "term-heap-kernel-migration")]
    ResultRetirementIncident {
        /// Canonical registry module (`global` or the requested `via` module).
        module: Atom,
    },
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eval { module, source } => {
                write!(f, "{module}:whereis_name/1 failed: {source}")
            }
            Self::NotPid { module, returned } => {
                write!(
                    f,
                    "{module}:whereis_name/1 returned {returned:?}, not a pid"
                )
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResultUnavailable { module, returned } => {
                write!(
                    f,
                    "{module}:whereis_name/1 result {returned:?} could not be projected"
                )
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResultRetirementIncident { module } => write!(
                f,
                "{module}:whereis_name/1 result owner raised a retirement incident"
            ),
        }
    }
}

impl std::error::Error for ResolveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Eval { source, .. } => Some(source),
            Self::NotPid { .. } => None,
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResultUnavailable { .. } | Self::ResultRetirementIncident { .. } => None,
        }
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
const SELECTED_RESOLVE_PID_SLICE_WORK: usize = 256;
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
const SELECTED_RESOLVE_PID_MAX_WORK: usize = 16 * 1024 * 1024;

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_resolved_pid(
    module: Atom,
    outcome: OwnedTerm,
    identity_domain: &dreamvm_term::VmIdentityDomain,
) -> Result<SendDest, ResolveDestError> {
    let mut session = OwnedDecodeSession::<DreamPid>::new(outcome);
    let mut work_remaining = SELECTED_RESOLVE_PID_MAX_WORK;
    loop {
        if work_remaining == 0 {
            return Err(ResolveDestError::Resolve(ResolveError::ResultUnavailable {
                module,
                returned: session.into_source(),
            }));
        }
        match session.resume(SELECTED_RESOLVE_PID_SLICE_WORK.min(work_remaining)) {
            OwnedDecodeProgress::Pending {
                session: pending,
                work_charged,
            } => {
                if work_charged == 0 {
                    return Err(ResolveDestError::Resolve(ResolveError::ResultUnavailable {
                        module,
                        returned: pending.into_source(),
                    }));
                }
                work_remaining = work_remaining.saturating_sub(work_charged);
                session = pending;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                work_charged,
            } => {
                work_remaining = work_remaining.saturating_sub(work_charged);
                session = match pending.reserve_cursor_capacity(required) {
                    Ok(session) => session,
                    Err(failure) => {
                        return Err(ResolveDestError::Resolve(ResolveError::ResultUnavailable {
                            module,
                            returned: failure.session.into_source(),
                        }));
                    }
                };
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending, ..
            } => {
                return Err(ResolveDestError::Resolve(ResolveError::ResultUnavailable {
                    module,
                    returned: pending.into_source(),
                }));
            }
            OwnedDecodeProgress::Ready { source, value, .. } => {
                if SelectedSemanticTermDocumentSource::from_owned(source)
                    .retire()
                    .is_err()
                {
                    return Err(ResolveDestError::Resolve(
                        ResolveError::ResultRetirementIncident { module },
                    ));
                }
                return Ok(pid_to_send_dest(value, identity_domain));
            }
            OwnedDecodeProgress::Failed {
                source,
                rejection: OwnedDecodeRejection::Typed(_),
                ..
            } => {
                return Err(ResolveDestError::Resolve(ResolveError::NotPid {
                    module,
                    returned: source,
                }));
            }
            OwnedDecodeProgress::Failed { source, .. } => {
                return Err(ResolveDestError::Resolve(ResolveError::ResultUnavailable {
                    module,
                    returned: source,
                }));
            }
        }
    }
}

enum ResolveDestError {
    #[cfg(feature = "beam")]
    VmStopped,
    #[cfg(feature = "beam")]
    Resolve(ResolveError),
    Destination(NodeDestError),
}

fn call_resolution_error(error: ResolveDestError) -> CallError {
    match error {
        #[cfg(feature = "beam")]
        ResolveDestError::VmStopped => CallError::VmStopped,
        #[cfg(feature = "beam")]
        ResolveDestError::Resolve(error) => CallError::Resolve(error),
        ResolveDestError::Destination(error) => CallError::Destination(error),
    }
}

fn send_resolution_error(error: ResolveDestError) -> SendError {
    match error {
        #[cfg(feature = "beam")]
        ResolveDestError::VmStopped => SendError::VmStopped,
        #[cfg(feature = "beam")]
        ResolveDestError::Resolve(error) => SendError::Resolve(error),
        ResolveDestError::Destination(error) => SendError::Destination(error),
    }
}

fn send_dispatch_error(error: EvalDispatchError) -> SendError {
    match error {
        EvalDispatchError::SchedulerGone | EvalDispatchError::Full => SendError::VmStopped,
        EvalDispatchError::Transfer(TermTransferError::DestinationTerminal) => SendError::VmStopped,
        EvalDispatchError::Transfer(error) => SendError::Transfer(error),
    }
}

/// Why a destination cannot be used by a [`Node`] operation.
///
/// VM-scoped process handles are checked by both async and blocking methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeDestError {
    /// The process handle was created by another VM's `Node`.
    ForeignProcessHandle {
        /// The canonical pid carried by the rejected handle.
        pid: Pid,
    },
}

impl std::fmt::Display for NodeDestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignProcessHandle { pid } => {
                write!(f, "process handle for {pid:?} belongs to another VM")
            }
        }
    }
}

impl std::error::Error for NodeDestError {}

/// Why a [`ProcessHandle`] lifecycle wait could not observe a monitor reason.
#[derive(Debug)]
pub enum WaitError {
    /// The VM stopped before it could report a monitor reason.
    VmStopped,
    /// A bounded wait's deadline elapsed. The monitor is unregistered and the
    /// target process continues running.
    Timeout,
    /// The monitor-only route received an ordinary reply instead of `DOWN`.
    /// The unexpected detached term is retained for diagnosis.
    UnexpectedCompletion(OwnedTerm),
}

impl std::fmt::Display for WaitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VmStopped => f.write_str("VM stopped before process wait completed"),
            Self::Timeout => f.write_str("process wait timed out"),
            Self::UnexpectedCompletion(term) => {
                write!(
                    f,
                    "process wait received a non-monitor completion: {term:?}"
                )
            }
        }
    }
}

impl std::error::Error for WaitError {}

/// Why a [`Node::call`] did not produce a decoded reply.
#[derive(Debug)]
pub enum CallError {
    /// The VM stopped before the operation completed.
    VmStopped,
    /// Selected request construction or reply projection could not reserve its
    /// bounded codec workspace.
    CodecUnavailable,
    /// The deadline elapsed during ingress or the reply wait. The alias is
    /// unregistered, so a late reply is dropped. Resolver timeouts retain their
    /// [`ResolveError`] context in [`Self::Resolve`].
    Timeout,
    /// The monitored server exited before replying. Carries the exact BEAM
    /// monitor reason (`noproc` for an absent local pid or name).
    ServerDown(OwnedTerm),
    /// The reply did not decode into the requested reply type.
    Decode(ConvError),
    /// The reply did not have the `{Tag, Reply}` gen-call shape. The complete
    /// unexpected reply is detached for inspection.
    InvalidReply(OwnedTerm),
    /// A `global` or `via` destination could not be resolved to a pid.
    /// Native-only runtimes do not produce this variant; it remains part of
    /// the public shape so additive Cargo feature unification cannot break an
    /// exhaustive match.
    Resolve(ResolveError),
    /// The process handle belongs to another VM, or the blocking path was
    /// given a destination that requires asynchronous resolution.
    Destination(NodeDestError),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VmStopped => f.write_str("VM stopped before call completed"),
            Self::CodecUnavailable => f.write_str("call codec workspace unavailable"),
            Self::Timeout => write!(f, "call timed out"),
            Self::ServerDown(reason) => write!(f, "call server exited: {reason:?}"),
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

/// Why a [`Node::send`], [`Node::send_owned`], or [`Node::cast`] could not be
/// delivered.
#[derive(Debug)]
pub enum SendError {
    /// The VM stopped before the operation was queued.
    VmStopped,
    /// A `global` or `via` destination could not be resolved to a pid.
    /// Native-only runtimes do not produce this variant; it remains part of
    /// the public shape so additive Cargo feature unification cannot break an
    /// exhaustive match.
    Resolve(ResolveError),
    /// The process handle belongs to another VM, or the blocking path was
    /// given a destination that requires asynchronous resolution.
    Destination(NodeDestError),
    /// The message carries an identity that cannot safely enter this VM.
    Transfer(TermTransferError),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VmStopped => f.write_str("VM stopped before send was queued"),
            Self::Resolve(error) => write!(f, "send destination resolution failed: {error}"),
            Self::Destination(error) => write!(f, "send destination invalid: {error}"),
            Self::Transfer(error) => write!(f, "send term transfer failed: {error}"),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Resolve(error) => Some(error),
            Self::Destination(error) => Some(error),
            Self::Transfer(error) => Some(error),
            Self::VmStopped => None,
        }
    }
}

/// Classify a pid for the local mailbox or distribution path.
fn pid_to_send_dest(pid: DreamPid, identity_domain: &dreamvm_term::VmIdentityDomain) -> SendDest {
    if pid.local_parts(identity_domain).is_some() {
        SendDest::LocalPid(pid)
    } else {
        SendDest::RemotePid(pid)
    }
}

/// Classify a registered name for the local registry or distribution path.
#[cfg(feature = "beam")]
fn name_to_send_dest(
    name: Atom,
    node: NodeName,
    internal_node: &Atom,
    live_node: &NodeName,
) -> SendDest {
    if node.as_str() == internal_node.as_str() || &node == live_node {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_gen_call_envelope(caller: &DreamPid, alias: &DreamRef, req: Term) -> Term {
    let gen_call = Term::atom_indexed(AtomIndex::pack(Atom::known("$gen_call"), 0, 0));
    let alias_tag = Term::cons(
        Term::atom_indexed(AtomIndex::pack(Atom::known("alias"), 0, 0)),
        Term::reference(alias.clone()),
    );
    let from = Term::tuple(vec![Term::pid(caller.clone()), alias_tag]);
    Term::tuple(vec![gen_call, from, req])
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedGenCallEnvelope<T> {
    caller: DreamPid,
    alias: DreamRef,
    request: T,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedGenCastEnvelope<T> {
    request: T,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSharedEncode<T>(Arc<T>);

#[cfg(feature = "term-heap-kernel-migration")]
impl<T: Encode> Encode for SelectedSharedEncode<T> {
    fn selected_owned_role_count(&self) -> usize {
        self.0.selected_owned_role_count()
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        self.0.encode_selected(context)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<T: Encode> Encode for SelectedGenCallEnvelope<T> {
    fn selected_owned_role_count(&self) -> usize {
        self.request.selected_owned_role_count()
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let call = context.atom(Atom::known("$gen_call"))?;
        let caller = context.pid(self.caller.clone())?;
        let alias_head = context.atom(Atom::known("alias"))?;
        let alias_tail = context.reference(self.alias.clone())?;
        let alias = context.cons(alias_head, alias_tail)?;
        let from = context.tuple(&[caller, alias])?;
        let request = self.request.encode_selected(context)?;
        context.tuple(&[call, from, request])
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<T: Encode> Encode for SelectedGenCastEnvelope<T> {
    fn selected_owned_role_count(&self) -> usize {
        self.request.selected_owned_role_count()
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let cast = context.atom(Atom::known("$gen_cast"))?;
        let request = self.request.encode_selected(context)?;
        context.tuple(&[cast, request])
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<T: Encode + Send + 'static> SelectedOffVmCallRecipe for SelectedGenCallEnvelope<T> {
    fn try_seal(
        self: Box<Self>,
    ) -> Result<
        (
            Vec<dreamvm_term::OwnedTerm>,
            dreamvm_term::PreparedTermBuildPlan,
        ),
        SelectedOffVmCallRecipeSealFailure,
    > {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dreamvm_nif::SelectedEncodeRecipe::try_from_owned(*self)
        }));
        match result {
            Ok(Ok(recipe)) => Ok(recipe.into_parts()),
            Ok(Err(failure)) => {
                drop(failure.owned_roles);
                match failure.rejection {
                    dreamvm_nif::SelectedEncodeRejection::Storage => Err(
                        SelectedOffVmCallRecipeSealFailure::Retry(Box::new(failure.source)),
                    ),
                    dreamvm_nif::SelectedEncodeRejection::RoleArity
                    | dreamvm_nif::SelectedEncodeRejection::Plan(_) => {
                        drop(failure.source);
                        Err(SelectedOffVmCallRecipeSealFailure::Fatal)
                    }
                }
            }
            Err(incident) => {
                if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(replacement);
                }
                Err(SelectedOffVmCallRecipeSealFailure::Fatal)
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_selected_gen_call_envelope<T: Encode + Send + 'static>(
    caller: &DreamPid,
    alias: &DreamRef,
    request: T,
) -> Result<OffVmCallSource, CallError> {
    let source = SelectedGenCallEnvelope {
        caller: caller.clone(),
        alias: alias.clone(),
        request,
    };
    Ok(OffVmCallSource::new(source))
}

/// Build the standard `{'$gen_cast', Msg}` envelope. The caller detaches the
/// complete envelope once before it crosses the scheduler ingress boundary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_gen_cast_envelope(msg: Term) -> Term {
    Term::tuple2(
        Term::atom_indexed(AtomIndex::pack(Atom::known("$gen_cast"), 0, 0)),
        msg,
    )
}

/// Decode a `{Tag, Reply}` gen_call reply into `T`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_call_reply<T: Decode>(msg: &Term) -> Result<T, CallError> {
    let reply = match msg.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
        _ => return Err(CallError::InvalidReply(OwnedTerm::from_raw(msg))),
    };
    T::decode(TermRef::new(&reply)).map_err(CallError::Decode)
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedCallReply<T> {
    Reply(T),
    Invalid,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedCallReplyDecodeState<T: Decode> {
    Reply(T::State),
    Invalid,
    Terminal,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<T: Decode> Decode for SelectedCallReply<T> {
    type State = SelectedCallReplyDecodeState<T>;

    fn begin_decode(
        document: &SelectedTermDocument,
        root: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        if !matches!(
            document.kind(root),
            Some(SelectedNodeKind::Tuple { arity: 2 })
        ) {
            return Ok(SelectedCallReplyDecodeState::Invalid);
        }
        let Some(reply) = document.child_at(root, 1) else {
            return Ok(SelectedCallReplyDecodeState::Invalid);
        };
        T::begin_decode(document, reply).map(SelectedCallReplyDecodeState::Reply)
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        match state {
            SelectedCallReplyDecodeState::Invalid => {
                *state = SelectedCallReplyDecodeState::Terminal;
                SelectedDecodeProgress::Ready {
                    value: SelectedCallReply::Invalid,
                    work_charged: 1,
                }
            }
            SelectedCallReplyDecodeState::Reply(reply) => {
                match T::resume_decode(reply, document, work_budget) {
                    SelectedDecodeProgress::Ready {
                        value,
                        work_charged,
                    } => {
                        *state = SelectedCallReplyDecodeState::Terminal;
                        SelectedDecodeProgress::Ready {
                            value: SelectedCallReply::Reply(value),
                            work_charged,
                        }
                    }
                    SelectedDecodeProgress::Pending { work_charged } => {
                        SelectedDecodeProgress::Pending { work_charged }
                    }
                    SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    } => SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    },
                    SelectedDecodeProgress::Failed {
                        error,
                        work_charged,
                    } => SelectedDecodeProgress::Failed {
                        error,
                        work_charged,
                    },
                }
            }
            SelectedCallReplyDecodeState::Terminal => {
                SelectedDecodeProgress::Pending { work_charged: 0 }
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode_selected_call_reply<T: Decode>(source: OwnedTerm) -> Result<T, CallError> {
    let mut session = OwnedDecodeSession::<SelectedCallReply<T>>::new(source);
    loop {
        match session.resume(256) {
            OwnedDecodeProgress::Pending {
                session: pending, ..
            } => session = pending,
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .map_err(|failure| {
                        drop(failure.session.into_source());
                        CallError::CodecUnavailable
                    })?;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending, ..
            } => {
                drop(pending.into_source());
                return Err(CallError::CodecUnavailable);
            }
            OwnedDecodeProgress::Ready { source, value, .. } => {
                return match value {
                    SelectedCallReply::Reply(value) => {
                        drop(source);
                        Ok(value)
                    }
                    SelectedCallReply::Invalid => Err(CallError::InvalidReply(source)),
                };
            }
            OwnedDecodeProgress::Failed {
                source,
                rejection: OwnedDecodeRejection::Typed(error),
                ..
            } => {
                drop(source);
                return Err(CallError::Decode(error));
            }
            OwnedDecodeProgress::Failed { source, .. } => {
                drop(source);
                return Err(CallError::CodecUnavailable);
            }
        }
    }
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
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn is_atom(t: &Term, name: &str) -> bool {
    matches!(t.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == name)
}

/// Walk a proper list into its elements. An improper tail (or a non-list) ends
/// the walk: callers here are reading OTP-produced lists, so a malformed tail
/// means the reply was not the shape we asked for, and the caller's own
/// `{Tag, ..}` check is what reports that.
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn compile_list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn compile_source_chars(source: &str) -> Term {
    // erl_scan:string/1 accepts an Erlang string: a list of codepoints.
    compile_list(source.chars().map(|ch| Term::int(ch as i64)).collect())
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn compile_tagged_value(reply: &Term, tag: &str, index: usize) -> Option<Term> {
    reply
        .as_tuple()
        .filter(|elements| elements.first().is_some_and(|head| is_atom(head, tag)))
        .and_then(|elements| elements.get(index).cloned())
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn compile_protocol_error(stage: &'static str, reply: &Term) -> CompileError {
    CompileError::Protocol {
        stage,
        reply: OwnedTerm::from_raw(reply),
    }
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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
    // `erl_scan:string/1` accepts a final token sequence without a terminating
    // dot. It is still a source form, and `erl_parse:parse_form/1` must see it
    // so callers receive OTP's structured syntax error. Silently discarding
    // it would compile and load the valid prefix of an invalid source string.
    if !current.is_empty() {
        forms.push(compile_list(current));
    }
    forms
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn compile_forms_args(forms: Vec<Term>) -> Vec<Term> {
    let options = compile_list(vec![
        Term::atom(Atom::known("binary")),
        Term::atom(Atom::known("return_errors")),
    ]);
    vec![compile_list(forms), options]
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn compile_result(reply: &Term) -> Result<(Term, Term, Atom), CompileError> {
    if let (Some(module), Some(beam)) = (
        compile_tagged_value(reply, "ok", 1),
        compile_tagged_value(reply, "ok", 2),
    ) {
        let ReprView::Atom(atom) = module.view() else {
            return Err(compile_protocol_error("compile:forms/2", reply));
        };
        let name = atom.atom().clone();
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

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn validate_loaded_module(reply: &Term, expected: &Atom) -> Result<(), CompileError> {
    if let Some(module) = compile_tagged_value(reply, "module", 1) {
        if matches!(module.view(), ReprView::Atom(atom) if atom.atom() == expected) {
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

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
#[derive(Clone, Debug)]
enum SelectedCompileRoot {
    Tagged { tag: Atom, arity: usize },
    UntaggedTuple,
    Cons,
    Nil,
    Other,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
struct SelectedCompileRootState {
    root: SelectedNodeId,
    terminal: bool,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl Decode for SelectedCompileRoot {
    type State = SelectedCompileRootState;

    fn begin_decode(
        _document: &SelectedTermDocument,
        root: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Ok(SelectedCompileRootState {
            root,
            terminal: false,
        })
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 || state.terminal {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        state.terminal = true;
        let value = match document.kind(state.root) {
            Some(SelectedNodeKind::Tuple { arity }) => {
                let tag =
                    document
                        .child_at(state.root, 0)
                        .and_then(|child| match document.kind(child) {
                            Some(SelectedNodeKind::Atom(tag)) => Some(tag.clone()),
                            _ => None,
                        });
                match tag {
                    Some(tag) => SelectedCompileRoot::Tagged { tag, arity: *arity },
                    None => SelectedCompileRoot::UntaggedTuple,
                }
            }
            Some(SelectedNodeKind::Cons) => SelectedCompileRoot::Cons,
            Some(SelectedNodeKind::Nil) => SelectedCompileRoot::Nil,
            _ => SelectedCompileRoot::Other,
        };
        SelectedDecodeProgress::Ready {
            value,
            work_charged: 1,
        }
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_decode_with_source<T: Decode>(source: OwnedTerm) -> Result<(OwnedTerm, T), OwnedTerm> {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        match session.resume(256) {
            OwnedDecodeProgress::Pending {
                session: pending, ..
            } => session = pending,
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = match pending.reserve_cursor_capacity(required) {
                    Ok(session) => session,
                    Err(failure) => return Err(failure.session.into_source()),
                };
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending, ..
            } => return Err(pending.into_source()),
            OwnedDecodeProgress::Ready { source, value, .. } => return Ok((source, value)),
            OwnedDecodeProgress::Failed { source, .. } => return Err(source),
        }
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
#[derive(Clone, Copy)]
enum CompileReplyKind {
    Scan,
    Parse,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_compile_protocol_error(stage: &'static str, reply: OwnedTerm) -> CompileError {
    CompileError::Protocol { stage, reply }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_tuple_roles(
    source: OwnedTerm,
    fields: &[usize],
    stage: &'static str,
) -> Result<Vec<OwnedTerm>, CompileError> {
    let mut paths = Vec::new();
    if paths
        .try_reserve_exact(fields.len().saturating_add(1))
        .is_err()
    {
        return Err(selected_compile_protocol_error(stage, source));
    }
    paths.push(OwnedTermRolePath::root());
    for field in fields {
        let path = match OwnedTermRolePath::root().tuple_field(*field) {
            Ok(path) => path,
            Err(_) => return Err(selected_compile_protocol_error(stage, source)),
        };
        paths.push(path);
    }
    source
        .select_same_backing_roles(paths.into_boxed_slice())
        .map(|selection| selection.into_roles())
        .map_err(|failure| selected_compile_protocol_error(stage, failure.source))
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_compile_tagged_value(
    source: OwnedTerm,
    expected: &str,
    field: usize,
    kind: CompileReplyKind,
) -> Result<OwnedTerm, CompileError> {
    let stage = match kind {
        CompileReplyKind::Scan => "erl_scan:string/1",
        CompileReplyKind::Parse => "erl_parse:parse_form/1",
    };
    let (source, root) = selected_decode_with_source::<SelectedCompileRoot>(source)
        .map_err(|source| selected_compile_protocol_error(stage, source))?;
    match root {
        SelectedCompileRoot::Tagged { tag, arity } if tag.as_str() == expected && field < arity => {
            let mut roles = selected_tuple_roles(source, &[field], stage)?.into_iter();
            let root = roles.next().expect("root role is selected first");
            let value = roles.next().expect("requested tuple field is selected");
            drop(root);
            Ok(value)
        }
        SelectedCompileRoot::Tagged { tag, .. } if tag.as_str() == "error" => match kind {
            CompileReplyKind::Scan => Err(CompileError::Scan { reply: source }),
            CompileReplyKind::Parse => Err(CompileError::Parse { reply: source }),
        },
        _ => Err(selected_compile_protocol_error(stage, source)),
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_split_cons(source: OwnedTerm) -> Result<Option<(OwnedTerm, OwnedTerm)>, CompileError> {
    let stage = "erl_scan:string/1";
    let (source, root) = selected_decode_with_source::<SelectedCompileRoot>(source)
        .map_err(|source| selected_compile_protocol_error(stage, source))?;
    match root {
        SelectedCompileRoot::Nil => {
            drop(source);
            Ok(None)
        }
        SelectedCompileRoot::Cons => {
            let head = match OwnedTermRolePath::root().cons_head() {
                Ok(path) => path,
                Err(_) => return Err(selected_compile_protocol_error(stage, source)),
            };
            let tail = match OwnedTermRolePath::root().cons_tail() {
                Ok(path) => path,
                Err(_) => return Err(selected_compile_protocol_error(stage, source)),
            };
            source
                .select_same_backing_roles(vec![head, tail].into_boxed_slice())
                .map(|selection| {
                    let mut roles = selection.into_roles().into_iter();
                    let head = roles.next().expect("cons head role");
                    let tail = roles.next().expect("cons tail role");
                    Some((head, tail))
                })
                .map_err(|failure| selected_compile_protocol_error(stage, failure.source))
        }
        _ => Err(selected_compile_protocol_error(stage, source)),
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_token_is_dot(source: OwnedTerm) -> (OwnedTerm, bool) {
    match selected_decode_with_source::<SelectedCompileRoot>(source) {
        Ok((source, SelectedCompileRoot::Tagged { tag, .. })) => {
            let is_dot = tag.as_str() == "dot";
            (source, is_dot)
        }
        Ok((source, _)) | Err(source) => (source, false),
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_compile_form_tokens(tokens: OwnedTerm) -> Result<Vec<Vec<OwnedTerm>>, CompileError> {
    let mut forms = Vec::new();
    let mut current = Vec::new();
    let mut tail = tokens;
    loop {
        let Some((head, next)) = selected_split_cons(tail)? else {
            break;
        };
        tail = next;
        let (head, is_dot) = selected_token_is_dot(head);
        if current.try_reserve(1).is_err() {
            drop(head);
            drop(tail);
            return Err(CompileError::Eval {
                stage: CompileStage::Parse.label(),
                source: EvalError::EncodingUnavailable,
            });
        }
        current.push(head);
        if is_dot {
            if forms.try_reserve(1).is_err() {
                drop(current);
                drop(tail);
                return Err(CompileError::Eval {
                    stage: CompileStage::Parse.label(),
                    source: EvalError::EncodingUnavailable,
                });
            }
            forms.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        forms.push(current);
    }
    Ok(forms)
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_compile_result(
    source: OwnedTerm,
) -> Result<(OwnedTerm, OwnedTerm, Atom), CompileError> {
    let stage = "compile:forms/2";
    let (source, root) = selected_decode_with_source::<SelectedCompileRoot>(source)
        .map_err(|source| selected_compile_protocol_error(stage, source))?;
    match root {
        SelectedCompileRoot::Tagged { tag, arity } if tag.as_str() == "ok" && arity >= 3 => {
            let mut roles = selected_tuple_roles(source, &[1, 2], stage)?.into_iter();
            let root = roles.next().expect("compile root role");
            let module = roles.next().expect("compiled module role");
            let beam = roles.next().expect("compiled BEAM role");
            let (module, name) = match selected_decode_with_source::<Atom>(module) {
                Ok(result) => result,
                Err(module) => {
                    drop(module);
                    drop(beam);
                    return Err(selected_compile_protocol_error(stage, root));
                }
            };
            drop(root);
            Ok((module, beam, name))
        }
        SelectedCompileRoot::Tagged { tag, arity } if tag.as_str() == "error" && arity >= 3 => {
            let mut roles = selected_tuple_roles(source, &[1, 2], stage)?.into_iter();
            let root = roles.next().expect("compile error root role");
            let errors = roles.next().expect("compile errors role");
            let warnings = roles.next().expect("compile warnings role");
            drop(root);
            Err(CompileError::Compiler { errors, warnings })
        }
        _ => Err(selected_compile_protocol_error(stage, source)),
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn selected_validate_loaded_module(source: OwnedTerm, expected: &Atom) -> Result<(), CompileError> {
    let stage = "erlang:load_module/2";
    let (source, root) = selected_decode_with_source::<SelectedCompileRoot>(source)
        .map_err(|source| selected_compile_protocol_error(stage, source))?;
    match root {
        SelectedCompileRoot::Tagged { tag, arity } if tag.as_str() == "module" && arity >= 2 => {
            let mut roles = selected_tuple_roles(source, &[1], stage)?.into_iter();
            let root = roles.next().expect("load root role");
            let module = roles.next().expect("loaded module role");
            match selected_decode_with_source::<Atom>(module) {
                Ok((module, actual)) if &actual == expected => {
                    drop(module);
                    drop(root);
                    Ok(())
                }
                Ok((module, _)) | Err(module) => {
                    drop(module);
                    Err(selected_compile_protocol_error(stage, root))
                }
            }
        }
        SelectedCompileRoot::Tagged { tag, .. } if tag.as_str() == "error" => {
            Err(CompileError::Load { reply: source })
        }
        _ => Err(selected_compile_protocol_error(stage, source)),
    }
}

/// Blocking typed imports use the same isolated runner as
/// [`Node::eval_blocking`].
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl BlockingImportHost for Node {
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        args: Vec<SelectedEncodeSource>,
        timeout: Duration,
    ) -> Result<OwnedTerm, ImportError> {
        crate::blocking::run(|| {
            let deadline = BlockingDeadline::new(timeout);
            self.eval_blocking_owned_terms(reg.module, reg.function, args, deadline)
                .map_err(|error| eval_error_to_import(error, reg))
        })
    }
}

/// Asynchronous typed imports use the same timeout and cancellation contract
/// as [`Node::eval`].
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl AsyncImportHost for Node {
    fn invoke_import_async(
        &self,
        reg: &'static BeamImportRegistration,
        args: Vec<SelectedEncodeSource>,
        timeout: Duration,
    ) -> impl Future<Output = Result<OwnedTerm, ImportError>> + Send + '_ {
        async move {
            self.eval_outcome(reg.module, reg.function, args, timeout)
                .await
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
        #[cfg(feature = "term-heap-kernel-migration")]
        EvalError::EncodingUnavailable => ImportError::EncodingUnavailable,
        EvalError::Raised(exception) => raised_import_error(exception, reg),
        error @ (EvalError::InvalidModuleName { .. }
        | EvalError::InvalidFunctionName { .. }
        | EvalError::ArityMismatch { .. }) => ImportError::Dispatch {
            source: Box::new(error),
        },
        EvalError::VmStopped => ImportError::VmStopped,
        EvalError::Decode(error) => ImportError::Decode(error),
        EvalError::InvalidReply(reply) => ImportError::InvalidReply(reply),
    }
}

/// Encode each arg through the codec and DETACH it off-heap, so the resulting
/// terms are heap-independent and safe to hand to the scheduler thread under the
/// arena flip (the boundary-detach discipline; a no-op-shaped clone under the
/// default build).
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn encode_args<A: Encode>(args: &[A]) -> Vec<OffHeapTerm> {
    args.iter()
        .map(|a| OffHeapTerm::detach(&encode_to_term(a)))
        .collect()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn encode_args<A>(args: &[A]) -> Vec<SelectedEncodeSource>
where
    A: Encode + Clone + Send + 'static,
{
    args.iter()
        .cloned()
        .map(SelectedEncodeSource::from_owned)
        .collect()
}

/// Decode the internal eval wire: `{Ref, {return, Value}}` or
/// `{Ref, {raise, Class, Reason, Stacktrace}}`.
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn completion_channel() -> (
    CompletionSender,
    tokio::sync::oneshot::Receiver<SelectedEvalCompletion>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let sender = CompletionSender::new_eval(move |completion| {
        let _ = tx.send(completion);
    });
    (sender, rx)
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn blocking_completion_channel() -> (CompletionSender, std::sync::mpsc::Receiver<OffHeapTerm>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let sender = CompletionSender::new(move |term| {
        let _ = tx.send(term);
    });
    (sender, rx)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn blocking_completion_channel() -> (
    CompletionSender,
    std::sync::mpsc::Receiver<SelectedEvalCompletion>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let sender = CompletionSender::new_eval(move |completion| {
        let _ = tx.send(completion);
    });
    (sender, rx)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
type MonitoredCompletion = Result<OffHeapTerm, OffHeapTerm>;
#[cfg(feature = "term-heap-kernel-migration")]
type MonitoredCompletion = Result<OwnedTerm, OwnedTerm>;

fn monitored_completion_channel() -> (
    CompletionSender,
    tokio::sync::oneshot::Receiver<MonitoredCompletion>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let sender = CompletionSender::new_monitored(move |completion| {
        let _ = tx.send(completion);
    });
    #[cfg(feature = "term-heap-kernel-migration")]
    let sender = CompletionSender::new_monitored_owned(move |completion| {
        let _ = tx.send(completion);
    });
    (sender, rx)
}

fn blocking_monitored_completion_channel() -> (
    CompletionSender,
    std::sync::mpsc::Receiver<MonitoredCompletion>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let sender = CompletionSender::new_monitored(move |completion| {
        let _ = tx.send(completion);
    });
    #[cfg(feature = "term-heap-kernel-migration")]
    let sender = CompletionSender::new_monitored_owned(move |completion| {
        let _ = tx.send(completion);
    });
    (sender, rx)
}

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn invalid_eval_reply(reply: &Term) -> EvalError {
    EvalError::InvalidReply(OwnedTerm::from_raw(reply))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_eval_outcome(completion: SelectedEvalCompletion) -> Result<OwnedTerm, EvalError> {
    match completion {
        SelectedEvalCompletion::Return(value) => Ok(value),
        SelectedEvalCompletion::Raise {
            class,
            reason,
            stacktrace,
        } => Err(EvalError::Raised(BeamException {
            class,
            reason,
            stacktrace,
        })),
        SelectedEvalCompletion::SystemLimit => Err(EvalError::EncodingUnavailable),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode_eval_owned<T: Decode>(source: OwnedTerm) -> Result<T, EvalError> {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        match session.resume(256) {
            OwnedDecodeProgress::Pending {
                session: pending, ..
            } => session = pending,
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .map_err(|failure| {
                        drop(failure.session.into_source());
                        EvalError::EncodingUnavailable
                    })?;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending, ..
            } => {
                drop(pending.into_source());
                return Err(EvalError::EncodingUnavailable);
            }
            OwnedDecodeProgress::Ready { source, value, .. } => {
                drop(source);
                return Ok(value);
            }
            OwnedDecodeProgress::Failed {
                source,
                rejection: OwnedDecodeRejection::Typed(error),
                ..
            } => {
                drop(source);
                return Err(EvalError::Decode(error));
            }
            OwnedDecodeProgress::Failed { source, .. } => {
                drop(source);
                return Err(EvalError::EncodingUnavailable);
            }
        }
    }
}

#[cfg(test)]
mod error_contract_tests {
    use super::*;

    #[test]
    fn child_ready_terminals_remain_typed_on_the_rust_surface() {
        assert!(matches!(
            map_ready_error(dreamvm_sched::ChildReadyError::SchedulerGone),
            SpawnError::VmStopped
        ));
        assert!(matches!(
            map_ready_error(dreamvm_sched::ChildReadyError::LinkFailed),
            SpawnError::LinkParentGone
        ));
        for error in [
            dreamvm_sched::ChildReadyError::StaleGeneration,
            dreamvm_sched::ChildReadyError::ActivationFailed,
            dreamvm_sched::ChildReadyError::AdmissionIncomplete,
            dreamvm_sched::ChildReadyError::DeliveryFailed,
            dreamvm_sched::ChildReadyError::StartupTerminated,
        ] {
            assert!(matches!(
                map_ready_error(error),
                SpawnError::InitInterrupted
            ));
        }
    }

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

        assert!(matches!(
            eval_error_to_import(EvalError::VmStopped, &registration),
            ImportError::VmStopped
        ));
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
        let domain = dreamvm_term::VmIdentityDomain::new();
        let local = domain.mint_pid(1, 0).expect("valid local pid");
        let remote = DreamPid::external(pid("peer@127.0.0.1", 2));

        assert_eq!(
            pid_to_send_dest(local.clone(), &domain),
            SendDest::LocalPid(local)
        );
        assert_eq!(
            pid_to_send_dest(remote.clone(), &domain),
            SendDest::RemotePid(remote)
        );
    }

    #[test]
    #[cfg(feature = "beam")]
    fn named_destination_uses_locality() {
        let internal_node = atom("nonode@nohost");
        let live_node = NodeName::parse("dream@127.0.0.1").expect("valid local node");
        let internal_name = NodeName::parse(internal_node.as_str()).expect("valid internal node");
        let service = atom("service");
        let remote_node = NodeName::parse("peer@127.0.0.1").expect("valid remote node");

        assert_eq!(
            name_to_send_dest(service.clone(), internal_name, &internal_node, &live_node),
            SendDest::LocalName(service.clone())
        );
        assert_eq!(
            name_to_send_dest(
                service.clone(),
                live_node.clone(),
                &internal_node,
                &live_node,
            ),
            SendDest::LocalName(service.clone())
        );
        assert_eq!(
            name_to_send_dest(
                service.clone(),
                remote_node.clone(),
                &internal_node,
                &live_node,
            ),
            SendDest::RemoteName {
                node: remote_node,
                name: service,
            }
        );
    }

    #[test]
    fn reply_destination_uses_exact_vm_identity() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let local_alias = domain.mint_ref([1, 0, 0]).expect("valid local ref");
        let remote_alias = DreamRef::external(
            Ref::new(atom("peer@127.0.0.1"), 1, &[3]).expect("valid remote ref"),
        );

        assert_eq!(
            reply_target_to_send_dest(ReplyTarget::Alias(local_alias.clone()), &domain,),
            SendDest::LocalAliasRef {
                alias_ref: local_alias,
            }
        );
        assert_eq!(
            reply_target_to_send_dest(ReplyTarget::Alias(remote_alias.clone()), &domain,),
            SendDest::AliasRef {
                alias_ref: remote_alias,
            }
        );
    }
}

#[cfg(test)]
mod detached_reply_tests {
    use super::*;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_messaging::{Delivery, KernelMask, ReplyScope, classify_scoped};
    use dreamvm_node_substrate::{EvalHandle, EvalPending, HostOp, LiveNodeIdentity, QueryHandle};
    use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    type TestIngress = tokio::sync::mpsc::Sender<HostOp>;
    #[cfg(feature = "term-heap-kernel-migration")]
    type TestIngress = dreamvm_node_substrate::SelectedBoundedHostOpSender;

    fn fixture() -> (
        Node,
        TestIngress,
        tokio::sync::mpsc::Receiver<HostOp>,
        VmIdentityDomain,
        ReplyScope,
        DreamPid,
    ) {
        let node_name = Atom::known("reply_test@localhost");
        let domain = VmIdentityDomain::new();
        let incarnation = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::select(
            erly_symbols::NodeName::parse(node_name.as_str()).expect("valid node name"),
            0,
        );
        domain
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();
        drop(incarnation);
        let caller = domain.mint_pid(1, 0).expect("valid local caller");
        let target = domain.mint_pid(2, 0).expect("valid local target");
        let scope = ReplyScope::from_domain(domain.clone());
        let (raw_ingress, ingress_rx) = tokio::sync::mpsc::channel(1);
        let (cleanup, _cleanup_rx) = std::sync::mpsc::channel();
        let live_node = LiveNodeIdentity::from_domain(domain.clone());
        let notify = Arc::new(tokio::sync::Notify::new());
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let (ingress, cleanup) = (raw_ingress, cleanup);
        #[cfg(feature = "term-heap-kernel-migration")]
        let (ingress, cleanup, child_gate) = {
            let gate = dreamvm_node_substrate::SelectedIngressGate::new();
            (
                dreamvm_node_substrate::SelectedBoundedHostOpSender::new(raw_ingress, gate.clone()),
                dreamvm_node_substrate::HostOpSender::new(
                    cleanup,
                    Arc::clone(&notify),
                    scope.clone(),
                    live_node.clone(),
                )
                .with_selected_ingress_gate(gate.clone()),
                gate,
            )
        };
        let eval = EvalHandle::with_live_node(
            ingress.clone(),
            cleanup,
            EvalPending::default(),
            live_node,
            caller,
            notify,
            scope.clone(),
        );
        let (query, _query_rx) = std::sync::mpsc::channel();
        let (spawn_child, _spawn_child_rx) = std::sync::mpsc::channel();
        let spawn_child = dreamvm_sched::ChildRequestSender::new(
            spawn_child,
            #[cfg(feature = "term-heap-kernel-migration")]
            child_gate,
        );
        let node = Node::assemble(
            eval,
            QueryHandle::new(query),
            spawn_child,
            Arc::new(AtomTable::default()),
            ThreadTierPool::new(1),
            tokio::runtime::Handle::try_current().ok(),
        );
        (node, ingress, ingress_rx, domain, scope, target)
    }

    fn reply_to(
        scope: Option<&ReplyScope>,
        identity_domain: &VmIdentityDomain,
        target: &DreamPid,
        tag: u32,
    ) -> ReplyTo {
        let reference = identity_domain
            .mint_ref([tag, 0, 0])
            .expect("valid reply ref");
        let from = Term::tuple2(Term::pid(target.clone()), Term::reference(reference));
        let envelope = Term::tuple3(Term::atom(Atom::known("$gen_call")), from, Term::int(0));
        let delivery = match scope {
            Some(scope) => {
                classify_scoped::<i64>(OwnedTerm::from_raw(&envelope), KernelMask::EMPTY, scope)
            }
            None => dreamvm_messaging::classify::<i64>(
                OwnedTerm::from_raw(&envelope),
                KernelMask::EMPTY,
            ),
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

    fn assert_reply_op(op: HostOp, target: &DreamPid, value: i64) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let HostOp::OffVmSend { dest, msg, .. } = op else {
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
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let HostOp::OffVmSendSource { dest, .. } = op else {
                panic!("expected selected semantic reply send op, got {op:?}");
            };
            assert_eq!(dest, SendDest::LocalPid(target.clone()));
            let _ = value;
        }
    }

    #[tokio::test]
    async fn async_reply_waits_for_ingress_capacity() {
        let (node, ingress, mut ingress_rx, domain, scope, target) = fixture();
        fill_ingress(&ingress);
        let mut reply = Box::pin(node.reply(reply_to(Some(&scope), &domain, &target, 1), 42_i64));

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
        let (node, ingress, mut ingress_rx, domain, scope, target) = fixture();
        fill_ingress(&ingress);
        let mut reply = Box::pin(node.reply(reply_to(Some(&scope), &domain, &target, 2), 42_i64));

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
        let (node, _ingress, ingress_rx, domain, scope, target) = fixture();
        let foreign = ReplyScope::from_domain(dreamvm_term::VmIdentityDomain::new());
        assert!(matches!(
            node.reply(reply_to(Some(&foreign), &domain, &target, 3), 1_i64,)
                .await,
            Err(DetachedReplyError::Scope(ReplyScopeError::ForeignVm))
        ));
        assert!(matches!(
            node.reply(reply_to(None, &domain, &target, 4), 1_i64).await,
            Err(DetachedReplyError::Scope(ReplyScopeError::Unbound))
        ));

        drop(ingress_rx);
        assert!(matches!(
            node.reply(reply_to(Some(&scope), &domain, &target, 5), 1_i64,)
                .await,
            Err(DetachedReplyError::VmStopped)
        ));
    }

    #[test]
    fn blocking_reply_waits_for_capacity_and_uses_the_same_route() {
        let (node, ingress, mut ingress_rx, domain, scope, target) = fixture();
        fill_ingress(&ingress);
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let expected = target.clone();
        std::thread::spawn(move || {
            let result = node.reply_blocking(reply_to(Some(&scope), &domain, &expected, 6), 42_i64);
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
        let (node, _ingress, _ingress_rx, domain, scope, target) = fixture();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime.block_on(async {
                node.reply_blocking(reply_to(Some(&scope), &domain, &target, 7), 1_i64)
            })
        }));
        assert!(outcome.is_err(), "current-thread Tokio must not block");

        dreamvm_fiber::channel::install_scoped(dreamvm_fiber::Resume::Start, scope.clone());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            node.reply_blocking(reply_to(Some(&scope), &domain, &target, 8), 1_i64)
        }));
        dreamvm_fiber::channel::take_down();
        assert!(
            outcome.is_err(),
            "a DREAM fiber must not block its scheduler"
        );
    }
}
