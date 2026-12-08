#![forbid(unsafe_code)]

//! Clean-slate public Rust SDK runtime, process homes, typed services, and OTP
//! supervision built directly over [`crate::core_host`].

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
#[cfg(any(feature = "beam-core", feature = "config"))]
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub use crate::fiber_types::{
    DEFAULT_STACK_BYTES, Delivery, DownObject, FiberApplyError, FiberCallError, FiberDest as Dest,
    FiberSendError, NodeDownReason, NodeInfo, NodeType, ProcessExit, RecvTimeout, ReplyTo,
    TrapSignalError, classify_delivery_slab,
};
#[cfg(feature = "beam-core")]
use crate::runtime_bundle::RuntimeBundle;
pub use dreamvm_core_actor::supervisor::{AutoShutdown, ChildType, Modules, RestartType};
use dreamvm_core_actor::{
    ALIAS_REF_FLAG, DetachedTerm, PidReservationGuard, SentTo, ServiceHomeObj, ServiceTurnStep,
    SpawnCustody,
};
use dreamvm_core_bif::ExtensionError;
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
#[cfg(feature = "beam-core")]
use dreamvm_core_code::{
    ApplicationBundle, CodePath, EmbeddedArchive, beam_loader::load_beam_module_with,
};
use dreamvm_core_heap::origin_alloc::{AllocCategory, Binary, Code, Ets, Processes};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_NORMAL, ATOM_UNDEFINED, HDR_EXTERNAL_ID, HDR_SUBTAG_MASK, HDR_TUPLE, HeaderWord, RawWord,
    SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
    erly_bridge::{EXT_ID_KIND_PID, erly_pid_to_local_raw_word},
};
#[cfg(feature = "beam-core")]
use dreamvm_nif::BeamException;
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnByteScratch,
    TurnDecoder, encode_to_detached_slab_with_node,
};
use dreamvm_nif::imports::{
    AsyncImportHost, AsyncProcessImportHost, BeamModuleImportDeclaration, BlockingImportHost,
    BlockingProcessImportHost, ImportArgBuilder, ImportArgPack, ImportArgumentEncoder, ImportError,
    ImportReply, PrepareProcessImportHost, ProcessImport, decode_import_reply,
    encode_arg_with_vm_tables,
};
use dreamvm_nif::{EvalArgs, ExceptionClass};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwner};
use dreamvm_resources::env_store::EnvStore;
use erly_symbols::{Atom, Mfa, NodeName, Pid, Ref};

#[cfg(feature = "beam-core")]
use crate::boot_error::BeamBootStage;
use crate::boot_error::{BeamBootError, BootError};
use crate::child_commands::{ChildCommandGuard, ChildCommandPolicy, install_child_commands};
use crate::core_host::homes::{BirthMonitorWatcher, ShutdownDeadline, detached_term_to_slab};
use crate::core_host::{
    CoreAsyncCtx, CoreNode, CoreNodeInner, CoreProcessHandle, CoreProcessSpec, CoreScopeError,
    CoreShutdownOutcome, CoreSpawnError, CoreThreadCtx, CoreVm, CoreVmConfig, RemoteDest,
    ReplyRoute, SendRoute,
};
pub use crate::core_host::{
    DEFAULT_SLICE_REDUCTIONS, ProcessDest, SliceBudgetHandle, SlicePolicy, SlicePolicyError,
};
pub use crate::errors::{
    AtomInternError, CallError, NodeDestError, PidScopeError, ReferenceMintError, ResolveError,
    SendError, WaitError,
};
pub use crate::node_dest::{IntoNodeDest, NodeDest};
pub use crate::process_effects::{IntoStopReason, ProcessEffectError, ProcessMonitor};

/// Why a non-blocking receive returned no message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TryRecvError {
    /// No message is waiting.
    #[error("mailbox is empty")]
    Empty,
    /// The process or its VM has stopped.
    #[error("mailbox is closed")]
    Closed,
}

pub use dreamvm_resources::os_signal::{OsSignal, SignalTrap};

/// Signals from [`Node::trap_signal_stream`]; dropping it removes the trap.
#[cfg(feature = "tokio")]
pub struct SignalStream {
    signals: tokio::sync::mpsc::Receiver<OsSignal>,
    _trap: SignalTrap,
}

#[cfg(feature = "tokio")]
impl SignalStream {
    /// The next trapped signal.
    pub async fn recv(&mut self) -> Option<OsSignal> {
        self.signals.recv().await
    }
}

#[cfg(feature = "tokio")]
impl futures_util::Stream for SignalStream {
    type Item = OsSignal;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<OsSignal>> {
        self.signals.poll_recv(cx)
    }
}

/// One destination's result from [`Node::multi_call_blocking`].
#[derive(Debug)]
pub struct MultiCallOutcome<T> {
    destination: NodeDest,
    result: Result<T, CallError>,
}

impl<T> MultiCallOutcome<T> {
    /// The destination this outcome belongs to.
    #[must_use]
    pub const fn destination(&self) -> &NodeDest {
        &self.destination
    }

    /// The reply, or why the call failed.
    pub const fn result(&self) -> &Result<T, CallError> {
        &self.result
    }

    /// The destination and its result.
    pub fn into_parts(self) -> (NodeDest, Result<T, CallError>) {
        (self.destination, self.result)
    }
}

/// How long a send waits for a `global` or `via` destination to resolve.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
use crate::scheduler_topology::SchedulerTopology;

/// Outcome of graceful VM shutdown (`Vm::stop` / `Vm::stop_blocking`).
pub type ShutdownOutcome = CoreShutdownOutcome;

/// Failure while awaiting VM shutdown on an async executor.
#[derive(Debug, thiserror::Error)]
pub enum ShutdownError {
    /// Tokio cancelled the task awaiting VM shutdown.
    #[cfg(feature = "tokio")]
    #[error("Tokio cancelled DREAM's shutdown task")]
    HostTaskCancelled {
        /// Underlying Tokio join error.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The background shutdown task panicked.
    #[cfg(feature = "tokio")]
    #[error("DREAM's shutdown task panicked")]
    HostTaskPanicked {
        /// Underlying Tokio join error.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The background shutdown thread failed to join.
    #[cfg(not(feature = "tokio"))]
    #[error("DREAM's shutdown task failed")]
    JoinFailed,
}

#[cfg(feature = "tokio")]
impl From<tokio::task::JoinError> for ShutdownError {
    fn from(source: tokio::task::JoinError) -> Self {
        if source.is_cancelled() {
            Self::HostTaskCancelled { source }
        } else {
            Self::HostTaskPanicked { source }
        }
    }
}

/// Error from [`Vm::run`] or [`Vm::run_blocking`].
///
/// `Boot` means the VM never started, so no body result exists.
/// `Shutdown` means the body completed and produced `output`, but the
/// background shutdown task failed.
pub enum VmRunError<R> {
    /// The VM failed to boot.
    Boot(BootError),
    /// The body ran to completion, but the shutdown task failed.
    Shutdown {
        /// The value the body returned before the shutdown failed.
        output: R,
        /// Why the shutdown task failed.
        error: ShutdownError,
    },
}

impl<R> fmt::Display for VmRunError<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Boot(e) => fmt::Display::fmt(e, f),
            Self::Shutdown { error, .. } => write!(f, "VM shutdown failed: {error}"),
        }
    }
}

impl<R: fmt::Debug> fmt::Debug for VmRunError<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Boot(e) => f.debug_tuple("Boot").field(e).finish(),
            Self::Shutdown { output, error } => f
                .debug_struct("Shutdown")
                .field("output", output)
                .field("error", error)
                .finish(),
        }
    }
}

impl<R: fmt::Debug> std::error::Error for VmRunError<R> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Boot(e) => Some(e),
            Self::Shutdown { error, .. } => Some(error),
        }
    }
}

impl<R> From<BootError> for VmRunError<R> {
    fn from(e: BootError) -> Self {
        Self::Boot(e)
    }
}

/// Construct an [`Atom`] from a validated UTF-8 string slice.
///
/// # Panics
///
/// Panics if `name` exceeds OTP's 255-character atom length limit.
#[must_use]
pub fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid BEAM atom literal")
}

/// VM-isolated environment variables (`os:getenv/1` and child-command `PATH`).
#[derive(Debug)]
pub struct BeamEnvironment {
    pub(crate) store: EnvStore,
}

impl Default for BeamEnvironment {
    fn default() -> Self {
        Self::empty()
    }
}

impl BeamEnvironment {
    /// Empty environment with zero inherited host variables.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            store: EnvStore::from_pairs(std::iter::empty::<(&str, &str)>()),
        }
    }

    /// Snapshot of the current host OS process environment.
    #[must_use]
    pub fn host_snapshot() -> Self {
        Self {
            store: EnvStore::from_host(),
        }
    }

    /// Construct from explicit `(key, value)` pairs.
    ///
    /// # Errors
    ///
    /// Returns [`BeamEnvironmentError`] if any key is empty or contains `'='` or NUL bytes.
    pub fn from_pairs<I, K, V>(pairs: I) -> Result<Self, BeamEnvironmentError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut vec_pairs = Vec::new();
        for (k, v) in pairs {
            let key = k.into();
            let val = v.into();
            if key.is_empty() || key.contains('=') || key.contains('\0') || val.contains('\0') {
                return Err(BeamEnvironmentError { key });
            }
            vec_pairs.push((key, val));
        }
        Ok(Self {
            store: EnvStore::from_pairs(vec_pairs),
        })
    }

    /// Read an environment variable from this VM environment.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<String> {
        self.store
            .get(key)
            .map(|v| v.to_string_lossy().into_owned())
    }
}

/// Invalid environment variable key or value supplied to [`BeamEnvironment::from_pairs`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid environment entry for key {key:?}")]
pub struct BeamEnvironmentError {
    /// Rejected variable key.
    pub key: String,
}

// ============================================================================
// Introspection (`MemoryStats` & `ProcessSummary`)
// ============================================================================

/// Point-in-time `OriginAlloc` memory counters across runtime categories, for
/// every VM in the host process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryStats {
    /// Live bytes in process heaps, mailboxes, and signal queues.
    pub processes_bytes: usize,
    /// Peak bytes in process heaps, mailboxes, and signal queues.
    pub processes_peak_bytes: usize,
    /// Live bytes in off-heap reference-counted binaries.
    pub binary_bytes: usize,
    /// Peak bytes in off-heap reference-counted binaries.
    pub binary_peak_bytes: usize,
    /// Live bytes in loaded bytecode and module metadata.
    pub code_bytes: usize,
    /// Peak bytes in loaded bytecode and module metadata.
    pub code_peak_bytes: usize,
    /// Live bytes in ETS and persistent-term storage.
    pub ets_bytes: usize,
    /// Peak bytes in ETS and persistent-term storage.
    pub ets_peak_bytes: usize,
}

impl MemoryStats {
    /// Total live bytes across all tracked categories.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.processes_bytes
            .saturating_add(self.binary_bytes)
            .saturating_add(self.code_bytes)
            .saturating_add(self.ets_bytes)
    }
}

/// Point-in-time summary of a single process slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessSummary {
    /// Canonical process identity.
    pub pid: Pid,
    /// Whether the process is currently alive.
    pub alive: bool,
    /// Queued unread messages in its mailbox.
    pub message_queue_len: u32,
    /// Total heap words held by the process.
    pub total_heap_words: u64,
    /// Minor garbage collections since the process's last full sweep, as
    /// `process_info(Pid, garbage_collection)` reports `minor_gcs`.
    pub minor_gc_count: u64,
    /// Whether `trap_exit` is enabled.
    pub trap_exit: bool,
}

/// Errors produced by process or VM introspection queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IntrospectionError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
}

// ============================================================================
// Errors (`SpawnError`, `EvalError`)
// ============================================================================

/// Why spawning a process or service failed.
#[derive(Clone, Debug, thiserror::Error)]
pub enum SpawnError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Requested registered name already belongs to a live process or port.
    #[error("name '{name}' is already registered")]
    AlreadyStarted {
        /// Conflicting registered name.
        name: Atom,
        /// Current live owner.
        existing: RegisteredNameOwner,
    },
    /// Requested registered name cannot be registered (OTP's `register/2`
    /// `badarg`): `undefined`, or not a valid atom.
    #[error("'{name}' cannot be a registered name")]
    InvalidName {
        /// Rejected name.
        name: String,
    },
    /// The VM is at its process limit (`+P`); BEAM `spawn` raises `system_limit` here.
    #[error("process limit reached")]
    ProcessLimitReached,
    /// `ThreadTierPool` ceiling reached; admission rejected immediately (`system_limit`).
    #[error("OS thread pool saturated at ceiling {ceiling}")]
    ThreadPoolSaturated {
        /// Configured thread ceiling.
        ceiling: usize,
    },
    /// The OS refused to create a thread for a thread-home process.
    #[error("OS thread creation failed ({kind:?}): {message}")]
    ThreadSpawnFailed {
        /// Underlying OS I/O error kind.
        kind: std::io::ErrorKind,
        /// Underlying OS error description.
        message: String,
    },
    /// Process or service initialization failed before readiness.
    ///
    /// A process whose body ended without reporting readiness fails with
    /// reason `noproc`. The failed process is killed; like any exit, its pid
    /// and registered name are released when its scheduler retires it, which
    /// can follow this error by a moment.
    #[error("initialization failed: {}", reason.display_limited(1024))]
    InitFailed {
        /// The exact reason term the initializer returned.
        reason: OwnedTerm,
    },
    /// A service initializer, or a supervised child's factory, panicked before
    /// readiness.
    #[error("initializer panicked: {message}")]
    FactoryPanicked {
        /// The panic message, truncated to the BEAM panic-message bound.
        message: String,
    },
    /// Process or service exceeded its configured `init_timeout`.
    ///
    /// The process is killed; as for [`Self::InitFailed`], its retirement can
    /// follow this error by a moment.
    #[error("initialization timed out after {timeout:?}")]
    InitTimeout {
        /// Configured initialization budget.
        timeout: Duration,
    },
}

impl SpawnError {
    pub(crate) fn from_spawn_blocking(err: crate::oneshot::SpawnBlockingError) -> Self {
        match err {
            crate::oneshot::SpawnBlockingError::SpawnFailed(io) => Self::ThreadSpawnFailed {
                kind: io.kind(),
                message: io.to_string(),
            },
            crate::oneshot::SpawnBlockingError::Panicked => Self::FactoryPanicked {
                message: "spawn blocking worker panicked".to_owned(),
            },
        }
    }
}

/// Why [`Node::with_process`] returned no value from its body.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ProcessScopeError {
    /// The process could not be spawned.
    #[error(transparent)]
    Spawn(#[from] SpawnError),
    /// The process ended before the body returned, for example from an exit
    /// signal or VM shutdown; the body was dropped.
    #[error("the process ended before its body returned")]
    Closed,
    /// The body panicked; the process was killed.
    #[error("the body panicked: {0}")]
    Panicked(String),
}

/// Existing owner of a conflicting locally registered name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisteredNameOwner {
    /// Owned by a live process.
    Pid(Pid),
    /// Owned by a live port.
    Port(erly_symbols::Port),
}

/// Why an isolated `.beam` evaluation (`Node::eval` / `eval_mfa`) failed.
#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    /// Runtime was built or booted without `.beam` execution.
    #[cfg_attr(
        not(feature = "beam-core"),
        error("BEAM execution is unavailable. Enable the `beam-core` Cargo feature")
    )]
    #[cfg_attr(
        feature = "beam-core",
        error(
            "BEAM execution is unavailable in this VM. For BEAM applications, omit `VmConfig::native_only()` and configure a `RuntimeBundle` or code paths with `VmConfig::library_dir()`"
        )
    )]
    Unavailable,
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Module name is not a valid BEAM atom.
    #[error("invalid module name {name:?}: {source}")]
    InvalidModuleName {
        /// Rejected module string.
        name: String,
        /// Underlying atom validation failure.
        #[source]
        source: erly_symbols::AtomError,
    },
    /// Function name is not a valid BEAM atom.
    #[error("invalid function name {name:?}: {source}")]
    InvalidFunctionName {
        /// Rejected function string.
        name: String,
        /// Underlying atom validation failure.
        #[source]
        source: erly_symbols::AtomError,
    },
    /// Target `M:F/A` is not exported.
    #[error("undef: {module}:{function}/{arity}{}", hint.as_deref().map(|h| format!(" ({h})")).unwrap_or_default())]
    Undef {
        /// Module name.
        module: String,
        /// Function name.
        function: String,
        /// Arity.
        arity: u32,
        /// Diagnostic suggestion (available arities, Elixir prefix, etc.).
        hint: Option<String>,
    },
    /// The arguments did not match the arity of the requested `Mfa` (checked
    /// before encoding arguments).
    #[error("arity mismatch calling {module}:{function}/{expected}: {got} argument(s) supplied")]
    ArityMismatch {
        /// Module name.
        module: String,
        /// Function name.
        function: String,
        /// Expected `Mfa.arity`.
        expected: u32,
        /// Number of arguments supplied.
        got: u32,
    },
    /// Evaluation deadline elapsed and the runner was cancelled.
    #[error("evaluation timed out")]
    Timeout,
    /// The function raised an uncaught `error`, `exit`, or `throw`.
    #[error("evaluation raised {}:{}", class.as_str(), reason.display_limited(1024))]
    Raised {
        /// The exception class.
        class: ExceptionClass,
        /// The exact exception reason.
        reason: OwnedTerm,
        /// Symbolic BEAM stacktrace (`[]` when none).
        stacktrace: OwnedTerm,
    },
    /// Argument failed `BeamEncode`, or the returned value exceeds a system limit.
    #[error("encode error: {0}")]
    Encode(CoreEncodeError),
    /// Return value failed `BeamDecode`; the returned term is kept.
    #[error("reply decode error: {error}")]
    Decode {
        /// The term the function returned.
        source: OwnedTerm,
        /// Underlying decode failure.
        #[source]
        error: CoreDecodeError,
    },
    /// Return value failed `BeamDecode`; retains the exact [`OwnedTerm`] and field/index path.
    #[error("reply decode error: {0}")]
    ResultDecode(dreamvm_nif::DecodeFailure),
    /// The process that asked for the evaluation was killed while the VM kept
    /// running, or the host worker driving it could not start or panicked.
    #[error("evaluation worker unavailable: {0}")]
    WorkerUnavailable(String),
    /// The runtime's reply envelope around the returned value is malformed.
    #[error("invalid reply: {0}")]
    InvalidReply(String),
}

impl EvalError {
    /// Borrow the source-preserving [`DecodeFailure`](dreamvm_nif::DecodeFailure) when
    /// this error is [`Self::ResultDecode`].
    #[must_use]
    pub const fn decode_failure(&self) -> Option<&dreamvm_nif::DecodeFailure> {
        match self {
            Self::ResultDecode(failure) => Some(failure),
            _ => None,
        }
    }

    /// Borrow the preserved raw return [`OwnedTerm`] when decoding failed.
    #[must_use]
    pub const fn raw_return_term(&self) -> Option<&OwnedTerm> {
        match self {
            Self::Decode { source, .. } => Some(source),
            Self::ResultDecode(failure) => Some(&failure.raw_term),
            _ => None,
        }
    }
}

/// Reduction and idle-wait budget for [`Node::eval_bounded`] and
/// [`Node::eval_bounded_blocking`].
///
/// - `max_reductions` bounds cumulative VM reductions while the evaluation runs,
///   checked between scheduler turns.
/// - `max_idle` bounds the wall time the evaluation spends with no BEAM process
///   runnable, such as a `receive` waiting for a message or a timer. Once those
///   waits add up to `max_idle` the evaluation ends, so a wait for a timer
///   further away than the remaining budget ends it when the budget runs out,
///   not at the timer. Time while any process is runnable is not charged. On a
///   busy host a timer can fire a little late, and that delay counts as waiting.
/// - Neither limit interrupts native code that does not yield, and neither
///   bounds memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntryBudget {
    /// Maximum reductions the evaluation may consume.
    pub max_reductions: u64,
    /// Maximum time the evaluation may wait with nothing runnable.
    pub max_idle: Duration,
}

/// Why [`Node::eval_bounded`] or [`Node::eval_bounded_blocking`] ended without a decoded value.
#[derive(Debug, thiserror::Error)]
pub enum BoundedEvalError {
    /// Underlying [`EvalError`] from [`Node::eval`].
    #[error(transparent)]
    Eval(#[from] EvalError),
    /// The run consumed more reductions than `budget.max_reductions`.
    #[error("evaluation used {used} reductions, more than its budget allows")]
    ReductionLimit {
        /// Reductions consumed when the runner was stopped.
        used: u64,
    },
    /// Nothing was runnable and waiting exceeded `budget.max_idle`.
    #[error("evaluation would have waited longer than its idle budget")]
    IdleLimit,
}

// ============================================================================
// Process Homes Typestate (`ProcessSpec<H>`, `ProcessHome`, `AsyncCtx`, `ThreadCtx`)
// ============================================================================

/// Marker types selecting a Rust process execution home on [`ProcessSpec`].
pub mod home {
    /// Cooperative async future home (`ProcessSpec::async_task`).
    pub struct AsyncTask;
    /// Dedicated bounded OS-thread home (`ProcessSpec::thread`).
    pub struct Thread;
    /// Scheduler-pinned stackful coroutine home (`ProcessSpec::fiber`).
    #[cfg(feature = "fiber")]
    pub struct Fiber;
}

mod private_home {
    pub trait Sealed {}
    impl Sealed for super::home::AsyncTask {}
    impl Sealed for super::home::Thread {}
    #[cfg(feature = "fiber")]
    impl Sealed for super::home::Fiber {}
}

/// Sealed marker trait implemented by [`home`] variants.
///
/// Three homes are available: `home::AsyncTask` (Tokio task),
/// `home::Thread` (bounded OS thread), and `home::Fiber` (VM fiber,
/// with the `fiber` feature). Most code infers the home from the spec
/// constructor (`ProcessSpec::async_task`, `thread`, or `fiber`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a valid DREAM process home",
    label = "not a process home type",
    note = "use `ProcessSpec::async_task(...)`, `ProcessSpec::thread(...)`, or `ProcessSpec::fiber(...)` to create a process"
)]
pub trait ProcessHome: private_home::Sealed + Send + 'static {}
impl ProcessHome for home::AsyncTask {}
impl ProcessHome for home::Thread {}
#[cfg(feature = "fiber")]
impl ProcessHome for home::Fiber {}

/// Sends a one-shot readiness result. A waiter that is a scheduler fiber
/// cannot block on the channel, so it is also woken with a `()` message.
struct ReadySender<T> {
    tx: mpsc::SyncSender<T>,
    wake: Option<(Node, RawWord)>,
}

impl<T> ReadySender<T> {
    fn channel(wake: Option<(Node, RawWord)>) -> (Self, mpsc::Receiver<T>) {
        let (tx, rx) = mpsc::sync_channel(1);
        (Self { tx, wake }, rx)
    }

    fn send(&self, value: T) {
        let _ = self.tx.send(value);
        if let Some((node, waiter)) = &self.wake {
            let _ = node.core.send(ProcessDest::raw_pid(*waiter), &());
        }
    }
}

/// Wakes a fiber that is polling a future by sending it a `()` message.
#[cfg(all(feature = "fiber", feature = "tokio"))]
struct FiberPoke {
    node: Node,
    pid: RawWord,
}

#[cfg(all(feature = "fiber", feature = "tokio"))]
impl std::task::Wake for FiberPoke {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let _ = self.node.core.send(ProcessDest::raw_pid(self.pid), &());
    }
}

/// A supervisor delivery deferred while it waits on a child.
pub(crate) enum SupDeferred {
    Exit {
        pid: Pid,
        reason: Option<String>,
        /// Full exit reason term preserved when cascading a parent exit.
        reason_term: OwnedTerm,
        /// The reason is `normal`, `shutdown` or `{shutdown, _}`, which
        /// stops a transient child for good (`supervisor.erl` `do_restart/3`).
        graceful: bool,
    },
    Call {
        req: OwnedTerm,
        from: ReplyTo,
    },
    /// Retry restarting from the child with this id after its start failed.
    RetryRestart {
        id: Atom,
    },
    /// A `SupervisorHandle` control command ordered behind earlier mailbox
    /// deliveries and ahead of later `RetryRestart` attempts.
    Command(SupCommand),
}

impl SupDeferred {
    /// The part of a supervisor mailbox delivery the supervisor acts on.
    fn from_delivery(delivery: Delivery<OwnedTerm>) -> Option<Self> {
        match delivery {
            Delivery::Exit {
                pid,
                reason_atom,
                reason,
            } => {
                let graceful = match reason_atom.as_deref() {
                    Some(atom) => matches!(atom, "normal" | "shutdown"),
                    None => reason
                        .decode::<(Atom, OwnedTerm)>()
                        .is_ok_and(|(tag, _)| tag.as_str() == "shutdown"),
                };
                Some(Self::Exit {
                    pid,
                    reason: reason_atom,
                    reason_term: reason,
                    graceful,
                })
            }
            Delivery::Call { msg, from } => Some(Self::Call { req: msg, from }),
            _ => None,
        }
    }
}

/// Deferred `EXIT`s and `$gen_call`s in arrival order, so the supervisor loop
/// handles them as OTP's `supervisor.erl` would from its mailbox.
pub(crate) type SupStashed = VecDeque<SupDeferred>;

/// How a spawner waits for a child to report readiness: an OS thread blocks
/// on the channel, while a supervisor fiber suspends so that its scheduler
/// keeps running the child, as OTP's supervisor awaits `proc_lib`'s ack.
#[cfg_attr(not(feature = "fiber"), allow(unused_lifetimes))]
pub(crate) enum ReadyWait<'w, 'f> {
    Thread,
    #[cfg(feature = "fiber")]
    Fiber {
        fiber: &'w mut Fiber<'f>,
        /// Only the Tokio `block_on` path reads the node, for its wake handle.
        #[cfg(feature = "tokio")]
        node: &'w Node,
        /// `EXIT`s and `$gen_call`s that arrive meanwhile, kept for the supervisor loop.
        stashed: &'w mut SupStashed,
    },
    #[cfg(not(feature = "fiber"))]
    #[doc(hidden)]
    _Phantom(PhantomData<(&'w (), &'f ())>),
}

impl ReadyWait<'_, '_> {
    /// The fiber to wake when readiness arrives, if the waiter is one.
    fn waker(&self, node: &Node) -> Option<(Node, RawWord)> {
        #[cfg(not(feature = "fiber"))]
        let _ = node;
        match self {
            Self::Thread => None,
            #[cfg(feature = "fiber")]
            Self::Fiber { fiber, .. } => Some((node.clone(), fiber.raw_pid())),
            #[cfg(not(feature = "fiber"))]
            Self::_Phantom(_) => unreachable!(),
        }
    }

    fn recv<T>(
        &mut self,
        rx: &mpsc::Receiver<T>,
        timeout: Option<Duration>,
    ) -> Result<T, mpsc::RecvTimeoutError> {
        match self {
            Self::Thread => match timeout {
                Some(timeout) => rx.recv_timeout(timeout),
                None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            },
            #[cfg(not(feature = "fiber"))]
            Self::_Phantom(_) => unreachable!(),
            #[cfg(feature = "fiber")]
            Self::Fiber { fiber, stashed, .. } => {
                // A timeout beyond the clock's range never expires, as `infinity`.
                let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
                loop {
                    match rx.try_recv() {
                        Ok(value) => return Ok(value),
                        Err(mpsc::TryRecvError::Disconnected) => {
                            return Err(mpsc::RecvTimeoutError::Disconnected);
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                    let slice = match deadline {
                        Some(deadline) => {
                            let left = deadline.saturating_duration_since(Instant::now());
                            if left.is_zero() {
                                return Err(mpsc::RecvTimeoutError::Timeout);
                            }
                            left.min(Duration::from_millis(50))
                        }
                        None => Duration::from_millis(50),
                    };
                    if let Ok(delivery) = fiber.recv_timeout::<OwnedTerm>(slice) {
                        stashed.extend(SupDeferred::from_delivery(delivery));
                    }
                }
            }
        }
    }

    /// Runs `future` to completion inside the VM's Tokio context. An OS
    /// thread blocks on it; a fiber polls it with a waker that pokes the
    /// fiber, suspending between polls so its scheduler keeps running.
    #[cfg(feature = "tokio")]
    fn block_on<F: Future>(&mut self, tokio: &tokio::runtime::Handle, future: F) -> F::Output {
        match self {
            Self::Thread => tokio.block_on(future),
            #[cfg(not(feature = "fiber"))]
            Self::_Phantom(_) => unreachable!(),
            #[cfg(feature = "fiber")]
            Self::Fiber {
                fiber,
                node,
                stashed,
            } => {
                let waker = std::task::Waker::from(Arc::new(FiberPoke {
                    node: (*node).clone(),
                    pid: fiber.raw_pid(),
                }));
                let mut cx = std::task::Context::from_waker(&waker);
                let mut future = std::pin::pin!(future);
                loop {
                    let polled = {
                        let _entered = tokio.enter();
                        future.as_mut().poll(&mut cx)
                    };
                    if let std::task::Poll::Ready(output) = polled {
                        return output;
                    }
                    if let Ok(delivery) = fiber.recv_timeout::<OwnedTerm>(Duration::from_millis(50))
                    {
                        stashed.extend(SupDeferred::from_delivery(delivery));
                    }
                }
            }
        }
    }

    /// Pauses without blocking a scheduler.
    fn pause(&mut self, duration: Duration) {
        match self {
            Self::Thread => std::thread::sleep(duration),
            #[cfg(feature = "fiber")]
            Self::Fiber { fiber, .. } => fiber.sleep(duration),
            #[cfg(not(feature = "fiber"))]
            Self::_Phantom(_) => unreachable!(),
        }
    }
}

/// A child's one-shot init result: ready, or the exit it failed with.
type InitResult = Result<(), ProcessExit>;

#[derive(Clone)]
struct InitGate(Arc<Mutex<Option<ReadySender<InitResult>>>>);

impl InitGate {
    fn new(wake: Option<(Node, RawWord)>) -> (Self, mpsc::Receiver<InitResult>) {
        let (sender, rx) = ReadySender::channel(wake);
        (Self(Arc::new(Mutex::new(Some(sender)))), rx)
    }

    fn noop() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    fn mark_ready(&self) {
        self.finish(Ok(()));
    }

    fn mark_failed(&self, err: ProcessExit) {
        self.finish(Err(err));
    }

    fn finish(&self, result: InitResult) {
        let sender = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(sender) = sender {
            sender.send(result);
        }
    }
}

struct InitPanicGuard(InitGate);

/// Reports a body that unwinds before settling readiness. Once readiness is
/// settled, its drop is a no-op.
impl Drop for InitPanicGuard {
    fn drop(&mut self) {
        self.0.mark_failed(ProcessExit::stop("rust_panic"));
    }
}

#[cfg(test)]
mod init_gate_tests {
    use super::*;

    /// Spawns `spec` and waits until its readiness gate is freed.
    fn gate_freed_after_exit<H>(node: &Node, spec: ProcessSpec<H>) -> bool {
        let (gate, _ready) = InitGate::new(None);
        let gate_alive = Arc::downgrade(&gate.0);
        let (core_spec, _, _) = spec
            .into_core_spec(node.clone(), gate)
            .expect("local core spec");
        node.core.spawn_process(core_spec).expect("process starts");
        let deadline = Instant::now() + Duration::from_secs(5);
        while gate_alive.strong_count() > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    /// A process whose readiness gate is dropped unsent, as when its body
    /// never runs: the process waits for mail and never reports.
    fn unreported() -> ProcessSpec<home::AsyncTask> {
        ProcessSpec {
            registered_name: None,
            initial_link: None,
            stack_bytes: DEFAULT_STACK_BYTES,
            trap_exit: false,
            init_timeout: None,
            action: ProcessSpecAction::Build(Box::new(|_node, _stack, init_gate| {
                drop(init_gate);
                let spec = CoreProcessSpec::async_fn(|ctx| async move {
                    let _ = ctx.recv_raw().await;
                });
                (spec, true)
            })),
            _home: PhantomData,
        }
    }

    /// A start whose readiness answer is dropped unsent fails with `noproc`,
    /// through both spawn routes, and leaves no process behind.
    #[test]
    fn an_unsent_readiness_answer_fails_the_start_with_noproc() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let node = vm.node();
        let noproc = |error: SpawnError| {
            matches!(error, SpawnError::InitFailed { reason }
                if reason.as_atom() == Some(Atom::known("noproc")))
        };
        let plain = node.spawn_process_blocking(unreported().registered(Atom::known("unreported")));
        assert!(
            plain.is_err_and(noproc),
            "spawn_process_blocking reports noproc"
        );
        let monitored = node.spawn_monitored_blocking(unreported());
        assert!(
            monitored.is_err_and(noproc),
            "spawn_monitored_blocking reports noproc"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while node.whereis("unreported").is_some() {
            assert!(Instant::now() < deadline, "the failed start is retired");
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = vm.stop_blocking();
    }

    #[test]
    fn a_finished_async_or_thread_process_frees_its_readiness_gate() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let node = vm.node();
        assert!(gate_freed_after_exit(
            node,
            ProcessSpec::async_task(|_ctx| async { Ok(()) })
        ));
        assert!(gate_freed_after_exit(
            node,
            ProcessSpec::async_task(|_ctx| async { Err(ProcessExit::normal()) })
        ));
        assert!(gate_freed_after_exit(
            node,
            ProcessSpec::thread(|_ctx| Ok(()))
        ));
        assert!(gate_freed_after_exit(
            node,
            ProcessSpec::thread(|_ctx| Err(ProcessExit::normal()))
        ));
        let _ = vm.stop_blocking();
    }

    #[test]
    fn unpolled_invoke_process_import_future_does_not_mark_init_ready() {
        use dreamvm_nif::imports::{AsyncProcessImportHost, ImportArgPack};

        static PROBE_IMPORT: BeamModuleImportDeclaration = BeamModuleImportDeclaration {
            module: "erlang",
            function: "node",
            arity: 0,
        };

        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let node = vm.node();

        // Constructing `invoke_process_import` without polling it must NOT mark
        // `init_gate` ready; returning an init failure must surface `InitFailed`.
        let unpolled = node.spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            let fut = ctx.invoke_process_import(&PROBE_IMPORT, ImportArgPack::empty());
            drop(fut);
            Err(ProcessExit::stop(Atom::known("init_aborted")))
        }));
        assert!(
            matches!(
                unpolled,
                Err(SpawnError::InitFailed { ref reason })
                    if reason.as_atom() == Some(Atom::known("init_aborted"))
            ),
            "unpolled invoke_process_import must not prematurely satisfy init_gate, got: {unpolled:?}"
        );

        // Polling the future DOES mark `init_gate` ready before awaiting completion.
        let polled = node.spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            let _ = ctx
                .invoke_process_import(&PROBE_IMPORT, ImportArgPack::empty())
                .await;
            Err(ProcessExit::stop(Atom::known("post_ready_exit")))
        }));
        assert!(
            polled.is_ok(),
            "polling invoke_process_import marks init_gate ready, got: {polled:?}"
        );

        let _ = vm.stop_blocking();
    }

    #[test]
    fn pdict_put_checks_key_length_and_atom_limit_on_async_and_thread_homes() {
        let limit = AtomLimit::new(8_192).unwrap();
        let vm = Vm::start_blocking(VmConfig::new().native_only().atom_limit(limit)).unwrap();
        let node = vm.node();
        for i in node.core.inner.atoms.len()..8_192 {
            node.intern_atom(&format!("pdict_limit_fill_{i}")).unwrap();
        }
        let check = |name_too_long: Result<Option<i64>, CallError>, at_limit| {
            assert!(matches!(
                name_too_long,
                Err(CallError::Atom(AtomInternError::NameTooLong))
            ));
            assert!(matches!(
                at_limit,
                Err(CallError::Atom(AtomInternError::TableFull { limit: 8_192 }))
            ));
        };
        let (thread, thread_exit) = node
            .spawn_monitored_blocking(ProcessSpec::thread(move |mut cx| {
                check(
                    cx.pdict_put(&"é".repeat(256), &1_i64),
                    cx.pdict_put::<_, i64>("pdict_limit_thread", &1_i64),
                );
                Ok(())
            }))
            .unwrap();
        let (_async, async_exit) = node
            .spawn_monitored_blocking(ProcessSpec::async_task(move |cx| async move {
                check(
                    cx.pdict_put(&"é".repeat(256), &1_i64).await,
                    cx.pdict_put::<_, i64>("pdict_limit_async", &1_i64).await,
                );
                Ok(())
            }))
            .unwrap();
        assert_eq!(
            thread_exit
                .wait_timeout_blocking(Duration::from_secs(2))
                .unwrap()
                .as_atom(),
            Some(Atom::known("normal"))
        );
        assert_eq!(
            async_exit
                .wait_timeout_blocking(Duration::from_secs(2))
                .unwrap()
                .as_atom(),
            Some(Atom::known("normal"))
        );
        drop(thread);
        let _ = vm.stop_blocking();
    }

    #[test]
    fn unpolled_apply_mfa_caught_future_does_not_mark_init_ready() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let node = vm.node();
        let target = Mfa::new(Atom::known("erlang"), Atom::known("node"), 0);

        let unpolled =
            node.spawn_process_blocking(ProcessSpec::async_task(move |ctx| async move {
                let fut = ctx.apply_mfa_caught::<OwnedTerm>(&target, ());
                drop(fut);
                Err(ProcessExit::stop(Atom::known("init_aborted")))
            }));
        assert!(
            matches!(
                unpolled,
                Err(SpawnError::InitFailed { ref reason })
                    if reason.as_atom() == Some(Atom::known("init_aborted"))
            ),
            "unpolled apply_mfa_caught must not prematurely satisfy init_gate, got: {unpolled:?}"
        );

        let _ = vm.stop_blocking();
    }
}

/// Async process execution context passed to [`ProcessSpec::async_task`].
#[derive(Clone)]
pub struct AsyncCtx {
    inner: CoreAsyncCtx,
    node: Node,
    init_gate: InitGate,
}

impl AsyncCtx {
    /// Read the VM extension registered under `T`.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.node.extension()
    }

    /// Read the VM extension registered under `T`, if present.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] after shutdown.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        self.node.try_extension()
    }

    /// The VM-internal word for this process's pid.
    #[inline]
    #[must_use]
    pub(crate) fn raw_pid(&self) -> RawWord {
        self.inner.raw_pid()
    }

    /// Canonical `erly_symbols::Pid` of this process.
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.inner.pid()
    }

    /// Owning [`Node`] handle.
    #[inline]
    #[must_use]
    pub const fn node(&self) -> &Node {
        &self.node
    }

    /// Process-bound `CoreResourceOwner` capability.
    #[inline]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.inner.resource_owner()
    }

    /// Acknowledges initialization readiness to the caller of `spawn_process`.
    pub fn ready(&mut self) {
        self.init_gate.mark_ready();
    }

    /// Awaits and classifies the next mailbox message into [`Delivery<T>`].
    /// Returns `None` only if the VM shuts down while waiting.
    pub async fn recv<T>(&mut self) -> Option<Delivery<T>>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        let det = self.inner.recv_raw().await;
        Some(self.node.classify(&det))
    }

    /// Takes the next mailbox message without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`TryRecvError::Empty`] when no message is waiting, or
    /// [`TryRecvError::Closed`] once the VM or this process has stopped and
    /// no unread messages remain.
    pub fn try_recv<T>(&mut self) -> Result<Delivery<T>, TryRecvError>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        if let Some(det) = self.inner.try_recv_raw() {
            return Ok(self.node.classify(&det));
        }
        if self.node.core.inner.stopped.load(Ordering::Acquire)
            || !self.node.core.is_alive_raw(self.inner.raw_pid())
        {
            return Err(TryRecvError::Closed);
        }
        Err(TryRecvError::Empty)
    }

    /// Traps `signal` for this process: each occurrence arrives as
    /// [`Delivery::Signal`] until the process exits. Trapping it again changes
    /// nothing. A trapped signal never takes its default action.
    ///
    /// # Errors
    ///
    /// Returns [`TrapSignalError::NotOwner`] unless the VM owns the OS signals
    /// ([`VmConfig::os_signals`]), and [`TrapSignalError::Uncatchable`] for SIGSTOP.
    pub fn trap_signal(&self, signal: OsSignal) -> Result<(), TrapSignalError> {
        Ok(self
            .node
            .core
            .inner
            .trap_signal_for(self.inner.raw_pid(), signal)?)
    }

    /// Awaits and classifies the next mailbox message up to `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout`] if `timeout` elapses with no message.
    pub async fn recv_timeout<T>(&mut self, timeout: Duration) -> Result<Delivery<T>, RecvTimeout>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        let det = self
            .inner
            .recv_raw_timeout(timeout)
            .await
            .ok_or(RecvTimeout)?;
        Ok(self.node.classify(&det))
    }

    /// Suspends asynchronously for `duration`.
    pub async fn sleep(&self, duration: Duration) {
        self.init_gate.mark_ready();
        self.inner.sleep(duration).await;
    }

    /// `put(Key, Value)` with the atom `key` in this process's dictionary,
    /// the same dictionary BEAM code applied on this pid reads with `get/1`.
    /// Returns the previous value.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] if `val` cannot be encoded or the previous value
    /// does not decode as `Prev`.
    pub async fn pdict_put<V, Prev>(&self, key: &str, val: &V) -> Result<Option<Prev>, CallError>
    where
        V: BeamEncode,
        Prev: for<'a> BeamDecode<'a>,
    {
        self.inner.pdict_put(key, val).await
    }

    /// `get(Key)` for the atom `key` in this process's dictionary.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] if the stored value does not decode as `V`.
    pub async fn pdict_get<V>(&self, key: &str) -> Result<Option<V>, CoreDecodeError>
    where
        V: for<'a> BeamDecode<'a>,
    {
        self.inner.pdict_get(key).await
    }

    /// Sends a typed fire-and-forget message to `target`. As with
    /// `erlang:send/2`, a message to a pid that has exited is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::NotRegistered`] for an unregistered name,
    /// [`SendError::Destination`] for a pid on another node when this VM has
    /// no distribution, and [`SendError::Encode`] for an unencodable message.
    pub fn send<M: BeamEncode>(
        &self,
        target: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), SendError> {
        self.inner.send(target, &msg)
    }

    /// Replies to a caller from [`Delivery::Call`]. The reply is this
    /// process's send, in order with its other sends.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if encoding fails. As with `gen_server:reply/2`, a
    /// reply to a caller that has exited is dropped.
    pub fn reply<R: BeamEncode>(&self, to: ReplyTo, reply: R) -> Result<(), SendError> {
        self.inner.reply(&to, &reply)
    }

    /// Performs a Drop-safe OTP `$gen_call` for a [`Request`] type.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] on timeout, `noproc`, server exit, self-call, or codec error.
    pub async fn call<R: Request>(
        &self,
        target: impl Into<ProcessDest>,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        self.init_gate.mark_ready();
        self.inner.call(target, &req, timeout).await
    }

    /// Calls `M:F(Args)` as this process: the same pid, mailbox, and process dictionary.
    ///
    /// It resolves as `erlang:apply/3` does: a loaded or BIF export, or a module
    /// autoloaded from the code path.
    ///
    /// Arguments encode before the future is returned and can be dropped before
    /// awaiting it.
    ///
    /// Dropped before the scheduler starts it, the call never runs. Once its
    /// BEAM code runs as this process it cannot be abandoned halfway, so a
    /// [`Node::with_process`] body that drops it then ends the process with
    /// `kill`.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] if BEAM execution is unavailable or codec conversion fails.
    pub fn apply<'ctx, Resp>(
        &'ctx self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        let call = self.inner.apply(module, function, args);
        async move {
            self.init_gate.mark_ready();
            call.await
        }
    }

    /// Evaluates a function on a separate BEAM process with a timeout.
    /// See [`Node::eval`] for argument and cancellation behavior.
    ///
    /// # Errors
    /// Returns [`EvalError`] if evaluation fails.
    pub fn eval<'ctx, Resp>(
        &'ctx self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'a> BeamDecode<'a> + Send + 'static,
    {
        let evaluation = self.node.eval(module, function, args, timeout);
        async move {
            self.init_gate.mark_ready();
            evaluation.await
        }
    }

    /// Evaluates a parsed MFA on a separate BEAM process with a timeout.
    /// See [`Node::eval_mfa`] for argument and cancellation behavior.
    ///
    /// # Errors
    /// Returns [`EvalError`] on arity mismatch or evaluation failure.
    pub fn eval_mfa<'ctx, Resp>(
        &'ctx self,
        target: impl core::borrow::Borrow<Mfa>,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'a> BeamDecode<'a> + Send + 'static,
    {
        let evaluation = self.node.eval_mfa(target, args, timeout);
        async move {
            self.init_gate.mark_ready();
            evaluation.await
        }
    }

    /// `link(Pid)`: links this process with `pid`.
    ///
    /// Like every link, monitor and exit call on this context, it queues the
    /// signal behind this process's earlier sends and returns without waiting
    /// for it to be delivered, as BEAM signals are asynchronous.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::NoProcess`] if `pid` does not exist and
    /// this process does not trap exits, as OTP's `link/1` raises `noproc`.
    pub fn link(&self, pid: &Pid) -> Result<(), ProcessEffectError> {
        crate::process_effects::link(self, pid)
    }

    /// `unlink(Pid)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, or `pid` is on another node
    /// and this VM runs no distribution.
    pub fn unlink(&self, pid: &Pid) -> Result<(), ProcessEffectError> {
        crate::process_effects::unlink(self, pid)
    }

    /// `exit(Pid, Reason)`: sends an exit signal; `kill` cannot be trapped.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, `pid` is on another node
    /// and this VM runs no distribution, or
    /// the reason cannot be encoded.
    pub fn exit(&self, pid: &Pid, reason: impl IntoStopReason) -> Result<(), ProcessEffectError> {
        crate::process_effects::exit(self, pid, reason)
    }

    /// `monitor(process, Pid)`: a monitor whose `DOWN` arrives as
    /// [`Delivery::Down`], immediately with `noproc` if `pid` is gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, or `pid` is on another node
    /// and this VM runs no distribution.
    pub fn monitor(&self, pid: &Pid) -> Result<ProcessMonitor, ProcessEffectError> {
        crate::process_effects::monitor(self, pid)
    }

    /// `demonitor(Ref)`: removes the monitor, as `erlang:demonitor/1` does. A
    /// `DOWN` this process has already received stays in its mailbox; one still
    /// in flight never arrives. Like `demonitor/1`, it does not report whether
    /// the monitor was still active.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stopped.
    pub fn demonitor(&self, monitor: &ProcessMonitor) -> Result<(), ProcessEffectError> {
        crate::process_effects::demonitor(self, monitor)
    }

    /// `erlang:send_after(Time, Dest, Msg)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, the destination is
    /// remote, or `msg` cannot be encoded.
    pub fn send_after<M: BeamEncode>(
        &self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        crate::process_effects::arm_timer(self, to.into(), &msg, delay, false)
    }

    /// `erlang:start_timer(Time, Dest, Msg)`: delivers `{timeout, TimerRef, Msg}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] as [`Self::send_after`] does.
    pub fn start_timer<M: BeamEncode>(
        &self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        crate::process_effects::arm_timer(self, to.into(), &msg, delay, true)
    }

    /// `erlang:cancel_timer(TimerRef)`: the time that was left, or `None` if
    /// the timer already fired or was cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn cancel_timer(&self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        crate::process_effects::cancel_timer(self, timer)
    }

    /// `erlang:read_timer(TimerRef)`: the time left, or `None` if the timer is gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn read_timer(&self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        crate::process_effects::read_timer(self, timer)
    }

    /// Calls `M:F(Args)` as this process, catching BEAM exceptions.
    ///
    /// It resolves as `erlang:apply/3` does: a loaded or BIF export, or a module
    /// autoloaded from the code path. It catches what an Erlang `try` catches; a
    /// `max_heap_size` kill or an exit signal still ends the process. Dropping
    /// it behaves as for [`Self::apply`].
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] if BEAM execution is unavailable, target raises, or codecs fail.
    pub fn apply_caught<'ctx, Resp>(
        &'ctx self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        let call = self.inner.apply_caught(module, function, args);
        async move {
            self.init_gate.mark_ready();
            call.await
        }
    }

    /// Calls `M:F(Args)` as this process using a heterogeneous [`EvalArgs`]
    /// tuple (`()`, `(a0,)`, ..., up to 16-tuples), checking `args.arity() == target.arity`
    /// **before** encoding a single word and encoding borrowed arguments synchronously before awaiting.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] on arity mismatch, unavailable BEAM runtime, uncaught BEAM
    /// exception, encode failure, or source-preserving [`DecodeFailure`](dreamvm_nif::DecodeFailure).
    pub fn apply_mfa_caught<'ctx, Resp>(
        &'ctx self,
        target: impl core::borrow::Borrow<Mfa>,
        cohort: impl EvalArgs,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        let fut = self.inner.apply_mfa_caught(target, cohort);
        async move {
            self.init_gate.mark_ready();
            fut.await
        }
    }
}

/// Dedicated bounded OS-thread execution context passed to [`ProcessSpec::thread`].
pub struct ThreadCtx<'ctx, 'raw> {
    inner: &'ctx mut CoreThreadCtx<'raw>,
    node: Node,
    init_gate: InitGate,
}

impl ThreadCtx<'_, '_> {
    /// Read the VM extension registered under `T`.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.node.extension()
    }

    /// Read the VM extension registered under `T`, if present.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] after shutdown.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        self.node.try_extension()
    }

    /// Calls `M:F(Args)` as this process: the same pid, mailbox, and process
    /// dictionary. The thread waits while its scheduler runs the BEAM code.
    ///
    /// It resolves as `erlang:apply/3` does: a loaded or BIF export, or a module
    /// autoloaded from the code path. An uncaught BEAM exception ends the process.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] if BEAM execution is unavailable, the process has
    /// ended, or codec conversion fails.
    pub fn apply<Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        self.inner.apply(module, function, args)
    }

    /// Calls `M:F(Args)` as this process, catching BEAM exceptions.
    ///
    /// It resolves as `erlang:apply/3` does: a loaded or BIF export, or a module
    /// autoloaded from the code path.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::Raised`] for a BEAM exception, and [`EvalError`]
    /// if BEAM execution is unavailable, the process has ended, or codec
    /// conversion fails.
    pub fn apply_caught<Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        self.inner.apply_caught(module, function, args)
    }

    /// Calls `M:F(Args)` as this OS-thread process using a heterogeneous
    /// [`EvalArgs`] tuple (`()`, `(a0,)`, ..., up to
    /// 16-tuples), checking `args.arity() == target.arity` **before** encoding a single word.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] on arity mismatch, unavailable BEAM runtime, uncaught BEAM
    /// exception, encode failure, or source-preserving [`DecodeFailure`](dreamvm_nif::DecodeFailure).
    pub fn apply_mfa_caught<Resp>(
        &mut self,
        target: impl core::borrow::Borrow<Mfa>,
        cohort: impl EvalArgs,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        self.inner.apply_mfa_caught(target, cohort)
    }

    /// Evaluates a function on a separate BEAM process with a timeout.
    ///
    /// # Errors
    /// See [`Node::eval_blocking`].
    pub fn eval<Resp>(
        &self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        self.node.eval_blocking(module, function, args, timeout)
    }

    /// Evaluates a parsed MFA on a separate BEAM process with a timeout.
    ///
    /// # Errors
    /// See [`Node::eval_mfa_blocking`].
    pub fn eval_mfa<Resp>(
        &self,
        target: impl core::borrow::Borrow<Mfa>,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        self.node.eval_mfa_blocking(target, args, timeout)
    }

    /// The VM-internal word for this OS-thread process's pid.
    #[inline]
    #[must_use]
    pub(crate) fn raw_pid(&self) -> RawWord {
        self.inner.raw_pid()
    }

    /// Canonical `erly_symbols::Pid` of this OS-thread process.
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.inner.pid()
    }

    /// Process-bound `CoreResourceOwner` capability.
    #[inline]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.inner.resource_owner()
    }

    /// Acknowledges initialization readiness to the caller of `spawn_process`.
    pub fn ready(&mut self) {
        self.init_gate.mark_ready();
    }

    /// Blocks waiting for the next mailbox message, classifying it into [`Delivery<T>`].
    /// Returns `None` if the actor is terminated or the VM shuts down.
    pub fn recv<T>(&mut self) -> Option<Delivery<T>>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        loop {
            if self.node.core.inner.stopped.load(Ordering::Acquire)
                || !self.node.core.is_alive_raw(self.inner.raw_pid())
            {
                return None;
            }
            if let Some(det) = self.inner.recv_raw(Duration::from_millis(50)) {
                return Some(self.node.classify(&det));
            }
        }
    }

    /// Takes the next mailbox message without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`TryRecvError::Empty`] when no message is waiting, or
    /// [`TryRecvError::Closed`] once this process or the VM has stopped.
    pub fn try_recv<T>(&mut self) -> Result<Delivery<T>, TryRecvError>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        if let Some(det) = self.inner.recv_raw(Duration::ZERO) {
            return Ok(self.node.classify(&det));
        }
        if self.node.core.inner.stopped.load(Ordering::Acquire)
            || !self.node.core.is_alive_raw(self.inner.raw_pid())
        {
            Err(TryRecvError::Closed)
        } else {
            Err(TryRecvError::Empty)
        }
    }

    /// Traps `signal` for this process: each occurrence arrives as
    /// [`Delivery::Signal`] until the process exits. Trapping it again changes
    /// nothing. A trapped signal never takes its default action.
    ///
    /// # Errors
    ///
    /// Returns [`TrapSignalError::NotOwner`] unless the VM owns the OS signals
    /// ([`VmConfig::os_signals`]), and [`TrapSignalError::Uncatchable`] for SIGSTOP.
    pub fn trap_signal(&self, signal: OsSignal) -> Result<(), TrapSignalError> {
        Ok(self
            .node
            .core
            .inner
            .trap_signal_for(self.inner.raw_pid(), signal)?)
    }

    /// Blocks up to `timeout` waiting for the next mailbox message.
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout`] on timeout or mailbox closure.
    pub fn recv_timeout<T>(&mut self, timeout: Duration) -> Result<Delivery<T>, RecvTimeout>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        let det = self.inner.recv_raw(timeout).ok_or(RecvTimeout)?;
        Ok(self.node.classify(&det))
    }

    /// Sends a typed fire-and-forget message to `target`. As with
    /// `erlang:send/2`, a message to a pid that has exited is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::NotRegistered`] for an unregistered name,
    /// [`SendError::Destination`] for a pid on another node when this VM has
    /// no distribution, and [`SendError::Encode`] for an unencodable message.
    pub fn send<M: BeamEncode>(
        &mut self,
        target: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), SendError> {
        self.inner.send(target, &msg)
    }

    /// Replies to a caller from [`Delivery::Call`]. The reply is this
    /// process's send, in order with its other sends.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if encoding fails. As with `gen_server:reply/2`, a
    /// reply to a caller that has exited is dropped.
    pub fn reply<R: BeamEncode>(&mut self, to: ReplyTo, reply: R) -> Result<(), SendError> {
        self.inner.reply(&to, &reply)
    }

    /// Synchronous OTP `$gen_call` for a [`Request`] type.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] on timeout, `noproc`, server exit, self-call, or codec error.
    pub fn call<R: Request>(
        &mut self,
        target: impl Into<ProcessDest>,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        self.init_gate.mark_ready();
        self.inner.call(target, &req, timeout)
    }

    /// `link(Pid)`: links this process with `pid`.
    ///
    /// Like every link, monitor and exit call on this context, it queues the
    /// signal behind this process's earlier sends and returns without waiting
    /// for it to be delivered, as BEAM signals are asynchronous.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::NoProcess`] if `pid` does not exist and
    /// this process does not trap exits, as OTP's `link/1` raises `noproc`.
    pub fn link(&self, pid: &Pid) -> Result<(), ProcessEffectError> {
        crate::process_effects::link(self, pid)
    }

    /// `unlink(Pid)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, or `pid` is on another node
    /// and this VM runs no distribution.
    pub fn unlink(&self, pid: &Pid) -> Result<(), ProcessEffectError> {
        crate::process_effects::unlink(self, pid)
    }

    /// `exit(Pid, Reason)`: sends an exit signal; `kill` cannot be trapped.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, `pid` is on another node
    /// and this VM runs no distribution, or
    /// the reason cannot be encoded.
    pub fn exit(&self, pid: &Pid, reason: impl IntoStopReason) -> Result<(), ProcessEffectError> {
        crate::process_effects::exit(self, pid, reason)
    }

    /// `monitor(process, Pid)`: a monitor whose `DOWN` arrives as
    /// [`Delivery::Down`], immediately with `noproc` if `pid` is gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, or `pid` is on another node
    /// and this VM runs no distribution.
    pub fn monitor(&self, pid: &Pid) -> Result<ProcessMonitor, ProcessEffectError> {
        crate::process_effects::monitor(self, pid)
    }

    /// `demonitor(Ref)`: removes the monitor, as `erlang:demonitor/1` does. A
    /// `DOWN` this process has already received stays in its mailbox; one still
    /// in flight never arrives. Like `demonitor/1`, it does not report whether
    /// the monitor was still active.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stopped.
    pub fn demonitor(&self, monitor: &ProcessMonitor) -> Result<(), ProcessEffectError> {
        crate::process_effects::demonitor(self, monitor)
    }

    /// `erlang:send_after(Time, Dest, Msg)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, the destination is
    /// remote, or `msg` cannot be encoded.
    pub fn send_after<M: BeamEncode>(
        &self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        crate::process_effects::arm_timer(self, to.into(), &msg, delay, false)
    }

    /// `erlang:start_timer(Time, Dest, Msg)`: delivers `{timeout, TimerRef, Msg}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] as [`Self::send_after`] does.
    pub fn start_timer<M: BeamEncode>(
        &self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        crate::process_effects::arm_timer(self, to.into(), &msg, delay, true)
    }

    /// `erlang:cancel_timer(TimerRef)`: the time that was left, or `None` if
    /// the timer already fired or was cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn cancel_timer(&self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        crate::process_effects::cancel_timer(self, timer)
    }

    /// `erlang:read_timer(TimerRef)`: the time left, or `None` if the timer is gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn read_timer(&self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        crate::process_effects::read_timer(self, timer)
    }

    /// Borrows this VM's [`Node`] handle.
    #[must_use]
    pub const fn node(&self) -> &Node {
        &self.node
    }

    /// `put(Key, Value)` with the atom `key` in this process's dictionary,
    /// the same dictionary BEAM code applied on this pid reads with `get/1`.
    /// Returns the previous value.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] if `val` cannot be encoded or the previous value
    /// does not decode as `Prev`.
    pub fn pdict_put<V, Prev>(&mut self, key: &str, val: &V) -> Result<Option<Prev>, CallError>
    where
        V: BeamEncode,
        Prev: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        self.inner.pdict_put(key, val)
    }

    /// `get(Key)` for the atom `key` in this process's dictionary.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] if the stored value does not decode as `V`.
    pub fn pdict_get<V>(&mut self, key: &str) -> Result<Option<V>, CoreDecodeError>
    where
        V: for<'a> BeamDecode<'a>,
    {
        self.init_gate.mark_ready();
        self.inner.pdict_get(key)
    }
}

/// Straight-line handle lent to a stackful fiber process body (`&mut Fiber<'_>`).
///
/// A `Fiber` lives solely on its coroutine stack on the pinned scheduler thread,
/// so local variables across suspension points may freely include `!Send` types
/// such as `std::rc::Rc`.
#[cfg(feature = "fiber")]
pub struct Fiber<'y> {
    inner: dreamvm_fiber::Fiber<'y>,
    node: Node,
}

#[cfg(feature = "fiber")]
impl Fiber<'_> {
    /// The node hosting this fiber.
    #[must_use]
    pub const fn node(&self) -> &Node {
        &self.node
    }

    /// Read the VM extension registered under `T`.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.node.extension()
    }

    /// Read the VM extension registered under `T`, if present.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] after shutdown.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        self.node.try_extension()
    }

    #[inline(always)]
    #[must_use]
    pub(crate) const fn raw_pid(&self) -> RawWord {
        self.inner.raw_pid()
    }

    /// Terminates this fiber itself with an arbitrary stop reason term.
    pub(crate) fn exit_self(&mut self, reason: impl IntoStopReason) -> ! {
        self.inner.exit_self(reason)
    }

    /// Traps `signal` for this process: each occurrence arrives as
    /// [`Delivery::Signal`] until the process exits.
    ///
    /// # Errors
    ///
    /// Returns [`TrapSignalError::NotOwner`] unless the VM owns the OS signals,
    /// and [`TrapSignalError::Uncatchable`] for SIGSTOP.
    pub fn trap_signal(
        &self,
        signal: dreamvm_resources::os_signal::OsSignal,
    ) -> Result<(), TrapSignalError> {
        self.inner.trap_signal(signal)
    }

    /// Returns this fiber's canonical [`Pid`].
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.inner.pid()
    }

    /// Borrows this fiber's [`CoreResourceOwner`] capability.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.inner.resource_owner()
    }

    /// Suspends until a mailbox message arrives and classifies it into [`Delivery<T>`].
    pub fn recv<T>(&mut self) -> Delivery<T>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.inner.recv()
    }

    /// Non-blocking check for the next mailbox message, classified into [`Delivery<T>`].
    pub fn try_recv<T>(&mut self) -> Option<Delivery<T>>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.inner.try_recv()
    }

    /// Suspends until a mailbox message arrives or `timeout` elapses.
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout`] if `timeout` elapses before any message arrives.
    pub fn recv_timeout<T>(&mut self, timeout: Duration) -> Result<Delivery<T>, RecvTimeout>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.inner.recv_timeout(timeout)
    }

    /// Cooperatively sleeps for `duration`.
    pub fn sleep(&mut self, duration: Duration) {
        self.inner.sleep(duration);
    }

    /// Sends a typed fire-and-forget message to `dest`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError`] on unregistered name, remote unsupported, or encode failure.
    pub fn send<M: BeamEncode>(
        &mut self,
        dest: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), FiberSendError> {
        self.inner.send(dest.into().into_fiber_dest(), msg)
    }

    /// Sends an OTP `{'$gen_cast', Msg}` envelope to `dest`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError`] on unregistered name, remote unsupported, or encode failure.
    pub fn cast<M: BeamEncode>(
        &mut self,
        dest: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), FiberSendError> {
        self.inner.cast(dest.into().into_fiber_dest(), msg)
    }

    /// Sends `{Tag, Reply}` back to the caller identified by [`ReplyTo`].
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError`] if `reply` fails `BeamEncode`.
    pub fn reply<R: BeamEncode>(&mut self, to: ReplyTo, reply: R) -> Result<(), FiberSendError> {
        self.inner.reply(to, reply)
    }

    /// Performs a synchronous cooperative OTP `$gen_call` for a [`Request`] type.
    ///
    /// # Errors
    ///
    /// Returns [`FiberCallError`] on timeout, `noproc`, server exit, self-call, or codec error.
    pub fn call<R: Request>(
        &mut self,
        dest: impl Into<ProcessDest>,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, FiberCallError> {
        self.inner.call(dest.into().into_fiber_dest(), req, timeout)
    }

    /// Performs a synchronous cooperative OTP `$gen_call` with explicit request/reply types.
    ///
    /// # Errors
    ///
    /// Returns [`FiberCallError`] on timeout, `noproc`, server exit, self-call, or codec error.
    pub fn call_raw<Req, Resp>(
        &mut self,
        dest: impl Into<ProcessDest>,
        req: Req,
        timeout: Duration,
    ) -> Result<Resp, FiberCallError>
    where
        Req: BeamEncode,
        Resp: for<'a> BeamDecode<'a>,
    {
        self.inner
            .call_raw(dest.into().into_fiber_dest(), req, timeout)
    }

    /// Establishes a bidirectional OTP link with `pid`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, `pid` does not exist
    /// while `trap_exit` is false, or distribution is unavailable.
    pub fn link(&mut self, pid: &Pid) -> Result<(), ProcessEffectError> {
        self.inner.link(pid)
    }

    /// Removes the bidirectional OTP link with `pid`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped or distribution is unavailable.
    pub fn unlink(&mut self, pid: &Pid) -> Result<(), ProcessEffectError> {
        self.inner.unlink(pid)
    }

    /// Starts monitoring `pid`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped or distribution is unavailable.
    pub fn monitor(&mut self, pid: &Pid) -> Result<ProcessMonitor, ProcessEffectError> {
        self.inner.monitor(pid)
    }

    /// Stops a monitor created by [`Self::monitor`].
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped.
    pub fn demonitor(&mut self, monitor: &ProcessMonitor) -> Result<(), ProcessEffectError> {
        self.inner.demonitor(monitor)
    }

    /// Sends an exit signal `reason` to `pid`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, distribution is unavailable,
    /// or `reason` fails to encode.
    pub fn exit(
        &mut self,
        pid: &Pid,
        reason: impl IntoStopReason,
    ) -> Result<(), ProcessEffectError> {
        self.inner.exit(pid, reason)
    }

    /// Enables or disables `trap_exit` on this fiber's own process.
    pub fn trap_exit(&mut self, enabled: bool) {
        self.inner.trap_exit(enabled);
    }

    /// Registers a local process name for this fiber's own PID.
    ///
    /// # Errors
    ///
    /// Returns `Err` if `name` is longer than an atom may be (255 characters),
    /// is `"undefined"`, or is already bound, or if it would be a new atom and
    /// the VM's atom table is full.
    pub fn register(&mut self, name: &str) -> Result<(), String> {
        self.inner.register(name)
    }

    /// Calls `M:F(Args)` as this fiber: the same pid, mailbox, and process dictionary.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on encode/decode error or if BEAM execution is unavailable.
    pub fn apply<Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
    ) -> Result<Resp, FiberApplyError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.inner.apply(module, function, args)
    }

    /// Calls `M:F(Args)` as this fiber, catching BEAM exceptions.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on exception, codec error, or unavailable BEAM execution.
    pub fn apply_caught<Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
    ) -> Result<Resp, FiberApplyError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.inner.apply_caught(module, function, args)
    }

    /// Calls `M:F(Args)` as this fiber using a heterogeneous tuple of arguments, catching exceptions.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on arity mismatch, exception, codec error, or unavailable BEAM execution.
    pub fn apply_mfa_caught<Resp>(
        &mut self,
        target: impl core::borrow::Borrow<Mfa>,
        cohort: impl EvalArgs,
    ) -> Result<Resp, FiberApplyError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.inner.apply_mfa_caught(target, cohort)
    }

    /// Evaluates `M:F(Args)` on an isolated runner actor with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on timeout, exception, codec error, or unavailable BEAM execution.
    pub fn eval<Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> Result<Resp, FiberApplyError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.inner.eval(module, function, args, timeout)
    }

    /// Evaluates a parsed [`Mfa`] on an isolated runner actor with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on arity mismatch, timeout, exception, or codec error.
    pub fn eval_mfa<Resp>(
        &mut self,
        target: &Mfa,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> Result<Resp, FiberApplyError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        self.inner.eval_mfa(target, args, timeout)
    }

    /// Evaluates a parsed [`Mfa`] with pre-encoded [`OwnedTerm`] arguments on an isolated runner.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on arity mismatch, timeout, exception, or codec error.
    pub fn eval_terms_mfa(
        &mut self,
        target: &Mfa,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, FiberApplyError> {
        self.inner.eval_terms_mfa(target, args, timeout)
    }

    /// `erlang:send_after(Time, Dest, Msg)`: sends `msg` to `to` after `delay`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, encoding fails, or the timer worker fails.
    pub fn send_after<M: BeamEncode>(
        &mut self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        self.inner
            .send_after(to.into().into_fiber_dest(), msg, delay)
    }

    /// `erlang:start_timer(Time, Dest, Msg)`: sends `{timeout, Ref, Msg}` to `to` after `delay`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, encoding fails, or the timer worker fails.
    pub fn start_timer<M: BeamEncode>(
        &mut self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        self.inner
            .start_timer(to.into().into_fiber_dest(), msg, delay)
    }

    /// `erlang:read_timer(TimerRef)`: the time left, or `None` if the timer is gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn read_timer(&mut self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        self.inner.read_timer(timer)
    }

    /// `erlang:cancel_timer(TimerRef)`: the time that was left, or `None` if gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn cancel_timer(&mut self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        self.inner.cancel_timer(timer)
    }
}

#[cfg(feature = "fiber")]
impl ImportArgumentEncoder for Fiber<'_> {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        self.inner.begin_import_args(arity)
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        self.inner.encode_import_arg(value)
    }
}

#[cfg(feature = "fiber")]
impl PrepareProcessImportHost for Fiber<'_> {
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        self.inner.check_process_import_available()
    }
}

#[cfg(feature = "fiber")]
impl dreamvm_nif::imports::FiberImportHost for Fiber<'_> {
    fn invoke_import_fiber(
        &mut self,
        declaration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError> {
        self.inner.invoke_import_fiber(declaration, args, timeout)
    }
}

#[cfg(feature = "fiber")]
impl dreamvm_nif::imports::FiberProcessImportHost for Fiber<'_> {
    fn invoke_process_import(
        &mut self,
        declaration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> Result<ImportReply, ImportError> {
        self.inner.invoke_process_import(declaration, args)
    }
}

impl crate::process_effects::EffectHost for ThreadCtx<'_, '_> {
    fn effect_node(&self) -> &Arc<crate::core_host::homes::CoreNodeInner> {
        self.inner.node_inner()
    }

    fn effect_self(&self) -> RawWord {
        self.inner.raw_pid()
    }

    fn push_effect(&self, effect: dreamvm_core_actor::ProcessEffect) {
        self.inner.effect(effect);
    }
}

impl crate::process_effects::EffectHost for AsyncCtx {
    fn effect_node(&self) -> &Arc<crate::core_host::homes::CoreNodeInner> {
        self.inner.node_inner()
    }

    fn effect_self(&self) -> RawWord {
        self.inner.raw_pid()
    }

    fn push_effect(&self, effect: dreamvm_core_actor::ProcessEffect) {
        self.inner.effect(effect);
    }
}

type ProcessSpecBuilderFn =
    Box<dyn FnOnce(Node, usize, InitGate) -> (CoreProcessSpec, bool) + Send + 'static>;

enum ProcessSpecAction {
    Build(ProcessSpecBuilderFn),
}

enum ProcessLink {
    Handle(ProcessHandle),
    Raw(RawWord),
}

/// Typestate specification for spawning a Rust process (`async_task`, `thread`, or `fiber`).
#[must_use = "a process specification does nothing until it is spawned or added to a supervisor"]
pub struct ProcessSpec<H = home::AsyncTask> {
    registered_name: Option<String>,
    initial_link: Option<ProcessLink>,
    stack_bytes: usize,
    trap_exit: bool,
    init_timeout: Option<Duration>,
    action: ProcessSpecAction,
    _home: PhantomData<H>,
}

impl ProcessSpec<home::AsyncTask> {
    /// Construct an async future process specification (`home::AsyncTask`).
    pub fn async_task<F, Fut>(factory: F) -> Self
    where
        F: FnOnce(AsyncCtx) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), ProcessExit>> + Send + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            stack_bytes: DEFAULT_STACK_BYTES,
            trap_exit: false,
            init_timeout: None,
            action: ProcessSpecAction::Build(Box::new(move |node, _stack, init_gate| {
                let spec = CoreProcessSpec::async_fn(move |core_ctx| async move {
                    let exit_ctx = core_ctx.clone();
                    let panic_guard = InitPanicGuard(init_gate.clone());
                    let ctx = AsyncCtx {
                        inner: core_ctx,
                        node: node.clone(),
                        init_gate: init_gate.clone(),
                    };
                    match factory(ctx).await {
                        Ok(()) => {
                            init_gate.mark_ready();
                            drop(panic_guard);
                        }
                        Err(exit) => {
                            init_gate.mark_failed(exit.clone());
                            drop(panic_guard);
                            let reason = crate::core_host::homes::encode_exit_reason(
                                &node.core.inner.atoms,
                                &exit.reason_atom,
                                exit.shutdown_detail(),
                            );
                            exit_ctx.raise_exit_detached(reason).await;
                        }
                    }
                });
                (spec, true)
            })),
            _home: PhantomData,
        }
    }
}

impl ProcessSpec<home::Thread> {
    /// Construct a dedicated bounded OS-thread process specification (`home::Thread`).
    pub fn thread<F>(body: F) -> Self
    where
        F: for<'ctx, 'raw> FnOnce(ThreadCtx<'ctx, 'raw>) -> Result<(), ProcessExit>
            + Send
            + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            stack_bytes: DEFAULT_STACK_BYTES,
            trap_exit: false,
            init_timeout: None,
            action: ProcessSpecAction::Build(Box::new(move |node, _stack, init_gate| {
                let atoms = Arc::clone(&node.core.inner.atoms);
                let spec = CoreProcessSpec::thread_detached(move |raw_tctx| {
                    let panic_guard = InitPanicGuard(init_gate.clone());
                    let tctx = ThreadCtx {
                        inner: raw_tctx,
                        node,
                        init_gate: init_gate.clone(),
                    };
                    let res = body(tctx);
                    match &res {
                        Ok(()) => init_gate.mark_ready(),
                        Err(exit) => init_gate.mark_failed(exit.clone()),
                    }
                    drop(panic_guard);
                    res.map_err(|exit| {
                        crate::core_host::homes::encode_exit_reason(
                            &atoms,
                            &exit.reason_atom,
                            exit.shutdown_detail(),
                        )
                    })
                });
                (spec, true)
            })),
            _home: PhantomData,
        }
    }
}

#[cfg(feature = "fiber")]
impl ProcessSpec<home::Fiber> {
    /// Construct a straight-line stackful coroutine process specification (`home::Fiber`).
    pub fn fiber<F>(body: F) -> Self
    where
        F: FnOnce(&mut Fiber<'_>) -> Result<(), ProcessExit> + Send + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            stack_bytes: DEFAULT_STACK_BYTES,
            trap_exit: false,
            init_timeout: None,
            action: ProcessSpecAction::Build(Box::new(move |node, stack_bytes, init_gate| {
                let cb = Box::new(move |res: Result<(), ProcessExit>| match res {
                    Ok(()) => init_gate.mark_ready(),
                    Err(e) => init_gate.mark_failed(e),
                });
                let spec = CoreProcessSpec::stackful_fiber_owned_with_init(
                    stack_bytes,
                    Some(cb),
                    move |raw_fiber| {
                        let mut fiber = Fiber {
                            inner: raw_fiber,
                            node,
                        };
                        body(&mut fiber)
                    },
                );
                (spec, true)
            })),
            _home: PhantomData,
        }
    }

    /// Override the coroutine stack size in bytes (available only on `ProcessSpec<home::Fiber>`).
    pub const fn stack_size(mut self, bytes: usize) -> Self {
        self.stack_bytes = bytes;
        self
    }
}

impl<H> ProcessSpec<H> {
    /// Register `name` atomically when spawning this process.
    pub fn registered(mut self, name: Atom) -> Self {
        self.registered_name = Some(name.as_str().to_owned());
        self
    }

    /// Register `name` atomically when spawning this process.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.registered_name = Some(name.into());
        self
    }

    /// Enable or disable `trap_exit` on this process.
    pub const fn trap_exit(mut self, enabled: bool) -> Self {
        self.trap_exit = enabled;
        self
    }

    /// Establish an atomic bidirectional link to `parent` at spawn time.
    ///
    /// Spawning rejects a handle belonging to another VM with [`SpawnError::InitFailed`].
    pub fn link_to_parent(mut self, parent: ProcessHandle) -> Self {
        self.initial_link = Some(ProcessLink::Handle(parent));
        self
    }

    /// Configure an initialization timeout budget.
    pub const fn init_timeout(mut self, timeout: Duration) -> Self {
        self.init_timeout = Some(timeout);
        self
    }

    fn into_core_spec(
        self,
        node: Node,
        init_gate: InitGate,
    ) -> Result<(CoreProcessSpec, bool, Option<Duration>), SpawnError> {
        let link_raw = match self.initial_link {
            None => None,
            Some(ProcessLink::Raw(raw)) => Some(raw),
            Some(ProcessLink::Handle(parent)) => {
                if !Arc::ptr_eq(&parent.node.core.inner, &node.core.inner) {
                    let reason = OwnedTerm::encode(&(Atom::known("foreign_parent"), parent.pid()))
                        .unwrap_or_else(|_| OwnedTerm::from_atom(Atom::known("badarg")));
                    return Err(SpawnError::InitFailed { reason });
                }
                Some(parent.raw_pid())
            }
        };
        let ProcessSpecAction::Build(builder) = self.action;
        let (core, wait_init) = builder(node, self.stack_bytes, init_gate);
        let mut core = core.trap_exit(self.trap_exit);
        if let Some(name) = self.registered_name {
            core = core.named(name);
        }
        if let Some(link_pid) = link_raw {
            core = core.link_to(link_pid);
        }
        Ok((core, wait_init, self.init_timeout))
    }
}

// ============================================================================
// Typed Services (`TypedGenServer`, `HandleCall`, `calls!`, `ServiceSpec`)
// ============================================================================

/// Uninhabited message type for unused `Cast` or `Info` channels on [`TypedGenServer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoMessage {}

impl BeamEncode for NoMessage {
    fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
        &self,
        _sink: &mut S,
    ) -> Result<RawWord, CoreEncodeError> {
        match *self {}
    }
}

impl dreamvm_nif::ImportResultPolicy for NoMessage {
    type Value = Self;
    type Error = core::convert::Infallible;

    fn decode_reply(reply: ImportReply) -> Result<Self, ImportError> {
        decode_import_reply(reply)
    }
}

impl<'a> BeamDecode<'a> for NoMessage {
    fn decode_beam<'turn>(
        _dec: &TurnDecoder<'a, 'turn>,
        _word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        Err(CoreDecodeError::WrongType {
            expected: "NoMessage",
            actual: "term",
        })
    }
}

/// Initialization context passed to `ServiceSpec::typed_with_init` / `typed_async`.
pub struct ServiceInitContext<'a> {
    raw_pid: RawWord,
    owner: &'a CoreResourceOwner,
    node: &'a Node,
}

impl ServiceInitContext<'_> {
    /// Read the VM extension registered under `T`.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.node.extension()
    }

    /// Read the VM extension registered under `T`, if present.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] after shutdown.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        self.node.try_extension()
    }

    /// `gen_server:call(To, Req, Timeout)` from a `typed_async` initializer.
    ///
    /// The service is not running yet, so the call is made from a helper
    /// process rather than from the service's reserved pid.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] as [`Node::call`] does.
    pub async fn call<R>(
        &self,
        to: impl IntoNodeDest,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError>
    where
        R: Request + Send + 'static,
        R::Reply: Send + 'static,
    {
        self.node.call(to, req, timeout).await
    }

    /// Canonical PID assigned to the initializing service.
    #[inline]
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.node.core.inner.raw_to_erly_pid(self.raw_pid)
    }

    /// Process-bound `CoreResourceOwner` capability.
    #[inline]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.owner
    }

    /// Cloneable [`Node`] handle for this VM.
    #[inline]
    #[must_use]
    pub const fn node(&self) -> &Node {
        self.node
    }
}

/// Per-turn callback context passed to [`TypedGenServer`] handlers.
pub struct ServiceContext<'a> {
    raw_pid: RawWord,
    owner: &'a CoreResourceOwner,
    node: &'a Node,
    monitors: &'a crate::process_effects::ServiceMonitors,
    current_from: Option<ReplyTo>,
    /// The sends of the service's current turn, delivered as its own when the
    /// turn's step returns; `None` outside a turn, where a send goes at once.
    sent: Option<&'a mut crate::raw_gen_server::TurnSends>,
}

impl ServiceContext<'_> {
    /// Read the VM extension registered under `T`.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.node.extension()
    }

    /// Read the VM extension registered under `T`, if present.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] after shutdown.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        self.node.try_extension()
    }

    /// Canonical PID of this service.
    #[inline]
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.node.core.inner.raw_to_erly_pid(self.raw_pid)
    }

    /// The VM-internal word for this service's pid.
    #[inline]
    #[must_use]
    pub(crate) const fn raw_pid(&self) -> RawWord {
        self.raw_pid
    }

    /// Process-bound `CoreResourceOwner` capability.
    #[inline]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.owner
    }

    /// Cloneable [`Node`] handle for this VM.
    #[inline]
    #[must_use]
    pub const fn node(&self) -> &Node {
        self.node
    }

    /// The reply address in the `From` of the call this turn is handling.
    /// `None` in a cast or info turn, and after
    /// [`take_reply_to`](Self::take_reply_to).
    #[must_use]
    pub fn client_pid(&self) -> Option<&Pid> {
        self.current_from.as_ref().and_then(ReplyTo::client_pid)
    }

    /// Takes the active caller [`ReplyTo`] handle when returning [`TypedCallReply::NoReply`].
    pub fn take_reply_to(&mut self) -> Option<ReplyTo> {
        self.current_from.take()
    }

    /// `erlang:send(To, Msg)`; a message to a dead pid is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] for an unregistered name or an unencodable message.
    pub fn send<M: BeamEncode>(
        &mut self,
        to: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), SendError> {
        let Some(sent) = self.sent.as_deref_mut() else {
            return self.node.core.send(to, &msg);
        };
        let inner = &self.node.core.inner;
        let route = inner.send_route(&to.into())?;
        inner.deliver(
            self.raw_pid,
            route,
            || inner.encode_detached(&msg).map_err(SendError::Encode),
            |to, message| {
                sent.push(to, message);
                Ok(())
            },
        )
    }

    /// Sends `msg` to this service; it arrives after the current callback.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if `msg` cannot be encoded or the VM stopped.
    pub fn send_self<M: BeamEncode>(&mut self, msg: M) -> Result<(), SendError> {
        self.send(ProcessDest::raw_pid(self.raw_pid), msg)
    }

    /// `erlang:send_after(Time, Dest, Msg)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, the destination is
    /// remote, or `msg` cannot be encoded.
    pub fn send_after<M: BeamEncode>(
        &self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        crate::process_effects::arm_timer(self, to.into(), &msg, delay, false)
    }

    /// `erlang:start_timer(Time, Dest, Msg)`: delivers `{timeout, TimerRef, Msg}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] as [`Self::send_after`] does.
    pub fn start_timer<M: BeamEncode>(
        &self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        crate::process_effects::arm_timer(self, to.into(), &msg, delay, true)
    }

    /// `erlang:cancel_timer(TimerRef)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn cancel_timer(&self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        crate::process_effects::cancel_timer(self, timer)
    }

    /// `erlang:read_timer(TimerRef)`: the time left, or `None` if the timer is gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn read_timer(&self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        crate::process_effects::read_timer(self, timer)
    }

    /// `erlang:monitor(process, Pid)`: the service receives
    /// `{'DOWN', Ref, process, Pid, Reason}` when `pid` exits, or at once with
    /// `noproc` when it is already gone. The monitor ends when the service
    /// exits.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, or `pid` is on another node
    /// and this VM runs no distribution.
    pub fn monitor(&self, pid: &Pid) -> Result<ProcessMonitor, ProcessEffectError> {
        crate::process_effects::monitor(self, pid)
    }

    /// `demonitor(Ref)`: removes the monitor, as `erlang:demonitor/1` does. A
    /// `DOWN` already in the mailbox stays; one still in flight never arrives.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stopped.
    pub fn demonitor(&self, monitor: &ProcessMonitor) -> Result<(), ProcessEffectError> {
        crate::process_effects::demonitor(self, monitor)
    }
}

impl crate::process_effects::EffectHost for ServiceContext<'_> {
    fn effect_node(&self) -> &Arc<crate::core_host::homes::CoreNodeInner> {
        &self.node.core.inner
    }

    fn effect_self(&self) -> RawWord {
        self.raw_pid
    }

    fn push_effect(&self, effect: dreamvm_core_actor::ProcessEffect) {
        self.monitors
            .signal(&self.node.core.inner, self.raw_pid, effect);
    }
}

/// Deferred concurrent reply future created by `TypedCallReply::defer`.
pub struct DeferredCallReply<R> {
    runner: Box<dyn FnOnce(Node, ReplyTo, RawWord) + Send>,
    _marker: PhantomData<fn() -> R>,
}

impl<R> std::fmt::Debug for DeferredCallReply<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeferredCallReply").finish_non_exhaustive()
    }
}

/// Action returned from [`HandleCall::handle_call`] and [`AsyncHandleCall::handle_call`].
pub enum TypedCallReply<R, S: ?Sized> {
    /// Send `R` to the caller and keep running.
    Reply(R),
    /// Send `R` to the caller, then hibernate (`{reply, Reply, State, hibernate}`).
    ReplyHibernate(R),
    /// `{reply, Reply, State, Timeout}`: send `R`, then call
    /// [`TypedGenServer::handle_timeout`] unless a message arrives within `after`.
    ReplyTimeout {
        /// Reply value.
        reply: R,
        /// How long to wait for the next message.
        after: Duration,
    },
    /// Defer replying (use [`ServiceContext::take_reply_to`] + [`Node::reply`]).
    NoReply,
    /// `{noreply, State, Timeout}`: defer replying, with a receive timeout as
    /// in [`Self::ReplyTimeout`].
    NoReplyTimeout {
        /// How long to wait for the next message.
        after: Duration,
    },
    /// Release `&mut self` immediately so subsequent inbox messages run
    /// concurrently while an independent `Send + 'static` future computes `R`
    /// and sends `{Tag, Reply}` via the caller's [`ReplyTo`] handle.
    Defer(DeferredCallReply<R>),
    /// `{stop, Reason, Reply, State}`: `terminate` runs, then `reply` is sent.
    StopWithReply {
        /// Reply value.
        reply: R,
        /// Exit reason.
        reason: OwnedTerm,
    },
    /// `{stop, Reason, State}` without a reply.
    Stop {
        /// Exit reason.
        reason: OwnedTerm,
        #[doc(hidden)]
        _marker: PhantomData<fn() -> S>,
    },
    /// Call `.beam` code in this process, then decide the reply in a resume
    /// callback. Built by [`Self::import`].
    Import(TypedImport<S, Self>),
}

/// A same-pid `#[import(process)]` call from a typed callback, with the
/// callback that continues once the BEAM function returns.
///
/// Built by [`TypedCallReply::import`] and [`TypedAction::import`].
pub struct TypedImport<S: ?Sized, Next> {
    inner: Box<TypedImportInner<S, Next>>,
}

struct TypedImportInner<S: ?Sized, Next> {
    registration: &'static BeamModuleImportDeclaration,
    arguments: ImportArgPack,
    resume: TypedResume<S, Next>,
}

type TypedResume<S, Next> = Box<
    dyn FnOnce(&mut S, Result<ImportReply, ImportError>, &mut ServiceContext<'_>) -> Next + Send,
>;

impl<S: ?Sized + 'static, Next: 'static> TypedImport<S, Next> {
    fn new<T, E, F>(import: ProcessImport<T, E>, resume: F) -> Self
    where
        T: 'static,
        E: 'static,
        F: FnOnce(&mut S, Result<T, ImportError<E>>, &mut ServiceContext<'_>) -> Next
            + Send
            + 'static,
    {
        let (registration, arguments, decode) = import.into_parts();
        Self {
            inner: Box::new(TypedImportInner {
                registration,
                arguments,
                resume: Box::new(move |service, reply, ctx| {
                    resume(
                        service,
                        reply.map_err(ImportError::into_domain).and_then(decode),
                        ctx,
                    )
                }),
            }),
        }
    }

    /// The same import continuing into `map(next)` instead.
    fn map<Mapped>(
        self,
        map: impl FnOnce(Next, &mut ServiceContext<'_>) -> Mapped + Send + 'static,
    ) -> TypedImport<S, Mapped> {
        let TypedImportInner {
            registration,
            arguments,
            resume,
        } = *self.inner;
        TypedImport {
            inner: Box::new(TypedImportInner {
                registration,
                arguments,
                resume: Box::new(move |service, reply, ctx| {
                    let next = resume(service, reply, ctx);
                    map(next, ctx)
                }),
            }),
        }
    }
}

impl<R: 'static, S: ?Sized + 'static> TypedCallReply<R, S> {
    /// Runs `import` in this process, then continues with `resume`, which
    /// returns the call's reply. The caller keeps waiting meanwhile, and
    /// [`ServiceContext::take_reply_to`] in `resume` still defers the reply.
    #[must_use]
    pub fn import<T, E, F>(import: ProcessImport<T, E>, resume: F) -> Self
    where
        T: 'static,
        E: 'static,
        F: FnOnce(&mut S, Result<T, ImportError<E>>, &mut ServiceContext<'_>) -> Self
            + Send
            + 'static,
    {
        Self::Import(TypedImport::new(import, resume))
    }
}

impl<R, S: ?Sized> TypedCallReply<R, S> {
    /// Release `&mut self` immediately so subsequent mailbox messages run
    /// concurrently while `fut` computes `R` on Tokio and replies via [`ReplyTo`].
    #[cfg(feature = "tokio")]
    #[must_use]
    pub fn defer<Fut>(fut: Fut) -> Self
    where
        R: BeamEncode + Send + 'static,
        Fut: Future<Output = R> + Send + 'static,
    {
        Self::Defer(DeferredCallReply {
            runner: Box::new(
                move |node: Node, reply_to: ReplyTo, service_raw_pid: RawWord| {
                    let tokio = node.core.inner.tokio.clone();
                    tokio.spawn(async move {
                        let val = fut.await;
                        if let Err(SendError::Encode(err)) = node.reply(reply_to, val) {
                            #[cfg(feature = "logging")]
                            tracing::error!(
                                error = %err,
                                "deferred typed service reply failed to encode; stopping service"
                            );
                            #[cfg(not(feature = "logging"))]
                            let _ = &err;
                            let _ = node.core.exit_raw(service_raw_pid, "bad_reply");
                        }
                    });
                },
            ),
            _marker: PhantomData,
        })
    }

    /// Reply `reply` and stop the service with `reason`.
    #[must_use]
    pub fn stop(reply: R, reason: impl IntoStopReason) -> Self {
        Self::StopWithReply {
            reply,
            reason: reason.into_stop_reason(),
        }
    }

    /// Stop without replying.
    #[must_use]
    pub fn stop_noreply(reason: impl IntoStopReason) -> Self {
        Self::Stop {
            reason: reason.into_stop_reason(),
            _marker: PhantomData,
        }
    }
}

/// Action returned from [`TypedGenServer::handle_cast`] and [`TypedGenServer::handle_info`].
pub enum TypedAction<S: ?Sized> {
    /// Keep running.
    Continue,
    /// Keep running, hibernating first (`{noreply, State, hibernate}`).
    Hibernate,
    /// `{noreply, State, Timeout}`: call [`TypedGenServer::handle_timeout`]
    /// unless a message arrives within `after`.
    Timeout {
        /// How long to wait for the next message.
        after: Duration,
    },
    /// `{stop, Reason, State}`.
    Stop {
        /// Exit reason.
        reason: OwnedTerm,
        #[doc(hidden)]
        _marker: PhantomData<fn() -> S>,
    },
    /// Call `.beam` code in this process, then continue in a resume callback.
    /// Built by [`Self::import`].
    Import(TypedImport<S, Self>),
}

impl<S: ?Sized + 'static> TypedAction<S> {
    /// Runs `import` in this process, then continues with `resume`.
    #[must_use]
    pub fn import<T, E, F>(import: ProcessImport<T, E>, resume: F) -> Self
    where
        T: 'static,
        E: 'static,
        F: FnOnce(&mut S, Result<T, ImportError<E>>, &mut ServiceContext<'_>) -> Self
            + Send
            + 'static,
    {
        Self::Import(TypedImport::new(import, resume))
    }
}

impl<S: ?Sized> TypedAction<S> {
    /// Stop the service with `reason`.
    #[must_use]
    pub fn stop(reason: impl IntoStopReason) -> Self {
        Self::Stop {
            reason: reason.into_stop_reason(),
            _marker: PhantomData,
        }
    }
}

/// Type-level request list node used by [`calls!`](crate::calls).
pub struct CallCons<Head, Tail>(PhantomData<(Head, Tail)>);

/// Marks a [`Request`] type in [`TypedGenServer::Calls`] (or [`calls!`](crate::calls)) for
/// lending serialized asynchronous dispatch via [`AsyncHandleCall`].
pub struct AsyncCall<R>(PhantomData<fn() -> R>);

/// Compose multiple [`Request`] types for [`TypedGenServer::Calls`].
#[macro_export]
macro_rules! calls {
    ($single:ty $(,)?) => {
        $single
    };
    ($head:ty, $($rest:ty),+ $(,)?) => {
        $crate::CallCons<$head, $crate::calls!($($rest),+)>
    };
}

/// Compose one or more [`AsyncHandleCall`] request types for [`TypedGenServer::Calls`].
#[macro_export]
macro_rules! async_calls {
    ($single:ty $(,)?) => {
        $crate::AsyncCall<$single>
    };
    ($head:ty, $($rest:ty),+ $(,)?) => {
        $crate::CallCons<$crate::AsyncCall<$head>, $crate::async_calls!($($rest),+)>
    };
}

/// Execution context lent to [`AsyncHandleCall::handle_call`] while holding
/// exclusive custody of `&mut self` across `.await` points (`0` concurrent
/// mailbox interleaving until the in-flight call resolves).
pub struct SerializedServiceContext<'a> {
    async_ctx: &'a CoreAsyncCtx,
    node: &'a Node,
    monitors: &'a mut crate::process_effects::ServiceMonitors,
    current_from: Option<ReplyTo>,
    sent: crate::raw_gen_server::TurnSends,
}

impl SerializedServiceContext<'_> {
    /// Read the VM extension registered under `T`.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.node.extension()
    }

    /// Read the VM extension registered under `T`, if present.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] after shutdown.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        self.node.try_extension()
    }

    /// Canonical PID of this service.
    #[inline]
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.async_ctx.pid()
    }

    /// The VM-internal word for this service's pid.
    #[inline]
    #[must_use]
    pub(crate) fn raw_pid(&self) -> RawWord {
        self.async_ctx.raw_pid()
    }

    /// Process-bound `CoreResourceOwner` capability.
    #[inline]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.async_ctx.resource_owner()
    }

    /// Cloneable [`Node`] handle for this VM.
    #[inline]
    #[must_use]
    pub const fn node(&self) -> &Node {
        self.node
    }

    /// The reply address in the `From` of the call this turn is handling.
    /// `None` in a cast or info turn, and after
    /// [`take_reply_to`](Self::take_reply_to).
    #[must_use]
    pub fn client_pid(&self) -> Option<&Pid> {
        self.current_from.as_ref().and_then(ReplyTo::client_pid)
    }

    /// Takes the active caller [`ReplyTo`] handle when returning [`TypedCallReply::NoReply`].
    pub fn take_reply_to(&mut self) -> Option<ReplyTo> {
        self.current_from.take()
    }

    /// `erlang:send(To, Msg)` in FIFO order with this actor's other sends.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] for an unregistered name or an unencodable message.
    pub fn send<M: BeamEncode>(
        &mut self,
        to: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), SendError> {
        self.async_ctx.send(to, &msg)
    }

    /// Sends `msg` to this service's own mailbox.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if `msg` cannot be encoded or the VM stopped.
    pub fn send_self<M: BeamEncode>(&mut self, msg: M) -> Result<(), SendError> {
        let me = self.raw_pid();
        self.send(ProcessDest::raw_pid(me), msg)
    }

    /// Suspends on `LocalTimerWheel` for `duration` while keeping subsequent
    /// mailbox messages queued until this handler resolves.
    pub async fn sleep(&mut self, duration: Duration) {
        self.async_ctx.sleep(duration).await;
    }

    /// Performs a Drop-safe OTP `$gen_call` from this service's own PID without
    /// consuming unrelated messages in this service's mailbox.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] on timeout, `noproc`, target exit, or codec failure.
    pub async fn call<R: Request>(
        &mut self,
        to: impl Into<ProcessDest>,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        self.async_ctx.call(to, &req, timeout).await
    }

    /// Invokes `M:F(Args)` on **this service's own PID** using a heterogeneous
    /// [`dreamvm_nif::EvalArgs`] tuple (`()`, `(a0,)`, ..., up to 16-tuples),
    /// checking `args.arity() == target.arity` before encoding a single word.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError`] on arity mismatch, BEAM exception, or decode failure.
    pub fn apply_mfa_caught<'ctx, Resp>(
        &'ctx mut self,
        target: impl core::borrow::Borrow<Mfa>,
        cohort: impl EvalArgs,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'ctx
    where
        Resp: for<'de> BeamDecode<'de>,
    {
        self.async_ctx.apply_mfa_caught(target, cohort)
    }

    /// `erlang:send_after(Time, Dest, Msg)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, the destination is
    /// remote, or `msg` cannot be encoded.
    pub fn send_after<M: BeamEncode>(
        &self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        crate::process_effects::arm_timer(self, to.into(), &msg, delay, false)
    }

    /// `erlang:start_timer(Time, Dest, Msg)`: delivers `{timeout, TimerRef, Msg}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] as [`Self::send_after`] does.
    pub fn start_timer<M: BeamEncode>(
        &self,
        to: impl Into<ProcessDest>,
        msg: M,
        delay: Duration,
    ) -> Result<Ref, ProcessEffectError> {
        crate::process_effects::arm_timer(self, to.into(), &msg, delay, true)
    }

    /// `erlang:cancel_timer(TimerRef)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn cancel_timer(&self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        crate::process_effects::cancel_timer(self, timer)
    }

    /// `erlang:read_timer(TimerRef)`: the time left, or `None` if the timer is gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn read_timer(&self, timer: &Ref) -> Result<Option<Duration>, ProcessEffectError> {
        crate::process_effects::read_timer(self, timer)
    }

    /// `erlang:monitor(process, Pid)` from this service.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped or distribution is disabled.
    pub fn monitor(&self, pid: &Pid) -> Result<ProcessMonitor, ProcessEffectError> {
        crate::process_effects::monitor(self, pid)
    }

    /// `demonitor(Ref)` from this service.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stopped.
    pub fn demonitor(&self, monitor: &ProcessMonitor) -> Result<(), ProcessEffectError> {
        crate::process_effects::demonitor(self, monitor)
    }
}

impl crate::process_effects::EffectHost for SerializedServiceContext<'_> {
    fn effect_node(&self) -> &Arc<crate::core_host::homes::CoreNodeInner> {
        &self.node.core.inner
    }

    fn effect_self(&self) -> RawWord {
        self.raw_pid()
    }

    fn push_effect(&self, effect: dreamvm_core_actor::ProcessEffect) {
        self.monitors
            .signal(&self.node.core.inner, self.raw_pid(), effect);
    }
}

impl dreamvm_nif::imports::ImportArgumentEncoder for SerializedServiceContext<'_> {
    fn begin_import_args(
        &self,
        arity: usize,
    ) -> Result<dreamvm_nif::imports::ImportArgBuilder<'_>, ImportError> {
        let n = &self.node.core.inner;
        Ok(dreamvm_nif::imports::ImportArgBuilder::new(
            arity,
            &n.atoms,
            Some(&n.resources),
            Some(&n.nodes),
            &n.node_atom,
            n.creation(),
        )
        .with_vm_id(Some(n.vm_id)))
    }

    fn encode_import_arg<T: BeamEncode>(
        &self,
        value: &T,
    ) -> Result<dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab, ImportError> {
        let n = &self.node.core.inner;
        encode_to_detached_slab_with_node(
            value,
            Arc::clone(&n.atoms),
            Some(Arc::clone(&n.resources)),
            Some(&n.nodes),
            &n.node_atom,
            n.creation(),
        )
        .map_err(ImportError::Encode)
    }
}

impl PrepareProcessImportHost for SerializedServiceContext<'_> {
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        #[cfg(not(feature = "beam-core"))]
        {
            Err(ImportError::Unavailable)
        }
        #[cfg(feature = "beam-core")]
        {
            if matches!(
                self.node.core.inner.backend,
                crate::core_host::homes::CorePoolBackend::Native(_)
            ) {
                Err(ImportError::Unavailable)
            } else {
                Ok(())
            }
        }
    }
}

impl AsyncProcessImportHost for SerializedServiceContext<'_> {
    #[allow(clippy::manual_async_fn)]
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_ {
        async move {
            #[cfg(not(feature = "beam-core"))]
            {
                let _ = (registration, args);
                Err(ImportError::Unavailable)
            }
            #[cfg(feature = "beam-core")]
            {
                let reply = self
                    .async_ctx
                    .apply_packed_caught::<OwnedTerm>(
                        registration.module,
                        registration.function,
                        &args,
                    )
                    .await;
                process_import_reply(self.node, registration, reply)
            }
        }
    }
}

/// Lending serialized asynchronous `$gen_call` handler for [`TypedGenServer`].
///
/// Register request `R` in [`TypedGenServer::Calls`] via [`AsyncCall<R>`] or
/// [`async_calls!`](crate::async_calls). While the returned future is awaiting
/// (for example calling `.beam` via `module::apply::foo(cx, ...)` or performing
/// async I/O), `&mut self` remains exclusively borrowed and subsequent mailbox
/// messages stay queued without interleaving.
pub trait AsyncHandleCall<R: Request>: TypedGenServer {
    /// Handle one decoded `$gen_call` request of type `R` asynchronously.
    fn handle_call<'s, 'c, 'ctx>(
        &'s mut self,
        request: R,
        context: &'c mut SerializedServiceContext<'ctx>,
    ) -> impl Future<Output = TypedCallReply<R::Reply, Self>> + Send + use<'s, 'c, 'ctx, Self, R>;
}

/// Step returned by [`DispatchTypedCalls::invoke_serialized`].
pub enum AsyncCallStep<'a, S: TypedGenServer> {
    /// Synchronous [`HandleCall`] completed immediately.
    Immediate(Option<CallDispatch<S>>),
    /// Asynchronous [`AsyncHandleCall`] future borrowing `(&'a mut S, &'a mut SerializedServiceContext<'a>)`.
    Future(Pin<Box<dyn Future<Output = Option<CallDispatch<S>>> + Send + 'a>>),
}

/// Per-request call handler for a [`TypedGenServer`].
pub trait HandleCall<R: Request>: TypedGenServer {
    /// Handle one decoded `$gen_call` request of type `R`.
    fn handle_call(
        &mut self,
        request: R,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<R::Reply, Self>;
}

/// Internal dispatch trait over `TypedGenServer::Calls` (`Single`, [`AsyncCall<R>`], or `CallCons<H, T>`).
pub trait DispatchTypedCalls<S: TypedGenServer> {
    /// `true` when this call list contains at least one [`AsyncCall<R>`] handler.
    const HAS_ASYNC_CALLS: bool = false;

    /// Number of leaf call handlers in this type list.
    const HANDLER_COUNT: usize = 1;

    /// Attempt to decode `req_bw` and dispatch `S::handle_call`, encoding any synchronous reply.
    fn try_dispatch<'a, 'turn>(
        service: &mut S,
        dec: &TurnDecoder<'a, 'turn>,
        req_bw: dreamvm_core_word::BrandWord<'turn>,
        ctx: &mut ServiceContext<'_>,
    ) -> Option<CallDispatch<S>>;

    /// Attempt to decode `req_det` on a serialized async service, returning `(handler_idx, boxed_req)`.
    fn decode_serialized(
        _node: &Node,
        _req_det: &DetachedTerm,
    ) -> Option<(usize, Box<dyn std::any::Any + Send>)> {
        None
    }

    /// Invoke the decoded handler at `handler_idx` on `service`.
    fn invoke_serialized<'call, 'ctx>(
        _handler_idx: usize,
        _decoded: Box<dyn std::any::Any + Send>,
        _service: &'call mut S,
        _cx: &'call mut SerializedServiceContext<'ctx>,
    ) -> AsyncCallStep<'call, S>
    where
        'ctx: 'call,
    {
        AsyncCallStep::Immediate(None)
    }
}

enum PreparedCallReply {
    /// `{Tag, Reply}` written directly onto one `RegionOwner` via `HeapMutSink`.
    Envelope(DetachedTerm),
    /// Bare `Reply` when `ServiceContext::take_reply_to` consumed `current_from`.
    Bare(DetachedTerm),
}

type DeferredCallRunner = Box<dyn FnOnce(Node, ReplyTo, RawWord) + Send>;

/// What one dispatched typed call produced.
pub struct CallDispatch<S: ?Sized> {
    reply: Option<PreparedCallReply>,
    deferred: Option<DeferredCallRunner>,
    stop: Option<OwnedTerm>,
    hibernate: bool,
    timeout: Option<Duration>,
    /// A same-pid import whose resume yields the call's next dispatch.
    import: Option<TypedImport<S, CallDispatch<S>>>,
}

fn reply_encode_stop_reason(err: CoreEncodeError) -> OwnedTerm {
    OwnedTerm::encode(&(Atom::known("bad_reply"), err.to_string()))
        .unwrap_or_else(|_| OwnedTerm::from_atom(Atom::known("bad_reply")))
}

impl<S: ?Sized + 'static> CallDispatch<S> {
    /// Encodes `reply`'s reply value directly onto a `RegionOwner`; when reply
    /// encoding fails, converts the dispatch into a service stop so the error is
    /// never mistaken for an unhandled request (`bad_call`).
    fn from_reply<R: BeamEncode + 'static>(
        reply: TypedCallReply<R, S>,
        n: &crate::core_host::homes::CoreNodeInner,
        to: Option<&ReplyTo>,
    ) -> Self {
        let encode = |value: &R| -> Result<PreparedCallReply, CoreEncodeError> {
            let mut temp = RegionOwner::with_capacity(32, 8);
            let reply_w = n.encode_on(value, &mut temp)?;
            if let Some(to) = to {
                let tag_w = to.tag.materialize_into(&mut temp);
                Ok(PreparedCallReply::Envelope(reply_message(
                    &mut temp, tag_w, reply_w,
                )))
            } else {
                Ok(PreparedCallReply::Bare(DetachedTerm::from_owner(
                    &mut temp, reply_w,
                )))
            }
        };
        let mut dispatch = Self {
            reply: None,
            deferred: None,
            stop: None,
            hibernate: false,
            timeout: None,
            import: None,
        };
        match reply {
            TypedCallReply::Reply(rep) => match encode(&rep) {
                Ok(prepared) => dispatch.reply = Some(prepared),
                Err(err) => dispatch.stop = Some(reply_encode_stop_reason(err)),
            },
            TypedCallReply::ReplyHibernate(rep) => match encode(&rep) {
                Ok(prepared) => {
                    dispatch.reply = Some(prepared);
                    dispatch.hibernate = true;
                }
                Err(err) => dispatch.stop = Some(reply_encode_stop_reason(err)),
            },
            TypedCallReply::ReplyTimeout { reply, after } => match encode(&reply) {
                Ok(prepared) => {
                    dispatch.reply = Some(prepared);
                    dispatch.timeout = Some(after);
                }
                Err(err) => dispatch.stop = Some(reply_encode_stop_reason(err)),
            },
            TypedCallReply::NoReplyTimeout { after } => dispatch.timeout = Some(after),
            TypedCallReply::NoReply => {}
            TypedCallReply::Defer(DeferredCallReply { runner, .. }) => {
                dispatch.deferred = Some(runner);
            }
            TypedCallReply::StopWithReply { reply, reason } => match encode(&reply) {
                Ok(prepared) => {
                    dispatch.reply = Some(prepared);
                    dispatch.stop = Some(reason);
                }
                Err(err) => dispatch.stop = Some(reply_encode_stop_reason(err)),
            },
            TypedCallReply::Stop { reason, .. } => dispatch.stop = Some(reason),
            TypedCallReply::Import(import) => {
                dispatch.import = Some(import.map(|next, ctx: &mut ServiceContext<'_>| {
                    Self::from_reply(next, &ctx.node.core.inner, ctx.current_from.as_ref())
                }));
            }
        }
        dispatch
    }
}

impl<S, R> DispatchTypedCalls<S> for R
where
    S: HandleCall<R>,
    R: Request + for<'a> BeamDecode<'a> + Send + 'static,
    R::Reply: 'static,
{
    const HAS_ASYNC_CALLS: bool = false;
    const HANDLER_COUNT: usize = 1;

    fn try_dispatch<'a, 'turn>(
        service: &mut S,
        dec: &TurnDecoder<'a, 'turn>,
        req_bw: dreamvm_core_word::BrandWord<'turn>,
        ctx: &mut ServiceContext<'_>,
    ) -> Option<CallDispatch<S>> {
        let req = R::decode_beam(dec, req_bw).ok()?;
        let reply = <S as HandleCall<R>>::handle_call(service, req, ctx);
        Some(CallDispatch::from_reply(
            reply,
            &ctx.node.core.inner,
            ctx.current_from.as_ref(),
        ))
    }

    fn decode_serialized(
        node: &Node,
        req_det: &DetachedTerm,
    ) -> Option<(usize, Box<dyn std::any::Any + Send>)> {
        let req = node.core.inner.decode_detached::<R>(req_det).ok()?;
        Some((0, Box::new(req)))
    }

    fn invoke_serialized<'call, 'ctx>(
        _handler_idx: usize,
        decoded: Box<dyn std::any::Any + Send>,
        service: &'call mut S,
        cx: &'call mut SerializedServiceContext<'ctx>,
    ) -> AsyncCallStep<'call, S>
    where
        'ctx: 'call,
    {
        let Ok(req) = decoded.downcast::<R>() else {
            return AsyncCallStep::Immediate(None);
        };
        let raw_pid = cx.raw_pid();
        let current_from = cx.current_from.take();
        let mut sync_ctx = ServiceContext {
            raw_pid,
            owner: cx.async_ctx.resource_owner(),
            node: cx.node,
            monitors: &*cx.monitors,
            current_from,
            sent: Some(&mut cx.sent),
        };
        let reply = <S as HandleCall<R>>::handle_call(service, *req, &mut sync_ctx);
        let out_from = sync_ctx.current_from;
        let dispatched = CallDispatch::from_reply(reply, &cx.node.core.inner, out_from.as_ref());
        cx.current_from = out_from;
        AsyncCallStep::Immediate(Some(dispatched))
    }
}

impl<S, R> DispatchTypedCalls<S> for AsyncCall<R>
where
    S: AsyncHandleCall<R>,
    R: Request + for<'a> BeamDecode<'a> + Send + 'static,
    R::Reply: 'static,
{
    const HAS_ASYNC_CALLS: bool = true;
    const HANDLER_COUNT: usize = 1;

    fn try_dispatch<'a, 'turn>(
        _service: &mut S,
        _dec: &TurnDecoder<'a, 'turn>,
        _req_bw: dreamvm_core_word::BrandWord<'turn>,
        _ctx: &mut ServiceContext<'_>,
    ) -> Option<CallDispatch<S>> {
        None
    }

    fn decode_serialized(
        node: &Node,
        req_det: &DetachedTerm,
    ) -> Option<(usize, Box<dyn std::any::Any + Send>)> {
        let req = node.core.inner.decode_detached::<R>(req_det).ok()?;
        Some((0, Box::new(req)))
    }

    fn invoke_serialized<'call, 'ctx>(
        _handler_idx: usize,
        decoded: Box<dyn std::any::Any + Send>,
        service: &'call mut S,
        cx: &'call mut SerializedServiceContext<'ctx>,
    ) -> AsyncCallStep<'call, S>
    where
        'ctx: 'call,
    {
        let Ok(req) = decoded.downcast::<R>() else {
            return AsyncCallStep::Immediate(None);
        };
        AsyncCallStep::Future(Box::pin(async move {
            let reply = <S as AsyncHandleCall<R>>::handle_call(service, *req, cx).await;
            Some(CallDispatch::from_reply(
                reply,
                &cx.node().core.inner,
                cx.current_from.as_ref(),
            ))
        }))
    }
}

/// A service without calls: every `$gen_call` is unhandled.
impl<S: TypedGenServer> DispatchTypedCalls<S> for NoMessage {
    const HAS_ASYNC_CALLS: bool = false;
    const HANDLER_COUNT: usize = 0;

    fn try_dispatch<'a, 'turn>(
        _service: &mut S,
        _dec: &TurnDecoder<'a, 'turn>,
        _req_bw: dreamvm_core_word::BrandWord<'turn>,
        _ctx: &mut ServiceContext<'_>,
    ) -> Option<CallDispatch<S>> {
        None
    }
}

impl<S, Head, Tail> DispatchTypedCalls<S> for CallCons<Head, Tail>
where
    S: TypedGenServer,
    Head: DispatchTypedCalls<S>,
    Tail: DispatchTypedCalls<S>,
{
    const HAS_ASYNC_CALLS: bool = Head::HAS_ASYNC_CALLS || Tail::HAS_ASYNC_CALLS;
    const HANDLER_COUNT: usize = Head::HANDLER_COUNT + Tail::HANDLER_COUNT;

    fn try_dispatch<'a, 'turn>(
        service: &mut S,
        dec: &TurnDecoder<'a, 'turn>,
        req_bw: dreamvm_core_word::BrandWord<'turn>,
        ctx: &mut ServiceContext<'_>,
    ) -> Option<CallDispatch<S>> {
        Head::try_dispatch(service, dec, req_bw, ctx)
            .or_else(|| Tail::try_dispatch(service, dec, req_bw, ctx))
    }

    fn decode_serialized(
        node: &Node,
        req_det: &DetachedTerm,
    ) -> Option<(usize, Box<dyn std::any::Any + Send>)> {
        if let Some((idx, boxed)) = Head::decode_serialized(node, req_det) {
            return Some((idx, boxed));
        }
        Tail::decode_serialized(node, req_det)
            .map(|(idx, boxed)| (Head::HANDLER_COUNT + idx, boxed))
    }

    fn invoke_serialized<'call, 'ctx>(
        handler_idx: usize,
        decoded: Box<dyn std::any::Any + Send>,
        service: &'call mut S,
        cx: &'call mut SerializedServiceContext<'ctx>,
    ) -> AsyncCallStep<'call, S>
    where
        'ctx: 'call,
    {
        if handler_idx < Head::HANDLER_COUNT {
            Head::invoke_serialized(handler_idx, decoded, service, cx)
        } else {
            Tail::invoke_serialized(handler_idx - Head::HANDLER_COUNT, decoded, service, cx)
        }
    }
}

/// Ergonomic typed OTP `gen_server` trait supporting multi-request [`calls!`](crate::calls) dispatch.
pub trait TypedGenServer: Send + Sized + 'static {
    /// Supported `$gen_call` request type(s) (`MyReq`, `NoMessage`, or `calls![ReqA, ReqB]`).
    type Calls: DispatchTypedCalls<Self>;
    /// Supported `$gen_cast` message type (`NoMessage` when unused).
    type Cast: for<'a> BeamDecode<'a> + Send;
    /// Supported plain mailbox message type (`NoMessage` when unused).
    type Info: for<'a> BeamDecode<'a> + Send;

    /// Handle an asynchronous `$gen_cast` message.
    fn handle_cast(
        &mut self,
        _message: Self::Cast,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::Continue
    }

    /// Handle a plain mailbox info message.
    fn handle_info(
        &mut self,
        _message: Self::Info,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::Continue
    }

    /// The receive timeout from [`TypedCallReply::ReplyTimeout`],
    /// [`TypedCallReply::NoReplyTimeout`], or [`TypedAction::Timeout`] elapsed
    /// with no message (`handle_info(timeout, State)` in OTP).
    fn handle_timeout(&mut self, _context: &mut ServiceContext<'_>) -> TypedAction<Self> {
        TypedAction::Continue
    }

    /// Runs when a callback stops the service or `sys:terminate/2` does, and
    /// when the parent's exit signal arrives at a service that traps exits.
    /// Without [`TypedGenServer::trap_exit`], an exit signal such as a
    /// supervisor's `shutdown` ends the service without it, as it ends a
    /// `gen_server` that does not trap exits. A `kill` never runs it.
    fn terminate(self, _reason: OwnedTerm, _context: &mut ServiceContext<'_>) {}

    /// Whether the service traps exits, as a `gen_server` does after
    /// `process_flag(trap_exit, true)` in its `init`. The exit signal of the
    /// process that started it then stops it with that reason, running
    /// [`TypedGenServer::terminate`] first; a linked process's exit arrives as
    /// the info message `{'EXIT', Pid, Reason}`.
    #[must_use]
    fn trap_exit() -> bool {
        false
    }

    /// Optional `#[derive(Inspect)]` hook returning `Some(self)` so `dreamvm_native:get_state/1,2`,
    /// `dreamvm_native:inspect_state/1,2`, and post-crash snapshots render the service's fields
    /// (`#[inspect(redact)]` -> `'$redacted'`, `#[inspect(skip)]` omitted).
    #[must_use]
    fn inspect(&self) -> Option<&dyn dreamvm_nif::DynInspect> {
        None
    }
}

/// A typed service whose state can be compacted while it waits.
///
/// Start it with [`ServiceSpec::hibernating_typed`] or
/// [`Node::spawn_hibernating_service_once`]; it hibernates on
/// [`TypedCallReply::ReplyHibernate`], [`TypedAction::Hibernate`], or an idle
/// [`HibernateAfter::After`] deadline, and resumes before its next message.
pub trait TypedHibernate: TypedGenServer {
    /// The cheaper state kept while the service sleeps.
    type Dormant: Send + 'static;

    /// Replaces the working state with its dormant form.
    fn hibernate(self) -> Self::Dormant;

    /// Rebuilds the working state before the next message.
    ///
    /// # Errors
    ///
    /// `Err(reason)` exits the service with `reason`.
    fn resume(dormant: Self::Dormant) -> Result<Self, OwnedTerm>;
}

/// Internal message that re-checks an idle typed service for hibernation.
const TYPED_HIBERNATE_TICK: &str = "$dreamvm_typed_hibernate";
const TYPED_TIMEOUT_TICK: &str = "$dreamvm_typed_timeout";
/// The callback module `sys:get_status/1` names for a typed Rust service.
pub(crate) const NATIVE_SERVICE_MODULE: &str = "dreamvm_native_service";
/// What `sys` shows of a typed service's Rust state.
const OPAQUE_STATE: &str = "$opaque";

type DormantState = Box<dyn std::any::Any + Send>;

/// A [`TypedHibernate`] service's hooks, erased so the home stays one type.
struct TypedHibernation<S> {
    after: HibernateAfter,
    hibernate: fn(S) -> DormantState,
    resume: fn(DormantState) -> Result<S, OwnedTerm>,
}

impl<S> Clone for TypedHibernation<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for TypedHibernation<S> {}

impl<S: TypedHibernate> TypedHibernation<S> {
    fn new(after: HibernateAfter) -> Self {
        Self {
            after,
            hibernate: |state| Box::new(state.hibernate()),
            resume: |dormant| {
                let dormant = dormant
                    .downcast::<S::Dormant>()
                    .expect("dormant state has the service's own type");
                S::resume(*dormant)
            },
        }
    }
}

enum TypedSlot<S> {
    Active(S),
    Dormant(DormantState),
    Gone,
}

struct TypedGenServerHome<S: TypedGenServer> {
    owner: CoreResourceOwner,
    _owner_down: SharedOwnerDownGuard,
    state: TypedSlot<S>,
    hibernation: Option<TypedHibernation<S>>,
    last_activity: Instant,
    raw_pid: RawWord,
    node: Node,
    monitors: crate::process_effects::ServiceMonitors,
    /// The armed receive timeout's tick generation; `0` when none is armed.
    timeout_generation: i64,
    /// How many receive timeouts this service has armed; the last generation.
    timeout_arms: i64,
    /// The armed receive timeout, re-armed after a `sys` request.
    timeout_after: Option<Duration>,
    /// The host timer carrying the armed receive timeout, cancelled when the
    /// timeout is superseded or cleared.
    timeout_timer: Option<Ref>,
    /// The host timer carrying the armed idle-hibernation check, cancelled on drop
    /// or when dormant so idle checks never pile up.
    hibernate_timer: Option<Ref>,
    /// The linked starter, which `sys:get_status/1` reports as the parent.
    parent: Option<RawWord>,
    /// Suspended by `sys:suspend/1`: only `sys` requests are handled.
    suspended: bool,
    /// What [`TypedGenServer::trap_exit`] answered once at start.
    trap_exit: bool,
    /// The callback continuation waiting on a same-pid import.
    pending_import: Option<PendingTypedImport<S>>,
    /// The message that callback handles, for a stop's report.
    import_handled: Option<[DetachedTerm; 2]>,
    /// Replies this step sent, which the scheduler delivers as this process's sends.
    sent: crate::raw_gen_server::TurnSends,
    /// Cached `process_flag(sensitive, bool)` bit refreshed before `step_message`.
    sensitive_hint: bool,
    /// Optional monomorphic `Inspect` renderer attached via `ServiceSpec::typed_inspectable`.
    inspect_fn: Option<TypedStateInspectFn<S>>,
}

type TypedStateInspectFn<S> = fn(
    &S,
    Arc<dreamvm_core_word::AtomTable>,
    Option<Arc<dreamvm_core_heap::cold_resources::SharedColdResourceTable>>,
) -> Result<
    dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab,
    dreamvm_nif::CoreEncodeError,
>;

/// A typed callback's same-pid import in flight.
struct PendingTypedImport<S> {
    registration: &'static BeamModuleImportDeclaration,
    resume: PendingResume<S>,
}

/// The message a turn handles and its caller, as a stopped `gen_server`
/// reports them: a call's request and calling pid, or a whole cast or info
/// message and `undefined`.
enum Handled {
    /// Words of this turn's heap.
    Words([RawWord; 2]),
    /// Kept while an import runs.
    Detached([DetachedTerm; 2]),
}

impl Handled {
    fn detach(&self, heap: &mut RegionOwner) -> [DetachedTerm; 2] {
        match self {
            Self::Words([message, client]) => [
                DetachedTerm::from_owner(heap, *message),
                DetachedTerm::from_owner(heap, *client),
            ],
            Self::Detached([message, client]) => [message.clone(), client.clone()],
        }
    }
}

/// Whether `msg` is `{'EXIT', Parent, _}` from `parent`, when `parent` names a
/// linked starter whose exit stops a service that traps exits.
///
/// A suspended service still takes this message: OTP's suspended loop
/// receives the parent's `EXIT` alongside system messages (`sys.erl`
/// `suspend_loop/6`).
fn is_parent_exit(heap: &RegionOwner, msg: RawWord, parent: Option<(RawWord, u32)>) -> bool {
    let Some((parent, atom_exit)) = parent else {
        return false;
    };
    msg.tag() == TAG_TUPLE
        && heap
            .with_turn_read(msg, |read, _| {
                let s = read.space_slice(msg.0);
                let idx = msg.ptr_index();
                s.get(idx).is_some_and(|hdr| {
                    (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE && RawWord::header_payload(hdr.0) == 3
                }) && s.get(idx + 1).and_then(|w| w.as_atom()) == Some(atom_exit)
                    && s.get(idx + 2) == Some(&parent)
            })
            .unwrap_or(false)
}

/// [`Handled`] for `msg`: a `$gen_call`'s request and client pid, or `msg`
/// itself with no client.
fn handled_message(heap: &RegionOwner, msg: RawWord, atom_gen_call: u32) -> Handled {
    let undefined = RawWord::atom(ATOM_UNDEFINED);
    let call = (msg.tag() == TAG_TUPLE)
        .then(|| {
            heap.with_turn_read(msg, |read, bw| {
                if read.tuple_arity(bw)? != 3
                    || read.tuple_element_1based(bw, 1)?.raw() != RawWord::atom(atom_gen_call)
                {
                    return None;
                }
                let from = read.tuple_element_1based(bw, 2)?;
                let client = read.tuple_element_1based(from, 1)?.raw();
                let request = read.tuple_element_1based(bw, 3)?.raw();
                // A caller on another node is a boxed external pid on this heap.
                let is_pid = client.as_pid().is_some()
                    || (client.tag() == TAG_BOXED
                        && read
                            .space_slice(client.0)
                            .get(client.ptr_index())
                            .is_some_and(|hdr| {
                                let hdr = HeaderWord(hdr.0);
                                hdr.subtag_raw() == HDR_EXTERNAL_ID
                                    && hdr.flags() == EXT_ID_KIND_PID
                            }));
                Some([request, if is_pid { client } else { undefined }])
            })
        })
        .flatten()
        .flatten();
    Handled::Words(call.unwrap_or([msg, undefined]))
}

enum PendingResume<S> {
    /// A call's continuation, with the reply route it still holds.
    Call {
        reply_to: Option<ReplyTo>,
        resume: TypedResume<S, CallDispatch<S>>,
    },
    Action(TypedResume<S, TypedAction<S>>),
}

/// What one callback asked the service to do next.
struct TurnResult<S> {
    stop: Option<OwnedTerm>,
    hibernate: bool,
    timeout: Option<Duration>,
    /// `(tag ref id, client word, client pid, {Tag, Reply})` for a call reply.
    /// The client word is the caller's own when it is a plain local pid, and
    /// `nil` when the caller is on another node and the reply routes by pid.
    reply: Option<(Option<u64>, RawWord, Pid, DetachedTerm)>,
    /// An import to run first, with its arguments.
    import: Option<(PendingTypedImport<S>, ImportArgPack)>,
}

impl<S> TurnResult<S> {
    const fn new() -> Self {
        Self {
            stop: None,
            hibernate: false,
            timeout: None,
            reply: None,
            import: None,
        }
    }

    /// Records a cast, info, timeout, or resumed callback's action.
    fn absorb(&mut self, action: TypedAction<S>) {
        match action {
            TypedAction::Continue => {}
            TypedAction::Hibernate => self.hibernate = true,
            TypedAction::Timeout { after } => self.timeout = Some(after),
            TypedAction::Stop { reason, .. } => self.stop = Some(reason),
            TypedAction::Import(import) => {
                let TypedImportInner {
                    registration,
                    arguments,
                    resume,
                } = *import.inner;
                self.import = Some((
                    PendingTypedImport {
                        registration,
                        resume: PendingResume::Action(resume),
                    },
                    arguments,
                ));
            }
        }
    }

    /// Records a dispatched call; `reply` builds its `{Tag, Reply}` message.
    fn absorb_call(
        &mut self,
        node: &Node,
        service_raw_pid: RawWord,
        dispatched: CallDispatch<S>,
        reply_to: Option<ReplyTo>,
        reply: impl FnOnce(PreparedCallReply) -> Option<(Option<u64>, RawWord, Pid, DetachedTerm)>,
    ) {
        self.hibernate = dispatched.hibernate;
        self.timeout = dispatched.timeout;
        self.stop = dispatched.stop;
        if let Some(runner) = dispatched.deferred {
            if let Some(to) = reply_to {
                runner(node.clone(), to, service_raw_pid);
            }
            return;
        }
        self.reply = dispatched.reply.and_then(reply);
        if let Some(import) = dispatched.import {
            let TypedImportInner {
                registration,
                arguments,
                resume,
            } = *import.inner;
            self.import = Some((
                PendingTypedImport {
                    registration,
                    resume: PendingResume::Call { reply_to, resume },
                },
                arguments,
            ));
        }
    }
}

/// The local pid word a deferred reply to `to` goes to; `None` off-node.
fn reply_client(inner: &crate::core_host::homes::CoreNodeInner, to: &ReplyTo) -> Option<RawWord> {
    if to.raw_client.as_pid().is_some() {
        Some(to.raw_client)
    } else {
        erly_pid_to_local_raw_word(&to.client_pid, inner.node_atom.as_str(), inner.creation())
    }
}

/// `{Tag, Reply}` on `heap`, detached for sending.
fn reply_message(heap: &mut RegionOwner, tag: RawWord, reply: RawWord) -> DetachedTerm {
    heap.reserve_young(3);
    let idx = heap.young_top;
    heap.young[idx] = RawWord::tuple_header(2);
    heap.young[idx + 1] = tag;
    heap.young[idx + 2] = reply;
    heap.young_top = idx + 3;
    let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
    DetachedTerm::from_owner(heap, tup)
}

impl<S: TypedGenServer> TypedGenServerHome<S> {
    /// Arms the receive timeout: its tick arrives after `after` unless a
    /// message comes first and cancels it.
    fn arm_timeout(&mut self, after: Duration) -> Result<(), String> {
        self.cancel_timer();
        self.timeout_after = Some(after);
        // Every arm gets a new generation, so a tick that left the timer before
        // a cancel cannot match a later arm.
        self.timeout_arms = self.timeout_arms.wrapping_add(1).max(1);
        self.timeout_generation = self.timeout_arms;
        let inner = &self.node.core.inner;
        let tick_term = (Atom::known(TYPED_TIMEOUT_TICK), self.timeout_generation);
        let tick = dreamvm_nif::core_codec::encode_to_detached_slab(
            &tick_term,
            Arc::clone(&inner.atoms),
            None,
        )
        .map_err(|err| err.to_string())?;
        match inner.timers.arm_for_host(
            crate::fiber_types::FiberDest::RawPid(self.raw_pid),
            after,
            tick,
            false,
        ) {
            Ok(timer) => {
                self.timeout_timer = Some(timer);
                Ok(())
            }
            Err(crate::core_host::homes::HostTimerError::Stopped)
                if inner.stopped.load(Ordering::Acquire) =>
            {
                Ok(())
            }
            Err(err) => Err(err.to_string()),
        }
    }

    /// `sys:handle_system_msg/6` for a typed service (`sys.erl` `do_cmd`). The
    /// callback module is `dreamvm_native_service` and its state is opaque.
    fn system(
        &mut self,
        from: crate::raw_gen_server::ReplyTo,
        request: crate::raw_gen_server::EtfTerm,
    ) -> ServiceTurnStep {
        use crate::raw_gen_server::{EtfTerm, SystemMessage};
        let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
        let reply = match dreamvm_core_actor::substrate::classify_system_message(request.clone()) {
            SystemMessage::Suspend => {
                self.suspended = true;
                atom("ok")
            }
            SystemMessage::Resume => {
                self.suspended = false;
                atom("ok")
            }
            SystemMessage::GetStatus => self.sys_status(),
            SystemMessage::GetState => {
                if let Some(det) = self.render_inspected_state_detached(self.sensitive_hint) {
                    let mut tmp = RegionOwner::with_capacity(16, 0);
                    let state_w = det.materialize_into(&mut tmp);
                    let ok_w = RawWord::atom(self.node.core.inner.atoms.intern("ok"));
                    let tup = alloc_tuple_on_owner(&mut tmp, &[ok_w, state_w]);
                    let reply_det = DetachedTerm::from_owner(&mut tmp, tup);
                    let _ = from.reply_detached_in_turn(self.raw_pid, reply_det, &mut self.sent);
                    if !self.suspended
                        && let Some(after) = self.timeout_after
                        && let Err(msg) = self.arm_timeout(after)
                    {
                        return self.sys_terminate(&EtfTerm::Tuple(vec![
                            atom("timer_worker_spawn"),
                            EtfTerm::Binary(msg.into_bytes()),
                        ]));
                    }
                    return ServiceTurnStep::YieldMore;
                }
                EtfTerm::Tuple(vec![atom("ok"), atom(OPAQUE_STATE)])
            }
            // A BEAM fun cannot see or rebuild Rust state.
            SystemMessage::ReplaceState(_) => EtfTerm::Tuple(vec![
                atom("error"),
                EtfTerm::Tuple(vec![
                    atom("callback_failed"),
                    EtfTerm::Tuple(vec![
                        atom(NATIVE_SERVICE_MODULE),
                        atom("system_replace_state"),
                    ]),
                    EtfTerm::Tuple(vec![atom("error"), atom("notsup")]),
                ]),
            ]),
            // Rust code is not upgraded in place; the state carries over.
            SystemMessage::ChangeCode { .. } if self.suspended => atom("ok"),
            SystemMessage::Debug(_) => atom("unknown_debug"),
            SystemMessage::Terminate { reason } => {
                let _ = from.reply_in_turn(self.raw_pid, &atom("ok"), &mut self.sent);
                return self.sys_terminate(&reason);
            }
            _ => EtfTerm::Tuple(vec![
                atom("error"),
                EtfTerm::Tuple(vec![atom("unknown_system_msg"), request]),
            ]),
        };
        let _ = from.reply_in_turn(self.raw_pid, &reply, &mut self.sent);
        // `system_continue` re-enters the loop with the same timeout.
        if !self.suspended
            && let Some(after) = self.timeout_after
            && let Err(msg) = self.arm_timeout(after)
        {
            return self.sys_terminate(&EtfTerm::Tuple(vec![
                atom("timer_worker_spawn"),
                EtfTerm::Binary(msg.into_bytes()),
            ]));
        }
        ServiceTurnStep::YieldMore
    }

    /// `{status, Pid, {module, Mod}, [PDict, SysState, Parent, Debug, Misc]}`
    /// (`sys.erl` `get_status/5`).
    fn sys_status(&self) -> crate::raw_gen_server::EtfTerm {
        use crate::raw_gen_server::EtfTerm;
        let inner = &self.node.core.inner;
        let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
        let parent = self.parent.map_or_else(
            || atom("undefined"),
            |pid| EtfTerm::Pid(inner.raw_to_erly_pid(pid)),
        );
        let list = |elements: Vec<EtfTerm>| EtfTerm::List {
            elements,
            tail: Box::new(EtfTerm::Nil),
        };
        // What `proc_lib` records for a `gen_server`: its initial call and
        // ancestors. The service home does not see the actor's own dictionary.
        let ancestors = self
            .parent
            .map(|pid| EtfTerm::Pid(inner.raw_to_erly_pid(pid)))
            .into_iter()
            .collect::<Vec<_>>();
        let initial_call = EtfTerm::Tuple(vec![
            atom(NATIVE_SERVICE_MODULE),
            atom("init"),
            EtfTerm::SmallInteger(1),
        ]);
        let pdict = list(vec![
            EtfTerm::Tuple(vec![atom("$initial_call"), initial_call]),
            EtfTerm::Tuple(vec![
                atom("$ancestors"),
                if ancestors.is_empty() {
                    EtfTerm::Nil
                } else {
                    list(ancestors)
                },
            ]),
        ]);
        EtfTerm::Tuple(vec![
            atom("status"),
            EtfTerm::Pid(inner.raw_to_erly_pid(self.raw_pid)),
            EtfTerm::Tuple(vec![atom("module"), atom(NATIVE_SERVICE_MODULE)]),
            EtfTerm::List {
                elements: vec![
                    pdict,
                    atom(if self.suspended {
                        "suspended"
                    } else {
                        "running"
                    }),
                    parent,
                    EtfTerm::Nil,
                    atom(OPAQUE_STATE),
                ],
                tail: Box::new(EtfTerm::Nil),
            },
        ])
    }

    /// `sys:terminate/2`: `terminate` runs, then the service exits with
    /// `reason`. A dormant state that does not resume exits with the resume
    /// error instead, and a panicking `terminate` with its panic.
    fn sys_terminate(&mut self, reason: &crate::raw_gen_server::EtfTerm) -> ServiceTurnStep {
        let inner = Arc::clone(&self.node.core.inner);
        let reason = crate::raw_gen_server::owned_term(&inner, reason);
        match self.take_service() {
            Ok(Some(service)) => {
                let mut ctx = ServiceContext {
                    raw_pid: self.raw_pid,
                    owner: &self.owner,
                    node: &self.node,
                    monitors: &self.monitors,
                    current_from: None,
                    sent: Some(&mut self.sent),
                };
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    service.terminate(reason.clone(), &mut ctx);
                })) {
                    let mut tmp = RegionOwner::with_capacity(16, 2);
                    return ServiceTurnStep::Stop {
                        reason: dreamvm_core_actor::rust_panic_exit_reason(
                            &mut tmp,
                            &inner.atoms,
                            &*payload,
                        ),
                    };
                }
            }
            Ok(None) => {}
            Err(resume_error) => return self.stop_step(&resume_error),
        }
        if reason.as_atom().is_some_and(|a| a.as_str() == "normal") {
            ServiceTurnStep::stop_atom(ATOM_NORMAL)
        } else {
            self.stop_step(&reason)
        }
    }

    /// Cancels the host timer of the armed receive timeout, if any.
    fn cancel_timer(&mut self) {
        if let Some(timer) = self.timeout_timer.take() {
            let _ = self.node.core.inner.timers.cancel_timer(&timer);
        }
    }

    /// `Some(true)` for the armed timeout's tick, `Some(false)` for a stale
    /// one, `None` for any other message, which cancels the timeout.
    fn timeout_tick(&mut self, heap: &RegionOwner, msg: RawWord) -> Option<bool> {
        let inner = &self.node.core.inner;
        let tick = (msg.tag() == TAG_TUPLE)
            .then(|| {
                heap.with_turn_read(msg, |read, word| {
                    let tag = read.tuple_element_1based(word, 1)?.raw();
                    let generation = read.tuple_element_1based(word, 2)?.raw().as_small()?;
                    let name = tag.as_atom().and_then(|id| inner.atoms.resolve(id))?;
                    (name.as_str() == TYPED_TIMEOUT_TICK).then_some(generation)
                })
            })
            .flatten()
            .flatten();
        match tick {
            Some(generation) => {
                let fired = generation == self.timeout_generation && generation != 0;
                if fired {
                    self.timeout_generation = 0;
                    self.timeout_after = None;
                    // The timer delivered this tick and is gone.
                    self.timeout_timer = None;
                }
                Some(fired)
            }
            None => {
                self.timeout_generation = 0;
                self.timeout_after = None;
                self.cancel_timer();
                None
            }
        }
    }

    fn cancel_hibernate_timer(&mut self) {
        if let Some(timer) = self.hibernate_timer.take() {
            let _ = self.node.core.inner.timers.cancel_timer(&timer);
        }
    }

    fn arm_hibernate_check(&mut self) {
        if !matches!(self.state, TypedSlot::Active(_)) || self.hibernate_timer.is_some() {
            return;
        }
        let Some(TypedHibernation {
            after: HibernateAfter::After(idle),
            ..
        }) = self.hibernation
        else {
            return;
        };
        let remaining = idle.saturating_sub(self.last_activity.elapsed());
        let inner = &self.node.core.inner;
        if let Ok(tick) = dreamvm_nif::core_codec::encode_to_detached_slab(
            &Atom::known(TYPED_HIBERNATE_TICK),
            Arc::clone(&inner.atoms),
            None,
        ) && let Ok(timer) = inner.timers.arm_for_host(
            crate::fiber_types::FiberDest::RawPid(self.raw_pid),
            remaining,
            tick,
            false,
        ) {
            self.hibernate_timer = Some(timer);
        }
    }

    /// Keeps `service` working, or hibernates it when asked and supported.
    fn park(&mut self, service: S, hibernate: bool) {
        self.last_activity = Instant::now();
        if hibernate && self.hibernation.is_some() {
            self.cancel_hibernate_timer();
        }
        self.state = match &self.hibernation {
            Some(hooks) if hibernate => TypedSlot::Dormant((hooks.hibernate)(service)),
            _ => TypedSlot::Active(service),
        };
        self.arm_hibernate_check();
    }

    /// Handles the idle tick; `true` when `msg` was the tick.
    fn idle_tick(&mut self, msg: RawWord) -> bool {
        let inner = &self.node.core.inner;
        if msg
            .as_atom()
            .and_then(|id| inner.atoms.resolve(id))
            .as_deref()
            != Some(TYPED_HIBERNATE_TICK)
        {
            return false;
        }
        self.hibernate_timer = None;
        if let Some(TypedHibernation {
            after: HibernateAfter::After(idle),
            hibernate,
            ..
        }) = self.hibernation
        {
            if self.last_activity.elapsed() >= idle {
                // Only working state hibernates; a dormant slot stays as it is.
                self.state = match std::mem::replace(&mut self.state, TypedSlot::Gone) {
                    TypedSlot::Active(service) => TypedSlot::Dormant(hibernate(service)),
                    other => other,
                };
            } else {
                self.arm_hibernate_check();
            }
        }
        true
    }

    /// The working state, resuming it from hibernation first.
    fn take_service(&mut self) -> Result<Option<S>, OwnedTerm> {
        match std::mem::replace(&mut self.state, TypedSlot::Gone) {
            TypedSlot::Active(service) => Ok(Some(service)),
            TypedSlot::Dormant(dormant) => {
                let resume = self
                    .hibernation
                    .as_ref()
                    .expect("only a hibernating service holds dormant state")
                    .resume;
                resume(dormant).map(Some)
            }
            TypedSlot::Gone => Ok(None),
        }
    }
}

pub(crate) struct SharedOwnerDownGuard {
    owners: Arc<dreamvm_resources::core_resource::CoreResourceOwnerRegistry>,
    pid: CorePid,
    _account: dreamvm_alloc::NativeAccount,
}

impl Drop for SharedOwnerDownGuard {
    fn drop(&mut self) {
        let _ = self.owners.fire_owner_down(self.pid);
    }
}

impl<S: TypedGenServer> TypedGenServerHome<S> {
    fn render_inspected_state_detached(&self, sensitive: bool) -> Option<DetachedTerm> {
        let inner = &self.node.core.inner;
        if sensitive {
            return Some(DetachedTerm::immediate(RawWord::atom(
                inner.atoms.intern("$redacted"),
            )));
        }
        let TypedSlot::Active(ref service) = self.state else {
            return None;
        };
        let slab = if let Some(f) = self.inspect_fn {
            f(
                service,
                Arc::clone(&inner.atoms),
                Some(Arc::clone(&inner.resources)),
            )
            .ok()?
        } else {
            service
                .inspect()?
                .render_inspect_slab(Arc::clone(&inner.atoms), Some(Arc::clone(&inner.resources)))
                .ok()?
        };
        let mut tmp = RegionOwner::with_capacity(16, 0);
        let w = copy_slab_onto_owner(&mut tmp, &slab)?;
        Some(DetachedTerm::from_owner(&mut tmp, w))
    }
}

/// A service that ends on an exit signal runs no `terminate`, as a
/// `gen_server` that does not trap exits; its state just drops. Its monitors
/// and the host timer of its receive timeout are released.
impl<S: TypedGenServer> Drop for TypedGenServerHome<S> {
    fn drop(&mut self) {
        self.monitors.release(&self.node.core.inner, self.raw_pid);
        self.cancel_timer();
        self.cancel_hibernate_timer();
    }
}

impl<S: TypedGenServer> TypedGenServerHome<S> {
    /// One message, with [`ServiceHomeObj::step_message`]'s arguments.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn step_one(
        &mut self,
        self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        atom_gen_cast: u32,
        heap: &mut RegionOwner,
    ) -> ServiceTurnStep {
        self.monitors.forget_down(heap, msg);
        if self.idle_tick(msg) {
            return ServiceTurnStep::YieldMore;
        }
        if msg.tag() == TAG_TUPLE
            && let Some((from, request)) =
                crate::raw_gen_server::system_request(heap, &self.node, msg)
        {
            return self.system(from, request);
        }
        // gen_server stops on its parent's `EXIT` once it traps exits
        // (`decode_msg/6` in gen_server.erl), suspended or not.
        let parent_exit = self
            .trap_exit
            .then_some(self.parent)
            .flatten()
            .filter(|&parent| parent != self_pid)
            .map(|parent| (parent, self.node.core.inner.atoms.intern("EXIT")));
        if self.suspended && !is_parent_exit(heap, msg, parent_exit) {
            return ServiceTurnStep::YieldMore;
        }
        let timed_out = match self.timeout_tick(heap, msg) {
            Some(false) => return ServiceTurnStep::YieldMore,
            Some(true) => true,
            None => false,
        };
        let handled = if timed_out {
            // OTP delivers the receive timeout as the message `timeout`.
            Handled::Words([
                RawWord::atom(self.node.core.inner.atoms.intern("timeout")),
                RawWord::atom(ATOM_UNDEFINED),
            ])
        } else {
            handled_message(heap, msg, atom_gen_call)
        };
        let mut service = match self.take_service() {
            Ok(Some(service)) => service,
            Ok(None) => return ServiceTurnStep::stop_atom(ATOM_NORMAL),
            Err(reason) => return self.stop_step(&reason),
        };

        let n = &self.node.core.inner;
        static ATOM_ALIAS_KEY: dreamvm_nif::core_codec::CachedAtomKey =
            dreamvm_nif::core_codec::CachedAtomKey::new("alias");
        let atom_alias = ATOM_ALIAS_KEY.lookup_existing(&n.atoms, 0);

        // Keep the reply capability on the stack through the callback turn.
        #[allow(clippy::large_enum_variant)]
        enum TurnEvent<S: ?Sized, C, I> {
            DispatchedCall {
                client_raw: RawWord,
                tag_ref_id: Option<u64>,
                raw_tag: RawWord,
                dispatched: Box<CallDispatch<S>>,
                /// The reply route the callback did not take.
                reply_to: Option<ReplyTo>,
                /// The caller's decoded pid, which routes a reply to a caller
                /// whose word is a boxed pid from another node.
                route_client: Pid,
            },
            Cast(C),
            Info(I),
            /// A call no request type accepts; carries its request term.
            UnknownCall(RawWord),
            /// The receive timeout elapsed.
            Timeout,
            /// `{'EXIT', Parent, Reason}` at a service that traps exits.
            ParentExit(OwnedTerm),
            Unhandled,
        }

        // The reply tag, held before the read below borrows the heap.
        let mut call_tag =
            gen_call_tag(heap, msg, atom_gen_call).map(|tag| DetachedTerm::from_owner(heap, tag));
        let turn_ev: TurnEvent<S, S::Cast, S::Info> = if timed_out {
            TurnEvent::Timeout
        } else {
            heap.with_turn_read(msg, |read, bw| {
                let scratch = TurnByteScratch::new();
                let dec = TurnDecoder::new(read, &n.atoms, &scratch)
                    .with_local_node(&n.node_atom, n.creation())
                    .with_shared_cold_table(&n.resources)
                    .with_node_table(&n.nodes)
                    .with_vm_arcs(&n.atoms, Some(&n.resources), Some(&n.nodes));

                if msg.tag() == TAG_TUPLE {
                    let s = read.space_slice(msg.0);
                    let idx = msg.ptr_index();
                    if let Some(hdr) = s.get(idx).map(|w| w.0)
                        && (hdr & HDR_SUBTAG_MASK) == HDR_TUPLE
                    {
                        let arity = RawWord::header_payload(hdr);
                        let first_atom = s.get(idx + 1).and_then(|w| w.as_atom());

                        if arity == 3
                            && first_atom == Some(atom_gen_call)
                            && let Some(from_bw) = read.tuple_element_1based(bw, 2)
                            && let Some(client_bw) = read.tuple_element_1based(from_bw, 1)
                            && let Some(tag_bw) = read.tuple_element_1based(from_bw, 2)
                            && let Some(req_bw) = read.tuple_element_1based(bw, 3)
                            && let Ok(client_pid) = Pid::decode_beam(&dec, client_bw)
                        {
                            let tag_ref_id = extract_ref_or_alias(read, tag_bw, atom_alias);
                            // A caller on another node has a boxed pid that
                            // does not outlive the turn.
                            let raw_client = if client_bw.raw().as_pid().is_some() {
                                client_bw.raw()
                            } else {
                                RawWord::nil()
                            };
                            // The decoded caller keeps its destination past the
                            // turn: an immediate reply routes by it.
                            let route_client = client_pid.clone();
                            let reply_to = ReplyTo {
                                vm_id: self.node.core.inner.vm_id,
                                client_pid,
                                raw_client,
                                tag_ref_id,
                                tag: call_tag
                                    .take()
                                    .unwrap_or(DetachedTerm::immediate(tag_bw.raw())),
                            };
                            let mut ctx = ServiceContext {
                                raw_pid: self_pid,
                                owner: &self.owner,
                                node: &self.node,
                                monitors: &self.monitors,
                                current_from: Some(reply_to),
                                sent: Some(&mut self.sent),
                            };
                            if let Some(dispatched) =
                                <S::Calls as DispatchTypedCalls<S>>::try_dispatch(
                                    &mut service,
                                    &dec,
                                    req_bw,
                                    &mut ctx,
                                )
                            {
                                return TurnEvent::DispatchedCall {
                                    client_raw: client_bw.raw(),
                                    tag_ref_id,
                                    raw_tag: tag_bw.raw(),
                                    dispatched: Box::new(dispatched),
                                    reply_to: ctx.current_from.take(),
                                    route_client,
                                };
                            }
                            return TurnEvent::UnknownCall(req_bw.raw());
                        }

                        if arity == 2
                            && first_atom == Some(atom_gen_cast)
                            && let Some(cast_bw) = read.tuple_element_1based(bw, 2)
                            && let Ok(cmsg) = S::Cast::decode_beam(&dec, cast_bw)
                        {
                            return TurnEvent::Cast(cmsg);
                        }

                        if arity == 3
                            && let Some((parent, atom_exit)) = parent_exit
                            && first_atom == Some(atom_exit)
                            && s.get(idx + 2) == Some(&parent)
                            && let Some(reason_bw) = read.tuple_element_1based(bw, 3)
                            && let Ok(reason) = OwnedTerm::decode_beam(&dec, reason_bw)
                        {
                            return TurnEvent::ParentExit(reason);
                        }
                    }
                }

                if let Ok(imsg) = S::Info::decode_beam(&dec, bw) {
                    TurnEvent::Info(imsg)
                } else {
                    TurnEvent::Unhandled
                }
            })
            .unwrap_or(TurnEvent::Unhandled)
        };

        let mut result = TurnResult::new();
        let mut ctx = ServiceContext {
            raw_pid: self_pid,
            owner: &self.owner,
            node: &self.node,
            monitors: &self.monitors,
            current_from: None,
            sent: Some(&mut self.sent),
        };
        match turn_ev {
            TurnEvent::DispatchedCall {
                client_raw,
                tag_ref_id,
                raw_tag,
                dispatched,
                reply_to,
                route_client,
            } => result.absorb_call(&self.node, self_pid, *dispatched, reply_to, |prepared| {
                // The reply echoes the caller's exact tag; OTP's
                // `gen:call` matches `{[alias | Mref], Reply}`, not `Mref`.
                let det = match prepared {
                    PreparedCallReply::Envelope(det) => det,
                    PreparedCallReply::Bare(bare) => {
                        let reply_w = bare.materialize_into(heap);
                        reply_message(heap, raw_tag, reply_w)
                    }
                };
                Some((tag_ref_id, client_raw, route_client, det))
            }),
            TurnEvent::Cast(cmsg) => result.absorb(service.handle_cast(cmsg, &mut ctx)),
            TurnEvent::Info(imsg) => result.absorb(service.handle_info(imsg, &mut ctx)),
            TurnEvent::Timeout => result.absorb(service.handle_timeout(&mut ctx)),
            // OTP crashes a server whose handle_call has no clause for a
            // request; a typed service stops with `{bad_call, Request}`.
            TurnEvent::UnknownCall(request) => {
                let bad_call = RawWord::atom(n.atoms.intern("bad_call"));
                let reason = alloc_tuple_on_owner(heap, &[bad_call, request]);
                result.stop = heap
                    .with_heap_mut(|h| DetachedTermSlab::from_heap(h, reason).ok())
                    .and_then(|(slab, _)| slab)
                    .map(|slab| {
                        OwnedTerm::from_vm_slab(
                            slab,
                            Arc::clone(&n.atoms),
                            Some(Arc::clone(&n.resources)),
                            Some(Arc::clone(&n.nodes)),
                            n.node_atom.clone(),
                            n.creation(),
                        )
                    })
                    .or_else(|| Some(OwnedTerm::from_atom(Atom::known("bad_call"))));
            }
            TurnEvent::ParentExit(reason) => result.stop = Some(reason),
            TurnEvent::Unhandled => {}
        }
        self.finish_turn(service, result, heap, self_pid, &handled)
    }
}

impl<S: TypedGenServer> TypedGenServerHome<S> {
    /// The exit step for `reason`.
    fn stop_step(&self, reason: &OwnedTerm) -> ServiceTurnStep {
        let n = &self.node.core.inner;
        match n.encode_detached(reason) {
            Ok(reason) => ServiceTurnStep::Stop { reason },
            Err(_) => ServiceTurnStep::stop_atom(n.atoms.intern("system_limit")),
        }
    }

    /// Replies, stops, or parks the service as `result` says, or first runs
    /// the import it asks for.
    fn finish_turn(
        &mut self,
        mut service: S,
        mut result: TurnResult<S>,
        heap: &mut RegionOwner,
        self_pid: RawWord,
        handled: &Handled,
    ) -> ServiceTurnStep {
        let n = Arc::clone(&self.node.core.inner);
        while let Some((pending, arguments)) = result.import.take() {
            let Err(error) = arguments.check_vm(n.vm_id) else {
                let Some(args) = arguments.materialize_onto(heap) else {
                    return ServiceTurnStep::stop_atom(n.atoms.intern("system_limit"));
                };
                let (mod_name, fun_name) =
                    (pending.registration.module, pending.registration.function);
                self.import_handled = Some(handled.detach(heap));
                self.pending_import = Some(pending);
                self.park(service, false);
                return ServiceTurnStep::ApplyBeam {
                    mod_name: mod_name.to_owned(),
                    fun_name: fun_name.to_owned(),
                    args,
                    catch_exceptions: true,
                };
            };
            result = self.resume_import(&mut service, pending, Err(error), heap, self_pid);
        }
        let TurnResult {
            stop: stop_reason_opt,
            hibernate,
            timeout: arm_timeout,
            reply: reply_out,
            ..
        } = result;
        // The reply goes out before the exit signal; a stop runs `terminate` first.
        let send_reply =
            |sent: &mut crate::raw_gen_server::TurnSends,
             reply: Option<(Option<u64>, RawWord, Pid, DetachedTerm)>| {
                let Some((tag_ref_id, client_raw, route_client, det)) = reply else {
                    return;
                };
                if let Some(ref_id) = tag_ref_id
                    && (ref_id & ALIAS_REF_FLAG) != 0
                {
                    sent.push(SentTo::Alias(ref_id), det);
                } else if tag_ref_id.is_none() && n.send_external_alias_reply(self_pid, &det) {
                    // An external `[alias | Ref]` tag wins over a local caller pid.
                } else if client_raw.as_pid().is_some() {
                    sent.push(SentTo::Process(client_raw), det);
                // A caller whose word is a boxed pid (another node's) gets
                // its reply routed by its decoded pid, as a raw service's
                // in-turn reply does; an unreachable caller drops it.
                } else if let Ok(route) = n.send_route(&ProcessDest::pid(route_client)) {
                    let _ = n.deliver(
                        self_pid,
                        route,
                        || Ok(det),
                        |to, message| {
                            n.send_detached(crate::core_host::homes::local_pid(to), message)
                        },
                    );
                }
            };
        let stop_reason_opt = match stop_reason_opt {
            Some(reason) => Some(reason),
            None => match arm_timeout {
                Some(after) => match self.arm_timeout(after) {
                    Ok(()) => None,
                    Err(msg) => Some(
                        OwnedTerm::encode(&(Atom::known("timer_worker_spawn"), msg))
                            .unwrap_or_else(|_| {
                                OwnedTerm::from_atom(Atom::known("timer_worker_spawn"))
                            }),
                    ),
                },
                None => None,
            },
        };
        if let Some(reason) = stop_reason_opt {
            let mut ctx = ServiceContext {
                raw_pid: self_pid,
                owner: &self.owner,
                node: &self.node,
                monitors: &self.monitors,
                current_from: None,
                sent: Some(&mut self.sent),
            };
            // gen_server: `try terminate(...) after reply(From, Reply) end`. A
            // panicking `terminate` still replies, then exits with its panic.
            let terminated = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                service.terminate(reason.clone(), &mut ctx);
            }));
            send_reply(&mut self.sent, reply_out);
            if let Err(payload) = terminated {
                return ServiceTurnStep::Stop {
                    reason: dreamvm_core_actor::rust_panic_exit_reason(heap, &n.atoms, &*payload),
                };
            }
            if reason.as_atom().is_some_and(|a| a.as_str() == "normal") {
                ServiceTurnStep::stop_atom(ATOM_NORMAL)
            } else {
                match n.encode_detached(&reason) {
                    Ok(reason) => {
                        let [last_message, client] = handled.detach(heap);
                        let name = n
                            .dir
                            .registered_name_of(self_pid)
                            .map_or(self_pid, RawWord::atom);
                        ServiceTurnStep::StopReported {
                            reason,
                            report: Box::new(dreamvm_core_actor::TerminateReport {
                                name: DetachedTerm::immediate(name),
                                last_message,
                                state: DetachedTerm::immediate(RawWord::atom(
                                    n.atoms.intern(OPAQUE_STATE),
                                )),
                                client,
                            }),
                        }
                    }
                    Err(_) => ServiceTurnStep::stop_atom(n.atoms.intern("system_limit")),
                }
            }
        } else {
            send_reply(&mut self.sent, reply_out);
            self.park(service, hibernate);
            ServiceTurnStep::YieldMore
        }
    }
}

impl<S: TypedGenServer> ServiceHomeObj for TypedGenServerHome<S> {
    fn trap_exit(&self) -> bool {
        self.trap_exit
    }

    fn set_sensitive_hint(&mut self, sensitive: bool) {
        self.sensitive_hint = sensitive;
    }

    fn inspect_crash_summary(&self, sensitive: bool) -> Option<String> {
        if sensitive {
            return Some("'$redacted'".to_string());
        }
        let det = self.render_inspected_state_detached(false)?;
        let mut tmp = RegionOwner::with_capacity(32, 4);
        let rw = det.materialize_into(&mut tmp);
        let atoms = &self.node.core.inner.atoms;
        tmp.with_turn_read(rw, |read, _| {
            dreamvm_core_heap::term_printer::render_term(read, atoms, None, rw, 128, Some(1024))
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        })
        .flatten()
        .or_else(|| Some(format!("{det:?}")))
    }

    fn accepts_message(&self, heap: &RegionOwner, msg: RawWord) -> bool {
        if !self.suspended {
            return true;
        }
        let inner = &self.node.core.inner;
        let system = inner.atoms.intern("system");
        let exit = inner.atoms.intern("EXIT");
        let parent = self
            .trap_exit
            .then_some(self.parent)
            .flatten()
            .filter(|&p| p != self.raw_pid);
        dreamvm_core_actor::is_sys_or_parent_exit_word(heap, msg, parent, system, exit)
    }

    fn take_flushed_monitors(&mut self) -> Vec<u64> {
        self.monitors.take_flushed()
    }

    fn take_send_names(&mut self) -> Vec<(usize, u32)> {
        self.sent.take_names()
    }

    fn step_message(
        &mut self,
        self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        atom_gen_cast: u32,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        let owner = self.owner.clone();
        dreamvm_resources::core_resource::with_core_resource_owner(owner, || {
            let step = self.step_one(self_pid, msg, atom_gen_call, atom_gen_cast, heap);
            self.sent.flush(outbound, alias_outbound);
            step
        })
    }

    /// Continues the callback waiting on a same-pid import with its result.
    fn resume_after_apply(
        &mut self,
        self_pid: RawWord,
        outcome: dreamvm_core_actor::BoundaryOutcome,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        let owner = self.owner.clone();
        dreamvm_resources::core_resource::with_core_resource_owner(owner, || {
            let Some(pending) = self.pending_import.take() else {
                return ServiceTurnStep::YieldMore;
            };
            let mut service = match self.take_service() {
                Ok(Some(service)) => service,
                Ok(None) => return ServiceTurnStep::stop_atom(ATOM_NORMAL),
                Err(reason) => return self.stop_step(&reason),
            };
            // Without BEAM execution no import can be prepared, so none is pending.
            #[cfg(feature = "beam-core")]
            let reply = crate::raw_gen_server::import_reply(
                heap,
                &self.node.core.inner,
                pending.registration,
                outcome,
            );
            #[cfg(not(feature = "beam-core"))]
            let reply = {
                let _ = outcome;
                Err(ImportError::Unavailable)
            };
            let result = self.resume_import(&mut service, pending, reply, heap, self_pid);
            let handled = self.import_handled.take().map_or(
                Handled::Words([RawWord::atom(ATOM_UNDEFINED), RawWord::atom(ATOM_UNDEFINED)]),
                Handled::Detached,
            );
            let step = self.finish_turn(service, result, heap, self_pid, &handled);
            self.sent.flush(outbound, alias_outbound);
            step
        })
    }
}

impl<S: TypedGenServer> TypedGenServerHome<S> {
    fn resume_import(
        &mut self,
        service: &mut S,
        pending: PendingTypedImport<S>,
        reply: Result<ImportReply, ImportError>,
        heap: &mut RegionOwner,
        self_pid: RawWord,
    ) -> TurnResult<S> {
        let inner = Arc::clone(&self.node.core.inner);
        let mut result = TurnResult::new();
        match pending.resume {
            PendingResume::Call { reply_to, resume } => {
                let mut ctx = ServiceContext {
                    raw_pid: self_pid,
                    owner: &self.owner,
                    node: &self.node,
                    monitors: &self.monitors,
                    current_from: reply_to,
                    sent: Some(&mut self.sent),
                };
                let dispatched = resume(service, reply, &mut ctx);
                let reply_to = ctx.current_from.take();
                // The resumed reply echoes the tag the call arrived with.
                let is_bare = matches!(dispatched.reply, Some(PreparedCallReply::Bare(_)));
                let route = reply_to.as_ref().map(|to| {
                    let client_raw = reply_client(&inner, to).unwrap_or(RawWord::nil());
                    let bare_tag = is_bare.then(|| to.tag.materialize_into(heap));
                    (to.tag_ref_id, client_raw, to.client_pid.clone(), bare_tag)
                });
                result.absorb_call(&self.node, self_pid, dispatched, reply_to, |prepared| {
                    match prepared {
                        PreparedCallReply::Envelope(det) => {
                            let (tag_ref_id, client_raw, route_client, _) = route?;
                            Some((tag_ref_id, client_raw, route_client, det))
                        }
                        PreparedCallReply::Bare(bare) => {
                            let (tag_ref_id, client_raw, route_client, bare_tag) = route?;
                            let tag_w = bare_tag?;
                            let reply_w = bare.materialize_into(heap);
                            Some((
                                tag_ref_id,
                                client_raw,
                                route_client,
                                reply_message(heap, tag_w, reply_w),
                            ))
                        }
                    }
                });
            }
            PendingResume::Action(resume) => {
                let mut ctx = ServiceContext {
                    raw_pid: self_pid,
                    owner: &self.owner,
                    node: &self.node,
                    monitors: &self.monitors,
                    current_from: None,
                    sent: Some(&mut self.sent),
                };
                result.absorb(resume(service, reply, &mut ctx));
            }
        }
        result
    }
}

/// Starts one service. A specification's mutable initializer sits behind its
/// own lock, held only while the initializer runs, never across a readiness
/// wait.
type RepeatableServiceSpawner = Arc<
    dyn Fn(Node, Placement, &mut ReadyWait<'_, '_>) -> Result<ProcessHandle, SpawnError>
        + Send
        + Sync
        + 'static,
>;

/// Locks a specification's shared initializer.
fn lock_init<F: ?Sized>(init: &Mutex<F>) -> std::sync::MutexGuard<'_, F> {
    init.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// When an idle hibernating service compacts its state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HibernateAfter {
    /// Only on an explicit hibernate action.
    #[default]
    Never,
    /// After this long without a message, as well as on a hibernate action.
    After(Duration),
}

/// Repeatable specification for spawning a [`TypedGenServer`] via [`Node::spawn_service`] or [`Child::service`].
///
/// Clones share one initializer, which runs for one start at a time; an async
/// initializer's future, and any readiness wait, run without holding it.
#[derive(Clone)]
#[must_use = "a service specification does nothing until it is spawned or added to a supervisor"]
pub struct ServiceSpec {
    registered_name: Option<String>,
    spawner: RepeatableServiceSpawner,
}

/// What a service initializer returns: the service, or `Result<S, E>`.
///
/// An `Err` becomes [`SpawnError::InitFailed`] with the encoded `E` as its exact
/// reason term, which `dreamvm_native:spawn_link/2,3` returns as `{error, Reason}`.
pub trait IntoServiceInit<S> {
    /// Converts the initializer's output into the service or its reason term,
    /// encoded against `node`'s VM.
    ///
    /// # Errors
    ///
    /// Returns the encoded initialization failure reason.
    fn into_service_init(self, node: &Node) -> Result<S, OwnedTerm>;
}

impl<S: TypedGenServer> IntoServiceInit<S> for S {
    fn into_service_init(self, _node: &Node) -> Result<S, OwnedTerm> {
        Ok(self)
    }
}

impl<S: TypedGenServer, E: BeamEncode> IntoServiceInit<S> for Result<S, E> {
    fn into_service_init(self, node: &Node) -> Result<S, OwnedTerm> {
        self.map_err(|reason| init_failure_reason(node, &reason))
    }
}

/// Encodes an initialization failure reason with `node`'s VM tables; a reason
/// that cannot be encoded (such as a non-finite float) reports `badarg`.
fn init_failure_reason<E: BeamEncode>(node: &Node, reason: &E) -> OwnedTerm {
    let n = &node.core.inner;
    encode_to_detached_slab_with_node(
        reason,
        Arc::clone(&n.atoms),
        Some(Arc::clone(&n.resources)),
        Some(&n.nodes),
        &n.node_atom,
        n.creation(),
    )
    .map_or_else(
        |_| OwnedTerm::from_atom(Atom::known("badarg")),
        |slab| {
            OwnedTerm::from_vm_slab(
                slab,
                Arc::clone(&n.atoms),
                Some(Arc::clone(&n.resources)),
                Some(Arc::clone(&n.nodes)),
                n.node_atom.clone(),
                n.creation(),
            )
        },
    )
}

/// The message of a caught panic, truncated to the BEAM panic-message bound.
pub(crate) fn panic_message(incident: Box<dyn std::any::Any + Send>) -> String {
    let message = incident
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| incident.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload");
    let message = dreamvm_resources::native_panic::truncate_panic_message(message).to_owned();
    drop_panic_payload(incident);
    message
}

/// Drops a caught panic's payload under its own unwind guard, so a payload
/// whose destructor panics does not escape the code that caught it. A payload
/// that keeps panicking as it drops is leaked.
pub(crate) fn drop_panic_payload(payload: Box<dyn std::any::Any + Send>) {
    let mut current = payload;
    for _ in 0..2 {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(current))) {
            Ok(()) => return,
            Err(next) => current = next,
        }
    }
    std::mem::forget(current);
}

impl ServiceSpec {
    /// Construct a repeatable `ServiceSpec` whose state automatically renders via
    /// `#[derive(Inspect)]` when queried by `dreamvm_native:get_state/1,2` or
    /// `dreamvm_native:inspect_state/1,2`.
    pub fn typed_inspectable<S, O, F>(constructor: F) -> Self
    where
        S: TypedGenServer + dreamvm_nif::Inspect,
        O: IntoServiceInit<S>,
        F: FnMut() -> O + Send + 'static,
    {
        let constructor = Mutex::new(constructor);
        Self {
            registered_name: None,
            spawner: Arc::new(
                move |node, placement: Placement, _wait: &mut ReadyWait<'_, '_>| {
                    spawn_typed_service_inner_ext(
                        &node,
                        placement,
                        None,
                        Some(dreamvm_nif::render_inspect_to_detached_slab::<S>),
                        |ctx| {
                            (lock_init(&constructor))()
                                .into_service_init(ctx.node)
                                .map_err(|reason| SpawnError::InitFailed { reason })
                        },
                    )
                },
            ),
        }
    }

    /// Construct a repeatable `ServiceSpec` from a synchronous constructor closure.
    ///
    /// The constructor returns the service or `Result<S, E>`; see [`IntoServiceInit`].
    pub fn typed<S, O, F>(mut constructor: F) -> Self
    where
        S: TypedGenServer,
        O: IntoServiceInit<S>,
        F: FnMut() -> O + Send + 'static,
    {
        Self::typed_with_init(move |_ctx| constructor())
    }

    /// Construct a repeatable `ServiceSpec` with access to [`ServiceInitContext`] during initialization.
    ///
    /// The initializer returns the service or `Result<S, E>`; see [`IntoServiceInit`].
    pub fn typed_with_init<S, O, F>(init: F) -> Self
    where
        S: TypedGenServer,
        O: IntoServiceInit<S>,
        F: FnMut(&mut ServiceInitContext<'_>) -> O + Send + 'static,
    {
        let init = Mutex::new(init);
        Self {
            registered_name: None,
            spawner: Arc::new(
                move |node, placement: Placement, _wait: &mut ReadyWait<'_, '_>| {
                    spawn_typed_service_inner(&node, placement, None, |ctx| {
                        let output = (lock_init(&init))(ctx);
                        output
                            .into_service_init(ctx.node)
                            .map_err(|reason| SpawnError::InitFailed { reason })
                    })
                },
            ),
        }
    }

    /// Construct a repeatable `ServiceSpec` with an async initializer closure.
    ///
    /// The future resolves to the service or `Result<S, E>`; see
    /// [`IntoServiceInit`]. It runs off the scheduler and waits without a
    /// deadline; see [`Self::typed_async_with_init_timeout`].
    #[cfg(feature = "tokio")]
    pub fn typed_async<S, O, F>(init: F) -> Self
    where
        S: TypedGenServer,
        O: IntoServiceInit<S>,
        F: for<'a> FnMut(
                &'a mut ServiceInitContext<'_>,
            ) -> Pin<Box<dyn Future<Output = O> + Send + 'a>>
            + Send
            + 'static,
    {
        Self::async_typed(init, None, None)
    }

    /// [`Self::typed_async`] whose initializer must finish within `timeout`;
    /// otherwise the spawn returns [`SpawnError::InitTimeout`] and the
    /// provisional process and its name are released.
    ///
    /// The deadline covers the call to `init` as well as the future it returns.
    /// Blocking work is not interrupted: a deadline that passes during it is
    /// reported once the initializer next yields.
    #[cfg(feature = "tokio")]
    pub fn typed_async_with_init_timeout<S, O, F>(init: F, timeout: Duration) -> Self
    where
        S: TypedGenServer,
        O: IntoServiceInit<S>,
        F: for<'a> FnMut(
                &'a mut ServiceInitContext<'_>,
            ) -> Pin<Box<dyn Future<Output = O> + Send + 'a>>
            + Send
            + 'static,
    {
        Self::async_typed(init, Some(timeout), None)
    }

    /// [`Self::typed_async`] for a [`TypedHibernate`] service; see
    /// [`Self::hibernating_typed`].
    #[cfg(feature = "tokio")]
    pub fn hibernating_typed_async<S, O, F>(init: F, hibernate_after: HibernateAfter) -> Self
    where
        S: TypedHibernate,
        O: IntoServiceInit<S>,
        F: for<'a> FnMut(
                &'a mut ServiceInitContext<'_>,
            ) -> Pin<Box<dyn Future<Output = O> + Send + 'a>>
            + Send
            + 'static,
    {
        Self::async_typed(init, None, Some(TypedHibernation::new(hibernate_after)))
    }

    /// [`Self::hibernating_typed_async`] whose initializer must finish within `timeout`.
    #[cfg(feature = "tokio")]
    pub fn hibernating_typed_async_with_init_timeout<S, O, F>(
        init: F,
        hibernate_after: HibernateAfter,
        timeout: Duration,
    ) -> Self
    where
        S: TypedHibernate,
        O: IntoServiceInit<S>,
        F: for<'a> FnMut(
                &'a mut ServiceInitContext<'_>,
            ) -> Pin<Box<dyn Future<Output = O> + Send + 'a>>
            + Send
            + 'static,
    {
        Self::async_typed(
            init,
            Some(timeout),
            Some(TypedHibernation::new(hibernate_after)),
        )
    }

    #[cfg(feature = "tokio")]
    fn async_typed<S, O, F>(
        init: F,
        timeout: Option<Duration>,
        hibernation: Option<TypedHibernation<S>>,
    ) -> Self
    where
        S: TypedGenServer,
        O: IntoServiceInit<S>,
        F: for<'a> FnMut(
                &'a mut ServiceInitContext<'_>,
            ) -> Pin<Box<dyn Future<Output = O> + Send + 'a>>
            + Send
            + 'static,
    {
        let init = Mutex::new(init);
        Self {
            registered_name: None,
            spawner: Arc::new(
                move |node: Node, placement: Placement, wait: &mut ReadyWait<'_, '_>| {
                    spawn_async_typed_service::<S, O, F>(
                        &node,
                        placement,
                        hibernation,
                        timeout,
                        wait,
                        &init,
                    )
                },
            ),
        }
    }

    /// A [`TypedHibernate`] service built by `constructor` that hibernates on a
    /// hibernate reply or action, or after `hibernate_after` without messages.
    ///
    /// The constructor returns the service or `Result<S, E>`; see [`IntoServiceInit`].
    pub fn hibernating_typed<S, O, F>(constructor: F, hibernate_after: HibernateAfter) -> Self
    where
        S: TypedHibernate,
        O: IntoServiceInit<S>,
        F: FnMut() -> O + Send + 'static,
    {
        let constructor = Mutex::new(constructor);
        Self {
            registered_name: None,
            spawner: Arc::new(
                move |node: Node, placement: Placement, _wait: &mut ReadyWait<'_, '_>| {
                    let hibernation = Some(TypedHibernation::new(hibernate_after));
                    spawn_typed_service_inner(&node, placement, hibernation, |ctx| {
                        (lock_init(&constructor))()
                            .into_service_init(ctx.node)
                            .map_err(|reason| SpawnError::InitFailed { reason })
                    })
                },
            ),
        }
    }

    /// A raw OTP `gen_server` started with `init_args`; see [`crate::raw_gen_server`].
    pub fn gen_server<G: crate::raw_gen_server::GenServer>(
        init_args: crate::raw_gen_server::EtfTerm,
    ) -> Self {
        Self::raw::<G, crate::raw_gen_server::NoHibernation>(init_args, HibernateAfter::Never)
    }

    /// A raw `gen_server` that compacts its state through
    /// [`Hibernate`](crate::raw_gen_server::Hibernate) on a hibernate action or
    /// after `hibernate_after` without messages.
    pub fn hibernating_gen_server<G: crate::raw_gen_server::Hibernate>(
        init_args: crate::raw_gen_server::EtfTerm,
        hibernate_after: HibernateAfter,
    ) -> Self {
        Self::raw::<G, crate::raw_gen_server::WithHibernation<G>>(init_args, hibernate_after)
    }

    fn raw<G, H>(init_args: crate::raw_gen_server::EtfTerm, hibernate_after: HibernateAfter) -> Self
    where
        G: crate::raw_gen_server::GenServer,
        H: crate::raw_gen_server::HibernationMode<G::State>,
    {
        Self {
            registered_name: None,
            spawner: Arc::new(
                move |node: Node, placement: Placement, _wait: &mut ReadyWait<'_, '_>| {
                    let args = init_args.clone();
                    let link_to = placement.link;
                    spawn_service_home(&node, placement, |seat| {
                        let home = crate::raw_gen_server::RawGenServerHome::<G, H>::start(
                            &node,
                            seat,
                            args,
                            hibernate_after,
                            link_to,
                        )?;
                        Ok(Box::new(home) as Box<dyn ServiceHomeObj>)
                    })
                },
            ),
        }
    }

    /// Register `name` atomically when spawning this service.
    pub fn registered(mut self, name: Atom) -> Self {
        self.registered_name = Some(name.as_str().to_owned());
        self
    }

    /// Register `name` atomically when spawning this service.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.registered_name = Some(name.into());
        self
    }

    /// Spawns at `placement`; a placement without a name uses this spec's name.
    pub(crate) fn spawn_placed(
        &self,
        node: Node,
        mut placement: Placement,
        wait: &mut ReadyWait<'_, '_>,
    ) -> Result<ProcessHandle, SpawnError> {
        if placement.name.is_none() {
            placement.name.clone_from(&self.registered_name);
        }
        (self.spawner)(node, placement, wait)
    }
}

/// Wraps an async service initializer future so thread-local origin-slot
/// accounting and [`CoreResourceOwner`] scoping are entered only for each
/// synchronous `poll` and dropped before any fiber yield between polls.
#[cfg(feature = "tokio")]
struct ScopedInitFuture<F> {
    future: F,
    origin_slot: u16,
    owner: CoreResourceOwner,
}

#[cfg(feature = "tokio")]
impl<F: Future + Unpin> Future for ScopedInitFuture<F> {
    type Output = F::Output;

    fn poll(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        let _acct = dreamvm_alloc::enter_origin_slot(this.origin_slot);
        dreamvm_resources::core_resource::with_core_resource_owner(this.owner.clone(), || {
            Pin::new(&mut this.future).poll(cx)
        })
    }
}

#[cfg(feature = "tokio")]
#[allow(clippy::too_many_lines)]
fn spawn_async_typed_service<S, O, F>(
    node: &Node,
    placement: Placement,
    hibernation: Option<TypedHibernation<S>>,
    timeout: Option<Duration>,
    wait: &mut ReadyWait<'_, '_>,
    init: &Mutex<F>,
) -> Result<ProcessHandle, SpawnError>
where
    S: TypedGenServer,
    O: IntoServiceInit<S>,
    F: for<'a> FnMut(
            &'a mut ServiceInitContext<'_>,
        ) -> Pin<Box<dyn Future<Output = O> + Send + 'a>>
        + Send
        + 'static,
{
    let inner = &node.core.inner;
    if inner.stopped.load(Ordering::Acquire) {
        return Err(SpawnError::VmStopped);
    }
    let Placement {
        name: reg_name,
        link: initial_link,
        initial_monitor,
        native_type,
        parentage,
    } = placement;
    let parent = initial_link;
    let (group_leader, dictionary) =
        parentage.map_or((None, Vec::new()), |p| (Some(p.group_leader), p.dictionary));
    let (sched_id, raw_pid, slot_idx) =
        inner.reserve_pid().ok_or(SpawnError::ProcessLimitReached)?;
    // Dropping it on any failure below releases the pid and its name.
    let custody = SpawnCustody::new(PidReservationGuard::new(&inner.dir, raw_pid));
    let cohort_atom = native_type.unwrap_or_else(|| inner.atoms.intern(NATIVE_SERVICE_MODULE));
    let (origin_slot, account) = inner.lease_native_account(raw_pid, cohort_atom);
    if let Some(type_atom) = native_type {
        inner.dir.set_native_type_name(raw_pid, type_atom);
        if let Some(slot) = inner.dir.slot_for_pid(raw_pid) {
            slot.set_initial_call(inner.atoms.intern("dreamvm_native"), type_atom, 1);
        }
    } else if let Some(slot) = inner.dir.slot_for_pid(raw_pid) {
        slot.set_initial_call(
            inner.atoms.intern(NATIVE_SERVICE_MODULE),
            inner.atoms.intern("init"),
            1,
        );
    }
    if let Some(ref name) = reg_name
        && let Err(conflict) = node.register_reserved(name, raw_pid)
    {
        return Err(conflict);
    }
    let cpid = CorePid::from_raw(raw_pid).unwrap_or_else(|| CorePid::new(0, 1));
    let owner = inner.owners.owner_for(cpid);
    let owner_down = SharedOwnerDownGuard {
        owners: Arc::clone(&inner.owners),
        pid: cpid,
        _account: account,
    };
    let tokio = inner.tokio.clone();

    // Never hold `OriginSlotGuard` or `CoreResourceOwner` across `wait.block_on`,
    // which suspends a supervisor fiber on `ReadyWait::Fiber`. Enter thread-local
    // scopes only around each synchronous step (factory call, each `poll`, and
    // service assembly).
    let built: Result<(dreamvm_core_actor::SpawnTarget, bool), SpawnError> =
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // The deadline starts before the factory runs, so its synchronous work counts too.
            let deadline = timeout.map(dreamvm_core_actor::instant_after);
            let output = {
                let mut init_ctx = ServiceInitContext {
                    raw_pid,
                    owner: &owner,
                    node,
                };
                // The shared factory is locked only while it builds the future;
                // the caller then drives it without the lock and without holding
                // thread-local guards across fiber yields.
                let future = {
                    let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
                    dreamvm_resources::core_resource::with_core_resource_owner(
                        owner.clone(),
                        || (lock_init(init))(&mut init_ctx),
                    )
                };
                let scoped = ScopedInitFuture {
                    future,
                    origin_slot,
                    owner: owner.clone(),
                };
                match (timeout, deadline) {
                    (Some(timeout), Some(deadline)) => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        let output = wait
                            .block_on(&tokio, async { tokio::time::timeout(left, scoped).await })
                            .map_err(|_| SpawnError::InitTimeout { timeout })?;
                        // A future that was ready at once wins its race with
                        // the timer, so the deadline is checked here too.
                        if Instant::now() > deadline {
                            return Err(SpawnError::InitTimeout { timeout });
                        }
                        output
                    }
                    _ => wait.block_on(&tokio, scoped),
                }
            };

            let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
            let (service, trap_exit) =
                dreamvm_resources::core_resource::with_core_resource_owner(owner.clone(), || {
                    output
                        .into_service_init(node)
                        .map(|service| (service, S::trap_exit()))
                        .map_err(|reason| SpawnError::InitFailed { reason })
                })?;

            if <S::Calls as DispatchTypedCalls<S>>::HAS_ASYNC_CALLS {
                let node_clone = node.clone();
                let home = CoreAsyncCtx::build_serialized_service_future_home(
                    Arc::clone(inner),
                    raw_pid,
                    Arc::clone(&inner.dir),
                    origin_slot,
                    owner,
                    owner_down,
                    move |core_ctx| {
                        run_serialized_service_loop::<S>(
                            core_ctx,
                            node_clone,
                            raw_pid,
                            parent,
                            trap_exit,
                            service,
                            hibernation,
                            None,
                        )
                    },
                );
                Ok((dreamvm_core_actor::SpawnTarget::RustFuture(home), trap_exit))
            } else {
                let mut home = TypedGenServerHome {
                    owner,
                    _owner_down: owner_down,
                    state: TypedSlot::Active(service),
                    hibernation,
                    last_activity: Instant::now(),
                    raw_pid,
                    node: node.clone(),
                    monitors: crate::process_effects::ServiceMonitors::default(),
                    timeout_generation: 0,
                    timeout_arms: 0,
                    pending_import: None,
                    import_handled: None,
                    timeout_after: None,
                    timeout_timer: None,
                    hibernate_timer: None,
                    parent,
                    suspended: false,
                    trap_exit,
                    sent: crate::raw_gen_server::TurnSends::default(),
                    sensitive_hint: false,
                    inspect_fn: None,
                };
                home.arm_hibernate_check();
                Ok((
                    dreamvm_core_actor::SpawnTarget::RustService(Box::new(home)),
                    false,
                ))
            }
        })) {
            Ok(res) => res,
            Err(incident) => {
                return Err(SpawnError::FactoryPanicked {
                    message: panic_message(incident),
                });
            }
        };

    let (target, spawn_trap_exit) = built?;

    let initial_link = initial_link
        .and_then(|p| crate::core_host::homes::link_at_spawn(&inner.dir, p, raw_pid).then_some(p));
    let spawn = dreamvm_core_actor::PendingSpawn {
        pid: raw_pid,
        slot_idx,
        target,
        initial_link,
        initial_remote_link: None,
        initial_monitor,
        young_cap: 256,
        old_cap: 256,
        mem_opts: dreamvm_core_actor::SpawnMemOpts {
            trap_exit: spawn_trap_exit,
            ..dreamvm_core_actor::SpawnMemOpts::default()
        },
        group_leader,
        dictionary,
        trace: Vec::new(),
        seq_token: None,
        spawn_reply: None,
    };
    inner.dir.shards[sched_id as usize].enqueue_spawn_with_custody(spawn, custody);
    if initial_link.is_none() {
        node.shutdown_track.record_standalone(raw_pid);
    }
    Ok(ProcessHandle {
        core: node.core.handle_for_raw(raw_pid),
        node: node.clone(),
    })
}

fn spawn_typed_service_inner<S, F>(
    node: &Node,
    placement: Placement,
    hibernation: Option<TypedHibernation<S>>,
    init: F,
) -> Result<ProcessHandle, SpawnError>
where
    S: TypedGenServer,
    F: FnOnce(&mut ServiceInitContext<'_>) -> Result<S, SpawnError>,
{
    spawn_typed_service_inner_ext(node, placement, hibernation, None, init)
}

fn spawn_typed_service_inner_ext<S, F>(
    node: &Node,
    placement: Placement,
    hibernation: Option<TypedHibernation<S>>,
    inspect_fn: Option<TypedStateInspectFn<S>>,
    init: F,
) -> Result<ProcessHandle, SpawnError>
where
    S: TypedGenServer,
    F: FnOnce(&mut ServiceInitContext<'_>) -> Result<S, SpawnError>,
{
    if <S::Calls as DispatchTypedCalls<S>>::HAS_ASYNC_CALLS {
        return spawn_serialized_typed_service(node, placement, hibernation, inspect_fn, init);
    }
    let parent = placement.link;
    spawn_service_home(node, placement, |seat| {
        let init_owner = seat.owner.clone();
        let state = dreamvm_resources::core_resource::with_core_resource_owner(init_owner, || {
            let mut init_ctx = ServiceInitContext {
                raw_pid: seat.raw_pid,
                owner: &seat.owner,
                node,
            };
            init(&mut init_ctx)
        })?;
        let mut home = TypedGenServerHome {
            owner: seat.owner,
            _owner_down: seat.owner_down,
            state: TypedSlot::Active(state),
            hibernation,
            last_activity: Instant::now(),
            raw_pid: seat.raw_pid,
            node: node.clone(),
            monitors: crate::process_effects::ServiceMonitors::default(),
            timeout_generation: 0,
            timeout_arms: 0,
            pending_import: None,
            import_handled: None,
            timeout_after: None,
            timeout_timer: None,
            hibernate_timer: None,
            parent,
            suspended: false,
            trap_exit: S::trap_exit(),
            sent: crate::raw_gen_server::TurnSends::default(),
            sensitive_hint: false,
            inspect_fn,
        };
        home.arm_hibernate_check();
        Ok(Box::new(home))
    })
}

#[allow(clippy::too_many_lines)]
fn spawn_serialized_typed_service<S, F>(
    node: &Node,
    placement: Placement,
    hibernation: Option<TypedHibernation<S>>,
    inspect_fn: Option<TypedStateInspectFn<S>>,
    init: F,
) -> Result<ProcessHandle, SpawnError>
where
    S: TypedGenServer,
    F: FnOnce(&mut ServiceInitContext<'_>) -> Result<S, SpawnError>,
{
    let inner = &node.core.inner;
    if inner.stopped.load(Ordering::Acquire) {
        return Err(SpawnError::VmStopped);
    }
    let Placement {
        name: reg_name,
        link: initial_link,
        initial_monitor,
        native_type,
        parentage,
    } = placement;
    let parent = initial_link;
    let (group_leader, dictionary) =
        parentage.map_or((None, Vec::new()), |p| (Some(p.group_leader), p.dictionary));
    let (sched_id, raw_pid, slot_idx) =
        inner.reserve_pid().ok_or(SpawnError::ProcessLimitReached)?;
    // Dropping it on any failure below releases the pid and its name.
    let custody = SpawnCustody::new(PidReservationGuard::new(&inner.dir, raw_pid));
    let cohort_atom = native_type.unwrap_or_else(|| inner.atoms.intern(NATIVE_SERVICE_MODULE));
    let (origin_slot, account) = inner.lease_native_account(raw_pid, cohort_atom);
    if let Some(type_atom) = native_type {
        inner.dir.set_native_type_name(raw_pid, type_atom);
        if let Some(slot) = inner.dir.slot_for_pid(raw_pid) {
            slot.set_initial_call(inner.atoms.intern("dreamvm_native"), type_atom, 1);
        }
    } else if let Some(slot) = inner.dir.slot_for_pid(raw_pid) {
        slot.set_initial_call(
            inner.atoms.intern(NATIVE_SERVICE_MODULE),
            inner.atoms.intern("init"),
            1,
        );
    }
    if let Some(ref name) = reg_name
        && let Err(conflict) = node.register_reserved(name, raw_pid)
    {
        return Err(conflict);
    }
    let cpid = CorePid::from_raw(raw_pid).unwrap_or_else(|| CorePid::new(0, 1));
    let owner = inner.owners.owner_for(cpid);
    let owner_down = SharedOwnerDownGuard {
        owners: Arc::clone(&inner.owners),
        pid: cpid,
        _account: account,
    };
    // Every callback that can unwind runs here, while releasing the reserved
    // pid still retracts the process and its name.
    let (service, trap_exit) = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
        dreamvm_resources::core_resource::with_core_resource_owner(owner.clone(), || {
            let mut init_ctx = ServiceInitContext {
                raw_pid,
                owner: &owner,
                node,
            };
            init(&mut init_ctx).map(|service| (service, S::trap_exit()))
        })
    })) {
        Ok(Ok(started)) => started,
        Ok(Err(error)) => return Err(error),
        Err(incident) => {
            return Err(SpawnError::FactoryPanicked {
                message: panic_message(incident),
            });
        }
    };

    let initial_link = initial_link
        .and_then(|p| crate::core_host::homes::link_at_spawn(&inner.dir, p, raw_pid).then_some(p));
    let node_clone = node.clone();
    let home = CoreAsyncCtx::build_serialized_service_future_home(
        Arc::clone(inner),
        raw_pid,
        Arc::clone(&inner.dir),
        origin_slot,
        owner,
        owner_down,
        move |core_ctx| {
            run_serialized_service_loop::<S>(
                core_ctx,
                node_clone,
                raw_pid,
                parent,
                trap_exit,
                service,
                hibernation,
                inspect_fn,
            )
        },
    );
    let spawn = dreamvm_core_actor::PendingSpawn {
        pid: raw_pid,
        slot_idx,
        target: dreamvm_core_actor::SpawnTarget::RustFuture(home),
        initial_link,
        initial_remote_link: None,
        initial_monitor,
        young_cap: 256,
        old_cap: 256,
        mem_opts: dreamvm_core_actor::SpawnMemOpts {
            trap_exit,
            ..dreamvm_core_actor::SpawnMemOpts::default()
        },
        group_leader,
        dictionary,
        trace: Vec::new(),
        seq_token: None,
        spawn_reply: None,
    };
    inner.dir.shards[sched_id as usize].enqueue_spawn_with_custody(spawn, custody);
    // A linked service stops with its parent; VM stop retires only the rest.
    if initial_link.is_none() {
        node.shutdown_track.record_standalone(raw_pid);
    }
    Ok(ProcessHandle {
        core: CoreProcessHandle::new_raw(raw_pid, node.core.clone()),
        node: node.clone(),
    })
}

struct SerializedState<S> {
    slot: TypedSlot<S>,
    hibernation: Option<TypedHibernation<S>>,
    last_activity: Instant,
}

impl<S> SerializedState<S> {
    fn new(service: S, hibernation: Option<TypedHibernation<S>>) -> Self {
        Self {
            slot: TypedSlot::Active(service),
            hibernation,
            last_activity: Instant::now(),
        }
    }

    const fn is_dormant(&self) -> bool {
        matches!(self.slot, TypedSlot::Dormant(_))
    }

    const fn active_ref(&self) -> Option<&S> {
        match &self.slot {
            TypedSlot::Active(s) => Some(s),
            _ => None,
        }
    }

    fn park(&mut self, service: S, hibernate: bool) {
        self.last_activity = Instant::now();
        self.slot = match &self.hibernation {
            Some(hooks) if hibernate => TypedSlot::Dormant((hooks.hibernate)(service)),
            _ => TypedSlot::Active(service),
        };
    }

    fn hibernate_now(&mut self) {
        if let Some(hooks) = &self.hibernation
            && let TypedSlot::Active(service) = std::mem::replace(&mut self.slot, TypedSlot::Gone)
        {
            self.slot = TypedSlot::Dormant((hooks.hibernate)(service));
        }
    }

    fn idle_wait(&self) -> Option<Duration> {
        if self.is_dormant() {
            return None;
        }
        let Some(TypedHibernation {
            after: HibernateAfter::After(idle),
            ..
        }) = self.hibernation
        else {
            return None;
        };
        Some(idle.saturating_sub(self.last_activity.elapsed()))
    }

    fn take(&mut self) -> Result<Option<S>, OwnedTerm> {
        match std::mem::replace(&mut self.slot, TypedSlot::Gone) {
            TypedSlot::Active(service) => Ok(Some(service)),
            TypedSlot::Dormant(dormant) => {
                let resume = self
                    .hibernation
                    .as_ref()
                    .expect("only a hibernating service holds dormant state")
                    .resume;
                resume(dormant).map(Some)
            }
            TypedSlot::Gone => Ok(None),
        }
    }
}

fn with_serialized_sync_ctx<R>(
    core_ctx: &CoreAsyncCtx,
    node: &Node,
    monitors: &crate::process_effects::ServiceMonitors,
    current_from: Option<ReplyTo>,
    f: impl FnOnce(&mut ServiceContext<'_>) -> R,
) -> (R, Option<ReplyTo>) {
    let mut sends = crate::raw_gen_server::TurnSends::default();
    let mut sync_ctx = ServiceContext {
        raw_pid: core_ctx.raw_pid(),
        owner: core_ctx.resource_owner(),
        node,
        monitors,
        current_from,
        sent: Some(&mut sends),
    };
    let out = f(&mut sync_ctx);
    let next_from = sync_ctx.current_from.take();
    drop(sync_ctx);
    core_ctx.flush_turn_sends(&mut sends);
    (out, next_from)
}

/// Whether `msg` is the `DOWN` of a monitor in `flushed`, which a service removed
/// while it was active; the marker is spent. OTP turns a `DOWN` signal into a
/// message only while its monitor is in the observer's table. Only the complete
/// `{'DOWN', Ref, process, Object, Reason}` notification spends a marker, as
/// `ServiceMonitors::forget_down` retires a monitor only by it; an ordinary
/// message that starts like one is delivered.
fn drop_flushed_down(
    flushed: &mut dreamvm_core_actor::FlushedMonitorSet,
    heap: &RegionOwner,
    msg: RawWord,
) -> bool {
    if flushed.is_empty() || msg.tag() != TAG_TUPLE {
        return false;
    }
    heap.with_turn_read(msg, |read, word| {
        if read.tuple_arity(word)? != 5 {
            return None;
        }
        let tag = read.tuple_element_1based(word, 1)?;
        if tag.raw() != RawWord::atom(dreamvm_core_word::ATOM_DOWN)
            || read.tuple_element_1based(word, 3)?.raw()
                != RawWord::atom(dreamvm_core_word::ATOM_PROCESS)
        {
            return None;
        }
        Some(read.tuple_element_1based(word, 2)?.raw())
    })
    .flatten()
    .and_then(|reference| dreamvm_core_actor::read_local_ref_id(heap, reference))
    .is_some_and(|id| flushed.take(id))
}

fn run_serialized_terminate<S: TypedGenServer>(
    service: S,
    reason: OwnedTerm,
    core_ctx: &CoreAsyncCtx,
    node: &Node,
    monitors: &crate::process_effects::ServiceMonitors,
) -> Result<(), Box<dyn std::any::Any + Send>> {
    let mut sends = crate::raw_gen_server::TurnSends::default();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut term_ctx = ServiceContext {
            raw_pid: core_ctx.raw_pid(),
            owner: core_ctx.resource_owner(),
            node,
            monitors,
            current_from: None,
            sent: Some(&mut sends),
        };
        service.terminate(reason, &mut term_ctx);
    }));
    core_ctx.flush_turn_sends(&mut sends);
    res
}

async fn raise_serialized_stop(
    core_ctx: &CoreAsyncCtx,
    inner: &crate::core_host::homes::CoreNodeInner,
    stop_reason: &OwnedTerm,
) -> RawWord {
    let det = inner.encode_detached(stop_reason).unwrap_or_else(|_| {
        DetachedTerm::immediate(RawWord::atom(inner.atoms.intern("system_limit")))
    });
    core_ctx.raise_exit_detached(det).await
}

async fn query_self_is_sensitive(
    core_ctx: &CoreAsyncCtx,
    inner: &crate::core_host::homes::CoreNodeInner,
) -> bool {
    #[cfg(not(feature = "beam-core"))]
    {
        let _ = (core_ctx, inner);
        false
    }
    #[cfg(feature = "beam-core")]
    {
        if matches!(
            inner.backend,
            crate::core_host::homes::CorePoolBackend::Native(_)
        ) {
            return false;
        }
        const PROBE_KEY: &str = "$dreamvm_sensitive_probe";
        let prev = core_ctx
            .pdict_put::<bool, OwnedTerm>(PROBE_KEY, &true)
            .await;
        let info = core_ctx
            .apply_mfa_caught::<((Atom, Atom), Atom)>(
                &dreamvm_nif::mfa!("erlang", "process_info", 2),
                (
                    core_ctx.pid(),
                    (Atom::known("dictionary"), Atom::known(PROBE_KEY)),
                ),
            )
            .await;
        match prev {
            Ok(Some(old)) => {
                let _ = core_ctx
                    .pdict_put::<OwnedTerm, OwnedTerm>(PROBE_KEY, &old)
                    .await;
            }
            _ => {
                let _ = core_ctx
                    .apply_mfa_caught::<OwnedTerm>(
                        &dreamvm_nif::mfa!("erlang", "erase", 1),
                        (Atom::known(PROBE_KEY),),
                    )
                    .await;
            }
        }
        !sensitivity_probe_is_clear(&info)
    }
}

/// Whether the `process_info(Self, {dictionary, Key})` answer read the probe
/// value back, which a process that is not sensitive allows. Redacted
/// (`undefined`) or unavailable inspection leaves the process's sensitivity
/// unknown, so the caller treats it as sensitive.
#[cfg(feature = "beam-core")]
fn sensitivity_probe_is_clear<E>(info: &Result<((Atom, Atom), Atom), E>) -> bool {
    matches!(info, Ok((_, value)) if value.as_str() == "true")
}

#[allow(clippy::too_many_lines)]
/// Runs a serialized typed service; `trap_exit` is the value its
/// [`TypedGenServer::trap_exit`] hook returned once at startup.
#[allow(clippy::too_many_arguments)]
async fn run_serialized_service_loop<S: TypedGenServer>(
    core_ctx: CoreAsyncCtx,
    node: Node,
    self_pid: RawWord,
    parent: Option<RawWord>,
    trap_exit: bool,
    initial_service: S,
    hibernation: Option<TypedHibernation<S>>,
    inspect_fn: Option<TypedStateInspectFn<S>>,
) -> RawWord {
    struct MonitorsState {
        monitors: crate::process_effects::ServiceMonitors,
        inner: Arc<crate::core_host::homes::CoreNodeInner>,
        self_pid: RawWord,
    }
    impl Drop for MonitorsState {
        fn drop(&mut self) {
            self.monitors.release(&self.inner, self.self_pid);
        }
    }

    enum WaitEvent {
        Msg(DetachedTerm),
        ReceiveTimeout,
        IdleHibernate,
    }

    let inner = Arc::clone(&node.core.inner);
    let mut mon_state = MonitorsState {
        monitors: crate::process_effects::ServiceMonitors::default(),
        inner: Arc::clone(&inner),
        self_pid,
    };
    let atom_gen_call = inner.atoms.intern("$gen_call");
    let atom_gen_cast = inner.atoms.intern("$gen_cast");
    let atom_system = inner.atoms.intern("system");
    let atom_exit = inner.atoms.intern("EXIT");
    static ATOM_ALIAS_KEY: dreamvm_nif::core_codec::CachedAtomKey =
        dreamvm_nif::core_codec::CachedAtomKey::new("alias");
    let parent_exit = trap_exit
        .then_some(parent)
        .flatten()
        .filter(|&p| p != self_pid)
        .map(|p| (p, atom_exit));

    let mut state = SerializedState::new(initial_service, hibernation);
    // Bounded, as the stepped home's: monitor churn of live targets cannot grow it.
    let mut flushed_monitors = dreamvm_core_actor::FlushedMonitorSet::new_in_proc();
    let mut suspended = false;
    let mut timeout_deadline: Option<(Duration, Instant)> = None;

    loop {
        // A `DOWN` still in flight for a monitor a callback removed while it
        // was active is not delivered, as the stepped home drops it. Every
        // turn, a timeout's included, can remove one.
        for monitor in mon_state.monitors.take_flushed() {
            flushed_monitors.insert(monitor);
        }
        let wait_ev = if suspended {
            WaitEvent::Msg(
                core_ctx
                    .recv_sys_or_parent_exit(parent_exit.map(|(p, _)| p), atom_system, atom_exit)
                    .await,
            )
        } else {
            if state.idle_wait() == Some(Duration::ZERO) {
                state.hibernate_now();
            }
            let recv_rem =
                timeout_deadline.map(|(_, dl)| dl.saturating_duration_since(Instant::now()));
            let idle_rem = state.idle_wait();
            match (recv_rem, idle_rem) {
                (None, None) => WaitEvent::Msg(core_ctx.recv_raw().await),
                (Some(r), None) => match core_ctx.recv_raw_timeout(r).await {
                    Some(det) => WaitEvent::Msg(det),
                    None => WaitEvent::ReceiveTimeout,
                },
                (None, Some(i)) => match core_ctx.recv_raw_timeout(i).await {
                    Some(det) => WaitEvent::Msg(det),
                    None => WaitEvent::IdleHibernate,
                },
                (Some(r), Some(i)) => {
                    let wait_dur = r.min(i);
                    match core_ctx.recv_raw_timeout(wait_dur).await {
                        Some(det) => WaitEvent::Msg(det),
                        None if r <= i => WaitEvent::ReceiveTimeout,
                        None => WaitEvent::IdleHibernate,
                    }
                }
            }
        };

        let msg_det = match wait_ev {
            WaitEvent::IdleHibernate => {
                state.hibernate_now();
                continue;
            }
            WaitEvent::ReceiveTimeout => {
                let mut service = match state.take() {
                    Ok(Some(s)) => s,
                    Ok(None) => return RawWord::atom(ATOM_NORMAL),
                    Err(reason) => return raise_serialized_stop(&core_ctx, &inner, &reason).await,
                };
                let (action, _) = with_serialized_sync_ctx(
                    &core_ctx,
                    &node,
                    &mon_state.monitors,
                    None,
                    |sync_ctx| service.handle_timeout(sync_ctx),
                );
                let mut next_timeout = None;
                let outcome = resolve_serialized_action(
                    &mut service,
                    action,
                    &core_ctx,
                    &node,
                    &mut mon_state.monitors,
                    &mut next_timeout,
                )
                .await;
                if let Some(stop_reason) = outcome.stop {
                    if let Err(payload) = run_serialized_terminate(
                        service,
                        stop_reason.clone(),
                        &core_ctx,
                        &node,
                        &mon_state.monitors,
                    ) {
                        let mut tmp = RegionOwner::with_capacity(16, 2);
                        let panic_det = dreamvm_core_actor::rust_panic_exit_reason(
                            &mut tmp,
                            &inner.atoms,
                            &*payload,
                        );
                        return core_ctx.raise_exit_detached(panic_det).await;
                    }
                    return raise_serialized_stop(&core_ctx, &inner, &stop_reason).await;
                }
                state.park(service, outcome.hibernate);
                timeout_deadline = next_timeout.map(|d| (d, dreamvm_core_actor::instant_after(d)));
                continue;
            }
            WaitEvent::Msg(det) => det,
        };

        let mut heap = RegionOwner::with_capacity(64, 16);
        let msg = msg_det.materialize_into(&mut heap);
        mon_state.monitors.forget_down(&heap, msg);
        if drop_flushed_down(&mut flushed_monitors, &heap, msg) {
            continue;
        }

        if msg.tag() == TAG_TUPLE
            && let Some((from, request)) =
                crate::raw_gen_server::system_request(&mut heap, &node, msg)
        {
            use crate::raw_gen_server::{EtfTerm, SystemMessage};
            let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
            let mut sys_sends = crate::raw_gen_server::TurnSends::default();
            match dreamvm_core_actor::substrate::classify_system_message(request.clone()) {
                SystemMessage::Suspend => {
                    suspended = true;
                    let _ = from.reply_in_turn(self_pid, &atom("ok"), &mut sys_sends);
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    continue;
                }
                SystemMessage::Resume => {
                    suspended = false;
                    let _ = from.reply_in_turn(self_pid, &atom("ok"), &mut sys_sends);
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    if let Some((dur, _)) = timeout_deadline {
                        timeout_deadline = Some((dur, dreamvm_core_actor::instant_after(dur)));
                    }
                    continue;
                }
                SystemMessage::GetStatus => {
                    let status = serialized_sys_status(&inner, self_pid, parent, suspended);
                    let _ = from.reply_in_turn(self_pid, &status, &mut sys_sends);
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    if !suspended && let Some((dur, _)) = timeout_deadline {
                        timeout_deadline = Some((dur, dreamvm_core_actor::instant_after(dur)));
                    }
                    continue;
                }
                SystemMessage::GetState => {
                    let sensitive = query_self_is_sensitive(&core_ctx, &inner).await;
                    if sensitive {
                        let _ = from.reply_in_turn(
                            self_pid,
                            &EtfTerm::Tuple(vec![atom("ok"), atom("$redacted")]),
                            &mut sys_sends,
                        );
                        core_ctx.flush_turn_sends(&mut sys_sends);
                        if !suspended && let Some((dur, _)) = timeout_deadline {
                            timeout_deadline = Some((dur, dreamvm_core_actor::instant_after(dur)));
                        }
                        continue;
                    }
                    let slab_opt = state.active_ref().and_then(|service_ref| {
                        if let Some(f) = inspect_fn {
                            f(
                                service_ref,
                                Arc::clone(&inner.atoms),
                                Some(Arc::clone(&inner.resources)),
                            )
                            .ok()
                        } else {
                            service_ref.inspect().and_then(|d| {
                                d.render_inspect_slab(
                                    Arc::clone(&inner.atoms),
                                    Some(Arc::clone(&inner.resources)),
                                )
                                .ok()
                            })
                        }
                    });
                    let inspected_det_opt = slab_opt.and_then(|slab| {
                        let mut tmp = RegionOwner::with_capacity(16, 0);
                        let state_w = copy_slab_onto_owner(&mut tmp, &slab)?;
                        let ok_w = RawWord::atom(inner.atoms.intern("ok"));
                        let tup = alloc_tuple_on_owner(&mut tmp, &[ok_w, state_w]);
                        Some(DetachedTerm::from_owner(&mut tmp, tup))
                    });
                    if let Some(reply_det) = inspected_det_opt {
                        let _ = from.reply_detached_in_turn(self_pid, reply_det, &mut sys_sends);
                    } else {
                        let _ = from.reply_in_turn(
                            self_pid,
                            &EtfTerm::Tuple(vec![atom("ok"), atom(OPAQUE_STATE)]),
                            &mut sys_sends,
                        );
                    }
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    if !suspended && let Some((dur, _)) = timeout_deadline {
                        timeout_deadline = Some((dur, dreamvm_core_actor::instant_after(dur)));
                    }
                    continue;
                }
                SystemMessage::Terminate { reason } => {
                    let _ = from.reply_in_turn(self_pid, &atom("ok"), &mut sys_sends);
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    let owned_reason = crate::raw_gen_server::owned_term(&inner, &reason);
                    // As a stop on a receive timeout: a state that does not resume
                    // and a terminate that panics each become the exit reason.
                    match state.take() {
                        Ok(Some(service)) => {
                            if let Err(payload) = run_serialized_terminate(
                                service,
                                owned_reason.clone(),
                                &core_ctx,
                                &node,
                                &mon_state.monitors,
                            ) {
                                let mut tmp = RegionOwner::with_capacity(16, 2);
                                let panic_det = dreamvm_core_actor::rust_panic_exit_reason(
                                    &mut tmp,
                                    &inner.atoms,
                                    &*payload,
                                );
                                return core_ctx.raise_exit_detached(panic_det).await;
                            }
                        }
                        Ok(None) => {}
                        Err(reason) => {
                            return raise_serialized_stop(&core_ctx, &inner, &reason).await;
                        }
                    }
                    return raise_serialized_stop(&core_ctx, &inner, &owned_reason).await;
                }
                SystemMessage::ChangeCode { .. } if suspended => {
                    let _ = from.reply_in_turn(self_pid, &atom("ok"), &mut sys_sends);
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    continue;
                }
                SystemMessage::Debug(_) => {
                    let _ = from.reply_in_turn(self_pid, &atom("unknown_debug"), &mut sys_sends);
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    if !suspended && let Some((dur, _)) = timeout_deadline {
                        timeout_deadline = Some((dur, dreamvm_core_actor::instant_after(dur)));
                    }
                    continue;
                }
                SystemMessage::ReplaceState(_) => {
                    let _ = from.reply_in_turn(
                        self_pid,
                        &EtfTerm::Tuple(vec![
                            atom("error"),
                            EtfTerm::Tuple(vec![
                                atom("callback_failed"),
                                EtfTerm::Tuple(vec![
                                    atom(NATIVE_SERVICE_MODULE),
                                    atom("system_replace_state"),
                                ]),
                                EtfTerm::Tuple(vec![atom("error"), atom("notsup")]),
                            ]),
                        ]),
                        &mut sys_sends,
                    );
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    if !suspended && let Some((dur, _)) = timeout_deadline {
                        timeout_deadline = Some((dur, dreamvm_core_actor::instant_after(dur)));
                    }
                    continue;
                }
                _ => {
                    let _ = from.reply_in_turn(
                        self_pid,
                        &EtfTerm::Tuple(vec![
                            atom("error"),
                            EtfTerm::Tuple(vec![atom("unknown_system_msg"), request]),
                        ]),
                        &mut sys_sends,
                    );
                    core_ctx.flush_turn_sends(&mut sys_sends);
                    if !suspended && let Some((dur, _)) = timeout_deadline {
                        timeout_deadline = Some((dur, dreamvm_core_actor::instant_after(dur)));
                    }
                    continue;
                }
            }
        }

        if suspended && !is_parent_exit(&heap, msg, parent_exit) {
            continue;
        }
        timeout_deadline = None;

        #[allow(clippy::large_enum_variant)]
        enum SerializedIncoming<C, I> {
            GenCall {
                reply_to: ReplyTo,
                client_raw: RawWord,
                tag_ref_id: Option<u64>,
                tag_det: DetachedTerm,
                req_det: DetachedTerm,
            },
            Cast(C),
            ParentExit(OwnedTerm),
            Info(I),
            Unhandled,
        }

        let atom_alias = ATOM_ALIAS_KEY.lookup_existing(&inner.atoms, 0);
        let mut call_parts: Option<(Pid, RawWord, Option<u64>, RawWord, RawWord)> = None;
        let classified = heap
            .with_turn_read(msg, |read, bw| {
                let scratch = TurnByteScratch::new();
                let dec = TurnDecoder::new(read, &inner.atoms, &scratch)
                    .with_local_node(&inner.node_atom, inner.creation())
                    .with_shared_cold_table(&inner.resources)
                    .with_node_table(&inner.nodes)
                    .with_vm_arcs(&inner.atoms, Some(&inner.resources), Some(&inner.nodes));
                if msg.tag() == TAG_TUPLE {
                    let s = read.space_slice(msg.0);
                    let idx = msg.ptr_index();
                    if let Some(hdr) = s.get(idx).map(|w| w.0)
                        && (hdr & HDR_SUBTAG_MASK) == HDR_TUPLE
                    {
                        let arity = RawWord::header_payload(hdr);
                        let first_atom = s.get(idx + 1).and_then(|w| w.as_atom());
                        if arity == 3
                            && first_atom == Some(atom_gen_call)
                            && let Some(from_bw) = read.tuple_element_1based(bw, 2)
                            && let Some(client_bw) = read.tuple_element_1based(from_bw, 1)
                            && let Some(tag_bw) = read.tuple_element_1based(from_bw, 2)
                            && let Some(req_bw) = read.tuple_element_1based(bw, 3)
                            && let Ok(client_pid) = Pid::decode_beam(&dec, client_bw)
                        {
                            let tag_ref_id = extract_ref_or_alias(read, tag_bw, atom_alias);
                            call_parts = Some((
                                client_pid,
                                client_bw.raw(),
                                tag_ref_id,
                                tag_bw.raw(),
                                req_bw.raw(),
                            ));
                            return None;
                        }
                        if arity == 2
                            && first_atom == Some(atom_gen_cast)
                            && let Some(cast_bw) = read.tuple_element_1based(bw, 2)
                            && let Ok(cmsg) = S::Cast::decode_beam(&dec, cast_bw)
                        {
                            return Some(SerializedIncoming::Cast(cmsg));
                        }
                        if arity == 3
                            && let Some((p, atom_exit)) = parent_exit
                            && first_atom == Some(atom_exit)
                            && s.get(idx + 2) == Some(&p)
                            && let Some(reason_bw) = read.tuple_element_1based(bw, 3)
                            && let Ok(reason) = OwnedTerm::decode_beam(&dec, reason_bw)
                        {
                            return Some(SerializedIncoming::ParentExit(reason));
                        }
                    }
                }
                if let Ok(imsg) = S::Info::decode_beam(&dec, bw) {
                    Some(SerializedIncoming::Info(imsg))
                } else {
                    Some(SerializedIncoming::Unhandled)
                }
            })
            .flatten();

        let incoming =
            if let Some((client_pid, client_raw_w, tag_ref_id, tag_w, req_w)) = call_parts {
                let tag_det = DetachedTerm::from_owner(&mut heap, tag_w);
                let req_det = DetachedTerm::from_owner(&mut heap, req_w);
                let raw_client = if client_raw_w.as_pid().is_some() {
                    client_raw_w
                } else {
                    RawWord::nil()
                };
                let reply_to = ReplyTo {
                    vm_id: node.core.inner.vm_id,
                    client_pid,
                    raw_client,
                    tag_ref_id,
                    tag: tag_det.clone(),
                };
                SerializedIncoming::GenCall {
                    reply_to,
                    client_raw: client_raw_w,
                    tag_ref_id,
                    tag_det,
                    req_det,
                }
            } else {
                classified.unwrap_or(SerializedIncoming::Unhandled)
            };

        let mut service = match state.take() {
            Ok(Some(s)) => s,
            Ok(None) => return RawWord::atom(ATOM_NORMAL),
            Err(reason) => return raise_serialized_stop(&core_ctx, &inner, &reason).await,
        };

        match incoming {
            SerializedIncoming::GenCall {
                reply_to,
                client_raw,
                tag_ref_id,
                tag_det,
                req_det,
            } => {
                let Some((handler_idx, boxed_req)) =
                    <S::Calls as DispatchTypedCalls<S>>::decode_serialized(&node, &req_det)
                else {
                    let req_w = req_det.materialize_into(&mut heap);
                    let bad_call = RawWord::atom(inner.atoms.intern("bad_call"));
                    let reason_w = alloc_tuple_on_owner(&mut heap, &[bad_call, req_w]);
                    let reason_det = DetachedTerm::from_owner(&mut heap, reason_w);
                    let owned_reason = inner.owned_term(&reason_det);
                    if let Err(payload) = run_serialized_terminate(
                        service,
                        owned_reason,
                        &core_ctx,
                        &node,
                        &mon_state.monitors,
                    ) {
                        let panic_det = dreamvm_core_actor::rust_panic_exit_reason(
                            &mut heap,
                            &inner.atoms,
                            &*payload,
                        );
                        return core_ctx.raise_exit_detached(panic_det).await;
                    }
                    return core_ctx.raise_exit_detached(reason_det).await;
                };

                // The caller's decoded pid outlives the turn, so the reply to a
                // caller whose pid word is another node's routes by it.
                let client_pid = reply_to.client_pid.clone();
                let (mut dispatched_opt, mut remaining_from) = {
                    let mut cx = SerializedServiceContext {
                        async_ctx: &core_ctx,
                        node: &node,
                        monitors: &mut mon_state.monitors,
                        current_from: Some(reply_to),
                        sent: crate::raw_gen_server::TurnSends::default(),
                    };
                    let out = match <S::Calls as DispatchTypedCalls<S>>::invoke_serialized(
                        handler_idx,
                        boxed_req,
                        &mut service,
                        &mut cx,
                    ) {
                        AsyncCallStep::Immediate(d) => d,
                        AsyncCallStep::Future(fut) => fut.await,
                    };
                    let rem = cx.current_from.take();
                    core_ctx.flush_turn_sends(&mut cx.sent);
                    (out, rem)
                };

                let mut parked = false;
                while let Some(mut d) = dispatched_opt.take() {
                    if let Some(import) = d.import.take() {
                        let TypedImportInner {
                            registration,
                            arguments,
                            resume,
                        } = *import.inner;
                        let (import_res, next_from) = {
                            let mut cx = SerializedServiceContext {
                                async_ctx: &core_ctx,
                                node: &node,
                                monitors: &mut mon_state.monitors,
                                current_from: remaining_from.take(),
                                sent: crate::raw_gen_server::TurnSends::default(),
                            };
                            let res = cx.invoke_process_import(registration, arguments).await;
                            let rem = cx.current_from.take();
                            core_ctx.flush_turn_sends(&mut cx.sent);
                            (res, rem)
                        };
                        let (next_disp, rem_from) = with_serialized_sync_ctx(
                            &core_ctx,
                            &node,
                            &mon_state.monitors,
                            next_from,
                            |sync_ctx| resume(&mut service, import_res, sync_ctx),
                        );
                        dispatched_opt = Some(next_disp);
                        remaining_from = rem_from;
                        continue;
                    }

                    let send_call_reply =
                        |deferred: Option<DeferredCallRunner>,
                         prepared: Option<PreparedCallReply>,
                         rem_from: Option<ReplyTo>| {
                            if let Some(runner) = deferred {
                                if let Some(to) = rem_from {
                                    runner(node.clone(), to, core_ctx.raw_pid());
                                }
                            } else if let Some(prep) = prepared {
                                let det = match prep {
                                    PreparedCallReply::Envelope(det) => det,
                                    PreparedCallReply::Bare(bare) => {
                                        let mut tmp = RegionOwner::with_capacity(16, 4);
                                        let tag_w = tag_det.materialize_into(&mut tmp);
                                        let reply_w = bare.materialize_into(&mut tmp);
                                        reply_message(&mut tmp, tag_w, reply_w)
                                    }
                                };
                                core_ctx.send_reply_raw(tag_ref_id, client_raw, &client_pid, det);
                            }
                        };

                    if let Some(stop_reason) = d.stop.take() {
                        let terminated = run_serialized_terminate(
                            service,
                            stop_reason.clone(),
                            &core_ctx,
                            &node,
                            &mon_state.monitors,
                        );
                        send_call_reply(d.deferred.take(), d.reply.take(), remaining_from.take());
                        if let Err(payload) = terminated {
                            let mut tmp = RegionOwner::with_capacity(16, 2);
                            let panic_det = dreamvm_core_actor::rust_panic_exit_reason(
                                &mut tmp,
                                &inner.atoms,
                                &*payload,
                            );
                            return core_ctx.raise_exit_detached(panic_det).await;
                        }
                        return raise_serialized_stop(&core_ctx, &inner, &stop_reason).await;
                    }

                    send_call_reply(d.deferred.take(), d.reply.take(), remaining_from.take());
                    timeout_deadline = d
                        .timeout
                        .map(|dur| (dur, dreamvm_core_actor::instant_after(dur)));
                    state.park(service, d.hibernate);
                    parked = true;
                    break;
                }
                if !parked {
                    // Malformed reply encoding (`CallDispatch::from_reply` returned `None`):
                    // preserve service state without dropping it.
                    let _ = remaining_from;
                    return RawWord::atom(inner.atoms.intern("system_limit"));
                }
            }
            SerializedIncoming::Cast(cmsg) => {
                let (action, _) = with_serialized_sync_ctx(
                    &core_ctx,
                    &node,
                    &mon_state.monitors,
                    None,
                    |sync_ctx| service.handle_cast(cmsg, sync_ctx),
                );
                let mut next_timeout = None;
                let outcome = resolve_serialized_action(
                    &mut service,
                    action,
                    &core_ctx,
                    &node,
                    &mut mon_state.monitors,
                    &mut next_timeout,
                )
                .await;
                if let Some(stop_reason) = outcome.stop {
                    if let Err(payload) = run_serialized_terminate(
                        service,
                        stop_reason.clone(),
                        &core_ctx,
                        &node,
                        &mon_state.monitors,
                    ) {
                        let panic_det = dreamvm_core_actor::rust_panic_exit_reason(
                            &mut heap,
                            &inner.atoms,
                            &*payload,
                        );
                        return core_ctx.raise_exit_detached(panic_det).await;
                    }
                    return raise_serialized_stop(&core_ctx, &inner, &stop_reason).await;
                }
                state.park(service, outcome.hibernate);
                timeout_deadline = next_timeout.map(|d| (d, dreamvm_core_actor::instant_after(d)));
            }
            SerializedIncoming::Info(imsg) => {
                let (action, _) = with_serialized_sync_ctx(
                    &core_ctx,
                    &node,
                    &mon_state.monitors,
                    None,
                    |sync_ctx| service.handle_info(imsg, sync_ctx),
                );
                let mut next_timeout = None;
                let outcome = resolve_serialized_action(
                    &mut service,
                    action,
                    &core_ctx,
                    &node,
                    &mut mon_state.monitors,
                    &mut next_timeout,
                )
                .await;
                if let Some(stop_reason) = outcome.stop {
                    if let Err(payload) = run_serialized_terminate(
                        service,
                        stop_reason.clone(),
                        &core_ctx,
                        &node,
                        &mon_state.monitors,
                    ) {
                        let panic_det = dreamvm_core_actor::rust_panic_exit_reason(
                            &mut heap,
                            &inner.atoms,
                            &*payload,
                        );
                        return core_ctx.raise_exit_detached(panic_det).await;
                    }
                    return raise_serialized_stop(&core_ctx, &inner, &stop_reason).await;
                }
                state.park(service, outcome.hibernate);
                timeout_deadline = next_timeout.map(|d| (d, dreamvm_core_actor::instant_after(d)));
            }
            SerializedIncoming::ParentExit(stop_reason) => {
                if let Err(payload) = run_serialized_terminate(
                    service,
                    stop_reason.clone(),
                    &core_ctx,
                    &node,
                    &mon_state.monitors,
                ) {
                    let panic_det = dreamvm_core_actor::rust_panic_exit_reason(
                        &mut heap,
                        &inner.atoms,
                        &*payload,
                    );
                    return core_ctx.raise_exit_detached(panic_det).await;
                }
                return raise_serialized_stop(&core_ctx, &inner, &stop_reason).await;
            }
            SerializedIncoming::Unhandled => {
                state.park(service, false);
            }
        }
    }
}

struct SerializedActionOutcome {
    stop: Option<OwnedTerm>,
    hibernate: bool,
}

async fn resolve_serialized_action<S: TypedGenServer>(
    service: &mut S,
    mut action: TypedAction<S>,
    core_ctx: &CoreAsyncCtx,
    node: &Node,
    monitors: &mut crate::process_effects::ServiceMonitors,
    timeout_out: &mut Option<Duration>,
) -> SerializedActionOutcome {
    loop {
        match action {
            TypedAction::Continue => {
                return SerializedActionOutcome {
                    stop: None,
                    hibernate: false,
                };
            }
            TypedAction::Hibernate => {
                return SerializedActionOutcome {
                    stop: None,
                    hibernate: true,
                };
            }
            TypedAction::Timeout { after } => {
                *timeout_out = Some(after);
                return SerializedActionOutcome {
                    stop: None,
                    hibernate: false,
                };
            }
            TypedAction::Stop { reason, .. } => {
                return SerializedActionOutcome {
                    stop: Some(reason),
                    hibernate: false,
                };
            }
            TypedAction::Import(import) => {
                let TypedImportInner {
                    registration,
                    arguments,
                    resume,
                } = *import.inner;
                let reply = {
                    let mut cx = SerializedServiceContext {
                        async_ctx: core_ctx,
                        node,
                        monitors,
                        current_from: None,
                        sent: crate::raw_gen_server::TurnSends::default(),
                    };
                    let out = cx.invoke_process_import(registration, arguments).await;
                    core_ctx.flush_turn_sends(&mut cx.sent);
                    out
                };
                let (next_action, _) =
                    with_serialized_sync_ctx(core_ctx, node, &*monitors, None, |sync_ctx| {
                        resume(service, reply, sync_ctx)
                    });
                action = next_action;
            }
        }
    }
}

fn serialized_sys_status(
    inner: &crate::core_host::homes::CoreNodeInner,
    self_pid: RawWord,
    parent: Option<RawWord>,
    suspended: bool,
) -> crate::raw_gen_server::EtfTerm {
    use crate::raw_gen_server::EtfTerm;
    let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
    let parent_term = parent.map_or_else(
        || atom("undefined"),
        |pid| EtfTerm::Pid(inner.raw_to_erly_pid(pid)),
    );
    let list = |elements: Vec<EtfTerm>| EtfTerm::List {
        elements,
        tail: Box::new(EtfTerm::Nil),
    };
    let ancestors = parent
        .map(|pid| EtfTerm::Pid(inner.raw_to_erly_pid(pid)))
        .into_iter()
        .collect::<Vec<_>>();
    let initial_call = EtfTerm::Tuple(vec![
        atom(NATIVE_SERVICE_MODULE),
        atom("init"),
        EtfTerm::SmallInteger(1),
    ]);
    let pdict = list(vec![
        EtfTerm::Tuple(vec![atom("$initial_call"), initial_call]),
        EtfTerm::Tuple(vec![
            atom("$ancestors"),
            if ancestors.is_empty() {
                EtfTerm::Nil
            } else {
                list(ancestors)
            },
        ]),
    ]);
    EtfTerm::Tuple(vec![
        atom("status"),
        EtfTerm::Pid(inner.raw_to_erly_pid(self_pid)),
        EtfTerm::Tuple(vec![atom("module"), atom(NATIVE_SERVICE_MODULE)]),
        EtfTerm::List {
            elements: vec![
                pdict,
                atom(if suspended { "suspended" } else { "running" }),
                parent_term,
                EtfTerm::Nil,
                atom(OPAQUE_STATE),
            ],
            tail: Box::new(EtfTerm::Nil),
        },
    ])
}

/// A reserved, named but not yet running service process.
pub(crate) struct ServiceSeat {
    pub(crate) raw_pid: RawWord,
    pub(crate) owner: CoreResourceOwner,
    /// Fires the owner's down notification when the service home is dropped.
    pub(crate) owner_down: SharedOwnerDownGuard,
}

/// Where a service spawn goes: its registered name, its link parent, the
/// `dreamvm_native:spawn_link` type that started it, and the BEAM parentage it
/// starts with.
#[derive(Default)]
pub(crate) struct Placement {
    pub(crate) name: Option<String>,
    pub(crate) link: Option<RawWord>,
    pub(crate) initial_monitor: Option<dreamvm_core_actor::MonitorEntry>,
    pub(crate) native_type: Option<u32>,
    pub(crate) parentage: Option<Parentage>,
}

/// What a child of BEAM code starts with, as `proc_lib:start_link/3` gives
/// one: its parent's group leader and the `'$ancestors'` and `'$initial_call'`
/// dictionary entries.
pub(crate) struct Parentage {
    pub(crate) group_leader: DetachedTerm,
    pub(crate) dictionary: Vec<(RawWord, DetachedTerm)>,
}

/// Reserves a pid, registers `reg_name` before `build` runs (as OTP's
/// `gen:start` does), and starts the service home `build` returns.
///
/// `build` must be synchronous (never yield a fiber) because `enter_origin_slot`
/// wraps its execution on the calling thread. A failed or panicking `build`
/// releases the pid and its name; dropping the unused seat fires its owner's
/// down notification.
pub(crate) fn spawn_service_home<F>(
    node: &Node,
    placement: Placement,
    build: F,
) -> Result<ProcessHandle, SpawnError>
where
    F: FnOnce(ServiceSeat) -> Result<Box<dyn ServiceHomeObj>, SpawnError>,
{
    let inner = &node.core.inner;
    if inner.stopped.load(Ordering::Acquire) {
        return Err(SpawnError::VmStopped);
    }
    let Placement {
        name: reg_name,
        link: initial_link,
        initial_monitor,
        native_type,
        parentage,
    } = placement;
    let (group_leader, dictionary) = parentage.map_or((None, Vec::new()), |parentage| {
        (Some(parentage.group_leader), parentage.dictionary)
    });
    let (sched_id, raw_pid, slot_idx) =
        inner.reserve_pid().ok_or(SpawnError::ProcessLimitReached)?;
    // Dropping it on any failure below releases the pid and its name.
    let custody = SpawnCustody::new(PidReservationGuard::new(&inner.dir, raw_pid));
    let cohort_atom = native_type.unwrap_or_else(|| inner.atoms.intern(NATIVE_SERVICE_MODULE));
    let (origin_slot, account) = inner.lease_native_account(raw_pid, cohort_atom);
    if let Some(type_atom) = native_type {
        inner.dir.set_native_type_name(raw_pid, type_atom);
        if let Some(slot) = inner.dir.slot_for_pid(raw_pid) {
            slot.set_initial_call(inner.atoms.intern("dreamvm_native"), type_atom, 1);
        }
    } else if let Some(slot) = inner.dir.slot_for_pid(raw_pid) {
        slot.set_initial_call(
            inner.atoms.intern(NATIVE_SERVICE_MODULE),
            inner.atoms.intern("init"),
            1,
        );
    }
    if let Some(ref name) = reg_name
        && let Err(conflict) = node.register_reserved(name, raw_pid)
    {
        return Err(conflict);
    }
    let cpid = CorePid::from_raw(raw_pid).unwrap_or_else(|| CorePid::new(0, 1));
    let seat = ServiceSeat {
        raw_pid,
        owner: inner.owners.owner_for(cpid),
        owner_down: SharedOwnerDownGuard {
            owners: Arc::clone(&inner.owners),
            pid: cpid,
            _account: account,
        },
    };
    let home = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
        build(seat)
    })) {
        Ok(Ok(home)) => home,
        Ok(Err(error)) => return Err(error),
        Err(incident) => {
            return Err(SpawnError::FactoryPanicked {
                message: panic_message(incident),
            });
        }
    };

    let initial_link = initial_link.and_then(|parent| {
        crate::core_host::homes::link_at_spawn(&inner.dir, parent, raw_pid).then_some(parent)
    });
    let spawn = dreamvm_core_actor::PendingSpawn {
        pid: raw_pid,
        slot_idx,
        target: dreamvm_core_actor::SpawnTarget::RustService(home),
        initial_link,
        initial_remote_link: None,
        initial_monitor,
        young_cap: 256,
        old_cap: 256,
        mem_opts: dreamvm_core_actor::SpawnMemOpts::default(),
        group_leader,
        dictionary,
        trace: Vec::new(),
        seq_token: None,
        spawn_reply: None,
    };
    inner.dir.shards[sched_id as usize].enqueue_spawn_with_custody(spawn, custody);
    if initial_link.is_none() {
        node.shutdown_track.record_standalone(raw_pid);
    }

    Ok(ProcessHandle {
        core: node.core.handle_for_raw(raw_pid),
        node: node.clone(),
    })
}

// ============================================================================
// Supervision (`Shutdown`, `SupervisorStrategy`, `Child`, `SupervisorSpec`, `SupervisorHandle`)
// ============================================================================

/// OTP child shutdown policy for [`Child::shutdown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shutdown {
    /// Terminate immediately with untrappable `'kill'`.
    BrutalKill,
    /// Send `'shutdown'` and wait up to `Duration` before escalating to `'kill'`.
    /// A duration past the clock's range waits as [`Shutdown::Infinity`] does.
    Timeout(Duration),
    /// Send `'shutdown'` and wait indefinitely (default for nested supervisors).
    Infinity,
}

/// OTP restart strategy for Rust-authored [`SupervisorSpec`] trees.
///
/// (`simple_one_for_one` is intentionally absent per OTP 29 deprecation.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SupervisorStrategy {
    /// Restart only the terminated child (`one_for_one`).
    #[default]
    OneForOne,
    /// Restart all children when one terminates (`one_for_all`).
    OneForAll,
    /// Restart the terminated child and any children started after it (`rest_for_one`).
    RestForOne,
}

#[derive(Clone)]
struct SubtreeTracker {
    pids: Arc<Mutex<Vec<RawWord>>>,
    children: Arc<Mutex<Vec<SubtreeTracker>>>,
}

impl SubtreeTracker {
    fn new() -> Self {
        Self {
            pids: Arc::new(Mutex::new(Vec::new())),
            children: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn record_pid(&self, pid: RawWord) {
        self.pids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(pid);
    }

    fn record_sub(&self, sub: SubtreeTracker) {
        self.children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(sub);
    }

    /// Forgets a child that is gone: its pid and, for a supervisor, its subtree,
    /// so restarts do not grow the records. A subtree that still has a live
    /// process stays recorded, so this tracker's owner can still kill it, and
    /// so does an instance that is itself still alive: a nested supervisor that
    /// outlived its shutdown can restart children into its subtree.
    fn remove_instance(&self, node: &Node, pid: RawWord, sub: Option<&SubtreeTracker>) {
        if node.core.is_alive_raw(pid) {
            return;
        }
        self.pids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|&p| p != pid);
        if let Some(sub) = sub
            && !sub.any_alive(node)
        {
            self.children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|child| !Arc::ptr_eq(&child.pids, &sub.pids));
        }
    }

    /// Retires an exited child whose running entry was already detached (for
    /// example after a timed-out shutdown wait), and prunes any recorded child
    /// subtree that now has no live processes.
    fn retire_exited(&self, node: &Node, exited_pid: &Pid) {
        self.pids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|&p| {
                node.core.is_alive_raw(p) || node.core.inner.raw_to_erly_pid(p) != *exited_pid
            });
        self.children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|child| child.any_alive(node));
    }

    /// Whether any process of this subtree is alive.
    fn any_alive(&self, node: &Node) -> bool {
        let mut pids = Vec::new();
        self.collect_subtree_pids(&mut pids);
        pids.iter().any(|&pid| node.core.is_alive_raw(pid))
    }

    /// Kills every process of this subtree, the deepest subtrees first, and
    /// returns their pids. It never waits: a supervisor fiber that blocked its
    /// scheduler would keep the processes there from handling the kill.
    fn brutal_kill_all(&self, node: &Node) -> Vec<RawWord> {
        let mut pids = Vec::new();
        self.collect_subtree_pids(&mut pids);
        kill_all(node, &pids);
        pids
    }

    /// Adds the subtree's pids to `out`, nested subtrees before this one. They
    /// stay recorded, so a parent can await what its killed supervisor left.
    fn collect_subtree_pids(&self, out: &mut Vec<RawWord>) {
        let subs = self
            .children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for sub in &subs {
            sub.collect_subtree_pids(out);
        }
        out.extend_from_slice(
            &self
                .pids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
}

/// How a supervisor tree answered a stop's [`SupCommand::ShutdownTree`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TreeShutdown {
    /// The supervisor replied within the deadline.
    Replied,
    /// The supervisor exited within the deadline without replying.
    Gone,
    /// The deadline passed. A supervisor kills what is left at the deadline and
    /// replies, so a reply at the deadline is also this.
    TimedOut,
}

/// Waits for the reply to a [`SupCommand::ShutdownTree`] until `deadline`.
fn await_tree_shutdown(reply: &mpsc::Receiver<()>, deadline: ShutdownDeadline) -> TreeShutdown {
    let answer = reply.recv_timeout(deadline.time_left());
    if deadline.time_left().is_zero() || answer == Err(mpsc::RecvTimeoutError::Timeout) {
        TreeShutdown::TimedOut
    } else if answer.is_ok() {
        TreeShutdown::Replied
    } else {
        TreeShutdown::Gone
    }
}

/// Kills each process of `pids` that is still alive.
fn kill_all(node: &Node, pids: &[RawWord]) {
    for pid in pids {
        if node.core.is_alive_raw(*pid) {
            let _ = node.core.exit_raw(*pid, "kill");
        }
    }
}

/// Blocks a host thread until every process of `pids` exits, 500 ms in all and
/// no later than the stop's `deadline`.
fn wait_for_exits(node: &Node, pids: &[RawWord], deadline: ShutdownDeadline) {
    let deadline = Instant::now() + deadline.time_left().min(Duration::from_millis(500));
    for pid in pids {
        while node.core.is_alive_raw(*pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_micros(100));
        }
    }
}

struct SubtreeDropGuard {
    tracker: SubtreeTracker,
    node: Node,
    disarmed: bool,
}

impl Drop for SubtreeDropGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = self.tracker.brutal_kill_all(&self.node);
        }
    }
}

struct StartedChildInstance {
    handle: ProcessHandle,
    nested_tracker: Option<SubtreeTracker>,
}

/// Failure starting one supervised child.
#[derive(Clone, Debug, thiserror::Error)]
pub enum SupervisorChildStartError {
    /// Child process or service failed to spawn.
    #[error("{source}")]
    Spawn {
        /// Underlying [`SpawnError`].
        #[source]
        source: SpawnError,
    },
    /// Nested supervisor failed to start.
    #[error("{0}")]
    NestedSupervisor(Box<SpecError>),
}

/// Failure starting a [`SupervisorSpec`] via [`Node::spawn_supervisor`].
#[derive(Clone, Debug, thiserror::Error)]
pub enum SpecError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Supervisor's registered name is invalid or already bound.
    #[error("supervisor name registration failed for '{0}'")]
    NameRegistrationFailed(String),
    /// Duplicate child ID in [`SupervisorSpec`] (OTP's `duplicate_child_name`).
    #[error("duplicate child id '{0}'")]
    DuplicateChildId(Atom),
    /// The VM is at its process limit (`+P`), so the supervisor cannot start.
    #[error("process limit reached")]
    ProcessLimitReached,
    /// The restart period is zero (OTP's `{invalid_period, 0}`).
    #[error("restart period must be positive")]
    InvalidRestartPeriod,
    /// A significant child under `auto_shutdown => never` (OTP's
    /// `{bad_combination, [{auto_shutdown, never}, {significant, true}]}`).
    #[error("child '{id}' is significant but auto_shutdown is never")]
    SignificantRequiresAutoShutdown {
        /// The child.
        id: Atom,
    },
    /// A significant child that restarts permanently (OTP's
    /// `{bad_combination, [{restart, permanent}, {significant, true}]}`).
    #[error("child '{id}' is significant and permanent")]
    SignificantChildCannotBePermanent {
        /// The child.
        id: Atom,
    },
    /// An initial child failed to start; earlier children were rolled back in reverse order.
    #[error("initial child '{id}' failed to start: {source}")]
    InitialChild {
        /// Failed child identifier.
        id: Atom,
        /// Underlying start failure.
        #[source]
        source: SupervisorChildStartError,
    },
    /// The parent PID supplied to [`Node::spawn_supervisor_linked`] does not belong to this VM.
    #[error("parent pid {pid} does not belong to this VM")]
    ParentNotLocal {
        /// The foreign or stale-incarnation PID.
        pid: Pid,
    },
    /// Spawning the supervisor process itself failed (for example OS thread or fiber stack exhaustion).
    #[error("supervisor process spawn failed: {0}")]
    SpawnFailed(String),
    /// The supervisor process exited or panicked before reporting initial startup completion.
    #[error("supervisor terminated before reporting startup completion")]
    StartupAborted,
    /// The host blocking worker pool could not start or panicked while spawning the supervisor.
    #[error("supervisor spawn worker unavailable: {0}")]
    WorkerUnavailable(String),
}

/// Error returned by dynamic [`SupervisorHandle`] child operations.
#[derive(Clone, Debug, thiserror::Error)]
pub enum SupervisorOperationError {
    /// Target VM or supervisor has stopped.
    #[error("supervisor is not running")]
    SupervisorStopped,
    /// The child specification breaks a rule OTP's `supervisor` checks
    /// before looking up the id, such as a significant child under
    /// `auto_shutdown => never`.
    #[error("invalid child specification: {0}")]
    InvalidChild(#[source] SpecError),
    /// The id names a stopped child whose specification is retained (OTP's
    /// `{error, already_present}`).
    #[error("child '{0}' is already present")]
    AlreadyPresent(Atom),
    /// The id names a running child (OTP's `{error, {already_started, Pid}}`).
    #[error("child '{id}' is already running")]
    AlreadyStarted {
        /// Child identifier.
        id: Atom,
        /// The running child.
        process: ProcessHandle,
    },
    /// Child ID was not found in this supervisor.
    #[error("child '{0}' not found")]
    NotFound(Atom),
    /// Child cannot be deleted or restarted while running.
    #[error("child '{0}' is currently running")]
    Running(Atom),
    /// Starting or restarting the child failed.
    #[error("child '{id}' failed to start: {source}")]
    StartFailed {
        /// Child identifier.
        id: Atom,
        /// Underlying start error.
        #[source]
        source: SupervisorChildStartError,
    },
    /// [`SupervisorHandle::wait_for_restart`] saw no new instance of the
    /// child before its timeout.
    #[error("child '{id}' did not restart within {timeout:?}")]
    TimedOut {
        /// Child identifier.
        id: Atom,
        /// How long the wait lasted.
        timeout: Duration,
    },
}

type ChildStarterClosure = Arc<
    dyn Fn(
            Node,
            RawWord,
            &mut ReadyWait<'_, '_>,
        ) -> Result<StartedChildInstance, SupervisorChildStartError>
        + Send
        + Sync
        + 'static,
>;

/// Supervised child specification for [`SupervisorSpec`] and [`SupervisorHandle::start_child`].
#[derive(Clone)]
#[must_use = "a child specification does nothing until it is added to or started by a supervisor"]
pub struct Child {
    id: Atom,
    restart: RestartType,
    shutdown: Shutdown,
    child_type: ChildType,
    modules: Modules,
    significant: bool,
    starter: ChildStarterClosure,
}

impl Child {
    /// Supervise a repeatable [`ProcessSpec`] factory.
    pub fn process<H, F>(id: Atom, factory: F) -> Self
    where
        H: ProcessHome,
        F: FnMut() -> ProcessSpec<H> + Send + 'static,
    {
        let factory = Mutex::new(factory);
        Self {
            id,
            restart: RestartType::Permanent,
            shutdown: Shutdown::Timeout(Duration::from_secs(5)),
            child_type: ChildType::Worker,
            modules: Modules::Dynamic,
            significant: false,
            starter: Arc::new(
                move |node: Node, sup_raw_pid: RawWord, wait: &mut ReadyWait<'_, '_>| {
                    // Hold the factory mutex only for the synchronous spec construction,
                    // never across the readiness wait inside `spawn_process_waiting`.
                    let mut spec = {
                        let mut guard = factory
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (*guard)()
                    };
                    let also_link_sup = if spec.initial_link.is_none() {
                        spec.initial_link = Some(ProcessLink::Raw(sup_raw_pid));
                        false
                    } else {
                        // Preserve user's `link_to_parent` AND link to the supervisor below!
                        true
                    };
                    let handle = node
                        .spawn_process_waiting(spec, wait)
                        .map_err(|source| SupervisorChildStartError::Spawn { source })?;
                    if also_link_sup {
                        link_pair_raw(&node, sup_raw_pid, handle.raw_pid());
                    }
                    Ok(StartedChildInstance {
                        handle,
                        nested_tracker: None,
                    })
                },
            ),
        }
    }

    /// Supervise a repeatable [`ServiceSpec`].
    pub fn service(id: Atom, spec: ServiceSpec) -> Self {
        Self {
            id,
            restart: RestartType::Permanent,
            shutdown: Shutdown::Timeout(Duration::from_secs(5)),
            child_type: ChildType::Worker,
            modules: Modules::Dynamic,
            significant: false,
            starter: Arc::new(
                move |node: Node, sup_raw_pid: RawWord, wait: &mut ReadyWait<'_, '_>| {
                    let handle = spec
                        .spawn_placed(
                            node.clone(),
                            Placement {
                                link: Some(sup_raw_pid),
                                ..Placement::default()
                            },
                            wait,
                        )
                        .map_err(|source| SupervisorChildStartError::Spawn { source })?;
                    let _ = node.core.inner.dir.send_signal(
                        sup_raw_pid,
                        dreamvm_core_actor::SignalEnvelope::Link {
                            from: handle.raw_pid(),
                        },
                    );
                    Ok(StartedChildInstance {
                        handle,
                        nested_tracker: None,
                    })
                },
            ),
        }
    }

    /// Supervise a nested [`SupervisorSpec`] subtree.
    pub fn supervisor(id: Atom, spec: SupervisorSpec) -> Self {
        Self {
            id,
            restart: RestartType::Permanent,
            shutdown: Shutdown::Infinity,
            child_type: ChildType::Supervisor,
            modules: Modules::Dynamic,
            significant: false,
            starter: Arc::new(
                move |node: Node, sup_raw_pid: RawWord, wait: &mut ReadyWait<'_, '_>| {
                    let sup_handle = node
                        .spawn_supervisor_waiting(spec.clone(), Some(sup_raw_pid), wait)
                        .map_err(|e| SupervisorChildStartError::NestedSupervisor(Box::new(e)))?;
                    Ok(StartedChildInstance {
                        handle: sup_handle.process.clone(),
                        nested_tracker: Some(sup_handle.tracker),
                    })
                },
            ),
        }
    }

    /// Set the OTP [`RestartType`] (`Permanent`, `Transient`, `Temporary`).
    pub const fn restart(mut self, restart: RestartType) -> Self {
        self.restart = restart;
        self
    }

    /// Set the OTP [`Shutdown`] policy (`BrutalKill`, `Timeout`, `Infinity`).
    pub const fn shutdown(mut self, shutdown: Shutdown) -> Self {
        self.shutdown = shutdown;
        self
    }

    /// Mark this child as `significant` for `auto_shutdown`.
    pub const fn significant(mut self, significant: bool) -> Self {
        self.significant = significant;
        self
    }

    /// Set the OTP [`Modules`] metadata reported by `supervisor:which_children/1`.
    pub fn modules(mut self, modules: Modules) -> Self {
        self.modules = modules;
        self
    }

    /// OTP's `validSignificant/3`: the child-level rules of `check_childspec/2`
    /// that depend on the supervisor's `auto_shutdown`.
    fn validate(&self, auto_shutdown: AutoShutdown) -> Result<(), SpecError> {
        if !self.significant {
            return Ok(());
        }
        if auto_shutdown == AutoShutdown::Never {
            return Err(SpecError::SignificantRequiresAutoShutdown {
                id: self.id.clone(),
            });
        }
        if self.restart == RestartType::Permanent {
            return Err(SpecError::SignificantChildCannotBePermanent {
                id: self.id.clone(),
            });
        }
        Ok(())
    }
}

/// Rust-authored OTP supervisor specification spawned via [`Node::spawn_supervisor`].
#[derive(Clone)]
#[must_use = "a supervisor specification does nothing until it is spawned or nested"]
pub struct SupervisorSpec {
    name: Option<String>,
    strategy: SupervisorStrategy,
    max_restarts: u32,
    period: Duration,
    auto_shutdown: AutoShutdown,
    children: Vec<Child>,
}

impl SupervisorSpec {
    /// Checks the rules OTP's `supervisor` applies before starting children.
    ///
    /// # Errors
    ///
    /// Returns the first rule the spec breaks, in OTP's checking order.
    pub fn validate(&self) -> Result<(), SpecError> {
        if self.period.is_zero() {
            return Err(SpecError::InvalidRestartPeriod);
        }
        for (i, child) in self.children.iter().enumerate() {
            child.validate(self.auto_shutdown)?;
            if self.children[..i].iter().any(|prev| prev.id == child.id) {
                return Err(SpecError::DuplicateChildId(child.id.clone()));
            }
        }
        Ok(())
    }
}

impl Default for SupervisorSpec {
    fn default() -> Self {
        Self::new()
    }
}

impl SupervisorSpec {
    /// A `OneForOne` supervisor allowing one restart per 5 seconds, OTP's
    /// default `intensity => 1, period => 5`.
    pub const fn new() -> Self {
        Self {
            name: None,
            strategy: SupervisorStrategy::OneForOne,
            max_restarts: 1,
            period: Duration::from_secs(5),
            auto_shutdown: AutoShutdown::Never,
            children: Vec::new(),
        }
    }

    /// Register `name` locally for the supervisor process.
    pub fn registered(mut self, name: Atom) -> Self {
        self.name = Some(name.as_str().to_owned());
        self
    }

    /// Register `name` locally for the supervisor process.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Set the [`SupervisorStrategy`].
    pub const fn strategy(mut self, strategy: SupervisorStrategy) -> Self {
        self.strategy = strategy;
        self
    }

    /// Set the restart intensity (`max_restarts` within `period`).
    pub const fn intensity(mut self, max_restarts: u32, period: Duration) -> Self {
        self.max_restarts = max_restarts;
        self.period = period;
        self
    }

    /// Set the OTP [`AutoShutdown`] mode.
    pub const fn auto_shutdown(mut self, mode: AutoShutdown) -> Self {
        self.auto_shutdown = mode;
        self
    }

    /// Append one supervised [`Child`].
    pub fn child(mut self, child: Child) -> Self {
        self.children.push(child);
        self
    }

    /// Append an iterator of supervised [`Child`] specifications.
    pub fn children<I: IntoIterator<Item = Child>>(mut self, iter: I) -> Self {
        self.children.extend(iter);
        self
    }
}

/// Current runtime state of a supervised child entry.
#[derive(Clone, Debug)]
pub enum SupervisorChildStatus {
    /// Child is currently running at `ProcessHandle`.
    Running(ProcessHandle),
    /// Child is stopped while its spec remains retained.
    Stopped,
}

/// Snapshot of one child entry returned by [`SupervisorHandle::children`].
#[derive(Clone, Debug)]
pub struct SupervisorChild {
    /// Child identifier.
    pub id: Atom,
    /// Current running or stopped status.
    pub status: SupervisorChildStatus,
    /// Configured [`RestartType`].
    pub restart: RestartType,
    /// Configured [`Shutdown`] policy.
    pub shutdown: Shutdown,
    /// Worker or Supervisor [`ChildType`].
    pub child_type: ChildType,
    /// Whether this child is marked `significant`.
    pub significant: bool,
}

/// Summary counts returned by [`SupervisorHandle::count_children`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SupervisorChildCounts {
    /// Total retained child specifications.
    pub specs: usize,
    /// Currently running children.
    pub active: usize,
    /// Retained nested supervisor specs.
    pub supervisors: usize,
    /// Retained worker specs.
    pub workers: usize,
}

pub(crate) enum SupCommand {
    StartChild {
        child: Child,
        reply: crate::oneshot::OneshotSender<Result<ProcessHandle, SupervisorOperationError>>,
    },
    TerminateChild {
        id: Atom,
        reply: crate::oneshot::OneshotSender<Result<(), SupervisorOperationError>>,
    },
    RestartChild {
        id: Atom,
        reply: crate::oneshot::OneshotSender<Result<ProcessHandle, SupervisorOperationError>>,
    },
    DeleteChild {
        id: Atom,
        reply: crate::oneshot::OneshotSender<Result<(), SupervisorOperationError>>,
    },
    WhichChildren {
        reply: crate::oneshot::OneshotSender<Vec<SupervisorChild>>,
    },
    CountChildren {
        reply: crate::oneshot::OneshotSender<SupervisorChildCounts>,
    },
    /// Shuts every child down, killing those still running at `deadline`.
    ShutdownTree {
        deadline: ShutdownDeadline,
        reply: mpsc::SyncSender<()>,
    },
}

/// Non-owning handle to a running OTP supervisor process.
#[derive(Clone)]
pub struct SupervisorHandle {
    process: ProcessHandle,
    cmd_tx: mpsc::Sender<SupCommand>,
    tracker: SubtreeTracker,
    /// Cleared by [`SupInbox`] when the supervisor loop ends, before its
    /// command channel closes.
    running: Arc<AtomicBool>,
}

/// The supervisor loop's end of its [`SupervisorHandle`]s' command channel.
struct SupInbox {
    commands: mpsc::Receiver<SupCommand>,
    running: Arc<AtomicBool>,
}

impl Drop for SupInbox {
    /// Runs before `commands` closes, so a handle whose queued operation
    /// fails with `SupervisorStopped` already reports the supervisor stopped.
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
    }
}

impl std::fmt::Debug for SupervisorHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SupervisorHandle")
            .field("pid", &self.process.pid())
            .finish()
    }
}

impl std::ops::Deref for SupervisorHandle {
    type Target = ProcessHandle;

    fn deref(&self) -> &Self::Target {
        &self.process
    }
}

impl SupervisorHandle {
    /// Underlying [`ProcessHandle`] of the supervisor actor.
    #[inline]
    #[must_use]
    pub const fn process(&self) -> &ProcessHandle {
        &self.process
    }

    /// Returns `true` while the supervisor accepts operations.
    ///
    /// A supervisor that gave up (its restart intensity ran out, an
    /// `auto_shutdown` fired, or its parent stopped it) reports `false` from the
    /// moment its operations start failing with
    /// [`SupervisorOperationError::SupervisorStopped`], even while its process
    /// is still finishing its exit. [`Self::process`] reports the process's
    /// own liveness.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.running.load(Ordering::Acquire) && self.process.is_alive()
    }

    fn enqueue_cmd<T>(
        &self,
        make: impl FnOnce(crate::oneshot::OneshotSender<T>) -> SupCommand,
    ) -> Result<crate::oneshot::OneshotReceiver<T>, SupervisorOperationError> {
        if !self.is_alive() {
            return Err(SupervisorOperationError::SupervisorStopped);
        }
        let (tx, rx) = crate::oneshot::channel();
        self.cmd_tx
            .send(make(tx))
            .map_err(|_| SupervisorOperationError::SupervisorStopped)?;
        let _ = self.process.send_blocking(());
        Ok(rx)
    }

    fn send_cmd_blocking<T>(
        &self,
        make: impl FnOnce(crate::oneshot::OneshotSender<T>) -> SupCommand,
    ) -> Result<T, SupervisorOperationError> {
        let rx = self.enqueue_cmd(make)?;
        rx.blocking_recv()
            .map_err(|_| SupervisorOperationError::SupervisorStopped)
    }

    async fn send_cmd_async<T>(
        &self,
        make: impl FnOnce(crate::oneshot::OneshotSender<T>) -> SupCommand,
    ) -> Result<T, SupervisorOperationError> {
        let rx = self.enqueue_cmd(make)?;
        rx.await
            .map_err(|_| SupervisorOperationError::SupervisorStopped)
    }

    /// Dynamically adds and starts `child` under this supervisor synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError`] if the supervisor stopped, ID is duplicate, or start fails.
    pub fn start_child_blocking(
        &self,
        child: Child,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        crate::blocking::run(|| {
            self.send_cmd_blocking(|reply| SupCommand::StartChild { child, reply })?
        })
    }

    /// Async twin of [`Self::start_child_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError`] if the supervisor stopped, ID is duplicate, or start fails.
    pub async fn start_child(
        &self,
        child: Child,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        self.send_cmd_async(|reply| SupCommand::StartChild { child, reply })
            .await?
    }

    /// Stops a running child while retaining its specification synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError`] if not found or supervisor stopped.
    pub fn terminate_child_blocking(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        crate::blocking::run(|| {
            self.send_cmd_blocking(|reply| SupCommand::TerminateChild { id, reply })?
        })
    }

    /// Async twin of [`Self::terminate_child_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError`] if not found or supervisor stopped.
    pub async fn terminate_child(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        self.send_cmd_async(|reply| SupCommand::TerminateChild { id, reply })
            .await?
    }

    /// Restarts a stopped child specification synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError`] if not found, already running, or restart fails.
    pub fn restart_child_blocking(
        &self,
        id: Atom,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        crate::blocking::run(|| {
            self.send_cmd_blocking(|reply| SupCommand::RestartChild { id, reply })?
        })
    }

    /// Async twin of [`Self::restart_child_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError`] if not found, already running, or restart fails.
    pub async fn restart_child(&self, id: Atom) -> Result<ProcessHandle, SupervisorOperationError> {
        self.send_cmd_async(|reply| SupCommand::RestartChild { id, reply })
            .await?
    }

    /// Deletes a stopped child specification synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError`] if not found, still running, or supervisor stopped.
    pub fn delete_child_blocking(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        crate::blocking::run(|| {
            self.send_cmd_blocking(|reply| SupCommand::DeleteChild { id, reply })?
        })
    }

    /// Async twin of [`Self::delete_child_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError`] if not found, still running, or supervisor stopped.
    pub async fn delete_child(&self, id: Atom) -> Result<(), SupervisorOperationError> {
        self.send_cmd_async(|reply| SupCommand::DeleteChild { id, reply })
            .await?
    }

    /// Lists all child entries synchronously, the most recently started first,
    /// as `supervisor:which_children/1` does.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::SupervisorStopped`] if the supervisor stopped.
    pub fn children_blocking(&self) -> Result<Vec<SupervisorChild>, SupervisorOperationError> {
        crate::blocking::run(|| self.send_cmd_blocking(|reply| SupCommand::WhichChildren { reply }))
    }

    /// Async twin of [`Self::children_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::SupervisorStopped`] if the supervisor stopped.
    pub async fn children(&self) -> Result<Vec<SupervisorChild>, SupervisorOperationError> {
        self.send_cmd_async(|reply| SupCommand::WhichChildren { reply })
            .await
    }

    /// Waits up to `timeout` until child `id` runs as a process other than
    /// `previous`, and returns that new instance.
    ///
    /// Use it after a child crashed to wait for its replacement. The
    /// supervisor answers only once the replacement has finished starting, so
    /// the returned process is ready for calls. The result is a snapshot: the
    /// process was alive when the wait returned and can exit at any time
    /// after, like any other process.
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use dreamvm_host_runtime::{Child, ProcessSpec, SupervisorSpec, Vm, VmConfig, atom};
    /// # let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    /// # let worker = Child::process(atom("worker"), || {
    /// #     ProcessSpec::async_task(|mut ctx| async move {
    /// #         ctx.ready();
    /// #         while ctx.recv::<i64>().await.is_some() {}
    /// #         Ok(())
    /// #     })
    /// #     .registered(atom("worker"))
    /// # });
    /// let supervisor = vm
    ///     .node()
    ///     .spawn_supervisor_blocking(SupervisorSpec::new().child(worker))?;
    /// let crashed = vm.node().whereis("worker").expect("running");
    /// crashed.exit("kill");
    /// let replacement = supervisor.wait_for_restart_blocking(
    ///     atom("worker"),
    ///     &crashed.pid(),
    ///     Duration::from_secs(5),
    /// )?;
    /// assert_ne!(replacement.pid(), crashed.pid());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::TimedOut`] when no new instance runs
    /// by the deadline (one deadline, `timeout` from the call, bounds the whole
    /// wait), [`SupervisorOperationError::NotFound`] when the
    /// supervisor has no child `id`, and
    /// [`SupervisorOperationError::SupervisorStopped`] when the supervisor
    /// stopped, for example because its restart intensity ran out.
    pub fn wait_for_restart_blocking(
        &self,
        id: Atom,
        previous: &Pid,
        timeout: Duration,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        crate::blocking::run(|| self.wait_for_restart_until(&id, previous, deadline, timeout))
    }

    /// Async twin of [`Self::wait_for_restart_blocking`]. The deadline also
    /// bounds the wait for a blocking-pool thread to run it.
    ///
    /// # Errors
    ///
    /// As [`Self::wait_for_restart_blocking`].
    pub async fn wait_for_restart(
        &self,
        id: Atom,
        previous: &Pid,
        timeout: Duration,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        loop {
            let supervisor = self.clone();
            let (wanted, previous) = (id.clone(), previous.clone());
            let wait = crate::oneshot::spawn_blocking_async(move || {
                supervisor.wait_for_restart_until(&wanted, &previous, deadline, timeout)
            });
            // Tokio's blocking pool can be saturated; a fresh OS thread cannot.
            // The timer is built inside the VM's runtime, which has time enabled
            // whatever runtime, if any, the caller polls this future on.
            #[cfg(feature = "tokio")]
            let joined = self
                .process
                .node
                .core
                .inner
                .tokio
                .spawn(async move {
                    tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), wait)
                        .await
                        .ok()
                })
                .await
                .map_err(|_| SupervisorOperationError::SupervisorStopped)?
                .ok_or_else(|| SupervisorOperationError::TimedOut {
                    id: id.clone(),
                    timeout,
                })?;
            #[cfg(not(feature = "tokio"))]
            let joined = wait.await;
            let replacement = joined.map_err(|_| SupervisorOperationError::SupervisorStopped)??;
            // It may have exited while this future waited to resume; then look
            // again under the same deadline.
            if replacement.is_alive() {
                return Ok(replacement);
            }
        }
    }

    fn wait_for_restart_until(
        &self,
        id: &Atom,
        previous: &Pid,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<ProcessHandle, SupervisorOperationError> {
        let timed_out = || SupervisorOperationError::TimedOut {
            id: id.clone(),
            timeout,
        };
        loop {
            if Instant::now() >= deadline {
                return Err(timed_out());
            }
            let children = self
                .enqueue_cmd(|reply| SupCommand::WhichChildren { reply })?
                .recv_until(deadline)
                .map_err(|_| SupervisorOperationError::SupervisorStopped)?
                .ok_or_else(timed_out)?;
            let child = children
                .into_iter()
                .find(|child| child.id == *id)
                .ok_or_else(|| SupervisorOperationError::NotFound(id.clone()))?;
            // A replacement that exited after starting stays listed as running
            // until the supervisor handles its exit; keep waiting for the next.
            if let SupervisorChildStatus::Running(handle) = child.status
                && handle.pid() != *previous
                && handle.is_alive()
            {
                return Ok(handle);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(Duration::from_millis(1)));
        }
    }

    /// Counts retained and active children synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::SupervisorStopped`] if the supervisor stopped.
    pub fn count_children_blocking(
        &self,
    ) -> Result<SupervisorChildCounts, SupervisorOperationError> {
        crate::blocking::run(|| self.send_cmd_blocking(|reply| SupCommand::CountChildren { reply }))
    }

    /// Async twin of [`Self::count_children_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorOperationError::SupervisorStopped`] if the supervisor stopped.
    pub async fn count_children(&self) -> Result<SupervisorChildCounts, SupervisorOperationError> {
        self.send_cmd_async(|reply| SupCommand::CountChildren { reply })
            .await
    }
}

struct SupEntry {
    child: Child,
    running: Option<StartedChildInstance>,
    restarting: bool,
}

impl SupEntry {
    /// OTP's `count_child/2`: a child is active only while its process is
    /// alive, so one that died before the supervisor handles its `EXIT` is not.
    fn is_active(&self, node: &Node) -> bool {
        self.running
            .as_ref()
            .is_some_and(|inst| node.core.is_alive_raw(inst.handle.raw_pid()))
    }
}

enum SupChildPidTerm {
    Pid(Pid),
    Restarting,
    Undefined,
}

impl BeamEncode for SupChildPidTerm {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        match self {
            Self::Pid(pid) => pid.encode_beam(sink),
            Self::Restarting => Atom::known("restarting").encode_beam(sink),
            Self::Undefined => Atom::known("undefined").encode_beam(sink),
        }
    }
}

enum SupModulesTerm<'a> {
    Dynamic,
    List(&'a Vec<Atom>),
}

impl BeamEncode for SupModulesTerm<'_> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        match self {
            Self::Dynamic => Atom::known("dynamic").encode_beam(sink),
            Self::List(mods) => (*mods).encode_beam(sink),
        }
    }
}

fn answer_supervisor_gen_call(
    node: &Node,
    entries: &[SupEntry],
    req: OwnedTerm,
    reply_to: ReplyTo,
) {
    match req.decode::<Atom>().ok().as_ref().map(Atom::as_str) {
        Some("which_children") => {
            let list: Vec<(Atom, SupChildPidTerm, Atom, SupModulesTerm<'_>)> = entries
                .iter()
                .rev()
                .map(|e| {
                    let pid_term = match &e.running {
                        Some(inst) => SupChildPidTerm::Pid(inst.handle.pid()),
                        None if e.restarting => SupChildPidTerm::Restarting,
                        None => SupChildPidTerm::Undefined,
                    };
                    let ctype = match e.child.child_type {
                        ChildType::Worker => Atom::known("worker"),
                        ChildType::Supervisor => Atom::known("supervisor"),
                    };
                    let mods = match &e.child.modules {
                        Modules::Dynamic => SupModulesTerm::Dynamic,
                        Modules::List(list) => SupModulesTerm::List(list),
                    };
                    (e.child.id.clone(), pid_term, ctype, mods)
                })
                .collect();
            let _ = node.reply(reply_to, list);
        }
        Some("count_children") => {
            let mut active: u64 = 0;
            let mut supervisors: u64 = 0;
            let mut workers: u64 = 0;
            for e in entries {
                if e.is_active(node) {
                    active += 1;
                }
                match e.child.child_type {
                    ChildType::Supervisor => supervisors += 1,
                    ChildType::Worker => workers += 1,
                }
            }
            let reply = vec![
                (Atom::known("specs"), entries.len() as u64),
                (Atom::known("active"), active),
                (Atom::known("supervisors"), supervisors),
                (Atom::known("workers"), workers),
            ];
            let _ = node.reply(reply_to, reply);
        }
        _ => {
            let _ = node.reply(reply_to, (Atom::known("error"), Atom::known("bad_call")));
        }
    }
}

fn link_pair_raw(node: &Node, a: RawWord, b: RawWord) {
    let _ = node
        .core
        .inner
        .dir
        .send_signal(a, dreamvm_core_actor::SignalEnvelope::Link { from: b });
    let _ = node
        .core
        .inner
        .dir
        .send_signal(b, dreamvm_core_actor::SignalEnvelope::Link { from: a });
}

fn start_sup_entry(
    node: &Node,
    sup_raw_pid: RawWord,
    tracker: &SubtreeTracker,
    child: &Child,
    wait: &mut ReadyWait<'_, '_>,
) -> Result<StartedChildInstance, SupervisorChildStartError> {
    // supervisor.erl's `do_start_child_i/3` reports a crashing start function
    // as a failed start, so a panicking factory must not take the supervisor down.
    let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (child.starter)(node.clone(), sup_raw_pid, wait)
    }));
    let inst = started.unwrap_or_else(|incident| {
        Err(SupervisorChildStartError::Spawn {
            source: SpawnError::FactoryPanicked {
                message: panic_message(incident),
            },
        })
    })?;
    tracker.record_pid(inst.handle.raw_pid());
    if let Some(ref sub) = inst.nested_tracker {
        tracker.record_sub(sub.clone());
    }
    Ok(inst)
}

trait SupHost {
    fn sup_raw_pid(&self) -> RawWord;
    fn sup_sleep(&mut self, duration: Duration);
    fn sup_try_recv(&mut self) -> Option<Delivery<OwnedTerm>>;
    fn sup_recv_timeout(&mut self, timeout: Duration) -> Result<Delivery<OwnedTerm>, RecvTimeout>;
    fn sup_recv(&mut self) -> Option<Delivery<OwnedTerm>>;
    fn with_ready_wait<R>(
        &mut self,
        node: &Node,
        stashed: &mut SupStashed,
        f: impl FnOnce(&mut ReadyWait<'_, '_>) -> R,
    ) -> R;
}

#[cfg(feature = "fiber")]
impl SupHost for Fiber<'_> {
    fn sup_raw_pid(&self) -> RawWord {
        self.raw_pid()
    }

    fn sup_sleep(&mut self, duration: Duration) {
        self.sleep(duration);
    }

    fn sup_try_recv(&mut self) -> Option<Delivery<OwnedTerm>> {
        self.try_recv::<OwnedTerm>()
    }

    fn sup_recv_timeout(&mut self, timeout: Duration) -> Result<Delivery<OwnedTerm>, RecvTimeout> {
        self.recv_timeout::<OwnedTerm>(timeout)
    }

    fn sup_recv(&mut self) -> Option<Delivery<OwnedTerm>> {
        Some(self.recv::<OwnedTerm>())
    }

    fn with_ready_wait<R>(
        &mut self,
        #[cfg(feature = "tokio")] node: &Node,
        #[cfg(not(feature = "tokio"))] _node: &Node,
        stashed: &mut SupStashed,
        f: impl FnOnce(&mut ReadyWait<'_, '_>) -> R,
    ) -> R {
        f(&mut ReadyWait::Fiber {
            fiber: self,
            #[cfg(feature = "tokio")]
            node,
            stashed,
        })
    }
}

impl SupHost for ThreadCtx<'_, '_> {
    fn sup_raw_pid(&self) -> RawWord {
        self.raw_pid()
    }

    fn sup_sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn sup_try_recv(&mut self) -> Option<Delivery<OwnedTerm>> {
        self.try_recv::<OwnedTerm>().ok()
    }

    fn sup_recv_timeout(&mut self, timeout: Duration) -> Result<Delivery<OwnedTerm>, RecvTimeout> {
        self.recv_timeout::<OwnedTerm>(timeout)
    }

    fn sup_recv(&mut self) -> Option<Delivery<OwnedTerm>> {
        self.recv::<OwnedTerm>()
    }

    fn with_ready_wait<R>(
        &mut self,
        node: &Node,
        stashed: &mut SupStashed,
        f: impl FnOnce(&mut ReadyWait<'_, '_>) -> R,
    ) -> R {
        let _ = (node, stashed);
        f(&mut ReadyWait::Thread)
    }
}

/// Kills what an exited nested supervisor left behind and waits for it to exit,
/// 500 ms in all and no later than `deadline`. Waiting yields the scheduler.
fn settle_subtree<H: SupHost>(
    host: &mut H,
    node: &Node,
    subtree: &SubtreeTracker,
    deadline: ShutdownDeadline,
) {
    let settle_dl = Instant::now() + deadline.time_left().min(Duration::from_millis(500));
    for pid in subtree.brutal_kill_all(node) {
        while node.core.is_alive_raw(pid) && Instant::now() < settle_dl {
            host.sup_sleep(Duration::from_millis(1));
        }
    }
}

/// Shuts a child down as its [`Shutdown`] says, within the VM's stop deadline
/// once the VM is stopping.
fn shutdown_sup_entry<H: SupHost>(
    host: &mut H,
    node: &Node,
    tracker: &SubtreeTracker,
    entry: &mut SupEntry,
    stashed: &mut SupStashed,
) {
    let deadline = node.shutdown_track.stop_deadline();
    shutdown_sup_entry_until(host, node, tracker, entry, stashed, deadline);
}

/// Shuts a child down as its [`Shutdown`] says, but kills it at `deadline` and
/// waits no longer.
fn shutdown_sup_entry_until<H: SupHost>(
    host: &mut H,
    node: &Node,
    tracker: &SubtreeTracker,
    entry: &mut SupEntry,
    stashed: &mut SupStashed,
    deadline: ShutdownDeadline,
) {
    entry.restarting = false;
    let Some(inst) = entry.running.take() else {
        return;
    };
    let child_pid = inst.handle.pid();
    let child_raw = inst.handle.raw_pid();
    if !node.core.is_alive_raw(child_raw) {
        // A supervisor that exited first may have left its children running.
        if let Some(ref sub) = inst.nested_tracker {
            settle_subtree(host, node, sub, deadline);
        }
        tracker.remove_instance(node, child_raw, inst.nested_tracker.as_ref());
        return;
    }

    let grace = match entry.child.shutdown {
        Shutdown::BrutalKill => None,
        Shutdown::Timeout(dur) => Some(dur),
        Shutdown::Infinity => Some(Duration::MAX),
    };
    let exited = grace.is_some_and(|grace| {
        let _ = node
            .core
            .exit_raw_from(host.sup_raw_pid(), child_raw, "shutdown");
        let grace = grace.min(deadline.time_left());
        wait_for_child_exit(host, node, &child_pid, child_raw, grace, stashed)
    });
    if !exited {
        if let Some(ref sub) = inst.nested_tracker {
            let _ = sub.brutal_kill_all(node);
        }
        let _ = node
            .core
            .exit_raw_from(host.sup_raw_pid(), child_raw, "kill");
        let left = deadline.time_left();
        wait_for_child_exit(host, node, &child_pid, child_raw, left, stashed);
        if let Some(ref sub) = inst.nested_tracker {
            settle_subtree(host, node, sub, deadline);
        }
    }
    // Ensure `PidSlotDirectory` slot release is visible before any name reuse.
    let settle_dl = Instant::now() + deadline.time_left().min(Duration::from_millis(200));
    while node.core.is_alive_raw(child_raw) && Instant::now() < settle_dl {
        host.sup_sleep(Duration::from_millis(1));
    }
    tracker.remove_instance(node, child_raw, inst.nested_tracker.as_ref());
}

fn wait_for_child_exit<H: SupHost>(
    host: &mut H,
    node: &Node,
    target_pid: &Pid,
    target_raw: RawWord,
    timeout: Duration,
    stashed: &mut SupStashed,
) -> bool {
    let is_target_exit = |deferred: &SupDeferred| matches!(deferred, SupDeferred::Exit { pid, .. } if pid == target_pid);
    if let Some(pos) = stashed.iter().position(is_target_exit) {
        stashed.remove(pos);
        return true;
    }
    // A timeout beyond the clock's range never expires, as `infinity`.
    let deadline = Instant::now().checked_add(timeout);
    loop {
        if !node.core.is_alive_raw(target_raw) {
            // Drain the already-queued EXIT message for `target_pid`, a bounded
            // part of the mailbox at a time so traffic that keeps arriving
            // cannot hold off the restart retry. An exit left behind is
            // ignored by the supervisor loop as one of an unknown child.
            for _ in 0..STASH_RECEIVED_LIMIT {
                let Some(delivery) = host.sup_try_recv() else {
                    break;
                };
                stashed.extend(SupDeferred::from_delivery(delivery).filter(|d| !is_target_exit(d)));
            }
            return true;
        }
        let wait_slice = match deadline {
            Some(dl) => {
                let rem = dl.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return false;
                }
                rem.min(Duration::from_millis(10))
            }
            None => Duration::from_millis(10),
        };
        if let Ok(delivery) = host.sup_recv_timeout(wait_slice) {
            match SupDeferred::from_delivery(delivery) {
                Some(deferred) if is_target_exit(&deferred) => return true,
                deferred => stashed.extend(deferred),
            }
        }
    }
}

fn record_restart_within_intensity(
    history: &mut VecDeque<Instant>,
    max_restarts: u32,
    period: Duration,
) -> bool {
    let now = Instant::now();
    while let Some(&front) = history.front() {
        if now.saturating_duration_since(front) >= period {
            history.pop_front();
        } else {
            break;
        }
    }
    history.push_back(now);
    history.len() <= (max_restarts as usize)
}

fn should_restart_child(restart: RestartType, graceful: bool) -> bool {
    match restart {
        RestartType::Permanent => true,
        RestartType::Transient => !graceful,
        RestartType::Temporary => false,
    }
}

enum SupExit {
    Atom(String),
    Term(OwnedTerm),
}

#[allow(clippy::too_many_lines)]
fn run_supervisor<H: SupHost>(
    host: &mut H,
    node: Node,
    parent_raw: Option<RawWord>,
    spec: SupervisorSpec,
    tracker: SubtreeTracker,
    inbox: SupInbox,
    startup_tx: ReadySender<Result<(), SpecError>>,
) -> Result<(), SupExit> {
    let mut drop_guard = SubtreeDropGuard {
        tracker: tracker.clone(),
        node: node.clone(),
        disarmed: false,
    };

    let sup_raw_pid = host.sup_raw_pid();
    let parent_pid = parent_raw.map(|r| node.core.inner.raw_to_erly_pid(r));

    // Validate like OTP's supervisor init: the name is already registered,
    // and a rejected spec releases it.
    if let Err(error) = spec.validate() {
        if let Some(ref sup_name) = spec.name
            && let Some(atom_id) = node.core.inner.atoms.lookup(sup_name.as_str())
        {
            let _ = node.core.inner.dir.unregister_name(atom_id);
        }
        drop_guard.disarmed = true;
        startup_tx.send(Err(error));
        return Ok(());
    }

    let mut entries: Vec<SupEntry> = Vec::with_capacity(spec.children.len());
    let mut stashed = SupStashed::new();

    // Start initial children in forward order; roll back in reverse order on failure!
    for child in spec.children {
        let started = host.with_ready_wait(&node, &mut stashed, |wait| {
            start_sup_entry(&node, sup_raw_pid, &tracker, &child, wait)
        });
        match started {
            Ok(inst) => {
                entries.push(SupEntry {
                    child,
                    running: Some(inst),
                    restarting: false,
                });
            }
            Err(source) => {
                let failed_id = child.id;
                for entry in entries.iter_mut().rev() {
                    shutdown_sup_entry(host, &node, &tracker, entry, &mut stashed);
                }
                if let Some(ref sup_name) = spec.name
                    && let Some(atom_id) = node.core.inner.atoms.lookup(sup_name.as_str())
                {
                    let _ = node.core.inner.dir.unregister_name(atom_id);
                }
                drop_guard.disarmed = true;
                startup_tx.send(Err(SpecError::InitialChild {
                    id: failed_id,
                    source,
                }));
                return Ok(());
            }
        }
    }

    startup_tx.send(Ok(()));

    let mut restart_history: VecDeque<Instant> = VecDeque::new();

    // Set after a command, so the mailbox gets a turn before the next one.
    let mut mailbox_turn = false;
    loop {
        // 1. Drain stashed deliveries/commands FIFO before pulling new commands or
        //    blocking on the mailbox so no later event can overtake an earlier one.
        //    Commands keep their order, and a child exit waits behind at most one
        //    command, however many are queued.
        let next = if let Some(deferred) = stashed.pop_front() {
            deferred
        } else if mailbox_turn && let Some(delivery) = host.sup_try_recv() {
            mailbox_turn = false;
            let Some(deferred) = SupDeferred::from_delivery(delivery) else {
                continue;
            };
            deferred
        } else if let Ok(cmd) = inbox.commands.try_recv() {
            mailbox_turn = true;
            SupDeferred::Command(cmd)
        } else {
            mailbox_turn = false;
            let Some(delivery) = host.sup_recv() else {
                return Ok(());
            };
            let Some(deferred) = SupDeferred::from_delivery(delivery) else {
                continue;
            };
            deferred
        };
        let restart_range: std::ops::Range<usize> = match next {
            SupDeferred::Command(cmd) => {
                match cmd {
                    SupCommand::StartChild { child, reply } => {
                        // supervisor.erl checks the specification before the id.
                        if let Err(error) = child.validate(spec.auto_shutdown) {
                            let _ = reply.send(Err(SupervisorOperationError::InvalidChild(error)));
                            continue;
                        }
                        if let Some(existing) = entries.iter().find(|e| e.child.id == child.id) {
                            let err = match &existing.running {
                                Some(inst) => SupervisorOperationError::AlreadyStarted {
                                    id: child.id,
                                    process: inst.handle.clone(),
                                },
                                None => SupervisorOperationError::AlreadyPresent(child.id),
                            };
                            let _ = reply.send(Err(err));
                            continue;
                        }
                        let started = host.with_ready_wait(&node, &mut stashed, |wait| {
                            start_sup_entry(&node, sup_raw_pid, &tracker, &child, wait)
                        });
                        match started {
                            Ok(inst) => {
                                let h = inst.handle.clone();
                                entries.push(SupEntry {
                                    child,
                                    running: Some(inst),
                                    restarting: false,
                                });
                                let _ = reply.send(Ok(h));
                            }
                            Err(source) => {
                                let _ = reply.send(Err(SupervisorOperationError::StartFailed {
                                    id: child.id,
                                    source,
                                }));
                            }
                        }
                    }
                    SupCommand::TerminateChild { id, reply } => {
                        if let Some(idx) = entries.iter().position(|e| e.child.id == id) {
                            shutdown_sup_entry(
                                host,
                                &node,
                                &tracker,
                                &mut entries[idx],
                                &mut stashed,
                            );
                            if entries[idx].child.restart == RestartType::Temporary {
                                entries.remove(idx);
                            }
                            let _ = reply.send(Ok(()));
                        } else {
                            let _ = reply.send(Err(SupervisorOperationError::NotFound(id)));
                        }
                    }
                    SupCommand::RestartChild { id, reply } => {
                        let Some(idx) = entries.iter().position(|e| e.child.id == id) else {
                            let _ = reply.send(Err(SupervisorOperationError::NotFound(id)));
                            continue;
                        };
                        if entries[idx].running.is_some() {
                            let _ = reply.send(Err(SupervisorOperationError::Running(id)));
                            continue;
                        }
                        let child_ref = &entries[idx].child;
                        let started = host.with_ready_wait(&node, &mut stashed, |wait| {
                            start_sup_entry(&node, sup_raw_pid, &tracker, child_ref, wait)
                        });
                        match started {
                            Ok(inst) => {
                                let h = inst.handle.clone();
                                entries[idx].running = Some(inst);
                                entries[idx].restarting = false;
                                let _ = reply.send(Ok(h));
                            }
                            Err(source) => {
                                let _ = reply.send(Err(SupervisorOperationError::StartFailed {
                                    id,
                                    source,
                                }));
                            }
                        }
                    }
                    SupCommand::DeleteChild { id, reply } => {
                        let Some(idx) = entries.iter().position(|e| e.child.id == id) else {
                            let _ = reply.send(Err(SupervisorOperationError::NotFound(id)));
                            continue;
                        };
                        if entries[idx].running.is_some() {
                            let _ = reply.send(Err(SupervisorOperationError::Running(id)));
                            continue;
                        }
                        entries.remove(idx);
                        let _ = reply.send(Ok(()));
                    }
                    SupCommand::WhichChildren { reply } => {
                        // supervisor.erl lists the most recently started child first.
                        let list = entries
                            .iter()
                            .rev()
                            .map(|e| SupervisorChild {
                                id: e.child.id.clone(),
                                status: match &e.running {
                                    Some(inst) => {
                                        SupervisorChildStatus::Running(inst.handle.clone())
                                    }
                                    None => SupervisorChildStatus::Stopped,
                                },
                                restart: e.child.restart,
                                shutdown: e.child.shutdown,
                                child_type: e.child.child_type,
                                significant: e.child.significant,
                            })
                            .collect();
                        let _ = reply.send(list);
                    }
                    SupCommand::CountChildren { reply } => {
                        let mut counts = SupervisorChildCounts {
                            specs: entries.len(),
                            ..SupervisorChildCounts::default()
                        };
                        for e in &entries {
                            if e.is_active(&node) {
                                counts.active += 1;
                            }
                            match e.child.child_type {
                                ChildType::Supervisor => counts.supervisors += 1,
                                ChildType::Worker => counts.workers += 1,
                            }
                        }
                        let _ = reply.send(counts);
                    }
                    SupCommand::ShutdownTree { deadline, reply } => {
                        for entry in entries.iter_mut().rev() {
                            shutdown_sup_entry_until(
                                host,
                                &node,
                                &tracker,
                                entry,
                                &mut stashed,
                                deadline,
                            );
                        }
                        drop_guard.disarmed = true;
                        let _ = reply.send(());
                        return Ok(());
                    }
                }
                continue;
            }
            SupDeferred::Call { req, from } => {
                answer_supervisor_gen_call(&node, &entries, req, from);
                continue;
            }
            // supervisor.erl's `try_again_restart` restarts from the child that failed,
            // unless that child left the restarting state meanwhile (it was terminated,
            // restarted or deleted).
            SupDeferred::RetryRestart { id } => {
                let Some(idx) = entries
                    .iter()
                    .position(|e| e.child.id == id && e.restarting)
                else {
                    continue;
                };
                match spec.strategy {
                    SupervisorStrategy::OneForOne => idx..(idx + 1),
                    SupervisorStrategy::RestForOne => idx..entries.len(),
                    SupervisorStrategy::OneForAll => 0..entries.len(),
                }
            }
            SupDeferred::Exit {
                pid: exited_pid,
                reason: reason_atom,
                reason_term,
                graceful,
            } => {
                // Check if our parent supervisor asked us to shut down!
                if parent_pid.as_ref() == Some(&exited_pid) {
                    for entry in entries.iter_mut().rev() {
                        shutdown_sup_entry(host, &node, &tracker, entry, &mut stashed);
                    }
                    drop_guard.disarmed = true;
                    if reason_atom.as_deref() == Some("normal") {
                        return Ok(());
                    }
                    if let Some(atom) = reason_atom {
                        return Err(SupExit::Atom(atom));
                    }
                    return Err(SupExit::Term(reason_term));
                }

                // Find the child entry matching `exited_pid`; if its running
                // entry was already detached (for example after a timed-out
                // shutdown wait), retire any retained tracker record for it.
                let Some(crashed_idx) = entries.iter().position(|e| {
                    e.running
                        .as_ref()
                        .is_some_and(|inst| inst.handle.pid() == exited_pid)
                }) else {
                    tracker.retire_exited(&node, &exited_pid);
                    continue;
                };

                if let Some(old_inst) = entries[crashed_idx].running.take() {
                    let old_raw = old_inst.handle.raw_pid();
                    let settle_dl = Instant::now() + Duration::from_millis(200);
                    while node.core.is_alive_raw(old_raw) && Instant::now() < settle_dl {
                        host.sup_sleep(Duration::from_millis(1));
                    }
                    // A restart may need the names the subtree registered.
                    if let Some(ref sub) = old_inst.nested_tracker {
                        let deadline = node.shutdown_track.stop_deadline();
                        settle_subtree(host, &node, sub, deadline);
                    }
                    tracker.remove_instance(&node, old_raw, old_inst.nested_tracker.as_ref());
                }

                let restart_policy = entries[crashed_idx].child.restart;
                let is_significant = entries[crashed_idx].child.significant;

                if !should_restart_child(restart_policy, graceful) {
                    if restart_policy == RestartType::Temporary {
                        entries.remove(crashed_idx);
                    }
                    // Check `auto_shutdown` for non-restarting significant child exit!
                    let trigger_auto = match spec.auto_shutdown {
                        AutoShutdown::Never => false,
                        AutoShutdown::AnySignificant => is_significant,
                        // A significant child awaiting its restart still counts
                        // (`supervisor.erl` `do_auto_shutdown/2`).
                        AutoShutdown::AllSignificant => {
                            is_significant
                                && !entries.iter().any(|e| {
                                    e.child.significant && (e.running.is_some() || e.restarting)
                                })
                        }
                    };
                    if trigger_auto {
                        for entry in entries.iter_mut().rev() {
                            shutdown_sup_entry(host, &node, &tracker, entry, &mut stashed);
                        }
                        drop_guard.disarmed = true;
                        return Err(SupExit::Atom("shutdown".to_owned()));
                    }
                    continue;
                }

                // Child requires restart: check intensity first!
                if !record_restart_within_intensity(
                    &mut restart_history,
                    spec.max_restarts,
                    spec.period,
                ) {
                    for entry in entries.iter_mut().rev() {
                        shutdown_sup_entry(host, &node, &tracker, entry, &mut stashed);
                    }
                    drop_guard.disarmed = true;
                    return Err(SupExit::Atom("shutdown".to_owned()));
                }

                // Determine group range to shut down (in reverse) and restart (in forward order).
                match spec.strategy {
                    SupervisorStrategy::OneForOne => crashed_idx..(crashed_idx + 1),
                    SupervisorStrategy::OneForAll => {
                        for idx in (0..entries.len()).rev() {
                            if idx != crashed_idx {
                                shutdown_sup_entry(
                                    host,
                                    &node,
                                    &tracker,
                                    &mut entries[idx],
                                    &mut stashed,
                                );
                            }
                        }
                        // supervisor.erl's terminate_children/2 removes terminated
                        // temporary children, so a group restart never restarts them.
                        entries.retain(|e| {
                            e.running.is_some() || e.child.restart != RestartType::Temporary
                        });
                        0..entries.len()
                    }
                    SupervisorStrategy::RestForOne => {
                        for idx in ((crashed_idx + 1)..entries.len()).rev() {
                            shutdown_sup_entry(
                                host,
                                &node,
                                &tracker,
                                &mut entries[idx],
                                &mut stashed,
                            );
                        }
                        // Only entries after the crashed child were terminated.
                        let mut position = 0;
                        entries.retain(|e| {
                            position += 1;
                            position <= crashed_idx + 1
                                || e.running.is_some()
                                || e.child.restart != RestartType::Temporary
                        });
                        crashed_idx..entries.len()
                    }
                }
            }
        };

        // Start the stopped children of the range in order.
        let mut failed_at: Option<usize> = None;
        for idx in restart_range.clone() {
            if entries[idx].running.is_some() {
                continue;
            }
            let child_ref = &entries[idx].child;
            let started = host.with_ready_wait(&node, &mut stashed, |wait| {
                start_sup_entry(&node, sup_raw_pid, &tracker, child_ref, wait)
            });
            match started {
                Ok(inst) => {
                    entries[idx].running = Some(inst);
                    entries[idx].restarting = false;
                }
                Err(_) => {
                    failed_at = Some(idx);
                    break;
                }
            }
        }
        let Some(failed_idx) = failed_at else {
            continue;
        };

        // A restart attempt failed: count another restart against intensity!
        if !record_restart_within_intensity(&mut restart_history, spec.max_restarts, spec.period) {
            for entry in entries.iter_mut().rev() {
                shutdown_sup_entry(host, &node, &tracker, entry, &mut stashed);
            }
            drop_guard.disarmed = true;
            return Err(SupExit::Atom("shutdown".to_owned()));
        }
        if matches!(spec.strategy, SupervisorStrategy::OneForAll) {
            for idx in restart_range.rev() {
                shutdown_sup_entry(host, &node, &tracker, &mut entries[idx], &mut stashed);
            }
        }
        entries[failed_idx].restarting = true;
        // Queue the retry behind what was already received, as supervisor.erl casts
        // `try_again_restart` to itself, so an earlier parent exit or call goes first.
        stash_received(host, &inbox, &mut stashed);
        stashed.push_back(SupDeferred::RetryRestart {
            id: entries[failed_idx].child.id.clone(),
        });
        host.sup_sleep(Duration::from_millis(2));
    }
}

/// How many deliveries, and as many commands, [`stash_received`] takes in one pass.
const STASH_RECEIVED_LIMIT: usize = 64;

/// Moves the deliveries and commands the supervisor already received to
/// `stashed`, so a restart retry queues behind them. The mailbox and the
/// commands alternate, so a pending exit is not behind a command backlog, and
/// the pass stops at [`STASH_RECEIVED_LIMIT`] of each, so a sender that keeps
/// up cannot hold the retry off. The rest is taken in turn from the queues.
fn stash_received<H: SupHost>(host: &mut H, inbox: &SupInbox, stashed: &mut SupStashed) {
    for _ in 0..STASH_RECEIVED_LIMIT {
        let delivery = host.sup_try_recv();
        let command = inbox.commands.try_recv().ok();
        if delivery.is_none() && command.is_none() {
            break;
        }
        stashed.extend(delivery.and_then(SupDeferred::from_delivery));
        stashed.extend(command.map(SupDeferred::Command));
    }
}

// ============================================================================
// `ProcessHandle`, `Node`, `VmConfig`, & `Vm`
// ============================================================================

/// Non-owning handle addressing a spawned process, service, or supervisor.
#[derive(Clone)]
pub struct ProcessHandle {
    pub(crate) core: CoreProcessHandle,
    pub(crate) node: Node,
}

impl std::fmt::Debug for ProcessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessHandle")
            .field("pid", &self.core.pid())
            .finish()
    }
}

/// Handles are equal when they address the same process of the same VM. The
/// pid alone is not enough: two VMs in one program can hand out equal pids.
impl PartialEq for ProcessHandle {
    fn eq(&self, other: &Self) -> bool {
        self.node == other.node && self.core.raw_pid() == other.core.raw_pid()
    }
}

impl Eq for ProcessHandle {}

impl std::hash::Hash for ProcessHandle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.node.hash(state);
        self.core.raw_pid().0.hash(state);
    }
}

impl From<&ProcessHandle> for ProcessDest {
    fn from(h: &ProcessHandle) -> Self {
        Self::handle(h.core.clone())
    }
}

impl From<ProcessHandle> for ProcessDest {
    fn from(h: ProcessHandle) -> Self {
        Self::handle(h.core)
    }
}

impl From<&ProcessHandle> for Dest {
    fn from(h: &ProcessHandle) -> Self {
        Self::VmPid {
            raw_pid: h.core.raw_pid(),
            pid: h.core.pid(),
            vm_id: h.node.core.inner.vm_id,
        }
    }
}

impl From<ProcessHandle> for Dest {
    fn from(h: ProcessHandle) -> Self {
        Self::VmPid {
            raw_pid: h.core.raw_pid(),
            pid: h.core.pid(),
            vm_id: h.node.core.inner.vm_id,
        }
    }
}

/// Atomic birth-monitor receipt returned by [`Node::spawn_monitored`] and
/// [`Node::spawn_service_monitored`].
///
/// The monitor is installed inside `ColdActorState` **before** the child's first
/// scheduler turn can execute, eliminating the classic `spawn` + `wait` `noproc`
/// race on sub-microsecond children without keeping global process tombstones.
/// Dropping [`BirthMonitorReceipt`] demonitors cleanly without killing the child.
#[derive(Debug)]
pub struct BirthMonitorReceipt {
    core: crate::core_host::CoreBirthMonitorReceipt,
}

impl BirthMonitorReceipt {
    /// Canonical [`Pid`] of the monitored child process.
    #[inline]
    #[must_use]
    pub const fn pid(&self) -> &Pid {
        self.core.pid()
    }

    /// Monitor [`Ref`] registered at birth.
    #[inline]
    #[must_use]
    pub const fn monitor_ref(&self) -> &Ref {
        self.core.monitor_ref()
    }

    /// Awaits the child's exact `'DOWN'` exit reason asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::VmStopped`] if the VM stops before the `'DOWN'` arrives.
    pub async fn wait(&self) -> Result<OwnedTerm, WaitError> {
        self.core.wait().await
    }

    /// Awaits the child's exact `'DOWN'` exit reason up to `timeout`.
    ///
    /// If the child is still running at `timeout`, returns [`WaitError::Timeout`]
    /// while leaving both the child and this birth monitor active.
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::Timeout`] or [`WaitError::VmStopped`].
    pub async fn wait_timeout(&self, timeout: Duration) -> Result<OwnedTerm, WaitError> {
        self.core.wait_timeout(timeout).await
    }

    /// Blocking twin of [`Self::wait`].
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::VmStopped`] if the VM stops before the `'DOWN'` arrives.
    pub fn wait_blocking(&self) -> Result<OwnedTerm, WaitError> {
        crate::blocking::run(|| self.core.wait_blocking())
    }

    /// Blocking twin of [`Self::wait_timeout`].
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::Timeout`] or [`WaitError::VmStopped`].
    pub fn wait_timeout_blocking(&self, timeout: Duration) -> Result<OwnedTerm, WaitError> {
        crate::blocking::run(|| self.core.wait_timeout_blocking(timeout))
    }
}

impl ProcessHandle {
    /// The VM-internal word for this process's pid.
    #[inline]
    #[must_use]
    pub(crate) const fn raw_pid(&self) -> RawWord {
        self.core.raw_pid()
    }

    /// Canonical `erly_symbols::Pid`. It carries the node's current
    /// creation, so it stays valid after the node registers with EPMD.
    #[inline]
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.core.pid()
    }

    /// Returns `true` if the target process is currently alive.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.core.is_alive()
    }

    /// Sends a typed fire-and-forget message asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if the process is gone or encoding fails.
    pub async fn send<M: BeamEncode>(&self, msg: M) -> Result<(), SendError> {
        self.core.send(&msg)
    }

    /// Sends a typed fire-and-forget message synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if the process is gone or encoding fails.
    pub fn send_blocking<M: BeamEncode>(&self, msg: M) -> Result<(), SendError> {
        self.core.send(&msg)
    }

    /// Sends an OTP `$gen_cast` asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if the process is gone or encoding fails.
    pub async fn cast<M: BeamEncode>(&self, msg: M) -> Result<(), SendError> {
        self.core.cast(&msg)
    }

    /// Sends an OTP `$gen_cast` synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if the process is gone or encoding fails.
    pub fn cast_blocking<M: BeamEncode>(&self, msg: M) -> Result<(), SendError> {
        self.core.cast(&msg)
    }

    /// Performs an async OTP `$gen_call` for a [`Request`] type.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] on timeout, `noproc`, target exit, or codec failure.
    pub async fn call<R>(&self, req: R, timeout: Duration) -> Result<R::Reply, CallError>
    where
        R: Request,
    {
        let inner = &self.node.core.inner;
        let deadline = dreamvm_core_actor::instant_after(timeout);
        self.node.check_call_start(deadline)?;
        let req_payload = {
            let encoded = inner.encode_detached(&req).map_err(CallError::Encode)?;
            drop(req);
            encoded
        };
        let det = self
            .node
            .core
            .call_raw_async_until(
                ProcessDest::raw_pid(self.core.raw_pid()),
                req_payload,
                deadline,
            )
            .await?;
        inner
            .decode_detached(&det)
            .map_err(|e| CallError::decode(inner.owned_term(&det), e))
    }

    /// Performs a synchronous host-thread OTP `$gen_call` for a [`Request`] type.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] on timeout, `noproc`, target exit, or codec failure.
    pub fn call_blocking<R: Request>(
        &self,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        crate::blocking::run(|| self.core.call_blocking(&req, timeout))
    }

    /// Waits up to `timeout` for this process to exit and returns its exit
    /// reason.
    ///
    /// The wait monitors the process, so a process that already exited
    /// reports `noproc`, as `erlang:monitor/2` does for a dead pid. To get the
    /// real reason however quickly the process exits, spawn it with
    /// [`Node::spawn_monitored`] and wait on its [`BirthMonitorReceipt`].
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::Timeout`] if it is still running at the deadline,
    /// or [`WaitError::VmStopped`].
    pub fn wait_timeout_blocking(&self, timeout: Duration) -> Result<OwnedTerm, WaitError> {
        self.wait_until(dreamvm_core_actor::instant_after(timeout))
    }

    fn wait_until(&self, deadline: Instant) -> Result<OwnedTerm, WaitError> {
        crate::blocking::run(|| {
            self.node
                .core
                .wait_raw_until(self.core.raw_pid(), Some(deadline))
        })
    }

    /// Waits for this process to exit and returns its exit reason, or
    /// `noproc` when it already exited (see [`Self::wait_timeout_blocking`]).
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::VmStopped`] if the VM stops first.
    pub fn wait_blocking(&self) -> Result<OwnedTerm, WaitError> {
        crate::blocking::run(|| self.node.core.wait_raw_until(self.core.raw_pid(), None))
    }

    /// Async [`Self::wait_timeout_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`WaitError`] as [`Self::wait_timeout_blocking`] does.
    pub async fn wait_timeout(&self, timeout: Duration) -> Result<OwnedTerm, WaitError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let h = self.clone();
        crate::oneshot::spawn_blocking_async(move || h.wait_until(deadline))
            .await
            .map_err(WaitError::from_spawn_blocking)?
    }

    /// Async [`Self::wait_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::VmStopped`] if the VM stops first.
    pub async fn wait(&self) -> Result<OwnedTerm, WaitError> {
        let h = self.clone();
        crate::oneshot::spawn_blocking_async(move || h.wait_blocking())
            .await
            .map_err(WaitError::from_spawn_blocking)?
    }

    /// Delivers an explicit exit signal (`reason_atom`) to this process.
    ///
    /// Returns `true` when the target's current process slot accepted the
    /// signal: either the signal entered its inbox or, for `kill`, only the
    /// untrappable kill mark was set while the slot refused further inbox
    /// admission — the process stops either way, and the owner decides the
    /// final disposition in signal order. Returns `false` when that slot is
    /// gone (the process already exited). It does not wait for termination,
    /// which [`Self::wait_timeout_blocking`] does. The reason is interned
    /// before admission without the atom table's name-length or capacity
    /// checks, so pass reason names (`normal`, `kill`, `shutdown`, ...)
    /// deliberately and intern a dynamic reason through
    /// [`Node::intern_atom`] first.
    pub fn exit(&self, reason_atom: &str) -> bool {
        self.core.exit(reason_atom)
    }

    /// Reads a point-in-time [`ProcessSummary`] for this process (`Ok(None)` if already exited).
    ///
    /// # Errors
    ///
    /// Returns [`IntrospectionError::VmStopped`] if the VM stopped.
    pub fn summary_blocking(&self) -> Result<Option<ProcessSummary>, IntrospectionError> {
        let inner = &self.node.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(IntrospectionError::VmStopped);
        }
        let Some((sc, generation, slot_idx)) = self.core.raw_pid().as_pid() else {
            return Ok(None);
        };
        let Some(slot) = inner
            .dir
            .shards
            .get(sc as usize)
            .and_then(|sh| sh.slot_arc(slot_idx))
        else {
            return Ok(None);
        };
        // A slot is reused once its process exits, so the counters are this
        // process's only if the slot still holds its generation after they are read.
        if !slot.matches_live(generation) {
            return Ok(None);
        }
        let summary = ProcessSummary {
            pid: self.core.pid(),
            alive: true,
            message_queue_len: slot.msg_queue_len.load(Ordering::Acquire),
            total_heap_words: slot.total_heap_words.load(Ordering::Acquire),
            minor_gc_count: slot.minor_gc_count.load(Ordering::Acquire),
            trap_exit: (slot.proc_flags_bits.load(Ordering::Acquire)
                & dreamvm_core_actor::PROC_FLAG_TRAP_EXIT)
                != 0,
        };
        Ok(slot.matches_live(generation).then_some(summary))
    }

    /// Async twin of [`Self::summary_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`IntrospectionError::VmStopped`] if the VM stopped.
    pub async fn summary(&self) -> Result<Option<ProcessSummary>, IntrospectionError> {
        self.summary_blocking()
    }
}

pub(crate) struct VmShutdownTrack {
    drain_timeout: Duration,
    top_supervisors: Mutex<Vec<SupervisorHandle>>,
    standalone_pids: Mutex<Vec<RawWord>>,
    /// Set when the VM's stop begins.
    stop_deadline: std::sync::OnceLock<ShutdownDeadline>,
}

impl VmShutdownTrack {
    fn new(drain_timeout: Duration) -> Self {
        Self {
            drain_timeout,
            top_supervisors: Mutex::new(Vec::new()),
            standalone_pids: Mutex::new(Vec::new()),
            stop_deadline: std::sync::OnceLock::new(),
        }
    }

    /// The deadline of the VM's stop, unbounded while the VM is not stopping.
    fn stop_deadline(&self) -> ShutdownDeadline {
        self.stop_deadline
            .get()
            .copied()
            .unwrap_or(ShutdownDeadline::Unbounded)
    }

    fn record_standalone(&self, pid: RawWord) {
        self.standalone_pids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(pid);
    }

    /// Records `sup` for the VM's stop to shut down. Once the stop has begun it
    /// takes the recorded supervisors under this same lock, so a supervisor
    /// that finishes starting after that is refused and handed back.
    fn record_top_supervisor(&self, sup: SupervisorHandle) -> Result<(), SupervisorHandle> {
        let mut sups = self
            .top_supervisors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.stop_deadline.get().is_some() {
            return Err(sup);
        }
        sups.push(sup);
        Ok(())
    }
}

/// Cloneable handle into a running [`Vm`].
#[derive(Clone)]
pub struct Node {
    pub(crate) core: CoreNode,
    pub(crate) max_threads: usize,
    pub(crate) shutdown_track: Arc<VmShutdownTrack>,
}

/// Nodes are equal when they are handles to the same running VM, even when two
/// VMs share a node name.
impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.core.inner, &other.core.inner)
    }
}

impl Eq for Node {}

impl std::hash::Hash for Node {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(Arc::as_ptr(&self.core.inner), state);
    }
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node")
            .field("name", self.core.name())
            .finish()
    }
}

/// Why a call's destination did not resolve. One deadline covers the lookup and
/// the call, so a lookup cut short by it is the call's timeout.
fn call_resolve_error(error: crate::node_dest::DestError) -> CallError {
    match CallError::from(error) {
        CallError::Resolve(ResolveError::Eval {
            source: EvalError::Timeout,
            ..
        }) => CallError::Timeout,
        other => other,
    }
}

/// How long [`Node::load_beam_bytes`] waits for the code server.
#[cfg(feature = "beam-core")]
const BEAM_LOAD_TIMEOUT: Duration = Duration::from_secs(5);

/// A load a Rust caller queued. Dropping it stops waiting for the answer.
#[cfg(feature = "beam-core")]
struct HostLoad {
    code: Arc<dreamvm_core_code::CodeServerShared>,
    view: Option<dreamvm_core_exec::CodeServerView>,
    key: dreamvm_core_code::CodeOpReceiptKey,
    module: Atom,
    mod_atom: u32,
}

#[cfg(feature = "beam-core")]
impl HostLoad {
    fn finish(&self, receipt: Option<dreamvm_core_code::CodeOpReceipt>) -> Result<Atom, EvalError> {
        let current_cs_ver = self.view.as_ref().map_or(0, |v| v.current().view_version());
        self.finish_with_view_version(receipt, current_cs_ver)
    }

    fn finish_with_view_version(
        &self,
        receipt: Option<dreamvm_core_code::CodeOpReceipt>,
        current_cs_ver: u64,
    ) -> Result<Atom, EvalError> {
        use dreamvm_core_code::CodeOpOutcome;
        let receipt = receipt.ok_or(EvalError::Timeout)?;
        if receipt.result.outcome == CodeOpOutcome::VmStopped {
            return Err(EvalError::VmStopped);
        }
        if receipt.key != self.key {
            return Err(raised_error("badfile"));
        }
        if receipt.result.module != self.mod_atom {
            return Err(raised_error("badfile"));
        }
        let reason = match receipt.result.outcome {
            CodeOpOutcome::Loaded => {
                if receipt.result.expected_gen.is_none()
                    || current_cs_ver < receipt.result.published_cs_ver
                {
                    return Err(raised_error("badfile"));
                }
                return Ok(self.module.clone());
            }
            CodeOpOutcome::VmStopped => unreachable!(),
            CodeOpOutcome::OnLoadFailed => "on_load_failure",
            CodeOpOutcome::OnLoadInProgress => "pending_on_load",
            CodeOpOutcome::NotPurged => "not_purged",
            CodeOpOutcome::Refused
            | CodeOpOutcome::Deleted
            | CodeOpOutcome::NotLoaded
            | CodeOpOutcome::PurgePrepared
            | CodeOpOutcome::Purged
            | CodeOpOutcome::NoOldCode
            | CodeOpOutcome::OnLoadPending
            | CodeOpOutcome::AlreadyLoaded => "badfile",
        };
        Err(raised_error(reason))
    }
}

#[cfg(feature = "beam-core")]
impl Drop for HostLoad {
    fn drop(&mut self) {
        self.code.discard_code_op_outcome(self.key);
    }
}

#[cfg(all(test, feature = "beam-core"))]
mod host_load_tests {
    use super::*;
    use dreamvm_core_code::{
        CodeOpKind, CodeOpOutcome, CodeOpReceipt, CodeOpReceiptKey, CodeOpResult, CodeServer,
    };

    fn test_key(op_id: u64) -> CodeOpReceiptKey {
        CodeOpReceiptKey {
            caller: CodeOpReceiptKey::RUST_CALLER,
            op_id,
            kind: CodeOpKind::LoadBinary,
        }
    }

    fn make_load(key: CodeOpReceiptKey, mod_atom: u32) -> std::mem::ManuallyDrop<HostLoad> {
        let shared = CodeServer::default().shared.clone();
        std::mem::ManuallyDrop::new(HostLoad {
            code: shared,
            view: None,
            key,
            module: Atom::known("test_module"),
            mod_atom,
        })
    }

    #[test]
    fn finish_accepts_matching_loaded_receipt() {
        let key = test_key(1);
        let load = make_load(key, 42);
        let receipt = CodeOpReceipt {
            key,
            result: CodeOpResult {
                module: 42,
                expected_gen: Some(1),
                published_cs_ver: 1,
                outcome: CodeOpOutcome::Loaded,
            },
        };
        assert!(load.finish_with_view_version(Some(receipt), 1).is_ok());
    }

    #[test]
    fn finish_rejects_stale_code_view() {
        let key = test_key(1);
        let load = make_load(key, 42);
        let receipt = CodeOpReceipt {
            key,
            result: CodeOpResult {
                module: 42,
                expected_gen: Some(1),
                published_cs_ver: 5,
                outcome: CodeOpOutcome::Loaded,
            },
        };
        assert!(load.finish_with_view_version(Some(receipt), 4).is_err());
    }

    #[test]
    fn finish_rejects_wrong_module() {
        let key = test_key(1);
        let load = make_load(key, 42);
        let receipt = CodeOpReceipt {
            key,
            result: CodeOpResult {
                module: 99,
                expected_gen: Some(1),
                published_cs_ver: 1,
                outcome: CodeOpOutcome::Loaded,
            },
        };
        assert!(load.finish_with_view_version(Some(receipt), 1).is_err());
    }

    #[test]
    fn finish_rejects_missing_expected_gen() {
        let key = test_key(1);
        let load = make_load(key, 42);
        let receipt = CodeOpReceipt {
            key,
            result: CodeOpResult {
                module: 42,
                expected_gen: None,
                published_cs_ver: 1,
                outcome: CodeOpOutcome::Loaded,
            },
        };
        assert!(load.finish_with_view_version(Some(receipt), 1).is_err());
    }

    #[test]
    fn finish_rejects_wrong_key() {
        let key = test_key(1);
        let load = make_load(key, 42);
        let wrong_key = test_key(2);
        let receipt = CodeOpReceipt {
            key: wrong_key,
            result: CodeOpResult {
                module: 42,
                expected_gen: Some(1),
                published_cs_ver: 1,
                outcome: CodeOpOutcome::Loaded,
            },
        };
        assert!(load.finish_with_view_version(Some(receipt), 1).is_err());
    }

    #[test]
    fn finish_rejects_timeout() {
        let key = test_key(1);
        let load = make_load(key, 42);
        assert!(load.finish_with_view_version(None, 1).is_err());
    }
}

#[cfg(feature = "beam-core")]
pub(crate) fn pin_atom_map_schema(
    atoms: &dreamvm_core_word::AtomTable,
    literals: &dreamvm_core_heap::literal_pool::LiteralPool,
    keys: &[Atom],
) -> Result<dreamvm_core_bif::AtomMapSchema, EvalError> {
    dreamvm_core_bif::AtomMapSchema::pin(atoms, literals, keys).map_err(|err| {
        raised_error(match err {
            dreamvm_core_bif::BifErr::BadArg => "badarg",
            _ => "system_limit",
        })
    })
}

/// `error:Reason`, as a BEAM function raises it.
#[cfg(feature = "beam-core")]
fn raised_error(reason: &'static str) -> EvalError {
    EvalError::Raised {
        class: ExceptionClass::Error,
        reason: OwnedTerm::from_atom(Atom::known(reason)),
        stacktrace: OwnedTerm::nil(),
    }
}

impl Node {
    /// Why `name` cannot be registered: its live owner, or OTP's `badarg` case.
    pub(crate) fn name_conflict(&self, name: &str) -> SpawnError {
        let inner = &self.core.inner;
        let owner = Atom::from_utf8(name.as_bytes()).ok().and_then(|atom| {
            let raw = inner.dir.whereis_name(inner.atoms.intern(name))?;
            let existing = if raw.as_port().is_some() {
                RegisteredNameOwner::Port(
                    dreamvm_core_word::erly_bridge::local_raw_word_to_erly_port(
                        raw,
                        &inner.node_atom,
                        inner.creation(),
                    )
                    .ok()?,
                )
            } else {
                RegisteredNameOwner::Pid(inner.raw_to_erly_pid(raw))
            };
            Some((atom, existing))
        });
        match owner {
            Some((name, existing)) => SpawnError::AlreadyStarted { name, existing },
            None => SpawnError::InvalidName {
                name: name.to_owned(),
            },
        }
    }

    /// Registers `name` for a reserved, not yet running `raw_pid`.
    fn register_reserved(&self, name: &str, raw_pid: RawWord) -> Result<(), SpawnError> {
        let inner = &self.core.inner;
        if name == "undefined" || Atom::from_utf8(name.as_bytes()).is_err() {
            return Err(SpawnError::InvalidName {
                name: name.to_owned(),
            });
        }
        if inner.dir.register_name(inner.atoms.intern(name), raw_pid) {
            Ok(())
        } else {
            Err(self.name_conflict(name))
        }
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn from_core(core: CoreNode, max_threads: usize, drain_timeout: Duration) -> Self {
        Self {
            core,
            max_threads,
            shutdown_track: Arc::new(VmShutdownTrack::new(drain_timeout)),
        }
    }

    /// Underlying [`CoreNode`].
    #[inline]
    #[must_use]
    pub(crate) const fn core(&self) -> &CoreNode {
        &self.core
    }

    /// The node's module search path, when it hosts BEAM code.
    #[cfg(feature = "beam-core")]
    #[doc(hidden)]
    #[must_use]
    pub fn code_path(&self) -> Option<&Arc<std::sync::RwLock<CodePath>>> {
        self.core.code_path()
    }

    /// Local [`NodeName`].
    #[inline]
    #[must_use]
    pub fn name(&self) -> &NodeName {
        self.core.name()
    }

    /// Returns the shared live slice-budget handle for this VM.
    #[inline]
    #[must_use]
    pub fn slice_budget_handle(&self) -> SliceBudgetHandle {
        self.core.slice_budget_handle()
    }

    /// Returns the active preemption slice policy for this VM.
    #[inline]
    #[must_use]
    pub fn slice_policy(&self) -> SlicePolicy {
        self.core.slice_policy()
    }

    /// Returns the preemptive slice reduction budget, or `None` when cooperative scheduling is active.
    #[inline]
    #[must_use]
    pub fn slice_reductions(&self) -> Option<std::num::NonZeroU32> {
        self.core.slice_reductions()
    }

    /// Dynamically updates the preemptive slice reduction budget for subsequent scheduler turns.
    ///
    /// # Errors
    ///
    /// Returns [`SlicePolicyError::VmStopped`] if the VM has already stopped, and
    /// [`SlicePolicyError::AttachedHost`] on a node attached to a VM whose
    /// schedulers another runtime owns.
    pub fn set_slice_reductions(&self, reds: std::num::NonZeroU32) -> Result<(), SlicePolicyError> {
        self.core.set_slice_reductions(reds)
    }

    /// Dynamically updates the scheduler preemption slice policy (`Preemptive(N)` or `Cooperative`).
    ///
    /// # Errors
    ///
    /// Returns [`SlicePolicyError::VmStopped`] if the VM has already stopped, and
    /// [`SlicePolicyError::AttachedHost`] on a node attached to a VM whose
    /// schedulers another runtime owns.
    pub fn set_slice_policy(&self, policy: SlicePolicy) -> Result<(), SlicePolicyError> {
        self.core.set_slice_policy(policy)
    }

    /// Calls `observer` each time `signal` reaches this process, until the
    /// returned [`SignalTrap`] is dropped.
    ///
    /// A trapped signal never takes its default action: SIGTERM no longer
    /// ends the process while the trap lives, so the observer acts in its
    /// place. The observer runs on the signal dispatcher thread and must return
    /// promptly.
    ///
    /// # Errors
    ///
    /// Returns [`TrapSignalError::NotOwner`] unless this VM was started with
    /// [`VmConfig::os_signals`], and [`TrapSignalError::Uncatchable`] for SIGSTOP.
    pub fn trap_signal(
        &self,
        signal: OsSignal,
        observer: impl Fn(OsSignal) + Send + Sync + 'static,
    ) -> Result<SignalTrap, TrapSignalError> {
        let owner = self
            .core
            .inner
            .os_signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let owner = owner.as_ref().ok_or(TrapSignalError::NotOwner)?;
        Ok(owner.trap(signal, move |signal, _| observer(signal))?)
    }

    /// [`Self::trap_signal`] as a stream of signals. Signals arriving while 64
    /// are unread are dropped.
    ///
    /// # Errors
    ///
    /// Returns [`TrapSignalError`] as [`Self::trap_signal`] does.
    #[cfg(feature = "tokio")]
    pub fn trap_signal_stream(&self, signal: OsSignal) -> Result<SignalStream, TrapSignalError> {
        let (tx, signals) = tokio::sync::mpsc::channel(64);
        let trap = self.trap_signal(signal, move |signal| {
            let _ = tx.try_send(signal);
        })?;
        Ok(SignalStream {
            signals,
            _trap: trap,
        })
    }

    /// `erlang:binary_to_atom(Name, utf8)`: interns `name` in this VM's atom table.
    ///
    /// # Errors
    ///
    /// Returns [`AtomInternError`] if the name is over 255 characters, the atom
    /// table is full, or the VM has stopped.
    pub fn intern_atom(&self, name: &str) -> Result<Atom, AtomInternError> {
        let atom = Atom::from_utf8(name.as_bytes()).map_err(|_| AtomInternError::NameTooLong)?;
        self.core.inner.intern_atom_checked(name)?;
        Ok(atom)
    }

    /// `erlang:make_ref()`: a reference unique on this node.
    ///
    /// # Errors
    ///
    /// Returns [`ReferenceMintError::VmStopped`] if the VM has stopped.
    ///
    /// # Panics
    ///
    /// Never: a three-word local reference is always valid.
    pub fn make_ref(&self) -> Result<Ref, ReferenceMintError> {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(ReferenceMintError::VmStopped);
        }
        let id = dreamvm_core_actor::alloc_kernel_ref_id();
        Ok(crate::core_host::homes::local_erl_ref(
            &inner.node_atom,
            inner.creation(),
            id,
        ))
    }

    /// Scopes `pid` to this node as a [`ProcessHandle`] for sends and calls.
    ///
    /// This only imports the address: it does not check that the process is
    /// alive, so a send to a gone pid is dropped as usual. Spawn APIs already
    /// return handles; this is for a pid that arrived in a message.
    ///
    /// # Errors
    ///
    /// Returns [`PidScopeError::NotLocal`] for a pid of another node or
    /// incarnation, or [`PidScopeError::VmStopped`].
    pub fn try_assume_pid_scope(&self, pid: &Pid) -> Result<ProcessHandle, PidScopeError> {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(PidScopeError::VmStopped);
        }
        let raw = erly_pid_to_local_raw_word(pid, inner.node_atom.as_str(), inner.creation())
            .ok_or_else(|| PidScopeError::NotLocal { pid: pid.clone() })?;
        Ok(ProcessHandle {
            core: self.core.handle_for_raw(raw),
            node: self.clone(),
        })
    }

    /// Resolves a locally registered process name.
    #[must_use]
    pub fn whereis(&self, name: &str) -> Option<ProcessHandle> {
        let core = self.core.whereis(name)?;
        Some(ProcessHandle {
            core,
            node: self.clone(),
        })
    }

    /// Returns the VM-scoped [`crate::grain_host::GrainHost`] coordinator (`feature = "grains"`).
    #[cfg(feature = "grains")]
    #[must_use]
    pub fn grain_host(&self) -> Arc<crate::grain_host::GrainHost> {
        crate::grain_host::GrainHost::get_or_init(&self.core)
    }

    /// Snapshots live virtual-actor metrics on this VM (`feature = "grains"`).
    #[cfg(feature = "grains")]
    #[must_use]
    pub fn grain_info(&self) -> crate::grain_host::GrainHostInfo {
        self.grain_host().info()
    }

    /// Registers a VM-scoped typed capability accessible inside any grain on this VM via
    /// [`crate::grain_host::GrainCtx::extension`] or [`crate::grain_host::SyncGrainCtx::extension`]
    /// (`feature = "grains"`).
    #[cfg(feature = "grains")]
    pub fn insert_grain_extension<T: Send + Sync + 'static>(&self, value: Arc<T>) {
        self.grain_host().insert_extension(value);
    }

    /// Evicts an active grain instance and purges its stored state/reminders while advancing its
    /// monotonic fencing epoch (`features = ["grains", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] if `G::GRAIN_TYPE` is invalid or storage
    /// fails, or `GrainError::HandoffFailed` if the active instance does not confirm it
    /// stopped within the timeout; storage is then left as it was.
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub async fn evict_and_purge_grain<G: crate::grain_host::GrainSpec>(
        &self,
        id: &<G::Key as crate::grain_host::GrainId>::Ref<'_>,
        timeout: Duration,
    ) -> Result<bool, crate::grain_host::GrainError> {
        let owned = <G::Key as crate::grain_host::GrainId>::from_lookup(id);
        let id_bytes = <G::Key as crate::grain_host::GrainId>::encode_grain_id(&owned);
        let key = crate::grain_host::GrainKey::from_type_str(G::GRAIN_TYPE, id_bytes)
            .map_err(|e| crate::grain_host::GrainError::InvalidKey(e.to_string()))?;
        self.grain_host().evict_and_purge_grain(&key, timeout).await
    }

    /// Registers a synchronous [`crate::grain_host::SyncGrainSpec`] backed by `store`
    /// (`feature = "grains"`, zero `tokio` required).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] if `G::GRAIN_TYPE` is invalid or already
    /// registered as another kind of grain, or reminder rehydration fails.
    #[cfg(feature = "grains")]
    pub fn register_sync_grain<G: crate::grain_host::SyncGrainSpec>(
        &self,
        store: Arc<dyn crate::grain_host::GrainStorageAdapter>,
    ) -> Result<(), crate::grain_host::GrainError> {
        self.grain_host().register_sync_grain::<G>(store)
    }

    /// Registers a synchronous [`crate::grain_host::SyncGrainSpec`] with per-registration
    /// typed configuration (`feature = "grains"`).
    ///
    /// # Errors
    ///
    /// Same as [`Self::register_sync_grain`].
    #[cfg(feature = "grains")]
    pub fn register_sync_grain_with<
        G: crate::grain_host::SyncGrainSpec,
        C: Send + Sync + 'static,
    >(
        &self,
        store: Arc<dyn crate::grain_host::GrainStorageAdapter>,
        config: C,
    ) -> Result<(), crate::grain_host::GrainError> {
        self.grain_host()
            .register_sync_grain_with::<G, C>(store, config)
    }

    /// Returns a typed [`crate::grain_host::SyncGrainRef`] for `id` (`feature = "grains"`).
    ///
    /// # Panics
    ///
    /// Enforces OTP's 255-character atom cap on `G::GRAIN_TYPE` at compile
    /// time, conservatively measured as 255 bytes. Cannot panic at runtime for
    /// any accepted `GRAIN_TYPE`.
    #[cfg(feature = "grains")]
    #[must_use]
    pub fn sync_grain<G: crate::grain_host::SyncGrainSpec>(
        &self,
        id: &<G::Key as crate::grain_host::GrainId>::Ref<'_>,
    ) -> crate::grain_host::SyncGrainRef<G> {
        const {
            assert!(
                G::GRAIN_TYPE.len() <= 255,
                "SyncGrainSpec::GRAIN_TYPE must fit within the 255-character BEAM atom cap (conservatively checked as 255 bytes)"
            );
        }
        self.grain_host()
            .sync_grain::<G>(id)
            .expect("SyncGrainSpec::GRAIN_TYPE must be a valid atom within the character cap")
    }

    /// Registers an asynchronous [`crate::grain_host::GrainSpec`] backed by `store`
    /// (`features = ["grains", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] if `G::GRAIN_TYPE` is invalid or already
    /// registered as another kind of grain, or reminder rehydration fails.
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub fn register_grain<G: crate::grain_host::GrainSpec>(
        &self,
        store: Arc<dyn crate::grain_host::GrainStorageAdapter>,
    ) -> Result<(), crate::grain_host::GrainError> {
        self.grain_host().register_grain::<G>(store)
    }

    /// Registers an asynchronous [`crate::grain_host::GrainSpec`] with per-registration
    /// typed configuration (`features = ["grains", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Same as [`Self::register_grain`].
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub fn register_grain_with<G: crate::grain_host::GrainSpec, C: Send + Sync + 'static>(
        &self,
        store: Arc<dyn crate::grain_host::GrainStorageAdapter>,
        config: C,
    ) -> Result<(), crate::grain_host::GrainError> {
        self.grain_host().register_grain_with::<G, C>(store, config)
    }

    /// Registers an asynchronous [`crate::grain_host::GrainSpec`] backed by a fresh
    /// [`crate::grain_host::InMemoryGrainStore`] (`features = ["grains", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] if `G::GRAIN_TYPE` is invalid.
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub fn register_grain_in_memory<G: crate::grain_host::GrainSpec>(
        &self,
    ) -> Result<Arc<crate::grain_host::InMemoryGrainStore>, crate::grain_host::GrainError> {
        let store = Arc::new(crate::grain_host::InMemoryGrainStore::new());
        self.register_grain::<G>(
            Arc::clone(&store) as Arc<dyn crate::grain_host::GrainStorageAdapter>
        )?;
        Ok(store)
    }

    /// Returns a location-transparent [`crate::grain_host::GrainRef`] for `id`
    /// (`features = ["grains", "tokio"]`).
    ///
    /// # Panics
    ///
    /// Enforces OTP's 255-character atom cap on `G::GRAIN_TYPE` at compile
    /// time, conservatively measured as 255 bytes. Cannot panic at runtime for
    /// any accepted `GRAIN_TYPE`.
    #[cfg(all(feature = "grains", feature = "tokio"))]
    #[must_use]
    pub fn grain<G: crate::grain_host::GrainSpec>(
        &self,
        id: &<G::Key as crate::grain_host::GrainId>::Ref<'_>,
    ) -> crate::grain_host::GrainRef<G> {
        const {
            assert!(
                G::GRAIN_TYPE.len() <= 255,
                "GrainSpec::GRAIN_TYPE must fit within the 255-character BEAM atom cap (conservatively checked as 255 bytes)"
            );
        }
        self.grain_host()
            .grain::<G>(id)
            .expect("GrainSpec::GRAIN_TYPE must be a valid atom within the character cap")
    }

    /// Calls a dynamically-typed or BEAM-implemented (`dreamvm_grain` / `DreamVM.Grain`) grain
    /// by `(grain_type, id)` (`features = ["grains", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] on invalid key, codec error, or target failure.
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub async fn call_dynamic_grain<K, Req, Resp>(
        &self,
        grain_type: &str,
        id: &K::Ref<'_>,
        req: &Req,
    ) -> Result<Resp, crate::grain_host::GrainError>
    where
        K: crate::grain_host::GrainId,
        Req: crate::grain_host::GrainCodec,
        Resp: crate::grain_host::GrainCodec,
    {
        self.grain_host()
            .call_dynamic_grain::<K, Req, Resp>(grain_type, id, req)
            .await
    }

    /// Synchronous blocking twin of [`Self::call_dynamic_grain`]
    /// (`features = ["grains", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] on invalid key, codec error, timeout, or target failure.
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub fn call_dynamic_grain_blocking<K, Req, Resp>(
        &self,
        grain_type: &str,
        id: &K::Ref<'_>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, crate::grain_host::GrainError>
    where
        K: crate::grain_host::GrainId,
        Req: crate::grain_host::GrainCodec,
        Resp: crate::grain_host::GrainCodec,
    {
        self.grain_host()
            .call_dynamic_grain_blocking::<K, Req, Resp>(grain_type, id, req, timeout)
    }

    /// Sends a fire-and-forget cast to a dynamically-typed or BEAM-implemented grain
    /// (`features = ["grains", "tokio"]`).
    ///
    /// `Ok(())` means the cast was submitted for delivery — admitted by a
    /// resident, buffered behind an in-flight handoff, or handed to a cold
    /// activation — not that the grain has processed it. Routing is immediate:
    /// a cold clustered cast can fail its consistency-lease turn admission
    /// with [`crate::grain_host::GrainError::LeaseExpired`], and a synchronous
    /// local activation can fail with its own error before the cast is queued.
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] on invalid key or codec error, and
    /// [`crate::grain_host::GrainError::GrainNotFound`] if no live activation accepts the cast.
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub fn cast_dynamic_grain<K, Msg>(
        &self,
        grain_type: &str,
        id: &K::Ref<'_>,
        msg: &Msg,
    ) -> Result<(), crate::grain_host::GrainError>
    where
        K: crate::grain_host::GrainId,
        Msg: crate::grain_host::GrainCodec,
    {
        self.grain_host()
            .cast_dynamic_grain::<K, Msg>(grain_type, id, msg)
    }

    /// Force passivation of `key` and return the barrier outcome
    /// (`feature = "grains"`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError::CallTimedOut`] if passivation does not
    /// complete within `timeout`.
    #[cfg(feature = "grains")]
    pub fn passivate_grain_barrier_blocking(
        &self,
        key: &crate::grain_host::GrainKey,
        timeout: Duration,
    ) -> Result<crate::grain_host::PassivationOutcome, crate::grain_host::GrainError> {
        self.grain_host()
            .passivate_grain_barrier_blocking(key, timeout)
    }

    /// Force passivation of `key` and return the barrier outcome
    /// (`features = ["grains", "tokio"]`).
    ///
    /// # Errors
    ///
    /// Same as [`Self::passivate_grain_barrier_blocking`].
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub async fn passivate_grain_barrier(
        &self,
        key: &crate::grain_host::GrainKey,
        timeout: Duration,
    ) -> Result<crate::grain_host::PassivationOutcome, crate::grain_host::GrainError> {
        self.grain_host()
            .passivate_grain_barrier(key, timeout)
            .await
    }

    /// Force immediate passivation of all idle grains, blocking until they
    /// complete or `timeout` elapses (`feature = "grains"`).
    #[cfg(feature = "grains")]
    pub fn sweep_idle_grains_now(&self, timeout: Duration) -> crate::grain_host::SweepOutcome {
        self.grain_host().sweep_idle_grains_now(timeout)
    }

    /// Async sweep of all idle grains (`features = ["grains", "tokio"]`).
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub async fn sweep_idle_grains_now_async(
        &self,
        timeout: Duration,
    ) -> crate::grain_host::SweepOutcome {
        self.grain_host().sweep_idle_grains_now_async(timeout).await
    }

    /// Observe the passivation of `key` without triggering it, blocking until
    /// it reaches a terminal state or `timeout` elapses (`feature = "grains"`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError::CallTimedOut`] if `timeout` elapses.
    #[cfg(feature = "grains")]
    pub fn await_grain_passivation(
        &self,
        key: &crate::grain_host::GrainKey,
        timeout: Duration,
    ) -> Result<crate::grain_host::PassivationOutcome, crate::grain_host::GrainError> {
        self.grain_host().await_passivation_blocking(key, timeout)
    }

    /// Evict and purge a grain's storage synchronously (`feature = "grains"`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] on invalid key, timeout, or storage failure.
    #[cfg(feature = "grains")]
    pub fn evict_and_purge_grain_blocking(
        &self,
        key: &crate::grain_host::GrainKey,
        timeout: Duration,
    ) -> Result<bool, crate::grain_host::GrainError> {
        crate::blocking::run(|| {
            self.grain_host()
                .evict_and_purge_grain_blocking(key, timeout)
        })
    }

    /// Attaches a distributed [`dreamvm_cluster::CoreDreamNode`] to this VM's [`crate::grain_host::GrainHost`].
    ///
    /// Prefer [`crate::embedded_node::NamedVm::enable_cluster_grains`] on the high-level SDK surface.
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] if `core_node` belongs to a different VM or
    /// spawning the cluster grain endpoint fails.
    #[doc(hidden)]
    #[cfg(all(feature = "grains", feature = "cluster"))]
    pub async fn enable_grain_cluster(
        &self,
        core_node: Arc<dreamvm_cluster::CoreDreamNode>,
        configured_voters: impl IntoIterator<Item = NodeName>,
    ) -> Result<
        Arc<dreamvm_cluster::grain_dist::ClusterGrainCoordinator>,
        crate::grain_host::GrainError,
    > {
        if !Arc::ptr_eq(core_node.dir(), &self.core.inner.dir)
            || !Arc::ptr_eq(core_node.atoms(), &self.core.inner.atoms)
        {
            return Err(crate::grain_host::GrainError::InvalidKey(
                "CoreDreamNode belongs to a different VM instance".to_owned(),
            ));
        }
        self.grain_host()
            .enable_cluster_routing(self, core_node, configured_voters)
            .await
    }

    /// Reads the `OriginAlloc` [`MemoryStats`] of the whole host process.
    ///
    /// The counters are shared by every VM in the process, so they are not
    /// one VM's usage, and they cover only the tracked categories above;
    /// all other host-process memory is not counted.
    ///
    /// # Errors
    ///
    /// Returns [`IntrospectionError::VmStopped`] if the VM has stopped.
    pub fn memory_stats_blocking(&self) -> Result<MemoryStats, IntrospectionError> {
        if self.core.inner.stopped.load(Ordering::Acquire) {
            return Err(IntrospectionError::VmStopped);
        }
        Ok(MemoryStats {
            processes_bytes: Processes::live_bytes(),
            processes_peak_bytes: Processes::peak_bytes(),
            binary_bytes: Binary::live_bytes(),
            binary_peak_bytes: Binary::peak_bytes(),
            code_bytes: Code::live_bytes(),
            code_peak_bytes: Code::peak_bytes(),
            ets_bytes: Ets::live_bytes(),
            ets_peak_bytes: Ets::peak_bytes(),
        })
    }

    /// Async twin of [`Self::memory_stats_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`IntrospectionError::VmStopped`] if the VM has stopped.
    pub async fn memory_stats(&self) -> Result<MemoryStats, IntrospectionError> {
        self.memory_stats_blocking()
    }

    /// Classifies a mailbox message into a [`Delivery`].
    fn classify<T>(&self, det: &DetachedTerm) -> Delivery<T>
    where
        T: for<'a> BeamDecode<'a>,
    {
        let n = &self.core.inner;
        match detached_term_to_slab(det) {
            Ok(slab) => classify_delivery_slab(
                slab,
                n.vm_id,
                &n.atoms,
                Some(&n.resources),
                Some(&n.nodes),
                &n.node_atom,
                n.creation(),
            ),
            Err(_) => Delivery::Unreadable,
        }
    }

    /// The distribution route for a `{Name, Node}` destination whose node is
    /// not this VM, or `None` for every other destination shape.
    fn remote_name_route(
        inner: &CoreNodeInner,
        to: &NodeDest,
    ) -> Result<Option<SendRoute>, SendError> {
        if let Some((name, node)) = to.as_name_on_node()
            && node.as_atom() != &inner.node_atom
        {
            return inner
                .remote_route(RemoteDest::Name {
                    name: name.clone(),
                    node: node.clone(),
                })
                .map(Some);
        }
        Ok(None)
    }

    /// Where a send to `to` goes: a `global`/`via` lookup gets
    /// [`RESOLVE_TIMEOUT`], and a name on another node goes through distribution.
    fn send_route(&self, to: impl IntoNodeDest) -> Result<SendRoute, SendError> {
        let to = to.into_node_dest()?;
        let inner = &self.core.inner;
        if let Some(route) = Self::remote_name_route(inner, &to)? {
            return Ok(route);
        }
        inner.send_route(&to.resolve(self, RESOLVE_TIMEOUT)?)
    }

    /// `erlang:send(To, Msg)`: a message to a dead pid is dropped, as in OTP.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] for an unregistered name, an unresolved or
    /// foreign destination, an unencodable message, or a stopped VM.
    pub fn send_blocking<M: BeamEncode>(
        &self,
        to: impl IntoNodeDest,
        msg: M,
    ) -> Result<(), SendError> {
        crate::blocking::run(|| self.core.send_routed(self.send_route(to)?, &msg))
    }

    /// Async [`Self::send_blocking`].
    ///
    /// Local, process-handle, and `{Name, Node}` destinations execute inline
    /// without `spawn_blocking`, allowing borrowed messages (`&M`).
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] as [`Self::send_blocking`] does.
    pub async fn send<M: BeamEncode>(
        &self,
        to: impl IntoNodeDest,
        msg: M,
    ) -> Result<(), SendError> {
        let to = to.into_node_dest()?;
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        if let Some(route) = Self::remote_name_route(inner, &to)? {
            return self.core.send_routed(route, &msg);
        }
        if let Some(direct) = to.resolve_direct(self) {
            let route = inner.send_route(&direct?)?;
            return self.core.send_routed(route, &msg);
        }
        // `global` / `via` destination: encode and drop `msg` before `.await` so
        // the returned future stays `Send` even when `M` is a borrowed reference.
        let payload = {
            let res = inner.encode_detached(&msg);
            drop(msg);
            res
        };
        let dest = to.resolve_async(self, RESOLVE_TIMEOUT).await?;
        let route = inner.send_route(&dest)?;
        inner.deliver(
            RawWord::nil(),
            route,
            || payload.map_err(SendError::Encode),
            |target, det| inner.send_detached(crate::core_host::homes::local_pid(target), det),
        )
    }

    /// `gen_server:cast(To, Msg)`: sends `{'$gen_cast', Msg}`.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] as [`Self::send_blocking`] does.
    pub fn cast_blocking<M: BeamEncode>(
        &self,
        to: impl IntoNodeDest,
        msg: M,
    ) -> Result<(), SendError> {
        crate::blocking::run(|| self.core.cast_routed(self.send_route(to)?, &msg))
    }

    /// Async [`Self::cast_blocking`].
    ///
    /// Local, process-handle, and `{Name, Node}` destinations execute inline
    /// without `spawn_blocking`, allowing borrowed messages (`&M`).
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] as [`Self::send_blocking`] does.
    pub async fn cast<M: BeamEncode>(
        &self,
        to: impl IntoNodeDest,
        msg: M,
    ) -> Result<(), SendError> {
        let to = to.into_node_dest()?;
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        if let Some(route) = Self::remote_name_route(inner, &to)? {
            return self.core.cast_routed(route, &msg);
        }
        if let Some(direct) = to.resolve_direct(self) {
            let route = inner.send_route(&direct?)?;
            return self.core.cast_routed(route, &msg);
        }
        let payload = {
            let res = (|| -> Result<DetachedTerm, CoreEncodeError> {
                let mut temp = RegionOwner::with_capacity(16, 8);
                let msg_w = inner.encode_on(&msg, &mut temp)?;
                let cast_atom = inner.atoms.intern("$gen_cast");
                temp.reserve_young(3);
                let idx = temp.young_top;
                temp.young[idx] = RawWord::tuple_header(2);
                temp.young[idx + 1] = RawWord::atom(cast_atom);
                temp.young[idx + 2] = msg_w;
                temp.young_top = idx + 3;
                let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
                Ok(DetachedTerm::from_owner(&mut temp, tup))
            })();
            drop(msg);
            res
        };
        let dest = to.resolve_async(self, RESOLVE_TIMEOUT).await?;
        let route = inner.send_route(&dest)?;
        inner.deliver(
            RawWord::nil(),
            route,
            || payload.map_err(SendError::Encode),
            |target, det| inner.send_detached(crate::core_host::homes::local_pid(target), det),
        )
    }

    /// Replies to a deferred or manual [`ReplyTo`] handle.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] if the reply cannot be encoded or the VM stopped.
    /// As with `gen_server:reply/2`, a reply to a caller that has exited is
    /// dropped.
    pub fn reply<R: BeamEncode>(&self, to: ReplyTo, reply: R) -> Result<(), SendError> {
        let inner = &self.core.inner;
        if to.vm_id != inner.vm_id {
            return Err(SendError::ForeignReplyHandle);
        }
        if inner.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        let mut temp = RegionOwner::with_capacity(32, 8);
        let reply = inner
            .encode_on(&reply, &mut temp)
            .map_err(SendError::Encode)?;
        let message = CoreNodeInner::reply_message(&mut temp, &to, reply);
        match inner.reply_route(&to) {
            None => Ok(()),
            Some(ReplyRoute::Alias(alias)) => {
                let _ = inner.dir.send_alias_reply(RawWord::nil(), alias, message);
                Ok(())
            }
            Some(ReplyRoute::ExternalAlias) => {
                inner.send_external_alias_reply(RawWord::nil(), &message);
                Ok(())
            }
            Some(ReplyRoute::Process(route)) => inner.deliver(
                RawWord::nil(),
                route,
                || Ok(message),
                |to, message| {
                    self.core
                        .send_raw_detached(crate::core_host::homes::local_pid(to), message)
                },
            ),
        }
    }

    /// `gen_server:call(To, Req, Timeout)`. One deadline covers resolving
    /// `to`, delivering the request, and the reply.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`]: [`CallError::ServerDown`] with the server's exit
    /// reason (`noproc` when absent), a timeout, a resolution or destination
    /// failure, or a codec failure.
    pub fn call_blocking<R: Request>(
        &self,
        to: impl IntoNodeDest,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        self.check_call_start(deadline)?;
        let to = to.into_node_dest()?;
        crate::blocking::run(|| self.call_dest(&to, &req, deadline))
    }

    /// Refuses a call before it resolves, encodes or starts anything, once the
    /// VM has stopped or `deadline` has passed.
    fn check_call_start(&self, deadline: Instant) -> Result<(), CallError> {
        if self.core.inner.stopped.load(Ordering::Acquire) {
            return Err(CallError::VmStopped);
        }
        if Instant::now() >= deadline {
            return Err(CallError::Timeout);
        }
        Ok(())
    }

    /// Resolves `to` and calls it, all by `deadline`.
    fn call_dest<R: Request>(
        &self,
        to: &NodeDest,
        req: &R,
        deadline: Instant,
    ) -> Result<R::Reply, CallError> {
        self.check_call_start(deadline)?;
        let left = deadline.saturating_duration_since(Instant::now());
        let dest = to.resolve(self, left).map_err(call_resolve_error)?;
        self.core.call_blocking_until(&dest, req, deadline)
    }

    /// Async [`Self::call_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] as [`Self::call_blocking`] does.
    pub async fn call<R>(
        &self,
        to: impl IntoNodeDest,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, CallError>
    where
        R: Request,
    {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        self.check_call_start(deadline)?;
        let to = to.into_node_dest()?;
        let inner = &self.core.inner;
        let req_res = {
            let encoded = inner.encode_detached(&req);
            drop(req);
            encoded
        };
        let left = deadline.saturating_duration_since(Instant::now());
        let dest = to
            .resolve_async(self, left)
            .await
            .map_err(call_resolve_error)?;
        let req_payload = req_res.map_err(CallError::Encode)?;
        let det = self
            .core
            .call_raw_async_until(dest, req_payload, deadline)
            .await?;
        inner
            .decode_detached(&det)
            .map_err(|e| CallError::decode(inner.owned_term(&det), e))
    }

    /// The outcomes of calls [`Self::check_call_start`] refused.
    fn refuse_calls<T>(&self, dests: Vec<NodeDest>, deadline: Instant) -> Vec<MultiCallOutcome<T>> {
        dests
            .into_iter()
            .map(|destination| MultiCallOutcome {
                destination,
                result: self.check_call_start(deadline).and(Err(CallError::Timeout)),
            })
            .collect()
    }

    /// Calls every destination concurrently under one shared deadline and
    /// returns one outcome per destination, in input order.
    ///
    /// Unlike `gen_server:multi_call/4`, which takes one name on many nodes,
    /// each destination here is independent; a failure affects only its own
    /// outcome. Each outcome names its [`NodeDest`], so the destinations are
    /// given as `NodeDest` values.
    ///
    /// # Panics
    ///
    /// A panic while decoding one destination's reply into `R::Reply`
    /// propagates to the caller once every call has finished.
    pub fn multi_call_blocking<R>(
        &self,
        dests: impl IntoIterator<Item = NodeDest>,
        req: R,
        timeout: Duration,
    ) -> Vec<MultiCallOutcome<R::Reply>>
    where
        R: Request + Sync,
        R::Reply: Send,
    {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let dests: Vec<NodeDest> = dests.into_iter().collect();
        if self.check_call_start(deadline).is_err() {
            return self.refuse_calls(dests, deadline);
        }
        let results: Vec<_> = crate::blocking::run(|| {
            std::thread::scope(|scope| {
                let calls: Vec<_> = dests
                    .iter()
                    .map(|dest| {
                        let req = &req;
                        scope.spawn(move || self.call_dest(dest, req, deadline))
                    })
                    .collect();
                calls
                    .into_iter()
                    .map(|call| {
                        call.join()
                            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                    })
                    .collect()
            })
        });
        dests
            .into_iter()
            .zip(results)
            .map(|(destination, result)| MultiCallOutcome {
                destination,
                result,
            })
            .collect()
    }

    /// Async [`Self::multi_call_blocking`].
    pub async fn multi_call<R>(
        &self,
        dests: impl IntoIterator<Item = NodeDest>,
        req: R,
        timeout: Duration,
    ) -> Vec<MultiCallOutcome<R::Reply>>
    where
        R: Request,
    {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let dests: Vec<NodeDest> = dests.into_iter().collect();
        if dests.is_empty() || self.check_call_start(deadline).is_err() {
            return self.refuse_calls(dests, deadline);
        }
        let inner = &self.core.inner;
        let req_encoded = {
            let encoded = inner.encode_detached(&req);
            drop(req);
            encoded
        };
        // Encoding may have used up the budget.
        if self.check_call_start(deadline).is_err() {
            return self.refuse_calls(dests, deadline);
        }
        #[cfg(feature = "tokio")]
        {
            let mut receivers = Vec::with_capacity(dests.len());
            for dest in &dests {
                let (mut tx, rx) =
                    tokio::sync::oneshot::channel::<Result<DetachedTerm, CallError>>();
                let node = self.clone();
                let dest = dest.clone();
                let req_res = req_encoded.clone();
                inner.tokio.spawn(async move {
                    let fut = async {
                        if node.core.inner.stopped.load(Ordering::Acquire) {
                            return Err(CallError::VmStopped);
                        }
                        let rem = deadline.saturating_duration_since(Instant::now());
                        let resolved = dest
                            .resolve_async(&node, rem)
                            .await
                            .map_err(call_resolve_error)?;
                        let payload = req_res.map_err(CallError::Encode)?;
                        node.core
                            .call_raw_async_until(resolved, payload, deadline)
                            .await
                    };
                    tokio::select! {
                        biased;
                        out = fut => { let _ = tx.send(out); }
                        () = tx.closed() => {}
                    }
                });
                receivers.push(rx);
            }
            let mut outcomes = Vec::with_capacity(dests.len());
            for (destination, rx) in dests.into_iter().zip(receivers) {
                let result = match rx.await {
                    Ok(Ok(det)) => inner
                        .decode_detached(&det)
                        .map_err(|e| CallError::decode(inner.owned_term(&det), e)),
                    Ok(Err(err)) => Err(err),
                    Err(err) => Err(CallError::WorkerUnavailable(err.to_string())),
                };
                outcomes.push(MultiCallOutcome {
                    destination,
                    result,
                });
            }
            outcomes
        }
        #[cfg(not(feature = "tokio"))]
        {
            let mut receivers = Vec::with_capacity(dests.len());
            for dest in &dests {
                let node = self.clone();
                let dest = dest.clone();
                let req_res = req_encoded.clone();
                // Every destination's call starts before the first is awaited.
                let rx = crate::oneshot::spawn_blocking_started(move || {
                    if node.core.inner.stopped.load(Ordering::Acquire) {
                        return Err(CallError::VmStopped);
                    }
                    let rem = deadline.saturating_duration_since(Instant::now());
                    let resolved = dest.resolve(&node, rem).map_err(call_resolve_error)?;
                    let payload = req_res.map_err(CallError::Encode)?;
                    crate::core_host::homes::block_on_host_thread(
                        node.core.call_raw_async_until(resolved, payload, deadline),
                        Some(deadline),
                    )
                });
                receivers.push(rx);
            }
            let mut outcomes = Vec::with_capacity(dests.len());
            for (destination, rx_res) in dests.into_iter().zip(receivers) {
                let result = match rx_res {
                    Err(err) => Err(CallError::from_spawn_blocking(err)),
                    Ok(rx) => match rx.await {
                        Ok(Ok(det)) => inner
                            .decode_detached(&det)
                            .map_err(|e| CallError::decode(inner.owned_term(&det), e)),
                        Ok(Err(err)) => Err(err),
                        Err(_) => Err(CallError::from_spawn_blocking(
                            crate::oneshot::SpawnBlockingError::Panicked,
                        )),
                    },
                };
                outcomes.push(MultiCallOutcome {
                    destination,
                    result,
                });
            }
            outcomes
        }
    }

    /// Runs `body` as a real process on the caller's executor and returns its
    /// value.
    ///
    /// The body gets an [`AsyncCtx`] with its own pid, mailbox, process
    /// dictionary, and resource owner. It need not be `Send` or `'static`: it
    /// may borrow locals and hold `Rc` values, because the caller's task polls
    /// it directly. The process exits `normal` when the body returns, and is
    /// killed when the body panics or the returned future is dropped first.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessScopeError::Spawn`] when the process cannot start,
    /// [`ProcessScopeError::Closed`] when it ends before the body returns, and
    /// [`ProcessScopeError::Panicked`] when the body panics.
    pub async fn with_process<F, R>(&self, body: F) -> Result<R, ProcessScopeError>
    where
        F: AsyncFnOnce(&mut AsyncCtx) -> R,
    {
        let node = self.clone();
        self.core
            .with_process(async move |inner| {
                let mut ctx = AsyncCtx {
                    inner: inner.clone(),
                    node,
                    init_gate: InitGate::noop(),
                };
                body(&mut ctx).await
            })
            .await
            .map_err(|end| match end {
                CoreScopeError::Spawn(err) => ProcessScopeError::Spawn(self.map_spawn_error(err)),
                CoreScopeError::Closed => ProcessScopeError::Closed,
                CoreScopeError::Panicked(payload) => {
                    ProcessScopeError::Panicked(panic_message(payload))
                }
            })
    }

    fn map_spawn_error(&self, err: CoreSpawnError) -> SpawnError {
        match err {
            CoreSpawnError::VmStopped => SpawnError::VmStopped,
            CoreSpawnError::NameRegistrationFailed(name) => self.name_conflict(&name),
            CoreSpawnError::ProcessLimitReached => SpawnError::ProcessLimitReached,
            CoreSpawnError::ThreadPoolExhausted => SpawnError::ThreadPoolSaturated {
                ceiling: self.max_threads,
            },
            CoreSpawnError::ThreadSpawnFailed { kind, message } => {
                SpawnError::ThreadSpawnFailed { kind, message }
            }
            CoreSpawnError::InitFailed(reason) => SpawnError::InitFailed {
                reason: init_failure_reason(self, &reason),
            },
        }
    }

    fn spawn_process_inner<H>(&self, spec: ProcessSpec<H>) -> Result<ProcessHandle, SpawnError> {
        self.spawn_process_waiting(spec, &mut ReadyWait::Thread)
    }

    /// Spawns `spec` and awaits its readiness through `wait`.
    /// Waits for a starting process's readiness answer. A failed start kills
    /// the process; one still alive when the settle wait ends goes to the
    /// shutdown ledger, so VM stop retires it.
    fn settle_readiness(
        &self,
        raw_pid: RawWord,
        init_rx: &mpsc::Receiver<InitResult>,
        budget: Duration,
        wait: &mut ReadyWait<'_, '_>,
    ) -> Result<(), SpawnError> {
        let failure = match wait.recv(init_rx, Some(budget)) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(exit)) => {
                let reason = if let Some(detail) = exit.shutdown_detail() {
                    let inner = &self.core.inner;
                    let detached = crate::core_host::homes::encode_exit_reason(
                        &inner.atoms,
                        &exit.reason_atom,
                        Some(detail),
                    );
                    inner
                        .decode_detached(&detached)
                        .unwrap_or_else(|_| OwnedTerm::from_atom(Atom::known("badarg")))
                } else {
                    Atom::from_utf8(exit.reason_atom.as_bytes()).map_or_else(
                        |_| init_failure_reason(self, &exit.reason_atom),
                        OwnedTerm::from_atom,
                    )
                };
                SpawnError::InitFailed { reason }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => SpawnError::InitTimeout { timeout: budget },
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if self.core.inner.stopped.load(Ordering::Acquire) {
                    return Err(SpawnError::VmStopped);
                }
                // The readiness answer was dropped unsent: the body ended
                // before it could report, so no ready process exists.
                SpawnError::InitFailed {
                    reason: OwnedTerm::from_atom(Atom::known("noproc")),
                }
            }
        };
        let _ = self.core.exit_raw(raw_pid, "kill");
        let settle_dl = Instant::now() + Duration::from_millis(200);
        while self.core.is_alive_raw(raw_pid) && Instant::now() < settle_dl {
            wait.pause(Duration::from_micros(100));
        }
        if self.core.is_alive_raw(raw_pid) {
            self.shutdown_track.record_standalone(raw_pid);
        }
        Err(failure)
    }

    fn spawn_process_waiting<H>(
        &self,
        spec: ProcessSpec<H>,
        wait: &mut ReadyWait<'_, '_>,
    ) -> Result<ProcessHandle, SpawnError> {
        let (init_gate, init_rx) = InitGate::new(wait.waker(self));
        let (core_spec, wait_init, init_timeout) = spec.into_core_spec(self.clone(), init_gate)?;
        let core = self
            .core
            .spawn_process(core_spec)
            .map_err(|e| self.map_spawn_error(e))?;
        let raw_pid = core.raw_pid();

        if wait_init {
            let budget = init_timeout.unwrap_or(Duration::from_secs(5));
            self.settle_readiness(raw_pid, &init_rx, budget, wait)?;
        }

        self.shutdown_track.record_standalone(raw_pid);
        Ok(ProcessHandle {
            core,
            node: self.clone(),
        })
    }

    /// Spawns a [`ProcessSpec`] synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if admission, initialization, or name registration fails.
    pub fn spawn_process_blocking<H>(
        &self,
        spec: ProcessSpec<H>,
    ) -> Result<ProcessHandle, SpawnError> {
        crate::blocking::run(|| self.spawn_process_inner(spec))
    }

    /// Spawns a [`ProcessSpec`] asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if admission, initialization, or name registration fails.
    pub async fn spawn_process<H>(&self, spec: ProcessSpec<H>) -> Result<ProcessHandle, SpawnError>
    where
        H: ProcessHome,
    {
        let node = self.clone();
        crate::oneshot::spawn_blocking_async(move || node.spawn_process_inner(spec))
            .await
            .map_err(SpawnError::from_spawn_blocking)?
    }

    fn spawn_process_monitored_inner<H>(
        &self,
        spec: ProcessSpec<H>,
    ) -> Result<(ProcessHandle, BirthMonitorReceipt), SpawnError> {
        let mut wait = ReadyWait::Thread;
        let (init_gate, init_rx) = InitGate::new(wait.waker(self));
        let (core_spec, wait_init, init_timeout) = spec.into_core_spec(self.clone(), init_gate)?;
        let (core, core_receipt) = self
            .core
            .spawn_process_monitored(core_spec)
            .map_err(|e| self.map_spawn_error(e))?;
        let raw_pid = core.raw_pid();
        let receipt = BirthMonitorReceipt { core: core_receipt };

        if wait_init {
            let budget = init_timeout.unwrap_or(Duration::from_secs(5));
            self.settle_readiness(raw_pid, &init_rx, budget, &mut wait)?;
        }

        self.shutdown_track.record_standalone(raw_pid);
        Ok((
            ProcessHandle {
                core,
                node: self.clone(),
            },
            receipt,
        ))
    }

    /// Spawns a [`ProcessSpec`] synchronously with an atomic [`BirthMonitorReceipt`]
    /// registered inside `ColdActorState` before the child's first turn executes.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if admission, initialization, or name registration fails.
    pub fn spawn_monitored_blocking<H>(
        &self,
        spec: ProcessSpec<H>,
    ) -> Result<(ProcessHandle, BirthMonitorReceipt), SpawnError> {
        crate::blocking::run(|| self.spawn_process_monitored_inner(spec))
    }

    /// Spawns a [`ProcessSpec`] asynchronously with an atomic [`BirthMonitorReceipt`]
    /// registered inside `ColdActorState` before the child's first turn executes.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if admission, initialization, or name registration fails.
    pub async fn spawn_monitored<H>(
        &self,
        spec: ProcessSpec<H>,
    ) -> Result<(ProcessHandle, BirthMonitorReceipt), SpawnError>
    where
        H: ProcessHome,
    {
        let node = self.clone();
        crate::oneshot::spawn_blocking_async(move || node.spawn_process_monitored_inner(spec))
            .await
            .map_err(SpawnError::from_spawn_blocking)?
    }

    fn spawn_service_monitored_inner(
        &self,
        spec: ServiceSpec,
    ) -> Result<(ProcessHandle, BirthMonitorReceipt), SpawnError> {
        let (entry, watcher) = self
            .core
            .prepare_birth_monitor()
            .map_err(|e| self.map_spawn_error(e))?;
        let placement = Placement {
            initial_monitor: Some(entry),
            ..Placement::default()
        };
        /// Ends the watcher of a service that failed to start.
        struct CancelUnlessStarted(Option<BirthMonitorWatcher>);
        impl Drop for CancelUnlessStarted {
            fn drop(&mut self) {
                if let Some(watcher) = self.0.take() {
                    dreamvm_core_actor::BirthWatcher::cancel(watcher);
                }
            }
        }
        let mut pending = CancelUnlessStarted(Some(watcher));
        let handle = spec.spawn_placed(self.clone(), placement, &mut ReadyWait::Thread)?;
        let watcher = pending.0.take().expect("taken only here");
        let core = watcher.into_receipt(handle.raw_pid());
        Ok((handle, BirthMonitorReceipt { core }))
    }

    /// Spawns a [`ServiceSpec`] synchronously with an atomic [`BirthMonitorReceipt`].
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if initialization or name registration fails.
    pub fn spawn_service_monitored_blocking(
        &self,
        spec: ServiceSpec,
    ) -> Result<(ProcessHandle, BirthMonitorReceipt), SpawnError> {
        crate::blocking::run(|| self.spawn_service_monitored_inner(spec))
    }

    /// Spawns a [`ServiceSpec`] asynchronously with an atomic [`BirthMonitorReceipt`].
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if initialization or name registration fails.
    pub async fn spawn_service_monitored(
        &self,
        spec: ServiceSpec,
    ) -> Result<(ProcessHandle, BirthMonitorReceipt), SpawnError> {
        let node = self.clone();
        crate::oneshot::spawn_blocking_async(move || node.spawn_service_monitored_inner(spec))
            .await
            .map_err(SpawnError::from_spawn_blocking)?
    }

    fn spawn_service_inner(&self, spec: ServiceSpec) -> Result<ProcessHandle, SpawnError> {
        spec.spawn_placed(self.clone(), Placement::default(), &mut ReadyWait::Thread)
    }

    /// Spawns a [`ServiceSpec`] synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if initialization or name registration fails.
    pub fn spawn_service_blocking(&self, spec: ServiceSpec) -> Result<ProcessHandle, SpawnError> {
        crate::blocking::run(|| self.spawn_service_inner(spec))
    }

    /// Spawns a [`ServiceSpec`] asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if initialization or name registration fails.
    pub async fn spawn_service(&self, spec: ServiceSpec) -> Result<ProcessHandle, SpawnError> {
        let node = self.clone();
        crate::oneshot::spawn_blocking_async(move || node.spawn_service_inner(spec))
            .await
            .map_err(SpawnError::from_spawn_blocking)?
    }

    /// Spawns a single-instance [`TypedGenServer`] value synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if spawning fails.
    pub fn spawn_service_once_blocking<S: TypedGenServer>(
        &self,
        service: S,
    ) -> Result<ProcessHandle, SpawnError> {
        crate::blocking::run(|| {
            spawn_typed_service_inner(self, Placement::default(), None, move |_ctx| Ok(service))
        })
    }

    /// Spawns a single-instance [`TypedGenServer`] value asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if spawning fails.
    pub async fn spawn_service_once<S: TypedGenServer>(
        &self,
        service: S,
    ) -> Result<ProcessHandle, SpawnError> {
        let node = self.clone();
        crate::oneshot::spawn_blocking_async(move || {
            spawn_typed_service_inner(&node, Placement::default(), None, move |_ctx| Ok(service))
        })
        .await
        .map_err(SpawnError::from_spawn_blocking)?
    }

    /// Spawns a single-instance [`TypedGenServer`] value synchronously under `name`.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if spawning or name registration fails.
    pub fn spawn_named_service_once_blocking<S: TypedGenServer>(
        &self,
        name: Atom,
        service: S,
    ) -> Result<ProcessHandle, SpawnError> {
        let registered_name = Some(name.as_str().to_owned());
        crate::blocking::run(|| {
            spawn_typed_service_inner(
                self,
                Placement {
                    name: registered_name,
                    ..Placement::default()
                },
                None,
                move |_ctx| Ok(service),
            )
        })
    }

    /// Spawns a single-instance [`TypedGenServer`] value asynchronously under `name`.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if spawning or name registration fails.
    pub async fn spawn_named_service_once<S: TypedGenServer>(
        &self,
        name: Atom,
        service: S,
    ) -> Result<ProcessHandle, SpawnError> {
        let node = self.clone();
        let registered_name = Some(name.as_str().to_owned());
        crate::oneshot::spawn_blocking_async(move || {
            spawn_typed_service_inner(
                &node,
                Placement {
                    name: registered_name,
                    ..Placement::default()
                },
                None,
                move |_ctx| Ok(service),
            )
        })
        .await
        .map_err(SpawnError::from_spawn_blocking)?
    }

    /// Spawns a single-instance [`TypedHibernate`] value synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if spawning fails.
    pub fn spawn_hibernating_service_once_blocking<S: TypedHibernate>(
        &self,
        service: S,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError> {
        crate::blocking::run(|| {
            let hibernation = Some(TypedHibernation::new(hibernate_after));
            spawn_typed_service_inner(self, Placement::default(), hibernation, move |_ctx| {
                Ok(service)
            })
        })
    }

    /// Spawns a single-instance [`TypedHibernate`] value asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError`] if spawning fails.
    pub async fn spawn_hibernating_service_once<S: TypedHibernate>(
        &self,
        service: S,
        hibernate_after: HibernateAfter,
    ) -> Result<ProcessHandle, SpawnError> {
        let node = self.clone();
        crate::oneshot::spawn_blocking_async(move || {
            let hibernation = Some(TypedHibernation::new(hibernate_after));
            spawn_typed_service_inner(&node, Placement::default(), hibernation, move |_ctx| {
                Ok(service)
            })
        })
        .await
        .map_err(SpawnError::from_spawn_blocking)?
    }

    fn spawn_supervisor_with_parent(
        &self,
        spec: SupervisorSpec,
        parent_raw: Option<RawWord>,
    ) -> Result<SupervisorHandle, SpecError> {
        self.spawn_supervisor_waiting(spec, parent_raw, &mut ReadyWait::Thread)
    }

    /// Spawns a supervisor and awaits its initial children through `wait`.
    fn spawn_supervisor_waiting(
        &self,
        spec: SupervisorSpec,
        parent_raw: Option<RawWord>,
        wait: &mut ReadyWait<'_, '_>,
    ) -> Result<SupervisorHandle, SpecError> {
        if self.core.inner.stopped.load(Ordering::Acquire) {
            return Err(SpecError::VmStopped);
        }
        if let Some(ref sup_name) = spec.name {
            if sup_name == "undefined" || Atom::from_utf8(sup_name.as_bytes()).is_err() {
                return Err(SpecError::NameRegistrationFailed(sup_name.clone()));
            }
            if let Some(existing) = self.core.whereis(sup_name)
                && existing.is_alive()
            {
                return Err(SpecError::NameRegistrationFailed(sup_name.clone()));
            }
        }

        let tracker = SubtreeTracker::new();
        let tracker_for_fiber = tracker.clone();
        let running = Arc::new(AtomicBool::new(true));
        let (cmd_tx, commands) = mpsc::channel::<SupCommand>();
        let inbox = SupInbox {
            commands,
            running: Arc::clone(&running),
        };
        let (startup_tx, startup_rx) =
            ReadySender::<Result<(), SpecError>>::channel(wait.waker(self));

        let sup_name_opt = spec.name.clone();
        let node_for_sup = self.clone();
        #[cfg(feature = "fiber")]
        let core_spec = {
            let mut proc_spec = ProcessSpec::fiber(move |fiber| {
                match run_supervisor(
                    fiber,
                    node_for_sup,
                    parent_raw,
                    spec,
                    tracker_for_fiber,
                    inbox,
                    startup_tx,
                ) {
                    Ok(()) => Ok(()),
                    Err(SupExit::Atom(atom)) => Err(ProcessExit::stop(atom)),
                    Err(SupExit::Term(term)) => fiber.exit_self(term),
                }
            })
            .trap_exit(true)
            .stack_size(256 * 1024);
            if let Some(name) = sup_name_opt {
                proc_spec = proc_spec.named(name);
            }
            if let Some(p_raw) = parent_raw {
                proc_spec.initial_link = Some(ProcessLink::Raw(p_raw));
            }
            let (core_spec, _, _) = proc_spec
                .into_core_spec(self.clone(), InitGate::noop())
                .map_err(|err| SpecError::SpawnFailed(err.to_string()))?;
            core_spec
        };
        #[cfg(not(feature = "fiber"))]
        let core_spec = {
            let node_for_exit = node_for_sup.clone();
            let mut core_spec = CoreProcessSpec::thread_detached(move |raw_tctx| {
                let mut tctx = ThreadCtx {
                    inner: raw_tctx,
                    node: node_for_sup.clone(),
                    init_gate: InitGate::noop(),
                };
                match run_supervisor(
                    &mut tctx,
                    node_for_sup,
                    parent_raw,
                    spec,
                    tracker_for_fiber,
                    inbox,
                    startup_tx,
                ) {
                    Ok(()) => Ok(()),
                    Err(SupExit::Atom(atom)) => {
                        let id = node_for_exit.core.inner.atoms.intern(&atom);
                        Err(DetachedTerm::immediate(RawWord::atom(id)))
                    }
                    Err(SupExit::Term(term)) => {
                        let det = node_for_exit
                            .core
                            .inner
                            .encode_detached(&term)
                            .unwrap_or_else(|_| {
                                DetachedTerm::immediate(RawWord::atom(
                                    node_for_exit.core.inner.atoms.intern("shutdown"),
                                ))
                            });
                        Err(det)
                    }
                }
            })
            .trap_exit(true);
            if let Some(name) = sup_name_opt {
                core_spec = core_spec.named(name);
            }
            if let Some(p_raw) = parent_raw {
                core_spec = core_spec.link_to(p_raw);
            }
            core_spec
        };
        let core_spec = core_spec.with_initial_call("dreamvm_native", "supervisor", 0);
        let core_handle = self.core.spawn_process(core_spec).map_err(|e| match e {
            CoreSpawnError::VmStopped => SpecError::VmStopped,
            CoreSpawnError::NameRegistrationFailed(n) => SpecError::NameRegistrationFailed(n),
            CoreSpawnError::ProcessLimitReached => SpecError::ProcessLimitReached,
            CoreSpawnError::ThreadPoolExhausted => {
                SpecError::SpawnFailed("OS thread pool exhausted".to_owned())
            }
            CoreSpawnError::ThreadSpawnFailed { message, .. } => SpecError::SpawnFailed(message),
            CoreSpawnError::InitFailed(reason) => SpecError::SpawnFailed(reason),
        })?;
        let sup_raw_pid = core_handle.raw_pid();

        match wait.recv(&startup_rx, None) {
            Ok(Ok(())) => {
                let handle = SupervisorHandle {
                    process: ProcessHandle {
                        core: core_handle,
                        node: self.clone(),
                    },
                    cmd_tx,
                    tracker,
                    running,
                };
                if parent_raw.is_none()
                    && let Err(late) = self.shutdown_track.record_top_supervisor(handle.clone())
                {
                    // The VM's stop already took its supervisors, so nothing
                    // else would stop this tree.
                    let mut pids = Vec::new();
                    late.tracker.collect_subtree_pids(&mut pids);
                    pids.push(late.process.raw_pid());
                    kill_all(self, &pids);
                    return Err(SpecError::VmStopped);
                }
                Ok(handle)
            }
            Ok(Err(err)) => {
                let settle_dl = Instant::now() + Duration::from_millis(200);
                while self.core.is_alive_raw(sup_raw_pid) && Instant::now() < settle_dl {
                    wait.pause(Duration::from_micros(100));
                }
                Err(err)
            }
            Err(_) => {
                if self.core.inner.stopped.load(Ordering::Acquire) {
                    Err(SpecError::VmStopped)
                } else {
                    Err(SpecError::StartupAborted)
                }
            }
        }
    }

    /// Spawns a [`SupervisorSpec`] synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError`] if initial child startup or name registration fails.
    pub fn spawn_supervisor_blocking(
        &self,
        spec: SupervisorSpec,
    ) -> Result<SupervisorHandle, SpecError> {
        crate::blocking::run(|| self.spawn_supervisor_with_parent(spec, None))
    }

    /// Spawns a [`SupervisorSpec`] asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError`] if initial child startup or name registration fails.
    pub async fn spawn_supervisor(
        &self,
        spec: SupervisorSpec,
    ) -> Result<SupervisorHandle, SpecError> {
        let node = self.clone();
        crate::oneshot::spawn_blocking_async(move || node.spawn_supervisor_with_parent(spec, None))
            .await
            .map_err(|err| SpecError::WorkerUnavailable(err.to_string()))?
    }

    /// Spawns a [`SupervisorSpec`] linked to `parent` synchronously so `parent` exiting cascades
    /// orderly child shutdown.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError`] if `parent` does not belong to this VM, initial child startup fails,
    /// or name registration fails.
    pub fn spawn_supervisor_linked_blocking(
        &self,
        spec: SupervisorSpec,
        parent: Pid,
    ) -> Result<SupervisorHandle, SpecError> {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(SpecError::VmStopped);
        }
        let raw = erly_pid_to_local_raw_word(&parent, inner.node_atom.as_str(), inner.creation())
            .ok_or(SpecError::ParentNotLocal { pid: parent })?;
        crate::blocking::run(|| self.spawn_supervisor_with_parent(spec, Some(raw)))
    }

    /// Async twin of [`Self::spawn_supervisor_linked_blocking`].
    ///
    /// # Errors
    ///
    /// Returns [`SpecError`] if `parent` does not belong to this VM, initial child startup fails,
    /// or name registration fails.
    pub async fn spawn_supervisor_linked(
        &self,
        spec: SupervisorSpec,
        parent: Pid,
    ) -> Result<SupervisorHandle, SpecError> {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(SpecError::VmStopped);
        }
        let raw = erly_pid_to_local_raw_word(&parent, inner.node_atom.as_str(), inner.creation())
            .ok_or(SpecError::ParentNotLocal { pid: parent })?;
        let node = self.clone();
        crate::oneshot::spawn_blocking_async(move || {
            node.spawn_supervisor_with_parent(spec, Some(raw))
        })
        .await
        .map_err(|err| SpecError::WorkerUnavailable(err.to_string()))?
    }

    /// Installs a `.beam` image in the running VM (`feature = "beam-core"`).
    ///
    /// Like `erlang:load_module/2`, this installs executable code. After
    /// OTP's code server starts, it leaves `code:is_loaded/1` and
    /// `code:all_loaded/0` unchanged. Call `code:load_binary/3` from BEAM
    /// to register an image and its filename with OTP's code server.
    ///
    /// The module is current when this returns `Ok`, after its `on_load`
    /// function, if it has one, returned `ok`. It blocks the calling thread;
    /// async code uses [`Self::load_beam_bytes`].
    ///
    /// # Errors
    ///
    /// - [`EvalError::Raised`] with reason `badfile` for invalid bytes or a module
    ///   the code server refuses, `on_load_failure` when the module's `on_load`
    ///   function refused the load (the image is discarded, as
    ///   `code:load_binary/3` does), `pending_on_load` while an earlier image of
    ///   the module still runs its `on_load` function, or `not_purged` when the
    ///   module's old code could not be purged first.
    /// - [`EvalError::Timeout`] if the load does not finish within five seconds. It
    ///   is not undone, so the module can still become current later.
    /// - [`EvalError::VmStopped`] if the VM stops first.
    /// - [`EvalError::Unavailable`] without BEAM execution.
    ///
    /// # Panics
    ///
    /// Panics on a DREAM scheduler or fiber, or when called directly on a
    /// single-threaded Tokio runtime. Use [`Self::load_beam_bytes`] in async
    /// code.
    #[cfg(feature = "beam-core")]
    #[track_caller]
    pub fn load_beam_bytes_blocking(&self, bytes: &[u8]) -> Result<Atom, EvalError> {
        crate::blocking::run(|| {
            let (watch, wait) = dreamvm_core_code::CodeOpWait::new();
            let load = self.start_load(bytes, watch)?;
            load.finish(wait.wait(BEAM_LOAD_TIMEOUT))
        })
    }

    /// Async twin of [`Self::load_beam_bytes_blocking`], for any async executor.
    ///
    /// Dropping the future stops the wait without blocking. A load it already
    /// started still finishes.
    ///
    /// # Errors
    ///
    /// As [`Self::load_beam_bytes_blocking`].
    #[cfg(feature = "beam-core")]
    pub async fn load_beam_bytes(&self, bytes: &[u8]) -> Result<Atom, EvalError> {
        #[cfg(feature = "tokio")]
        {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let load = self.start_load(
                bytes,
                Box::new(move |receipt| {
                    let _ = tx.send(receipt);
                }),
            )?;
            let answer = {
                let _runtime = self.core.inner.tokio.enter();
                tokio::time::timeout(BEAM_LOAD_TIMEOUT, rx)
            };
            load.finish(answer.await.ok().and_then(Result::ok))
        }
        #[cfg(not(feature = "tokio"))]
        {
            let (watch, wait) = dreamvm_core_code::CodeOpWait::new();
            let load = self.start_load(bytes, watch)?;
            let canceller = wait.canceller();
            let receipt = crate::oneshot::spawn_blocking_cancellable(
                move || canceller.cancel(),
                move || wait.wait(BEAM_LOAD_TIMEOUT),
            )
            .await
            .map_err(|_| EvalError::Unavailable)?;
            load.finish(receipt)
        }
    }

    /// Decodes `bytes` and queues the module. `watch` is told the outcome.
    #[cfg(feature = "beam-core")]
    fn start_load(
        &self,
        bytes: &[u8],
        watch: dreamvm_core_code::CodeOpWatch,
    ) -> Result<HostLoad, EvalError> {
        use dreamvm_core_code::{CodeOpKind, CodeOpReceiptKey, ImageSource, StagedImage};
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(EvalError::VmStopped);
        }
        let view = self
            .core
            .current_code_server_view()
            .ok_or(EvalError::Unavailable)?;
        let cs = view.current();
        // `erlang:load_module/2` rejects invalid bytes as `badfile`. The code server
        // decodes them again only if its load options change first.
        let options = cs.load_options();
        let image = load_beam_module_with(bytes, &inner.atoms, options)
            .map_err(|_| raised_error("badfile"))?;
        let name = image.name_atom;
        let load = HostLoad {
            mod_atom: name,
            module: dreamvm_core_word::erly_bridge::resolve_erly_atom(
                &inner.atoms,
                RawWord::atom(name),
            )
            .map_err(|_| raised_error("badfile"))?,
            key: CodeOpReceiptKey {
                caller: CodeOpReceiptKey::RUST_CALLER,
                op_id: cs.alloc_code_op_id(),
                kind: CodeOpKind::LoadBinary,
            },
            code: Arc::clone(&cs.shared),
            view: Some(view),
        };
        let source = ImageSource {
            bytes: bytes.to_vec(),
            options,
        };
        cs.enqueue_watched_load(
            name,
            StagedImage::DecodedFrom(Box::new(image), source),
            load.key,
            watch,
        );
        for shard in &inner.dir.shards {
            shard.doorbell.notify();
        }
        Ok(load)
    }

    /// Registers the atom keys `keys` with this VM, for native functions that read or
    /// build maps with exactly these keys.
    ///
    /// The VM keeps the keys until it stops, and registering the same keys again reuses
    /// them. A native function reaches the schema through, for example, an extension
    /// ([`Self::insert_extension`]).
    ///
    /// # Errors
    ///
    /// - [`EvalError::Raised`] with reason `badarg` when `keys` is empty or repeats a
    ///   key, or `system_limit` for more than 32 keys or when the VM has no room for
    ///   them.
    /// - [`EvalError::VmStopped`] once the VM has stopped.
    /// - [`EvalError::Unavailable`] without BEAM execution.
    #[cfg(feature = "beam-core")]
    pub fn pin_atom_map_schema(
        &self,
        keys: &[Atom],
    ) -> Result<dreamvm_core_bif::AtomMapSchema, EvalError> {
        let inner = &self.core.inner;
        if inner.stopped.load(Ordering::Acquire) {
            return Err(EvalError::VmStopped);
        }
        let cs = self
            .core
            .current_code_server()
            .ok_or(EvalError::Unavailable)?;
        inner.run_with_memory_quota(|| pin_atom_map_schema(&inner.atoms, &cs.literals, keys))
    }

    /// Stores `value` for everything that runs in this VM, replacing an earlier one of
    /// the same type. Native functions read it with `env.extension::<T>()`.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped; `value` is dropped.
    pub fn insert_extension<T: std::any::Any + Send + Sync>(
        &self,
        value: T,
    ) -> Result<(), ExtensionError> {
        self.core.inner.extensions.insert(value)
    }

    /// Like [`Self::insert_extension`], for a value the caller keeps a reference to.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped.
    pub fn insert_extension_arc<T: std::any::Any + Send + Sync>(
        &self,
        value: Arc<T>,
    ) -> Result<(), ExtensionError> {
        self.core.inner.extensions.insert_arc(value)
    }

    /// Install a value and return this handle. Passing `Arc<T>` registers
    /// it under `Arc<T>`.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] if the store has closed.
    pub fn with_extension<T: std::any::Any + Send + Sync>(
        self,
        value: T,
    ) -> Result<Self, ExtensionError> {
        self.insert_extension(value)?;
        Ok(self)
    }

    /// Install a shared value under `T` and return this handle.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] if the store has closed.
    pub fn with_extension_arc<T: std::any::Any + Send + Sync>(
        self,
        value: Arc<T>,
    ) -> Result<Self, ExtensionError> {
        self.insert_extension_arc(value)?;
        Ok(self)
    }

    /// The VM's `T`, or `None` when there is none or the VM has stopped.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.core.inner.extensions.get()
    }

    /// Look up the VM extension registered under `T`.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] after shutdown.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        self.core.inner.extensions.try_get()
    }

    /// Sample live and peak memory attributed to this VM. Enable accounting
    /// with [`VmConfig::track_memory`] or [`VmConfig::max_memory`].
    #[must_use]
    pub fn memory_snapshot(&self) -> Option<crate::IsolateMemorySnapshot> {
        let inner = &self.core.inner;
        let account = inner.memory_quota.as_ref()?;
        let _ = inner.check_memory_limit();
        Some(account.snapshot())
    }

    /// The VM's `T`, storing what `init` returns when there is none.
    ///
    /// `init` may use this VM. When several threads find no value at once, each runs its
    /// `init` and all of them get the value that was stored first.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped.
    pub fn get_or_insert_extension_with<T: std::any::Any + Send + Sync>(
        &self,
        init: impl FnOnce() -> T,
    ) -> Result<Arc<T>, ExtensionError> {
        self.core.inner.extensions.get_or_insert_with(init)
    }

    /// Takes the VM's `T` out of its extensions.
    pub fn remove_extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.core.inner.extensions.remove()
    }

    /// Evaluates `module:function(args)` on a separate BEAM process.
    ///
    /// Use a tuple or a slice, array, or vector of encodable values. See [`EvalArgs`]
    /// for the distinction between an argument list and a single tuple or list.
    ///
    /// # Errors
    /// Returns [`EvalError`] on undef, exception, timeout, or codec failure.
    pub fn eval_blocking<Resp>(
        &self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let packed = self.prepare_eval(module, function, &args)?;
        crate::blocking::run(|| self.eval_packed(module, function, &packed, deadline, None))
    }

    /// Evaluates `module:function(args)` on a separate BEAM process with `timeout`.
    ///
    /// Arguments encode before this method returns its future. You can drop
    /// borrowed inputs and this node handle before awaiting the future.
    /// Evaluation starts when polled. Dropping the future requests termination
    /// of its helper process, including during module autoload, and discards
    /// any late result.
    ///
    /// # Errors
    /// Returns [`EvalError`] on undef, exception, timeout, or codec failure.
    pub fn eval<Resp>(
        &self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'static
    where
        Resp: for<'a> BeamDecode<'a> + Send + 'static,
    {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let prep = self.prepare_eval(module, function, &args);
        self.eval_prepared(module, function, prep, deadline)
    }

    /// Evaluates on a separate BEAM process under an [`EntryBudget`] of
    /// reductions and idle wait time.
    ///
    /// # Errors
    /// Returns [`BoundedEvalError`] on evaluation error, reduction limit, or idle limit.
    pub fn eval_bounded_blocking<Resp>(
        &self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
        budget: EntryBudget,
    ) -> Result<Resp, BoundedEvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        let packed = self.prepare_eval(module, function, &args)?;
        crate::blocking::run(|| self.eval_bounded_packed(module, function, &packed, budget, None))
    }

    /// Async twin of [`Self::eval_bounded_blocking`]. Borrowed arguments encode
    /// before the future is returned. Dropping the future cancels the helper.
    ///
    /// # Errors
    /// Returns [`BoundedEvalError`] on evaluation error, reduction limit, or idle limit.
    pub fn eval_bounded<Resp>(
        &self,
        module: &str,
        function: &str,
        args: impl EvalArgs,
        budget: EntryBudget,
    ) -> impl Future<Output = Result<Resp, BoundedEvalError>> + Send + 'static
    where
        Resp: for<'a> BeamDecode<'a> + Send + 'static,
    {
        let prep = self.prepare_eval(module, function, &args);
        let (module, function) = (module.to_owned(), function.to_owned());
        let node = self.clone();
        async move {
            let packed = prep?;
            run_eval_worker(move |cancel| {
                node.eval_bounded_packed(&module, &function, &packed, budget, Some(cancel))
            })
            .await
            .map_err(|err| EvalError::WorkerUnavailable(err.to_string()))?
        }
    }

    /// Evaluates a parsed [`Mfa`] on a separate BEAM process.
    ///
    /// # Errors
    /// Checks the arity before encoding. See [`Self::eval_blocking`] for other errors.
    pub fn eval_mfa_blocking<Resp>(
        &self,
        target: impl core::borrow::Borrow<Mfa>,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        let mfa = target.borrow();
        let (module, function) = (mfa.module.as_str(), mfa.function.as_str());
        check_eval_arity(module, function, args.arity(), Some(mfa.arity))?;
        self.eval_blocking(module, function, args, timeout)
    }

    /// Async twin of [`Self::eval_mfa_blocking`]. Borrowed arguments encode
    /// before the future is returned.
    pub fn eval_mfa<Resp>(
        &self,
        target: impl core::borrow::Borrow<Mfa>,
        args: impl EvalArgs,
        timeout: Duration,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'static
    where
        Resp: for<'a> BeamDecode<'a> + Send + 'static,
    {
        let mfa = target.borrow();
        let (module, function) = (mfa.module.as_str(), mfa.function.as_str());
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let prep = check_eval_arity(module, function, args.arity(), Some(mfa.arity))
            .and_then(|()| self.prepare_eval(module, function, &args));
        self.eval_prepared(module, function, prep, deadline)
    }

    fn eval_prepared<Resp>(
        &self,
        module: &str,
        function: &str,
        prep: Result<ImportArgPack, EvalError>,
        deadline: Instant,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + 'static + use<Resp>
    where
        Resp: for<'a> BeamDecode<'a> + Send + 'static,
    {
        let (module, function) = (module.to_owned(), function.to_owned());
        let node = self.clone();
        async move {
            let packed = prep?;
            run_eval_worker(move |cancel| {
                node.eval_packed(&module, &function, &packed, deadline, Some(cancel))
            })
            .await
            .map_err(|err| EvalError::WorkerUnavailable(err.to_string()))?
        }
    }

    fn prepare_eval(
        &self,
        module: &str,
        function: &str,
        args: &impl EvalArgs,
    ) -> Result<ImportArgPack, EvalError> {
        #[cfg(not(feature = "beam-core"))]
        {
            let _ = (module, function, args);
            Err(EvalError::Unavailable)
        }
        #[cfg(feature = "beam-core")]
        {
            Atom::from_utf8(module.as_bytes()).map_err(|source| EvalError::InvalidModuleName {
                name: module.to_owned(),
                source,
            })?;
            Atom::from_utf8(function.as_bytes()).map_err(|source| {
                EvalError::InvalidFunctionName {
                    name: function.to_owned(),
                    source,
                }
            })?;
            let n = &self.core.inner;
            if n.stopped.load(Ordering::Acquire) {
                return Err(EvalError::VmStopped);
            }
            if matches!(
                n.backend,
                crate::core_host::homes::CorePoolBackend::Native(_)
            ) {
                return Err(EvalError::Unavailable);
            }
            if args.arity() > 255 {
                return Err(EvalError::Raised {
                    class: ExceptionClass::Error,
                    reason: OwnedTerm::from_atom(Atom::known("system_limit")),
                    stacktrace: OwnedTerm::nil(),
                });
            }
            ImportArgPack::from_cohort(
                args,
                &n.atoms,
                Some(&n.resources),
                Some(&n.nodes),
                &n.node_atom,
                n.creation(),
            )
            .map_err(EvalError::Encode)
        }
    }

    fn eval_packed<Resp>(
        &self,
        module: &str,
        function: &str,
        packed: &ImportArgPack,
        deadline: Instant,
        cancel: Option<&AtomicBool>,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        #[cfg(not(feature = "beam-core"))]
        {
            let _ = (module, function, packed, deadline, cancel);
            Err(EvalError::Unavailable)
        }
        #[cfg(feature = "beam-core")]
        {
            let slab = self
                .core
                .eval_packed_until(module, function, packed, deadline, cancel)?;
            self.decode_eval_slab(slab)
        }
    }

    fn eval_bounded_packed<Resp>(
        &self,
        module: &str,
        function: &str,
        packed: &ImportArgPack,
        budget: EntryBudget,
        cancel: Option<&AtomicBool>,
    ) -> Result<Resp, BoundedEvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        #[cfg(not(feature = "beam-core"))]
        {
            let _ = (module, function, packed, budget, cancel);
            Err(EvalError::Unavailable.into())
        }
        #[cfg(feature = "beam-core")]
        {
            let slab = self
                .core
                .eval_bounded_packed(module, function, packed, budget, cancel)?;
            Ok(self.decode_eval_slab(slab)?)
        }
    }

    #[cfg(feature = "beam-core")]
    fn decode_eval_slab<Resp>(&self, slab: DetachedTermSlab) -> Result<Resp, EvalError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        decode_import_reply(self.import_reply(slab)).map_err(eval_reply_error)
    }

    #[cfg(feature = "beam-core")]
    fn import_reply(&self, slab: DetachedTermSlab) -> ImportReply {
        let n = &self.core.inner;
        ImportReply {
            slab,
            atoms: Arc::clone(&n.atoms),
            resources: Some(Arc::clone(&n.resources)),
            nodes: Some(Arc::clone(&n.nodes)),
            local_node: n.node_atom.clone(),
            creation: n.creation(),
        }
    }

    /// Verifies every link-time `#[beam_module]` import declaration against this node's
    /// `CodeServer` and linked BIFs.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_nif::BeamExportVerificationError`] on missing modules, missing
    /// exports, or arity mismatches.
    pub fn verify_beam_module_exports(
        &self,
    ) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
        self.core
            .inner
            .verify_imports(dreamvm_nif::registered_beam_module_imports())
    }

    /// Verifies an explicit slice/iterator of [`dreamvm_nif::BeamModuleImportDeclaration`]s.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_nif::BeamExportVerificationError`] on missing or mismatched exports.
    pub fn verify_beam_module_exports_for<'a>(
        &self,
        declarations: impl IntoIterator<Item = &'a dreamvm_nif::BeamModuleImportDeclaration>,
    ) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
        self.core.inner.verify_imports(declarations)
    }
}

// ============================================================================
// `#[beam_module]` Import Host Implementations (`Node`, `AsyncCtx`, `ThreadCtx`)
// ============================================================================

async fn run_eval_worker<R: Send + 'static>(
    work: impl FnOnce(&AtomicBool) -> R + Send + 'static,
) -> Result<R, crate::oneshot::SpawnBlockingError> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let on_cancel = Arc::clone(&cancelled);
    crate::oneshot::spawn_blocking_cancellable(
        move || on_cancel.store(true, Ordering::Release),
        move || work(&cancelled),
    )
    .await
}

fn check_eval_arity(
    module: &str,
    function: &str,
    arity: usize,
    expected: Option<u32>,
) -> Result<(), EvalError> {
    if let Some(expected) = expected
        && arity != expected as usize
    {
        return Err(EvalError::ArityMismatch {
            module: module.to_owned(),
            function: function.to_owned(),
            expected,
            got: arity as u32,
        });
    }
    Ok(())
}

impl ImportArgumentEncoder for Node {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        let n = &self.core.inner;
        Ok(ImportArgBuilder::new(
            arity,
            &n.atoms,
            Some(&n.resources),
            Some(&n.nodes),
            &n.node_atom,
            n.creation(),
        )
        .with_vm_id(Some(n.vm_id)))
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        let n = &self.core.inner;
        encode_arg_with_vm_tables(
            value,
            Arc::clone(&n.atoms),
            Some(Arc::clone(&n.resources)),
            Some(&n.nodes),
            &n.node_atom,
            n.creation(),
        )
    }
}

impl Node {
    fn invoke_import_until(
        &self,
        registration: &'static BeamModuleImportDeclaration,
        args: &ImportArgPack,
        deadline: Instant,
        cancel: Option<&AtomicBool>,
    ) -> Result<ImportReply, ImportError> {
        #[cfg(not(feature = "beam-core"))]
        {
            let _ = (registration, args, deadline, cancel);
            Err(ImportError::Unavailable)
        }
        #[cfg(feature = "beam-core")]
        {
            let slab = self
                .core
                .eval_packed_until(
                    registration.module,
                    registration.function,
                    args,
                    deadline,
                    cancel,
                )
                .map_err(|err| map_eval_to_import_error(err, registration))?;
            Ok(self.import_reply(slab))
        }
    }
}

impl BlockingImportHost for Node {
    fn invoke_import_blocking(
        &self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        crate::blocking::run(|| self.invoke_import_until(registration, &args, deadline, None))
    }
}

impl AsyncImportHost for Node {
    fn invoke_import_async(
        &self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_ {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let node = self.clone();
        async move {
            run_eval_worker(move |cancel| {
                node.invoke_import_until(registration, &args, deadline, Some(cancel))
            })
            .await
            .map_err(|err| ImportError::WorkerUnavailable(err.to_string()))?
        }
    }
}

impl ImportArgumentEncoder for ServiceContext<'_> {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        self.node.begin_import_args(arity)
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        self.node.encode_import_arg(value)
    }
}

/// A typed callback prepares a process import here and returns it with
/// [`TypedCallReply::import`] or [`TypedAction::import`].
impl PrepareProcessImportHost for ServiceContext<'_> {
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        #[cfg(feature = "beam-core")]
        {
            if self.node.core.current_code_server().is_some() {
                return Ok(());
            }
        }
        Err(ImportError::Unavailable)
    }
}

impl ImportArgumentEncoder for AsyncCtx {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        self.node.begin_import_args(arity)
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        self.node.encode_import_arg(value)
    }
}

impl PrepareProcessImportHost for AsyncCtx {
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        #[cfg(feature = "beam-core")]
        {
            if self.node.core.current_code_server().is_some() {
                return Ok(());
            }
        }
        Err(ImportError::Unavailable)
    }
}

impl AsyncProcessImportHost for AsyncCtx {
    async fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> Result<ImportReply, ImportError> {
        self.init_gate.mark_ready();
        #[cfg(not(feature = "beam-core"))]
        {
            let _ = (registration, args);
            Err(ImportError::Unavailable)
        }
        #[cfg(feature = "beam-core")]
        {
            let reply = self
                .inner
                .apply_packed_caught::<OwnedTerm>(registration.module, registration.function, &args)
                .await;
            process_import_reply(&self.node, registration, reply)
        }
    }
}

impl ImportArgumentEncoder for ThreadCtx<'_, '_> {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        self.node.begin_import_args(arity)
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        self.node.encode_import_arg(value)
    }
}

impl PrepareProcessImportHost for ThreadCtx<'_, '_> {
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        #[cfg(feature = "beam-core")]
        {
            if self.node.core.current_code_server().is_some() {
                return Ok(());
            }
        }
        Err(ImportError::Unavailable)
    }
}

impl BlockingProcessImportHost for ThreadCtx<'_, '_> {
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> Result<ImportReply, ImportError> {
        self.init_gate.mark_ready();
        let reply = self.inner.apply_packed_caught::<OwnedTerm>(
            registration.module,
            registration.function,
            &args,
        );
        process_import_reply(&self.node, registration, reply)
    }
}

#[cfg(feature = "beam-core")]
pub(crate) fn process_import_reply_pub(
    node: &Node,
    registration: &'static BeamModuleImportDeclaration,
    reply: Result<OwnedTerm, EvalError>,
) -> Result<ImportReply, ImportError> {
    process_import_reply(node, registration, reply)
}

/// An `#[import(process)]` reply from a same-pid `apply_caught`.
fn process_import_reply(
    node: &Node,
    registration: &'static BeamModuleImportDeclaration,
    reply: Result<OwnedTerm, EvalError>,
) -> Result<ImportReply, ImportError> {
    #[cfg(not(feature = "beam-core"))]
    let _ = registration;
    let n = &node.core.inner;
    let value = match reply {
        Ok(value) => value,
        #[cfg(feature = "beam-core")]
        Err(err) => return Err(map_eval_to_import_error(err, registration)),
        #[cfg(not(feature = "beam-core"))]
        Err(_) => return Err(ImportError::Unavailable),
    };
    let slab = match value.into_slab() {
        Some(slab) => slab,
        None => {
            unreachable!("freshly decoded OwnedTerm from apply_packed_caught is uniquely owned")
        }
    };
    Ok(ImportReply {
        slab,
        atoms: Arc::clone(&n.atoms),
        resources: Some(Arc::clone(&n.resources)),
        nodes: Some(Arc::clone(&n.nodes)),
        local_node: n.node_atom.clone(),
        creation: n.creation(),
    })
}

/// Why an evaluation's returned value did not decode.
#[cfg(feature = "beam-core")]
fn eval_reply_error(err: ImportError) -> EvalError {
    match err {
        ImportError::ResultDecode(failure) => EvalError::ResultDecode(failure),
        ImportError::Encode(err) => EvalError::Encode(err),
        other => EvalError::InvalidReply(other.to_string()),
    }
}

#[cfg(feature = "beam-core")]
fn map_eval_to_import_error(
    err: EvalError,
    registration: &'static BeamModuleImportDeclaration,
) -> ImportError {
    match err {
        EvalError::Unavailable => ImportError::Unavailable,
        EvalError::VmStopped => ImportError::VmStopped,
        // A function whose name is not an atom cannot exist.
        EvalError::Undef { .. }
        | EvalError::ArityMismatch { .. }
        | EvalError::InvalidModuleName { .. }
        | EvalError::InvalidFunctionName { .. } => ImportError::Undef {
            module: registration.module.to_owned(),
            function: registration.function.to_owned(),
            arity: registration.arity,
        },
        EvalError::Timeout => ImportError::Timeout,
        EvalError::Raised {
            class,
            reason,
            stacktrace,
        } => ImportError::Raised(BeamException::with_stacktrace(class, reason, stacktrace)),
        EvalError::Encode(e) => ImportError::Encode(e),
        EvalError::Decode { error, .. } => ImportError::Decode(error),
        EvalError::ResultDecode(f) => ImportError::ResultDecode(f),
        EvalError::WorkerUnavailable(msg) => ImportError::WorkerUnavailable(msg),
        EvalError::InvalidReply(_) => ImportError::InvalidReply,
    }
}

// ============================================================================
// `VmConfig` & `Vm`
// ============================================================================

/// Configuration for starting an embedded [`Vm`].
pub struct VmConfig {
    core: CoreVmConfig,
    force_native_only: bool,
    child_commands: Option<ChildCommandPolicy>,
    #[cfg(feature = "beam-core")]
    library_dirs: Vec<std::path::PathBuf>,
    #[cfg(feature = "beam-core")]
    init_flags: Vec<(Atom, Vec<String>)>,
    #[cfg(feature = "beam-core")]
    plain_arguments: Vec<String>,
    #[cfg(feature = "beam-core")]
    start_applications: Vec<String>,
    /// Primary `logger` level a project manifest or `DREAMVM_LOG_LEVEL` selected.
    #[cfg(any(feature = "beam-core", feature = "logging"))]
    logger_level: Option<String>,
    /// Ring capacity for the VM-owned logging backend (`[logging].ring_capacity`).
    #[cfg(feature = "logging")]
    log_ring_capacity: Option<usize>,
    #[cfg(feature = "beam-core")]
    runtime_bundle: Option<RuntimeBundle>,
    #[cfg(feature = "beam-core")]
    app_bundle: Option<ApplicationBundle>,
    #[cfg(feature = "beam-core")]
    embedded_archives: Vec<EmbeddedArchive>,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl VmConfig {
    /// Creates a default `VmConfig`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            core: CoreVmConfig::new(),
            force_native_only: false,
            child_commands: None,
            #[cfg(feature = "beam-core")]
            library_dirs: Vec::new(),
            #[cfg(feature = "beam-core")]
            init_flags: Vec::new(),
            #[cfg(feature = "beam-core")]
            plain_arguments: Vec::new(),
            #[cfg(feature = "beam-core")]
            start_applications: Vec::new(),
            #[cfg(any(feature = "beam-core", feature = "logging"))]
            logger_level: None,
            #[cfg(feature = "logging")]
            log_ring_capacity: None,
            #[cfg(feature = "beam-core")]
            runtime_bundle: None,
            #[cfg(feature = "beam-core")]
            app_bundle: None,
            #[cfg(feature = "beam-core")]
            embedded_archives: Vec::new(),
        }
    }

    /// Sets the local node name (e.g. `"app@127.0.0.1"`).
    #[must_use]
    pub fn node_name(mut self, name: impl Into<String>) -> Self {
        self.core = self.core.node_name(name);
        self
    }

    /// Sets the local node creation generation (`0` by default).
    #[must_use]
    pub fn creation(mut self, creation: u32) -> Self {
        self.core = self.core.creation(creation);
        self
    }

    /// Register a value for this VM's Rust callbacks. Passing `Arc<T>` here
    /// registers it under `Arc<T>`. To register under `T`, use
    /// [`Self::with_extension_arc`].
    #[must_use]
    pub fn with_extension<T: std::any::Any + Send + Sync>(self, value: T) -> Self {
        self.with_extension_arc(Arc::new(value))
    }

    /// Register an existing shared value under the type `T`.
    #[must_use]
    pub fn with_extension_arc<T: std::any::Any + Send + Sync>(mut self, value: Arc<T>) -> Self {
        self.core = self.core.with_extension_arc(value);
        self
    }

    /// Initialize an extension before application boot. The callback can read
    /// earlier extensions and pin map schemas. If it returns an error, startup
    /// fails and releases the VM's references in reverse registration order.
    /// Any external `Arc` clones keep their values alive.
    #[must_use]
    pub fn with_extension_init<T, E, F>(mut self, init: F) -> Self
    where
        T: std::any::Any + Send + Sync,
        E: std::fmt::Display,
        F: Fn(&crate::ExtensionInitCtx<'_>) -> Result<T, E> + Send + Sync + 'static,
    {
        self.core = self.core.with_extension_init(init);
        self
    }

    /// Starts `topology.total()` scheduler threads with `topology.online()` of
    /// them online, as `erl +S Total:Online` does. The others stay parked until
    /// `erlang:system_flag(schedulers_online, N)` brings them online.
    #[must_use]
    pub fn scheduler_topology(mut self, topology: SchedulerTopology) -> Self {
        self.core = self
            .core
            .schedulers(topology.total())
            .online_schedulers(topology.online());
        self
    }

    /// Sets the number of scheduler threads directly.
    #[must_use]
    pub fn schedulers(mut self, count: usize) -> Self {
        self.core = self.core.schedulers(count);
        self
    }

    /// Sets the preemptive reduction slice budget per scheduler turn (`default: 4000`).
    #[must_use]
    pub fn slice_reductions(mut self, reds: std::num::NonZeroU32) -> Self {
        self.core = self.core.slice_reductions(reds);
        self
    }

    /// Enables cooperative scheduling (`u32::MAX` turn budget without reduction preemption).
    #[must_use]
    pub fn cooperative_scheduling(mut self) -> Self {
        self.core = self.core.cooperative_scheduling();
        self
    }

    /// Configures the scheduler preemption [`SlicePolicy`].
    #[must_use]
    pub fn slice_policy(mut self, policy: SlicePolicy) -> Self {
        self.core = self.core.slice_policy(policy);
        self
    }

    /// Sets the OS-thread pool ceiling for [`ProcessSpec::thread`].
    /// Setting `thread_ceiling(n)` also configures non-blocking permit rejection
    /// when all `n` permits are occupied.
    #[must_use]
    pub fn thread_ceiling(mut self, ceiling: usize) -> Self {
        self.core = self
            .core
            .max_threads(ceiling)
            .thread_acquire_timeout(Duration::ZERO);
        self
    }

    /// How long [`Vm::stop`] may take to shut down supervisors, applications,
    /// and processes before it kills them; `Duration::MAX` waits without limit.
    #[must_use]
    pub fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.core = self.core.drain_timeout(timeout);
        self
    }

    /// Runs async and thread process bodies inside an application-owned Tokio
    /// runtime instead of one the VM creates. The runtime must keep running
    /// (a multi-thread runtime, or one the application keeps driving), since
    /// it drives Tokio timers and I/O for those bodies.
    #[cfg(feature = "tokio")]
    #[must_use]
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.core = self.core.tokio_handle(handle);
        self
    }

    /// Configures the VM's isolated [`BeamEnvironment`].
    #[must_use]
    pub fn beam_environment(mut self, env: BeamEnvironment) -> Self {
        self.core = self.core.with_env_store(env.store);
        self
    }

    /// Makes this VM the owner of the process's OS signals, as the `erl`
    /// emulator owns them: `os:set_signal/2` then takes effect, a handled
    /// signal reaches `erl_signal_server` as `{notify, Signal}`, and
    /// [`Node::trap_signal`] works. At most one VM in a process may own them
    /// at a time; [`Vm::start`] fails with [`BootError::OsSignals`] otherwise.
    /// Stopping the VM restores each signal's default action. Off by default.
    #[must_use]
    pub fn os_signals(mut self, own: bool) -> Self {
        self.core = self.core.os_signals(own);
        self
    }

    /// Sets the VM-wide live-process limit, as `erl +P` does.
    #[must_use]
    pub fn process_limit(mut self, limit: ProcessLimit) -> Self {
        self.core = self.core.process_limit(limit.0);
        self
    }

    /// Sets the atom table limit, as `erl +t` does.
    #[must_use]
    pub fn atom_limit(mut self, limit: AtomLimit) -> Self {
        self.core = self.core.atom_limit(limit.0);
        self
    }

    /// Sets the dirty CPU scheduler count (`1..=1024`), as `erl +SDcpu` does.
    #[must_use]
    pub fn dirty_cpu_schedulers(mut self, count: usize) -> Self {
        self.core = self.core.dirty_cpu_schedulers(count);
        self
    }

    /// Sets the dirty I/O scheduler count (`1..=1024`), as `erl +SDio` does.
    #[must_use]
    pub fn dirty_io_schedulers(mut self, count: usize) -> Self {
        self.core = self.core.dirty_io_schedulers(count);
        self
    }

    /// Sets the async thread pool size (`1..=1024`), as `erl +A` does.
    #[must_use]
    pub fn async_threads(mut self, count: usize) -> Self {
        self.core = self.core.async_threads(count);
        self
    }

    /// Sets the open port limit (`[limits] max_ports` / `DREAMVM_MAX_PORTS`).
    #[must_use]
    pub fn port_limit(mut self, limit: usize) -> Self {
        self.core = self.core.port_limit(limit);
        self
    }

    /// Sets the hard ETS table quota and reported `ets_limit` (`[limits] max_ets_tables` / `DREAMVM_MAX_ETS_TABLES`).
    #[must_use]
    pub fn ets_limit(mut self, limit: u32) -> Self {
        self.core = self.core.ets_limit(limit, true);
        self
    }

    /// Enable or disable per-VM accounting for [`Node::memory_snapshot`].
    /// A configured memory ceiling always enables accounting.
    #[must_use]
    pub fn track_memory(mut self, enabled: bool) -> Self {
        self.core = self.core.track_memory(enabled);
        self
    }

    /// Sets a VM-wide byte ceiling (`[limits] max_memory` / `DREAMVM_MAX_MEMORY`).
    #[must_use]
    pub fn max_memory(mut self, bytes: u64) -> Self {
        self.core = self.core.max_memory(bytes);
        self
    }

    /// Configures child-command shim installation policy.
    #[must_use]
    pub fn child_command_policy(mut self, policy: ChildCommandPolicy) -> Self {
        self.child_commands = Some(policy);
        self
    }

    /// Enables interactive development hot-reload mode for this VM.
    ///
    /// In development mode, `.beam` reloads of NIF wrapper modules rebind idempotently
    /// across generations and `dreamvm:code_info/0,1` reports `dev_reload => true`.
    /// Production builds keep this off by default.
    #[must_use]
    pub fn enable_dev_reload(mut self) -> Self {
        self.core = self.core.enable_dev_reload();
        self
    }

    /// Forces pure-Rust `NativeActorPool` execution even when `feature = "beam-core"` is unified.
    #[must_use]
    pub const fn native_only(mut self) -> Self {
        self.force_native_only = true;
        self
    }

    #[cfg(all(feature = "beam-core", feature = "runtime-base", feature = "cluster"))]
    pub(crate) const fn is_native_only(&self) -> bool {
        self.force_native_only
    }

    /// Pre-loads raw `.beam` module bytes at startup (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn with_beam_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.core = self.core.with_beam_bytes(bytes);
        self
    }

    /// Treats every Unicode character as printable when BEAM code formats or
    /// tests lists as strings, as `erl +pc unicode` does (`feature = "beam-core"`).
    /// By default the range is OTP's `latin1`: `io:format("~tp", [[1024]])`
    /// prints `[1024]`, and with this set it prints `"Ѐ"`.
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn unicode_printable_range(mut self, unicode: bool) -> Self {
        self.core = self.core.unicode_printable_range(unicode);
        self
    }

    /// Adds an OTP/Elixir `lib` directory (or `.beam` directory) to the VM code path (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn library_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.library_dirs.push(dir.as_ref().to_path_buf());
        self
    }

    /// Adds a user flag, like `-flag value...` on the `erl` command line, which
    /// `init:get_argument(flag)` returns. Repeated flags keep their order.
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn argument<I, V>(mut self, flag: Atom, values: I) -> Self
    where
        I: IntoIterator<Item = V>,
        V: Into<String>,
    {
        self.init_flags
            .push((flag, values.into_iter().map(Into::into).collect()));
        self
    }

    /// Sets the plain arguments, like those after `-extra` on the `erl` command
    /// line, which `init:get_plain_arguments()` returns.
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn plain_arguments<I, V>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = V>,
        V: Into<String>,
    {
        self.plain_arguments = arguments.into_iter().map(Into::into).collect();
        self
    }

    /// Starts `application` and its dependencies while the VM boots, as
    /// `application:ensure_all_started/1` does, after `kernel` and `stdlib`.
    ///
    /// Its `.app` file must be on the code path. A failed start makes
    /// [`Vm::start`] return [`BootError::Beam`] at
    /// [`BeamBootStage::ApplicationBoot`] with the OTP reason. Repeating a name
    /// is harmless; the first occurrence sets the order.
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn start_application(mut self, application: impl Into<String>) -> Self {
        let application = application.into();
        if !self.start_applications.contains(&application) {
            self.start_applications.push(application);
        }
        self
    }

    /// [`Self::start_application`] for several applications, in order.
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn start_applications<I, S>(mut self, applications: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for application in applications {
            self = self.start_application(application);
        }
        self
    }

    /// Attaches a packed [`RuntimeBundle`] (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn runtime_bundle(mut self, bundle: impl Into<RuntimeBundle>) -> Self {
        self.runtime_bundle = Some(bundle.into());
        self
    }

    /// Attaches a packed [`ApplicationBundle`] (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn application_bundle(mut self, bundle: ApplicationBundle) -> Self {
        self.app_bundle = Some(bundle);
        self
    }

    /// Adds an [`EmbeddedArchive`] to the code path without starting profile
    /// applications (`feature = "beam-core"`).
    ///
    /// Unlike [`Self::runtime_bundle`], which automatically starts the
    /// bundle's profile applications (`kernel`, `stdlib`, and for Elixir
    /// profiles `elixir`), this appends each `lib/*/ebin` directory from
    /// `archive` to the code search path and registers the archive without
    /// booting any OTP applications unless requested via
    /// [`Self::start_application`].
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn embedded_archive(mut self, archive: EmbeddedArchive) -> Self {
        self.embedded_archives.push(archive);
        self
    }

    /// Build a [`VmConfig`] backed by the compiled-in embedded OTP runtime
    /// archive (`feature = "embedded-otp"`).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::RuntimeBundle`] if the embedded OTP archive is
    /// missing or fails validation.
    #[cfg(feature = "embedded-otp")]
    pub fn with_embedded_otp() -> Result<Self, ConfigError> {
        let bundle = RuntimeBundle::embedded_otp(ApplicationBundle::empty())?;
        Ok(Self::new().runtime_bundle(bundle))
    }

    /// Build a [`VmConfig`] backed by the compiled-in embedded OTP and Elixir
    /// runtime archives (`feature = "embedded-elixir"`).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::RuntimeBundle`] if either embedded archive is
    /// missing or fails validation.
    #[cfg(feature = "embedded-elixir")]
    pub fn with_embedded_elixir() -> Result<Self, ConfigError> {
        let bundle = RuntimeBundle::embedded_elixir(ApplicationBundle::empty())?;
        Ok(Self::new().runtime_bundle(bundle))
    }

    /// Build a [`VmConfig`] with an Erlang/OTP runtime resolved via the
    /// deterministic ladder (`DREAMVM_OTP_ROOT` -> `[toolchain] otp_root` ->
    /// compiled-in `embedded-otp` -> sanctioned `PATH` discovery).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::InvalidRuntimeRoot`] if an explicit root is
    /// invalid, or [`ConfigError::MissingRuntimeRoot`] if no OTP runtime can be
    /// found.
    #[cfg(feature = "beam-std")]
    pub fn with_otp() -> Result<Self, ConfigError> {
        let has_explicit_otp_env =
            std::env::var_os("DREAMVM_OTP_ROOT").is_some_and(|v| !v.is_empty());
        let cfg_otp = if has_explicit_otp_env {
            None
        } else {
            toolchain_roots_from_cwd()?.0
        };
        attach_otp_runtime(Self::new(), cfg_otp.as_deref())
    }

    /// Build a [`VmConfig`] with Erlang/OTP and Elixir runtimes resolved via
    /// the deterministic ladder (`DREAMVM_OTP_ROOT` / `DREAMVM_ELIXIR_ROOT` ->
    /// `[toolchain]` -> compiled-in `embedded-elixir` -> sanctioned `PATH`
    /// discovery).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::InvalidRuntimeRoot`] if an explicit root is
    /// invalid, or [`ConfigError::MissingRuntimeRoot`] if OTP or Elixir cannot
    /// be found.
    #[cfg(feature = "beam-std")]
    pub fn with_elixir() -> Result<Self, ConfigError> {
        let otp_env = std::env::var_os("DREAMVM_OTP_ROOT");
        let elixir_env = std::env::var_os("DREAMVM_ELIXIR_ROOT");
        let has_otp_env = otp_env.as_ref().is_some_and(|v| !v.is_empty());
        let has_elixir_env = elixir_env.as_ref().is_some_and(|v| !v.is_empty());
        if has_otp_env {
            let _ =
                crate::toolchain_discovery::discover_otp_root_with(otp_env.as_deref(), None, None)?;
        }
        if has_elixir_env {
            let _ = crate::toolchain_discovery::discover_elixir_root_with(
                elixir_env.as_deref(),
                None,
                None,
            )?;
        }
        let (cfg_otp, cfg_elixir) = if has_otp_env && has_elixir_env {
            (None, None)
        } else {
            let (co, ce) = toolchain_roots_from_cwd()?;
            (
                if has_otp_env { None } else { co },
                if has_elixir_env { None } else { ce },
            )
        };
        attach_elixir_runtime(Self::new(), cfg_otp.as_deref(), cfg_elixir.as_deref())
    }

    /// Load `dreamvm.toml` for the current project (honoring CLI-propagated
    /// `DREAMVM_CONFIG`, `DREAMVM_PROFILE`, `DREAMVM_PROJECT_LOCKED`, and
    /// `DREAMVM_BEAM_LIB_DIRS`, or walking upward from the current working
    /// directory to `.git`) and build a configured [`VmConfig`].
    ///
    /// The code path includes the compiled output of each configured BEAM
    /// subproject, such as a Mix project's `_build/<MIX_ENV>/lib`, so a Rust
    /// binary started with plain `cargo run` or `cargo test` finds it too.
    /// `MIX_ENV` selects the environment; without it the `prod` and `test`
    /// profiles use `prod` and `test`, and every other profile uses `dev`, as
    /// `dreamvm run` does. `MIX_BUILD_PATH` replaces `_build/<MIX_ENV>`.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if no `dreamvm.toml` is found, configuration
    /// parsing/validation fails, a required Cargo feature (`beam-core` /
    /// `beam-std`) is disabled, or a required OTP/Elixir runtime root cannot be
    /// resolved.
    #[cfg(feature = "config")]
    pub fn from_project() -> Result<Self, ConfigError> {
        let cwd = std::env::current_dir().map_err(|source| {
            ConfigError::ProjectConfig(crate::config::UnifiedConfigError::Io {
                path: std::path::PathBuf::from("."),
                source,
            })
        })?;
        Self::from_project_dir(&cwd)
    }

    /// Like [`Self::from_project`], resolving Mix subprojects from `build`.
    ///
    /// `build` names where Mix built the project's Mix subprojects, such as
    /// the [`MixBuild`](crate::config::MixBuild) passed to
    /// `dreamvm::toolchain::compile_mix_project`. It applies only to Mix
    /// subprojects and wins over `MIX_ENV`, `MIX_BUILD_PATH`, and any default
    /// Mix entries in `DREAMVM_BEAM_LIB_DIRS`, while keeping rebar3, Gleam,
    /// `[[project.applications]]`, and non-Mix `DREAMVM_BEAM_LIB_DIRS` entries
    /// on their existing resolution.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] on missing manifest, invalid configuration,
    /// missing Cargo feature, or unresolved runtime roots.
    #[cfg(feature = "config")]
    pub fn from_project_with_mix_build(
        build: &crate::config::MixBuild,
    ) -> Result<Self, ConfigError> {
        let cwd = std::env::current_dir().map_err(|source| {
            ConfigError::ProjectConfig(crate::config::UnifiedConfigError::Io {
                path: std::path::PathBuf::from("."),
                source,
            })
        })?;
        Self::from_project_dir_with_mix_build(&cwd, build)
    }

    /// Like [`Self::from_project`], starting upward `dreamvm.toml` discovery
    /// from `start_dir` (when `DREAMVM_CONFIG` is not set).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] on missing manifest, invalid configuration,
    /// missing Cargo feature, or unresolved runtime roots.
    #[cfg(feature = "config")]
    pub fn from_project_dir(start_dir: &Path) -> Result<Self, ConfigError> {
        let env = crate::config::unified::UnifiedEnvOverrides::from_process_env()?;
        let locked = std::env::var("DREAMVM_PROJECT_LOCKED")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"));
        Self::from_project_dir_with_env(start_dir, &env, locked, None)
    }

    /// Like [`Self::from_project_dir`], resolving Mix subprojects from `build`.
    ///
    /// `build` applies only to Mix subprojects (winning over `MIX_ENV`,
    /// `MIX_BUILD_PATH`, and default Mix entries in `DREAMVM_BEAM_LIB_DIRS`)
    /// while preserving rebar3, Gleam, `[[project.applications]]`, and non-Mix
    /// `DREAMVM_BEAM_LIB_DIRS` entries.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] on missing manifest, invalid configuration,
    /// missing Cargo feature, or unresolved runtime roots.
    #[cfg(feature = "config")]
    pub fn from_project_dir_with_mix_build(
        start_dir: &Path,
        build: &crate::config::MixBuild,
    ) -> Result<Self, ConfigError> {
        let env = crate::config::unified::UnifiedEnvOverrides::from_process_env()?;
        let locked = std::env::var("DREAMVM_PROJECT_LOCKED")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"));
        Self::from_project_dir_with_env(start_dir, &env, locked, Some(build))
    }

    #[cfg(feature = "config")]
    fn from_project_dir_with_env(
        start_dir: &Path,
        env: &crate::config::unified::UnifiedEnvOverrides,
        locked: bool,
        mix_build: Option<&crate::config::MixBuild>,
    ) -> Result<Self, ConfigError> {
        use crate::config::unified::{
            MAX_SCHEDULER_THREADS, ManifestSearch, ProjectRuntime, SubcommandKind,
            UnifiedCliOverrides, discover_project_root, load_and_resolve_unified,
        };

        let cli = UnifiedCliOverrides {
            locked,
            ..UnifiedCliOverrides::default()
        };

        if env.config_path.is_none()
            && (!start_dir.exists() || discover_project_root(start_dir)?.is_none())
        {
            return Err(ConfigError::ProjectNotFound {
                start_dir: start_dir.to_path_buf(),
            });
        }

        let loaded = load_and_resolve_unified(
            start_dir,
            ManifestSearch::Upward,
            SubcommandKind::Run,
            &cli,
            env,
        )?;
        let (manifest_dir, resolved) = (loaded.dir, loaded.resolved);
        let eff = &resolved.effective;
        let is_non_default = |key: &str| {
            resolved
                .provenance_of(key)
                .is_some_and(|r| !matches!(r, crate::config::unified::ConfigRung::Default))
        };

        let mut cfg = Self::new();
        let default_scheds = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .clamp(1, MAX_SCHEDULER_THREADS);
        cfg = cfg.schedulers(eff.schedulers.unwrap_or(default_scheds));
        if let Some(dcpu) = eff.dirty_cpu_schedulers {
            cfg = cfg.dirty_cpu_schedulers(dcpu);
        }
        cfg = cfg.dirty_io_schedulers(eff.dirty_io_schedulers);
        cfg = cfg.async_threads(eff.async_threads);
        if let Some(ref node) = eff.node_name {
            cfg = cfg.node_name(node.clone());
        }
        cfg = cfg.drain_timeout(eff.shutdown_timeout.as_duration());
        cfg = match eff.slice_reductions {
            crate::config::SlicePolicyConfig::Preemptive(reds) => cfg.slice_reductions(reds),
            crate::config::SlicePolicyConfig::Cooperative => cfg.cooperative_scheduling(),
        };
        cfg = cfg.process_limit(ProcessLimit::new(eff.max_processes as u64)?);
        cfg = cfg.atom_limit(AtomLimit::new(eff.max_atoms as u64)?);
        if is_non_default("limits.max_ports") {
            cfg = cfg.port_limit(eff.max_ports);
        }
        if is_non_default("limits.max_ets_tables") {
            cfg = cfg.ets_limit(u32::try_from(eff.max_ets_tables).unwrap_or(u32::MAX));
        }
        if let Some(mem) = eff.max_memory {
            cfg = cfg.max_memory(mem.as_bytes());
        }

        let cfg_otp = eff
            .toolchain_otp_root
            .as_deref()
            .map(|p| resolved.anchor_path("toolchain.otp_root", p, &manifest_dir));
        let cfg_elixir = eff
            .toolchain_elixir_root
            .as_deref()
            .map(|p| resolved.anchor_path("toolchain.elixir_root", p, &manifest_dir));

        match eff.runtime {
            ProjectRuntime::None => {
                cfg = cfg.native_only();
            }
            ProjectRuntime::Minimal => {
                #[cfg(not(feature = "beam-core"))]
                {
                    let _ = (&cfg_otp, &cfg_elixir);
                    return Err(ConfigError::MissingCargoFeature {
                        runtime: "minimal",
                        feature: "beam-core",
                    });
                }
                #[cfg(feature = "beam-core")]
                {
                    let _ = (&cfg_otp, &cfg_elixir);
                }
            }
            ProjectRuntime::Otp => {
                #[cfg(not(feature = "beam-std"))]
                {
                    let _ = (&cfg_otp, &cfg_elixir);
                    return Err(ConfigError::MissingCargoFeature {
                        runtime: "otp",
                        feature: "beam-std",
                    });
                }
                #[cfg(feature = "beam-std")]
                {
                    cfg = attach_otp_runtime(cfg, cfg_otp.as_deref())?;
                }
            }
            ProjectRuntime::Elixir => {
                #[cfg(not(feature = "beam-std"))]
                {
                    let _ = (&cfg_otp, &cfg_elixir);
                    return Err(ConfigError::MissingCargoFeature {
                        runtime: "elixir",
                        feature: "beam-std",
                    });
                }
                #[cfg(feature = "beam-std")]
                {
                    cfg = attach_elixir_runtime(cfg, cfg_otp.as_deref(), cfg_elixir.as_deref())?;
                }
            }
        }

        #[cfg(not(feature = "beam-core"))]
        let _ = mix_build;

        #[cfg(feature = "beam-core")]
        if eff.runtime != ProjectRuntime::None {
            for cp in &eff.code_paths {
                cfg =
                    cfg.library_dir(resolved.anchor_path("project.code_paths", cp, &manifest_dir));
            }
            // An explicit Mix build applies only to Mix subprojects; rebar3,
            // Gleam, [[project.applications]], and non-Mix DREAMVM_BEAM_LIB_DIRS
            // entries keep their existing resolution.
            let lib_dirs = match (mix_build, std::env::var_os("DREAMVM_BEAM_LIB_DIRS")) {
                (Some(build), Some(env_dirs)) => {
                    let profile_build =
                        crate::config::unified::MixBuild::for_profile(&resolved.active_profile);
                    let default_mix_dirs = eff.mix_lib_dirs(&manifest_dir, &profile_build);
                    let mut dirs = eff.mix_lib_dirs(&manifest_dir, build);
                    for dir in std::env::split_paths(&env_dirs) {
                        if !dir.as_os_str().is_empty()
                            && !default_mix_dirs.contains(&dir)
                            && !dirs.contains(&dir)
                        {
                            dirs.push(dir);
                        }
                    }
                    dirs
                }
                (Some(build), None) => {
                    let profile_build =
                        crate::config::unified::MixBuild::for_profile(&resolved.active_profile);
                    let mut dirs = eff.mix_lib_dirs(&manifest_dir, build);
                    for dir in eff.non_mix_beam_lib_dirs(&manifest_dir, &profile_build) {
                        if !dirs.contains(&dir) {
                            dirs.push(dir);
                        }
                    }
                    dirs
                }
                (None, Some(lib_dirs)) => std::env::split_paths(&lib_dirs).collect(),
                (None, None) => eff.beam_lib_dirs(
                    &manifest_dir,
                    &crate::config::unified::MixBuild::for_profile(&resolved.active_profile),
                ),
            };
            for dir in lib_dirs {
                if !dir.as_os_str().is_empty() {
                    cfg = cfg.library_dir(dir);
                }
            }
            if !eff.start_apps.is_empty() {
                cfg = cfg.start_applications(eff.start_apps.iter().cloned());
            }
        }
        #[cfg(any(feature = "beam-core", feature = "logging"))]
        if is_non_default("logging.level") {
            cfg.logger_level = Some(eff.log_level.clone());
        }
        #[cfg(feature = "logging")]
        if is_non_default("logging.ring_capacity") {
            cfg.log_ring_capacity = Some(eff.log_ring_capacity);
        }

        Ok(cfg)
    }
}

/// Errors returned while constructing a [`VmConfig`] from runtime discovery,
/// embedded runtime bundles, or a `dreamvm.toml` project manifest.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// Required OTP or Elixir runtime root could not be resolved from env,
    /// `dreamvm.toml`, embedded archives, or `PATH`.
    #[error(
        "missing {runtime} runtime root: run via `dreamvm run`, enable \
         `features = [\"embedded-{runtime}\"]`, install Erlang/Elixir \
         (`mise install`), or set {env_var}"
    )]
    MissingRuntimeRoot {
        /// `"otp"` or `"elixir"`.
        runtime: &'static str,
        /// Primary environment variable (`"DREAMVM_OTP_ROOT"` or `"DREAMVM_ELIXIR_ROOT"`).
        env_var: &'static str,
    },
    /// An explicitly configured OTP or Elixir root directory is invalid.
    #[error(transparent)]
    InvalidRuntimeRoot(#[from] crate::toolchain_discovery::DiscoveryError),
    /// Failed to assemble a compiled-in embedded [`RuntimeBundle`].
    #[cfg(feature = "beam-core")]
    #[error("embedded runtime bundle error: {0}")]
    RuntimeBundle(#[from] dreamvm_core_code::RuntimeBundleError),
    /// No `dreamvm.toml` was found in `start_dir` or any parent directory up to `.git`.
    #[cfg(feature = "config")]
    #[error("no `dreamvm.toml` found in `{}` or any parent directory", start_dir.display())]
    ProjectNotFound {
        /// Starting directory for upward discovery.
        start_dir: std::path::PathBuf,
    },
    /// Failed to load, parse, or validate `dreamvm.toml`.
    #[cfg(feature = "config")]
    #[error(transparent)]
    ProjectConfig(#[from] crate::config::UnifiedConfigError),
    /// Project manifest requested a runtime tier not compiled into this binary.
    #[cfg(feature = "config")]
    #[error(
        "project requires `runtime = \"{runtime}\"` but this binary was built without the `{feature}` Cargo feature"
    )]
    MissingCargoFeature {
        /// Configured `[project] runtime`.
        runtime: &'static str,
        /// Required Cargo feature name.
        feature: &'static str,
    },
    /// Configured process or atom limit was outside OTP bounds.
    #[error("invalid VM limit: {0}")]
    Limit(#[from] LimitError),
}

#[cfg(feature = "beam-std")]
fn toolchain_roots_from_cwd()
-> Result<(Option<std::path::PathBuf>, Option<std::path::PathBuf>), ConfigError> {
    #[cfg(feature = "config")]
    {
        use crate::config::unified::{
            ManifestSearch, SubcommandKind, UnifiedCliOverrides, UnifiedEnvOverrides,
            discover_project_root, load_and_resolve_unified,
        };
        let env = UnifiedEnvOverrides::from_process_env()?;
        let locked = std::env::var("DREAMVM_PROJECT_LOCKED")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"));
        let cli = UnifiedCliOverrides {
            locked,
            ..UnifiedCliOverrides::default()
        };
        let cwd = match std::env::current_dir() {
            Ok(dir) => dir,
            Err(_) if env.config_path.is_none() => return Ok((None, None)),
            Err(source) => {
                return Err(ConfigError::ProjectConfig(
                    crate::config::UnifiedConfigError::Io {
                        path: std::path::PathBuf::from("."),
                        source,
                    },
                ));
            }
        };
        if env.config_path.is_none() && discover_project_root(&cwd)?.is_none() {
            return Ok((None, None));
        }
        let loaded = load_and_resolve_unified(
            &cwd,
            ManifestSearch::Upward,
            SubcommandKind::Run,
            &cli,
            &env,
        )?;
        let (manifest_dir, resolved) = (loaded.dir, loaded.resolved);
        Ok((
            resolved
                .effective
                .toolchain_otp_root
                .as_deref()
                .map(|p| resolved.anchor_path("toolchain.otp_root", p, &manifest_dir)),
            resolved
                .effective
                .toolchain_elixir_root
                .as_deref()
                .map(|p| resolved.anchor_path("toolchain.elixir_root", p, &manifest_dir)),
        ))
    }
    #[cfg(not(feature = "config"))]
    {
        Ok((None, None))
    }
}

#[cfg(feature = "beam-std")]
enum ResolvedRuntimeSource {
    OnDisk(std::path::PathBuf),
    #[cfg(feature = "embedded-otp")]
    Embedded(EmbeddedArchive),
}

#[cfg(feature = "beam-std")]
fn resolve_otp_source(config_root: Option<&Path>) -> Result<ResolvedRuntimeSource, ConfigError> {
    let env_root = std::env::var_os("DREAMVM_OTP_ROOT");
    // Steps 1 & 2: explicit env -> [toolchain] otp_root
    if let Some(root) =
        crate::toolchain_discovery::discover_otp_root_with(env_root.as_deref(), config_root, None)?
    {
        return Ok(ResolvedRuntimeSource::OnDisk(root));
    }
    // Step 3: compiled-in embedded OTP archive
    #[cfg(feature = "embedded-otp")]
    if let Some(archive) = dreamvm_embedded_bundles::embedded_otp() {
        return Ok(ResolvedRuntimeSource::Embedded(archive));
    }
    // Step 4: sanctioned PATH discovery
    let path_var = std::env::var_os("PATH");
    if let Some(root) =
        crate::toolchain_discovery::discover_otp_root_with(None, None, path_var.as_deref())?
    {
        return Ok(ResolvedRuntimeSource::OnDisk(root));
    }
    // Step 5: typed error
    Err(ConfigError::MissingRuntimeRoot {
        runtime: "otp",
        env_var: "DREAMVM_OTP_ROOT",
    })
}

#[cfg(feature = "beam-std")]
fn resolve_elixir_source(config_root: Option<&Path>) -> Result<ResolvedRuntimeSource, ConfigError> {
    let env_root = std::env::var_os("DREAMVM_ELIXIR_ROOT");
    // Steps 1 & 2: explicit env -> [toolchain] elixir_root
    if let Some(root) = crate::toolchain_discovery::discover_elixir_root_with(
        env_root.as_deref(),
        config_root,
        None,
    )? {
        return Ok(ResolvedRuntimeSource::OnDisk(root));
    }
    // Step 3: compiled-in embedded Elixir archive
    #[cfg(feature = "embedded-elixir")]
    if let Some(archive) = dreamvm_embedded_bundles::embedded_elixir() {
        return Ok(ResolvedRuntimeSource::Embedded(archive));
    }
    // Step 4: sanctioned PATH discovery
    let path_var = std::env::var_os("PATH");
    if let Some(root) =
        crate::toolchain_discovery::discover_elixir_root_with(None, None, path_var.as_deref())?
    {
        return Ok(ResolvedRuntimeSource::OnDisk(root));
    }
    // Step 5: typed error
    Err(ConfigError::MissingRuntimeRoot {
        runtime: "elixir",
        env_var: "DREAMVM_ELIXIR_ROOT",
    })
}

#[cfg(feature = "beam-std")]
fn attach_otp_runtime(
    mut cfg: VmConfig,
    config_otp: Option<&Path>,
) -> Result<VmConfig, ConfigError> {
    match resolve_otp_source(config_otp)? {
        ResolvedRuntimeSource::OnDisk(root) => {
            cfg = cfg
                .library_dir(root.join("lib"))
                .start_applications(["kernel", "stdlib"]);
        }
        #[cfg(feature = "embedded-otp")]
        ResolvedRuntimeSource::Embedded(archive) => {
            let bundle = RuntimeBundle::from_archives(
                dreamvm_core_code::RuntimeProfile::Otp,
                Some(archive),
                None,
                ApplicationBundle::empty(),
            )?;
            cfg = cfg.runtime_bundle(bundle);
        }
    }
    Ok(cfg)
}

#[cfg(feature = "beam-std")]
fn attach_elixir_runtime(
    mut cfg: VmConfig,
    config_otp: Option<&Path>,
    config_elixir: Option<&Path>,
) -> Result<VmConfig, ConfigError> {
    let otp = resolve_otp_source(config_otp)?;
    let elixir = resolve_elixir_source(config_elixir)?;
    match (otp, elixir) {
        #[cfg(feature = "embedded-elixir")]
        (ResolvedRuntimeSource::Embedded(otp_arc), ResolvedRuntimeSource::Embedded(ex_arc)) => {
            let bundle = RuntimeBundle::from_archives(
                dreamvm_core_code::RuntimeProfile::Elixir,
                Some(otp_arc),
                Some(ex_arc),
                ApplicationBundle::empty(),
            )?;
            cfg = cfg.runtime_bundle(bundle);
        }
        (otp_src, elixir_src) => {
            match otp_src {
                ResolvedRuntimeSource::OnDisk(root) => {
                    cfg = cfg.library_dir(root.join("lib"));
                }
                #[cfg(feature = "embedded-otp")]
                ResolvedRuntimeSource::Embedded(arc) => {
                    cfg = cfg.embedded_archive(arc);
                }
            }
            match elixir_src {
                ResolvedRuntimeSource::OnDisk(root) => {
                    cfg = cfg.library_dir(root.join("lib"));
                }
                #[cfg(feature = "embedded-otp")]
                ResolvedRuntimeSource::Embedded(arc) => {
                    cfg = cfg.embedded_archive(arc);
                }
            }
            cfg = cfg.start_applications(["kernel", "stdlib", "elixir"]);
        }
    }
    Ok(cfg)
}

/// A live-process limit for [`VmConfig::process_limit`], checked like `erl +P`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessLimit(pub(crate) dreamvm_core_actor::ProcessLimit);

impl Default for ProcessLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[doc(hidden)]
impl From<dreamvm_core_actor::ProcessLimit> for ProcessLimit {
    fn from(limit: dreamvm_core_actor::ProcessLimit) -> Self {
        Self(limit)
    }
}

impl ProcessLimit {
    /// Default process table capacity (`1,048,576`, matching `erl +P`).
    pub const DEFAULT: Self = Self(dreamvm_core_actor::ProcessLimit::DEFAULT);

    /// A limit of at least `requested` processes. As `erl` does, the value is
    /// rounded up to a power of two, which `erlang:system_info(process_limit)`
    /// then reports.
    ///
    /// # Errors
    ///
    /// Returns [`LimitError`] outside `1_024..=134_217_727`, where `erl`
    /// reports `bad number of processes`.
    pub const fn new(requested: u64) -> Result<Self, LimitError> {
        match dreamvm_core_actor::ProcessLimit::from_request(requested) {
            Some(limit) => Ok(Self(limit)),
            None => Err(LimitError {
                requested,
                min: dreamvm_core_actor::ProcessLimit::MIN_REQUEST,
                max: dreamvm_core_actor::ProcessLimit::MAX_REQUEST,
            }),
        }
    }

    /// The number of processes that may exist at once.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.table_size()
    }
}

/// An atom table limit for [`VmConfig::atom_limit`], checked like `erl +t`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtomLimit(pub(crate) dreamvm_core_word::AtomLimit);

impl Default for AtomLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[doc(hidden)]
impl From<dreamvm_core_word::AtomLimit> for AtomLimit {
    fn from(limit: dreamvm_core_word::AtomLimit) -> Self {
        Self(limit)
    }
}

impl AtomLimit {
    /// Default atom table capacity (`1,048,576`, matching `erl +t`).
    pub const DEFAULT: Self = Self(dreamvm_core_word::AtomLimit::DEFAULT);

    /// A limit of `requested` atoms, which `erlang:system_info(atom_limit)`
    /// reports.
    ///
    /// # Errors
    ///
    /// Returns [`LimitError`] outside `8_192..=2_147_483_647`, where `erl`
    /// reports `bad atom table size`.
    pub const fn new(requested: u64) -> Result<Self, LimitError> {
        match dreamvm_core_word::AtomLimit::from_request(requested) {
            Some(limit) => Ok(Self(limit)),
            None => Err(LimitError {
                requested,
                min: dreamvm_core_word::AtomLimit::MIN_REQUEST,
                max: dreamvm_core_word::AtomLimit::MAX_REQUEST,
            }),
        }
    }

    /// The limit `erlang:system_info(atom_limit)` reports.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.reported()
    }
}

/// A [`ProcessLimit`] or [`AtomLimit`] request outside the range `erl` accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("limit {requested} is outside {min}..={max}")]
pub struct LimitError {
    /// The rejected value.
    pub requested: u64,
    /// The smallest accepted value.
    pub min: u64,
    /// The largest accepted value.
    pub max: u64,
}

/// Adds a `VmConfig::library_dir` to `cp`: a directory of `.beam` files itself,
/// or an OTP-style `lib` directory by each application's `ebin`. A directory
/// that does not exist adds nothing, so an optional library can be absent; one
/// that exists but cannot be read, or whose entries cannot, is an error.
#[cfg(feature = "beam-core")]
fn add_library_dir(cp: &mut CodePath, lib_dir: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(lib_dir) {
        Ok(entries) => entries.collect::<std::io::Result<Vec<_>>>()?,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(source),
    };
    if entries
        .iter()
        .any(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("beam"))
    {
        cp.add_pathz(lib_dir.to_path_buf());
        return Ok(());
    }
    for entry in entries {
        let ebin = entry.path().join("ebin");
        if ebin.is_dir() {
            cp.add_pathz(ebin);
        }
    }
    cp.add_pathz(lib_dir.to_path_buf());
    Ok(())
}

/// The OTP installation root for a `kernel` application's `ebin` directory, when
/// it sits in the conventional `<root>/lib/kernel-<vsn>/ebin` layout.
#[cfg(feature = "beam-core")]
fn otp_root_of_kernel_ebin(ebin: &Path) -> Option<std::path::PathBuf> {
    fn named(path: &Path) -> Option<&str> {
        path.file_name().and_then(|name| name.to_str())
    }
    let application = ebin.parent()?;
    let lib = application.parent()?;
    (named(ebin) == Some("ebin")
        && named(application).is_some_and(|name| name == "kernel" || name.starts_with("kernel-"))
        && named(lib) == Some("lib"))
    .then(|| lib.parent().map(Path::to_path_buf))
    .flatten()
}

/// The flags `erlexec` puts before the user's: `-root`, `-bindir`, and
/// `-progname`, then `-home` when `HOME` is set. `root` is the installation
/// whose `lib` holds `kernel`, found from a `kernel.app` in the conventional
/// `<root>/lib/kernel-<vsn>/ebin` layout; with `kernel` anywhere else the three
/// flags are left out. OTP's code server reads `root` at startup. `bindir`
/// is [`dreamvm_core_code::otp_bindir`], where kernel finds `inet_gethost`.
#[cfg(feature = "beam-core")]
fn erlexec_flags(
    code_path: &CodePath,
    env: &dreamvm_resources::env_store::EnvStore,
) -> Vec<(Atom, Vec<String>)> {
    let mut flags = Vec::new();
    let root = code_path.get_path().iter().find_map(|dir| {
        // <root>/lib/kernel-<vsn>/ebin/kernel.app
        let kernel_app = dir.join("kernel.app");
        (kernel_app.is_file() || code_path.embedded_read_file(&kernel_app).is_some())
            .then(|| otp_root_of_kernel_ebin(dir))
            .flatten()
    });
    if let Some(root) = root {
        let bindir = dreamvm_core_code::otp_bindir(&root, code_path.embedded_otp_archive());
        flags.push((
            Atom::known("root"),
            vec![root.to_string_lossy().into_owned()],
        ));
        if let Some(bindir) = bindir {
            flags.push((
                Atom::known("bindir"),
                vec![bindir.to_string_lossy().into_owned()],
            ));
        }
        flags.push((Atom::known("progname"), vec!["erl".to_owned()]));
    }
    if let Some(home) = env.get("HOME") {
        flags.push((
            Atom::known("home"),
            vec![home.to_string_lossy().into_owned()],
        ));
    }
    flags
}

/// Starts and registers the embedded `init` surrogate before any user code
/// runs; an embedded VM does not boot OTP's own `init`.
#[cfg(feature = "beam-core")]
fn start_host_init(
    node: &Node,
    (flags, plain): (Vec<(Atom, Vec<String>)>, Vec<String>),
) -> Result<ProcessHandle, BootError> {
    let charlist = |s: &String| {
        s.chars()
            .map(|c| i64::from(u32::from(c)))
            .collect::<Vec<i64>>()
    };
    let flags: Vec<(Atom, Vec<Vec<i64>>)> = flags
        .iter()
        .map(|(flag, values)| (flag.clone(), values.iter().map(charlist).collect()))
        .collect();
    let plain: Vec<Vec<i64>> = plain.iter().map(charlist).collect();
    let failed = |detail: String| {
        BootError::Beam(Box::new(BeamBootError::new(
            BeamBootStage::RuntimeService,
            detail,
        )))
    };
    let args = [
        OwnedTerm::encode(&flags).map_err(|e| failed(format!("init arguments: {e}")))?,
        OwnedTerm::encode(&plain).map_err(|e| failed(format!("init plain arguments: {e}")))?,
    ];
    let (_, pid): (Atom, Pid) = node
        .eval_blocking::<(Atom, Pid)>("dreamvm_host_init", "start", &args, Duration::from_secs(5))
        .map_err(|e| failed(format!("init surrogate did not start: {e}")))?;
    node.try_assume_pid_scope(&pid)
        .map_err(|e| failed(format!("init surrogate pid: {e}")))
}

/// Starts `kernel`, `stdlib`, and `applications` the way the CLI does without
/// a boot script: OTP's `application_controller` from `kernel.app`, the logger,
/// then `application:ensure_all_started/1` for each application, all in one
/// `dreamvm_boot_driver` process.
#[cfg(feature = "beam-core")]
fn boot_applications(
    node: &Node,
    code_path: &CodePath,
    applications: &[String],
    logger_level: Option<&str>,
) -> Result<(), BootError> {
    use erly_etf::Term as EtfTerm;
    let beam_error = |error: BeamBootError| BootError::Beam(Box::new(error));
    let atom = |name: &str| {
        Atom::from_utf8(name.as_bytes())
            .map(EtfTerm::Atom)
            .map_err(|source| beam_error(BeamBootError::invalid_application_name_err(name, source)))
    };
    let list = |elements: Vec<EtfTerm>| EtfTerm::List {
        elements,
        tail: Box::new(EtfTerm::Nil),
    };
    let mfa = |m: &str, f: &str, args: Vec<EtfTerm>| -> Result<EtfTerm, BootError> {
        Ok(EtfTerm::Tuple(vec![atom(m)?, atom(f)?, list(args)]))
    };
    let apply = |m: &str, f: &str, args: Vec<EtfTerm>| -> Result<EtfTerm, BootError> {
        Ok(EtfTerm::Tuple(vec![atom("apply")?, mfa(m, f, args)?]))
    };

    let failed = |source: crate::boot_error::BootExecError| {
        beam_error(BeamBootError::application_boot(source))
    };
    let invalid = |detail| {
        failed(crate::boot_error::BootExecError::Script(Box::new(
            std::io::Error::other(detail),
        )))
    };
    let eval_error = |error| failed(crate::boot_error::BootExecError::Script(Box::new(error)));
    let timeout = Duration::from_secs(5);
    type InitArgument = (Atom, Vec<Vec<Vec<u32>>>);
    let read_argument = |name| -> Result<Option<InitArgument>, BootError> {
        let term: OwnedTerm = node
            .eval_blocking("init", "get_argument", &[Atom::known(name)], timeout)
            .map_err(eval_error)?;
        Ok(term.decode().ok())
    };
    let root = read_argument("root")?
        .filter(|(tag, _)| tag.as_str() == "ok")
        .and_then(|(_, groups)| {
            let [group] = groups.as_slice() else {
                return None;
            };
            let [path] = group.as_slice() else {
                return None;
            };
            path.iter()
                .copied()
                .map(char::from_u32)
                .collect::<Option<String>>()
        })
        .filter(|path| !path.is_empty())
        .ok_or_else(|| invalid("kernel requires one nonempty init root directory".to_owned()))?;
    let embedded = read_argument("mode")?.is_some_and(|(_, groups)| {
        groups.first().is_some_and(|group| {
            matches!(group.as_slice(), [mode]
            if mode.iter().copied().eq("embedded".chars().map(u32::from)))
        })
    });
    let lib = Path::new(&root).join("lib");
    if !embedded
        && !code_path.loader_virtual_list_dir(&lib).map_or_else(
            || std::fs::read_dir(&lib).is_ok(),
            |entries| entries.is_some(),
        )
    {
        return Err(invalid(format!("kernel cannot list {}", lib.display())));
    }
    for dir in code_path.get_path() {
        if !code_path.is_valid_path_entry(dir) {
            return Err(invalid(format!(
                "invalid code path directory {}",
                dir.display()
            )));
        }
    }

    let ok: Atom = node
        .eval_blocking("dreamvm_user_io", "ensure_preloaded_processes", (), timeout)
        .map_err(eval_error)?;
    if ok.as_str() != "ok" {
        return Err(invalid(format!(
            "could not start OTP loader services: {ok}"
        )));
    }
    let dirs: Vec<Vec<u32>> = code_path
        .get_path()
        .iter()
        .map(|dir| dir.to_string_lossy().chars().map(u32::from).collect())
        .collect();
    let ok: Atom = node
        .eval_blocking("erl_prim_loader", "set_path", &[dirs], timeout)
        .map_err(eval_error)?;
    if ok.as_str() != "ok" {
        return Err(invalid(format!("erl_prim_loader:set_path/1 returned {ok}")));
    }

    let keys = dreamvm_core_code::kernel_app_keys_from_code_path(code_path)
        .map_err(|e| beam_error(BeamBootError::kernel_application(e)))?;
    let kernel = dreamvm_core_code::pack_app_descriptor_etf("kernel", &keys)
        .map_err(|e| beam_error(BeamBootError::kernel_application(e)))?;
    // code:start_link/0 loads its helpers before the code server takes ownership.
    // Warm their actual exports while the VM can still autoload missing images.
    let mut script = Vec::new();
    for module in [
        "code",
        "code_server",
        "error_handler",
        "beam_lib",
        "binary",
        "ets",
        "filename",
        "gb_sets",
        "gb_trees",
        "lists",
        "os",
        "unicode",
        "erl_features",
        "persistent_term",
        "maps",
        "file",
    ] {
        script.push(apply(module, "module_info", vec![atom("module")?])?);
    }
    script.push(EtfTerm::Tuple(vec![
        atom("kernel_process")?,
        atom("application_controller")?,
        mfa("application_controller", "start", vec![kernel])?,
    ]));
    #[cfg(feature = "logging")]
    for instruction in crate::logging::make_logger_preamble(true) {
        match instruction {
            dreamvm_core_code::BootInstruction::KernelProcess(entry) => {
                script.push(EtfTerm::Tuple(vec![
                    atom("kernel_process")?,
                    EtfTerm::Atom(entry.name),
                    EtfTerm::Tuple(vec![
                        EtfTerm::Atom(entry.module),
                        EtfTerm::Atom(entry.function),
                        list(entry.args),
                    ]),
                ]));
            }
            dreamvm_core_code::BootInstruction::Apply(entry) => {
                script.push(EtfTerm::Tuple(vec![
                    atom("apply")?,
                    EtfTerm::Tuple(vec![
                        EtfTerm::Atom(entry.module),
                        EtfTerm::Atom(entry.function),
                        list(entry.args),
                    ]),
                ]));
            }
            _ => {}
        }
    }
    let mut started: Vec<&str> = Vec::new();
    for application in ["kernel", "stdlib"]
        .into_iter()
        .chain(applications.iter().map(String::as_str))
    {
        if started.contains(&application) {
            continue;
        }
        started.push(application);
        script.push(apply(
            "dreamvm_boot_driver",
            "ensure_application_started",
            vec![atom(application)?],
        )?);
        if application == "kernel" {
            // kernel starts the logger; set the selected level before the
            // remaining applications log anything.
            if let Some(level) = logger_level {
                script.push(apply(
                    "logger",
                    "set_primary_config",
                    vec![atom("level")?, atom(level)?],
                )?);
            }
        }
    }

    let inner = &node.core.inner;
    let code = node
        .core
        .current_code_server_view()
        .ok_or_else(|| invalid("kernel boot requires BEAM execution".to_owned()))?;
    let script = crate::raw_gen_server::term_to_slab(inner, &list(script))
        .map_err(|e| failed(crate::boot_error::BootExecError::Script(Box::new(e))))?;
    let script = OwnedTerm::from_vm_slab(
        script,
        Arc::clone(&inner.atoms),
        Some(Arc::clone(&inner.resources)),
        Some(Arc::clone(&inner.nodes)),
        inner.node_atom.clone(),
        inner.creation(),
    );
    code.current().arm_boot_handoff();
    // init runs the script, so the kernel processes it starts are init's.
    let result: OwnedTerm = node
        .eval_blocking(
            "dreamvm_host_init",
            "boot",
            &[script],
            Duration::from_secs(60),
        )
        .map_err(|e| failed(crate::boot_error::BootExecError::Script(Box::new(e))))?;
    if let Ok((tag, reason)) = result.decode::<(Atom, OwnedTerm)>()
        && tag.as_str() == "error"
    {
        return Err(failed(boot_failure(reason)));
    }
    if !code.current().code_server_started() {
        return Err(invalid(
            "OTP code server did not take over code loading".to_owned(),
        ));
    }
    let guest_path: Vec<Vec<u32>> = node
        .eval_blocking("code", "get_path", (), timeout)
        .map_err(eval_error)?;
    let guest_path: Vec<String> = guest_path
        .into_iter()
        .filter_map(|dir| dir.into_iter().map(char::from_u32).collect())
        .collect();
    for dir in code_path.get_path() {
        if !guest_path.iter().any(|entry| Path::new(entry) == dir) {
            return Err(invalid(format!(
                "OTP code server rejected path {}",
                dir.display()
            )));
        }
    }
    Ok(())
}

/// Reads the `Reason` of `dreamvm_boot_driver`'s `{boot_failed, Reason}`.
#[cfg(feature = "beam-core")]
fn boot_failure(reason: OwnedTerm) -> crate::boot_error::BootExecError {
    use crate::boot_error::BootExecError;
    type Apply = (Atom, Atom, Atom, i64, (Atom, OwnedTerm, OwnedTerm));
    type Kernel = (Atom, Atom, Atom, Atom, i64, OwnedTerm);
    if let Ok((_, module, function, arity, (_, cause, _))) = reason.decode::<Apply>()
        && let Ok(arity) = u32::try_from(arity)
    {
        // `application:ensure_all_started/1` reports an application without
        // a `.app` file as `{App, {"no such file or directory", "App.app"}}`.
        if let Ok((application, (error, _))) = cause.decode::<(Atom, (Vec<u32>, OwnedTerm))>()
            && error
                .iter()
                .copied()
                .eq("no such file or directory".chars().map(u32::from))
        {
            return BootExecError::MissingApplication { application };
        }
        return BootExecError::ApplyFailed {
            mfa: Mfa::new(module, function, arity),
            reason: cause,
        };
    }
    if let Ok((_, name, module, function, arity, cause)) = reason.decode::<Kernel>()
        && let Ok(arity) = u32::try_from(arity)
    {
        return BootExecError::KernelProcess {
            name,
            mfa: Mfa::new(module, function, arity),
            reason: cause,
        };
    }
    BootExecError::Script(Box::new(std::io::Error::other(format!(
        "application boot failed: {}",
        reason.display_limited(1024)
    ))))
}

#[cfg(all(test, feature = "beam-core"))]
mod boot_failure_tests {
    use super::*;
    use crate::boot_error::BootExecError;

    /// The kernel-process failure keeps the start MFA the embedded driver
    /// reports, and its Display names the producing invocation.
    #[test]
    fn a_kernel_process_failure_keeps_its_start_mfa() {
        let driver_reason = OwnedTerm::encode(&(
            atom("kernel_process"),
            atom("logger"),
            atom("logger"),
            atom("start"),
            1_i64,
            atom("badarg"),
        ))
        .expect("the driver reason encodes");
        let error = boot_failure(driver_reason);
        let BootExecError::KernelProcess {
            name,
            mfa,
            reason: cause,
        } = error
        else {
            panic!("expected a kernel_process failure");
        };
        assert_eq!(name, atom("logger"));
        assert_eq!(
            (mfa.module, mfa.function, mfa.arity),
            (atom("logger"), atom("start"), 1)
        );
        assert_eq!(cause.as_atom(), Some(atom("badarg")));
        let display = boot_failure(
            OwnedTerm::encode(&(
                atom("kernel_process"),
                atom("logger"),
                atom("logger"),
                atom("start"),
                1_i64,
                atom("badarg"),
            ))
            .expect("the driver reason encodes"),
        )
        .to_string();
        assert!(
            display.contains("logger:start/1"),
            "the Display names the start MFA: {display}"
        );
    }
}

/// Owned embedded DREAM virtual machine.
pub struct Vm {
    core: Option<CoreVm>,
    node: Node,
    #[cfg(feature = "beam-core")]
    _native_children: Option<Arc<crate::native_children::NativeChildHost>>,
    /// The embedded `init` surrogate, which outlives every other process.
    #[cfg(feature = "beam-core")]
    host_init: Option<ProcessHandle>,
    /// Whether `init` booted OTP applications that it must shut down.
    #[cfg(feature = "beam-core")]
    booted_applications: bool,
    _child_cleanup: Option<ChildCommandGuard>,
}

impl Vm {
    #[cfg_attr(not(feature = "beam-core"), allow(unused_mut))]
    /// The boot boundary: an aborting panic strategy cannot contain process panics, and a
    /// panic while the VM is constructed becomes [`BootError::BootPanicked`] instead of
    /// unwinding into the embedder.
    fn start_sync(config: VmConfig) -> Result<Self, BootError> {
        if cfg!(panic = "abort") {
            return Err(BootError::PanicAbort);
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Self::construct(config)))
            .unwrap_or(Err(BootError::BootPanicked))
    }

    fn construct(config: VmConfig) -> Result<Self, BootError> {
        // Only the BEAM build takes the runtime bundle out of the config.
        #[cfg(feature = "beam-core")]
        let mut config = config;
        #[cfg(feature = "beam-core")]
        if config.force_native_only
            && (!config.start_applications.is_empty()
                || !config.library_dirs.is_empty()
                || config.runtime_bundle.is_some()
                || config.app_bundle.is_some()
                || !config.embedded_archives.is_empty()
                || config.core.has_beam_modules())
        {
            return Err(BootError::Beam(Box::new(BeamBootError::new(
                BeamBootStage::ApplicationBoot,
                "cannot start OTP applications or load BEAM code when VmConfig::native_only() is enabled",
            ))));
        }

        let max_threads = config.core.max_threads_limit();
        let drain_timeout = config.core.drain_timeout_limit();
        let mut child_cleanup = None;
        if let Some(ref policy) = config.child_commands {
            child_cleanup = install_child_commands(config.core.env_store(), policy, false)
                .map_err(|e| BootError::Beam(Box::new(BeamBootError::child_commands(e))))?;
        }

        #[cfg(feature = "beam-core")]
        let mut application_code_path = None;
        // A runtime bundle's profile starts its base applications.
        #[cfg(feature = "beam-core")]
        let mut profile_applications: &[&str] = &[];
        #[cfg(feature = "beam-core")]
        if !config.force_native_only {
            let mut cp = CodePath::new();
            if let Some(rb) = config.runtime_bundle.take() {
                profile_applications = match rb.profile() {
                    dreamvm_core_code::RuntimeProfile::Minimal => &[],
                    dreamvm_core_code::RuntimeProfile::Otp => &["kernel", "stdlib"],
                    dreamvm_core_code::RuntimeProfile::Elixir => &["kernel", "stdlib", "elixir"],
                };
                rb.install(&mut cp);
            }
            if let Some(ab) = config.app_bundle.take() {
                ab.install(&mut cp);
            }
            for archive in config.embedded_archives.drain(..) {
                for ebin in archive.lib_ebin_dirs() {
                    cp.add_pathz(ebin);
                }
                cp.add_embedded_archive(archive);
            }
            for lib_dir in &config.library_dirs {
                add_library_dir(&mut cp, lib_dir).map_err(|source| {
                    BootError::Beam(Box::new(BeamBootError::new(
                        BeamBootStage::ApplicationBoot,
                        format!(
                            "cannot read the library directory `{}`: {source}",
                            lib_dir.display()
                        ),
                    )))
                })?;
            }
            // An Elixir VM finds the public `DreamVM` modules whichever Elixir it runs.
            if matches!(cp.resolve_module_name_cow("elixir"), Ok(Some(_))) {
                crate::support_modules::add_elixir_support_path(&mut cp);
            }
            application_code_path = Some(cp.clone());
            config.core = config.core.with_code_path(cp);
        }

        #[cfg(feature = "beam-core")]
        let runs_beam = !config.force_native_only;
        #[cfg(feature = "beam-core")]
        let init_arguments = {
            let mut flags = application_code_path
                .as_ref()
                .map_or_else(Vec::new, |cp| erlexec_flags(cp, config.core.env_store()));
            // There is no terminal: unless told otherwise, kernel's user_sup
            // starts DREAM's I/O server as `user`, which writes to stdout.
            if !config
                .init_flags
                .iter()
                .any(|(flag, _)| matches!(flag.as_str(), "user" | "nouser"))
            {
                flags.push((Atom::known("user"), vec!["dreamvm_user_io".to_owned()]));
            }
            flags.append(&mut config.init_flags);
            (flags, std::mem::take(&mut config.plain_arguments))
        };
        let core_vm = if config.force_native_only {
            CoreVm::start_native(config.core)?
        } else {
            CoreVm::start(config.core)?
        };
        let core_node = core_vm.node().clone();
        #[cfg(feature = "logging")]
        if let Some(backend) = core_node.inner.logging_backend() {
            let threshold = config
                .logger_level
                .as_deref()
                .and_then(crate::logging::Threshold::from_atom_name)
                .unwrap_or_else(|| backend.primary_level());
            let capacity = config
                .log_ring_capacity
                .unwrap_or(crate::logging::ring::DEFAULT_CAPACITY);
            if config.logger_level.is_some() || config.log_ring_capacity.is_some() {
                backend.configure(capacity, threshold);
            }
        }
        let node = Node {
            core: core_node,
            max_threads,
            shutdown_track: Arc::new(VmShutdownTrack::new(drain_timeout)),
        };
        // The applications booted below may start Rust children through
        // `dreamvm_native:spawn_link/2,3`.
        #[cfg(feature = "beam-core")]
        let native_children = if runs_beam {
            Some(crate::native_children::NativeChildHost::register(
                node.clone(),
                None,
            )?)
        } else {
            None
        };
        #[cfg(feature = "beam-core")]
        let host_init = if runs_beam {
            Some(
                node.core
                    .inner
                    .run_with_memory_quota(|| start_host_init(&node, init_arguments))?,
            )
        } else {
            None
        };
        #[cfg(feature = "beam-core")]
        let booted_applications = {
            let applications: Vec<String> = profile_applications
                .iter()
                .map(|&name| name.to_owned())
                .chain(config.start_applications.iter().cloned())
                .collect();
            match application_code_path {
                Some(code_path) if !applications.is_empty() => {
                    let booted = node.core.inner.run_with_memory_quota(|| {
                        boot_applications(
                            &node,
                            &code_path,
                            &applications,
                            config.logger_level.as_deref(),
                        )
                    });
                    if let Err(refusal) = booted {
                        // The applications that started before the refusal stop as
                        // a graceful stop stops them, before the core retires.
                        node.core
                            .inner
                            .shutdown_host_init(ShutdownDeadline::from_timeout(Some(
                                drain_timeout,
                            )));
                        return Err(refusal);
                    }
                    true
                }
                _ => false,
            }
        };
        node.core.inner.check_memory_limit()?;
        Ok(Self {
            #[cfg(feature = "beam-core")]
            host_init,
            #[cfg(feature = "beam-core")]
            booted_applications,
            core: Some(core_vm),
            #[cfg(feature = "beam-core")]
            _native_children: native_children,
            node,
            _child_cleanup: child_cleanup,
        })
    }

    /// Starts an embedded [`Vm`] synchronously.
    ///
    /// # Errors
    ///
    /// Returns [`BootError`] if configuration or startup fails.
    pub fn start_blocking(config: VmConfig) -> Result<Self, BootError> {
        crate::blocking::run(|| Self::start_sync(config))
    }

    /// Starts an embedded [`Vm`] asynchronously without blocking a Tokio worker.
    ///
    /// # Errors
    ///
    /// Returns [`BootError`] if configuration or startup fails.
    pub async fn start(config: VmConfig) -> Result<Self, BootError> {
        #[cfg(feature = "tokio")]
        {
            tokio::task::spawn_blocking(move || Self::start_sync(config))
                .await
                .map_err(|source| {
                    if source.is_cancelled() {
                        BootError::HostTaskCancelled { source }
                    } else {
                        BootError::HostTaskPanicked { source }
                    }
                })?
        }
        #[cfg(not(feature = "tokio"))]
        {
            crate::oneshot::spawn_blocking_async(move || Self::start_sync(config))
                .await
                .map_err(|_| BootError::BootPanicked)?
        }
    }

    /// Borrows the cloneable [`Node`] handle for this VM.
    #[inline]
    #[must_use]
    pub const fn node(&self) -> &Node {
        &self.node
    }

    /// Verifies every link-time `#[beam_module]` import declaration against this VM's
    /// `CodeServer` and linked BIFs after boot/module load.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_nif::BeamExportVerificationError`] on missing modules, missing
    /// exports, or arity mismatches.
    pub fn verify_beam_module_exports(
        &self,
    ) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
        self.node.verify_beam_module_exports()
    }

    /// Verifies an explicit slice/iterator of [`dreamvm_nif::BeamModuleImportDeclaration`]s.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_nif::BeamExportVerificationError`] on missing or mismatched exports.
    pub fn verify_beam_module_exports_for<'a>(
        &self,
        declarations: impl IntoIterator<Item = &'a dreamvm_nif::BeamModuleImportDeclaration>,
    ) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
        self.node.verify_beam_module_exports_for(declarations)
    }

    /// Starts an embedded [`Vm`] from `config`, runs `body(node)` asynchronously, and
    /// guarantees bounded graceful [`Self::stop`] on both `Ok` and early `?` `Err` returns.
    ///
    /// On success the body's result and the [`ShutdownOutcome`] are returned together.
    /// [`VmRunError::Boot`] means the VM never started (no body result). A
    /// failed shutdown task is [`VmRunError::Shutdown`], which carries both the
    /// body's output and the [`ShutdownError`]; this is distinct from
    /// [`ShutdownOutcome::TimedOut`], which reports an expired drain.
    ///
    /// # Errors
    ///
    /// Returns [`VmRunError::Boot`] if VM startup fails, or
    /// [`VmRunError::Shutdown`] if the shutdown task fails after the body completes.
    pub async fn run<F, R>(config: VmConfig, body: F) -> Result<(R, ShutdownOutcome), VmRunError<R>>
    where
        F: AsyncFnOnce(Node) -> R,
    {
        let vm = Self::start(config).await?;
        let node = vm.node().clone();
        let out = body(node).await;
        match vm.stop().await {
            Ok(outcome) => Ok((out, outcome)),
            Err(error) => Err(VmRunError::Shutdown { output: out, error }),
        }
    }

    /// Blocking twin of [`Self::run`]: starts an embedded [`Vm`], executes `body(node)`,
    /// and guarantees bounded graceful [`Self::stop_blocking`] on both `Ok` and early `?`
    /// `Err` returns.
    ///
    /// # Errors
    ///
    /// Returns [`VmRunError::Boot`] if VM startup fails. The blocking stop path
    /// cannot fail, so [`VmRunError::Shutdown`] is never returned here.
    pub fn run_blocking<F, R>(
        config: VmConfig,
        body: F,
    ) -> Result<(R, ShutdownOutcome), VmRunError<R>>
    where
        F: FnOnce(Node) -> R,
    {
        let vm = Self::start_blocking(config)?;
        let node = vm.node().clone();
        let out = body(node);
        let shutdown = vm.stop_blocking();
        Ok((out, shutdown))
    }

    /// The logging backend this VM records OTP logger events into: its ring
    /// of recent events, level thresholds, and Rust handlers. Any thread can
    /// read it, including the one that started the VM.
    ///
    /// `None` for a VM that runs no BEAM code, which keeps no log ring.
    #[cfg(all(feature = "beam-core", feature = "logging"))]
    #[must_use]
    pub fn logging_backend(&self) -> Option<Arc<crate::logging::Backend>> {
        self.node.core.inner.logging_backend()
    }

    /// The lower [`CoreVm`] this VM owns, for runtime layers such as
    /// distribution that attach to its process directory and subsystem hooks.
    ///
    /// # Panics
    ///
    /// Never while the `Vm` is alive: the core is taken only by `stop`, which
    /// consumes the `Vm`.
    #[must_use]
    pub(crate) fn core(&self) -> &CoreVm {
        self.core.as_ref().expect("a live Vm owns its CoreVm")
    }

    /// Stops the VM. A graceful stop runs every phase, down to the scheduler
    /// drain, within one `drain_timeout` from here.
    fn stop_sync(&mut self, graceful: bool) -> ShutdownOutcome {
        let drain_timeout = self.node.shutdown_track.drain_timeout;
        let deadline = ShutdownDeadline::from_timeout(graceful.then_some(drain_timeout));
        let _ = self.node.shutdown_track.stop_deadline.set(deadline);
        let sups: Vec<SupervisorHandle> = core::mem::take(
            &mut *self
                .node
                .shutdown_track
                .top_supervisors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let standalone: Vec<RawWord> = core::mem::take(
            &mut *self
                .node
                .shutdown_track
                .standalone_pids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );

        let mut sup_timed_out = false;
        // Supervisor trees that did not shut down in time: each is killed at
        // once, and all of them are awaited within one deadline at the end.
        let mut killed: Vec<RawWord> = Vec::new();
        let kill_tree = |sup: &SupervisorHandle, killed: &mut Vec<RawWord>| {
            let first = killed.len();
            sup.tracker.collect_subtree_pids(killed);
            killed.push(sup.process.raw_pid());
            kill_all(&self.node, &killed[first..]);
        };
        if graceful {
            for sup in sups.into_iter().rev() {
                if !sup.process.is_alive() {
                    continue;
                }
                if deadline.time_left().is_zero() {
                    sup_timed_out = true;
                    kill_tree(&sup, &mut killed);
                    continue;
                }
                let (tx, rx) = mpsc::sync_channel(1);
                if sup
                    .cmd_tx
                    .send(SupCommand::ShutdownTree {
                        deadline,
                        reply: tx,
                    })
                    .is_ok()
                {
                    let _ = sup.process.send_blocking(());
                    let answer = await_tree_shutdown(&rx, deadline);
                    if answer == TreeShutdown::TimedOut {
                        sup_timed_out = true;
                        kill_tree(&sup, &mut killed);
                    } else {
                        if answer == TreeShutdown::Gone {
                            // The supervisor exited within the deadline without
                            // replying; sweep what its tree left.
                            kill_tree(&sup, &mut killed);
                        }
                        let settle =
                            Instant::now() + deadline.time_left().min(Duration::from_millis(100));
                        while sup.process.is_alive() && Instant::now() < settle {
                            std::thread::sleep(Duration::from_micros(100));
                        }
                    }
                }
            }
            for pid in &standalone {
                if self.node.core.is_alive_raw(*pid) {
                    let _ = self.node.core.exit_raw(*pid, "shutdown");
                }
            }
            let grace = Instant::now() + deadline.time_left().min(Duration::from_millis(15));
            for pid in &standalone {
                while self.node.core.is_alive_raw(*pid) && Instant::now() < grace {
                    std::thread::sleep(Duration::from_micros(250));
                }
                if self.node.core.is_alive_raw(*pid) {
                    let _ = self.node.core.exit_raw(*pid, "kill");
                }
            }
        } else {
            for sup in sups.into_iter().rev() {
                kill_tree(&sup, &mut killed);
            }
            for pid in &standalone {
                if self.node.core.is_alive_raw(*pid) {
                    let _ = self.node.core.exit_raw(*pid, "kill");
                }
            }
        }
        wait_for_exits(&self.node, &killed, deadline);

        #[cfg(feature = "grains")]
        crate::grain_host::GrainHost::shutdown_grains_if_present(
            &self.node.core,
            graceful,
            if graceful {
                deadline.time_left()
            } else {
                drain_timeout
            },
        );

        // OTP's init stops last: it first shuts down the kernel processes
        // it booted, then it is killed, since it traps exits.
        #[cfg(feature = "beam-core")]
        if let Some(init) = self.host_init.take() {
            if graceful
                && self.booted_applications
                && self.node.core.inner.halted().is_none()
                && !self.node.core.inner.shutdown_host_init(deadline)
            {
                sup_timed_out = true;
            }
            let _ = init.exit("kill");
        }
        self._child_cleanup.take();
        if let Some(status) = self.node.core.inner.halted() {
            if let Some(core) = self.core.take() {
                if graceful {
                    let _ = core.stop_until(deadline);
                } else {
                    drop(core);
                }
            } else if graceful {
                let _ = self.node.core.inner.shutdown(Some(deadline), true);
            }
            return ShutdownOutcome::Halted { status };
        }
        if let Some(core) = self.core.take() {
            if graceful {
                let out = core.stop_until(deadline);
                if let Some(status) = self.node.core.inner.halted() {
                    ShutdownOutcome::Halted { status }
                } else if sup_timed_out {
                    ShutdownOutcome::TimedOut
                } else {
                    out
                }
            } else {
                drop(core);
                ShutdownOutcome::TimedOut
            }
        } else {
            ShutdownOutcome::Drained
        }
    }

    /// Drains and stops the VM synchronously.
    pub fn stop_blocking(mut self) -> ShutdownOutcome {
        crate::blocking::run(|| self.stop_sync(true))
    }

    /// Drains and stops the VM asynchronously without blocking a Tokio worker.
    ///
    /// # Errors
    ///
    /// Returns [`ShutdownError`] only if the background join task fails.
    pub async fn stop(mut self) -> Result<ShutdownOutcome, ShutdownError> {
        #[cfg(feature = "tokio")]
        {
            tokio::task::spawn_blocking(move || self.stop_sync(true))
                .await
                .map_err(ShutdownError::from)
        }
        #[cfg(not(feature = "tokio"))]
        {
            crate::oneshot::spawn_blocking_async(move || self.stop_sync(true))
                .await
                .map_err(|_| ShutdownError::JoinFailed)
        }
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        if self.core.is_some() {
            let _ = self.stop_sync(false);
        }
    }
}

// ============================================================================
// Internal Helpers
// ============================================================================

pub(crate) fn detached_to_slab(det: &DetachedTerm) -> Option<DetachedTermSlab> {
    detached_term_to_slab(det).ok()
}

/// Allocates the tuple `elems` on `owner`'s young heap.
fn alloc_tuple_on_owner(owner: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
    owner.reserve_young(elems.len() + 1);
    let idx = owner.young_top;
    owner.young[idx] = RawWord::tuple_header(elems.len());
    owner.young[idx + 1..idx + 1 + elems.len()].copy_from_slice(elems);
    owner.young_top = idx + 1 + elems.len();
    RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
}

pub(crate) fn copy_slab_onto_owner(
    owner: &mut RegionOwner,
    slab: &DetachedTermSlab,
) -> Option<RawWord> {
    loop {
        let saved_top = owner.young_top;
        let saved_vheap = owner.bin_vheap_young;
        let saved_gc = owner.needs_gc;
        let out = owner.with_heap_mut(|h| slab.copy_into_heap(h).ok())?;
        match out {
            (Some(w), None) => return Some(w),
            (_, Some(ov)) => {
                owner.young_top = saved_top;
                owner.bin_vheap_young = saved_vheap;
                owner.needs_gc = saved_gc;
                owner.grow_young(ov.words.len() + 64);
            }
            (None, None) => return None,
        }
    }
}

/// The `Tag` of a `{'$gen_call', {Pid, Tag}, Request}` message.
fn gen_call_tag(heap: &RegionOwner, msg: RawWord, atom_gen_call: u32) -> Option<RawWord> {
    if msg.tag() != TAG_TUPLE {
        return None;
    }
    heap.with_turn_read(msg, |read, bw| {
        if read.tuple_element_1based(bw, 1)?.raw() != RawWord::atom(atom_gen_call) {
            return None;
        }
        let from = read.tuple_element_1based(bw, 2)?;
        Some(read.tuple_element_1based(from, 2)?.raw())
    })
    .flatten()
}

fn extract_ref_or_alias<'turn>(
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    bw: dreamvm_core_word::BrandWord<'turn>,
    alias_atom: Option<u32>,
) -> Option<u64> {
    let raw = bw.raw();
    if raw.tag() == TAG_BOXED {
        let rs = read.space_slice(raw.0);
        let ri = raw.ptr_index();
        return dreamvm_core_word::decode_vm_local_ref_id(rs.get(ri)?.0, rs.get(ri + 1)?.0);
    } else if raw.tag() == dreamvm_core_word::TAG_CONS
        && let Some(a_atom) = alias_atom
        && let Some((head, tail)) = read.as_cons(bw)
    {
        // `gen:reply/2` answers `[alias | Ref]` and `[[alias | Ref] | _]`
        // through the alias (`gen.erl`).
        let (head, candidate) = if head.raw().tag() == dreamvm_core_word::TAG_CONS {
            read.as_cons(head)?
        } else {
            (head, tail)
        };
        if head.as_atom() != Some(a_atom) {
            return None;
        }
        if candidate.raw().tag() == TAG_BOXED {
            let rs = read.space_slice(candidate.raw().0);
            let ri = candidate.raw().ptr_index();
            return dreamvm_core_word::decode_vm_local_ref_id(rs.get(ri)?.0, rs.get(ri + 1)?.0);
        }
    }
    None
}

#[doc(hidden)]
pub mod internal_seams {
    #[must_use]
    pub const fn node_core(node: &super::Node) -> &crate::CoreNode {
        node.core()
    }

    #[must_use]
    pub fn vm_core(vm: &super::Vm) -> &crate::core_host::CoreVm {
        vm.core()
    }

    #[must_use]
    pub fn detached_to_owned(
        node: &super::Node,
        term: &dreamvm_core_actor::DetachedTerm,
    ) -> dreamvm_nif::OwnedTerm {
        node.core().inner.owned_term(term)
    }
}

#[cfg(all(test, feature = "beam-core"))]
mod embedded_archive_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn embedded_archive_resolves_beam_modules_without_booting_profile_applications() {
        let beam = dreamvm_test_support::fixtures::fixture_bytes("arith");
        let mut zip_bytes = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            zip.start_file(
                "lib/demo-1.0/ebin/arith.beam",
                zip::write::FileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .expect("start zip entry");
            zip.write_all(beam).expect("write beam bytes");
            zip.finish().expect("finish zip");
        }
        let archive =
            EmbeddedArchive::from_zip_bytes(zip_bytes, dreamvm_core_code::EMBEDDED_OTP_ROOT);

        let vm = Vm::start_blocking(VmConfig::new().schedulers(1).embedded_archive(archive))
            .expect("start VM with code-path-only embedded archive");

        assert!(
            !vm.booted_applications,
            "embedded_archive must not auto-start kernel/stdlib profile applications"
        );
        assert!(
            vm.node().whereis("application_controller").is_none(),
            "application_controller must not be running without start_application"
        );
        let sum: i64 = vm
            .node()
            .eval_blocking("arith", "add", [19_i64, 23_i64], Duration::from_secs(5))
            .expect("arith:add/2 must resolve from EmbeddedArchive code path");
        assert_eq!(sum, 42);
    }
}

#[cfg(test)]
mod typed_timeout_timer_tests {
    use super::*;
    use dreamvm_nif::core_codec::{CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder};

    /// `arm` asks for a reply and a long receive timeout; `plain` for a reply.
    struct Ask(Atom);

    impl BeamEncode for Ask {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            self.0.encode_beam(sink)
        }
    }

    impl<'a> BeamDecode<'a> for Ask {
        fn decode_beam<'turn>(
            dec: &TurnDecoder<'a, 'turn>,
            word: dreamvm_core_word::BrandWord<'turn>,
        ) -> Result<Self, CoreDecodeError> {
            Atom::decode_beam(dec, word).map(Self)
        }
    }

    impl Request for Ask {
        type Reply = Atom;
    }

    struct Arming;

    impl TypedGenServer for Arming {
        type Calls = Ask;
        type Cast = NoMessage;
        type Info = NoMessage;
    }

    impl HandleCall<Ask> for Arming {
        fn handle_call(
            &mut self,
            ask: Ask,
            _: &mut ServiceContext<'_>,
        ) -> TypedCallReply<Atom, Self> {
            if ask.0.as_str() == "arm" {
                TypedCallReply::ReplyTimeout {
                    reply: ask.0,
                    after: Duration::from_secs(60),
                }
            } else {
                TypedCallReply::Reply(ask.0)
            }
        }
    }

    /// A service that ends with a receive timeout armed releases its timer.
    #[test]
    fn a_stopped_typed_service_releases_its_receive_timer() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::typed(|| Arming))
            .expect("typed service starts");
        let timers = &vm.node().core.inner.timers;
        service
            .call_blocking(Ask(Atom::known("arm")), Duration::from_secs(5))
            .expect("call");
        assert_eq!(timers.armed_count(), 1);
        assert!(service.exit("kill"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while timers.armed_count() != 0 {
            assert!(Instant::now() < deadline, "the timer is released");
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = vm.stop_blocking();
    }

    /// A message that clears the receive timeout also cancels its host timer.
    #[test]
    fn a_cleared_typed_receive_timeout_releases_its_timer() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::typed(|| Arming))
            .expect("typed service starts");
        let timers = &vm.node().core.inner.timers;
        let ask = |what| {
            service
                .call_blocking(Ask(Atom::known(what)), Duration::from_secs(5))
                .expect("call")
        };
        ask("arm");
        assert_eq!(timers.armed_count(), 1, "the receive timeout is armed");
        ask("arm");
        assert_eq!(timers.armed_count(), 1, "re-arming replaces the timer");
        ask("plain");
        assert_eq!(timers.armed_count(), 0, "a cleared timeout keeps no timer");
        let _ = vm.stop_blocking();
    }
}

#[cfg(test)]
mod serialized_custody_tests {
    use super::*;
    use dreamvm_nif::core_codec::{CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder};

    struct Ping;

    impl BeamEncode for Ping {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            Atom::known("ping").encode_beam(sink)
        }
    }

    impl<'a> BeamDecode<'a> for Ping {
        fn decode_beam<'turn>(
            dec: &TurnDecoder<'a, 'turn>,
            word: dreamvm_core_word::BrandWord<'turn>,
        ) -> Result<Self, CoreDecodeError> {
            Atom::decode_beam(dec, word).map(|_| Self)
        }
    }

    impl Request for Ping {
        type Reply = Atom;
    }

    struct Serialized;

    impl TypedGenServer for Serialized {
        type Calls = crate::async_calls!(Ping);
        type Cast = NoMessage;
        type Info = NoMessage;
    }

    impl AsyncHandleCall<Ping> for Serialized {
        async fn handle_call(
            &mut self,
            _: Ping,
            _: &mut SerializedServiceContext<'_>,
        ) -> TypedCallReply<Atom, Self> {
            TypedCallReply::Reply(Atom::known("pong"))
        }
    }

    fn standalone(node: &Node) -> Vec<RawWord> {
        node.shutdown_track
            .standalone_pids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// A serialized service its supervisor links to stops with that
    /// supervisor, so VM stop does not also retire it as standalone.
    #[test]
    fn a_supervised_serialized_service_is_not_standalone() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
        let node = vm.node();
        let sup = node
            .spawn_supervisor_blocking(SupervisorSpec::new().child(Child::service(
                Atom::known("serialized"),
                ServiceSpec::typed(|| Serialized),
            )))
            .expect("supervisor starts");
        let children = sup.children_blocking().expect("children");
        let SupervisorChildStatus::Running(child) = &children[0].status else {
            panic!("the child runs");
        };
        assert!(!standalone(node).contains(&child.raw_pid()));

        let lone = node
            .spawn_service_blocking(ServiceSpec::typed(|| Serialized))
            .expect("unlinked service starts");
        assert!(standalone(node).contains(&lone.raw_pid()));
        let _ = vm.stop_blocking();
    }

    #[cfg(feature = "config")]
    #[test]
    fn from_project_dir_defaults_schedulers_to_available_parallelism_and_honors_env() {
        use crate::config::unified::{MAX_SCHEDULER_THREADS, UnifiedEnvOverrides};

        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("sched_default_proj");
        std::fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
        std::fs::write(
            repo.join("dreamvm.toml"),
            "[project]\nname = \"sched_default\"\nruntime = \"none\"\n",
        )
        .expect("write manifest");

        let expected_default = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .clamp(1, MAX_SCHEDULER_THREADS);

        let unset_env = UnifiedEnvOverrides::default();
        let cfg_default = VmConfig::from_project_dir_with_env(&repo, &unset_env, false, None)
            .expect("load manifest");
        assert_eq!(cfg_default.core.scheduler_count(), expected_default);

        let env_override = UnifiedEnvOverrides {
            schedulers: Some((5, "DREAMVM_SCHEDULERS")),
            ..UnifiedEnvOverrides::default()
        };
        let cfg_env = VmConfig::from_project_dir_with_env(&repo, &env_override, false, None)
            .expect("load manifest with env override");
        assert_eq!(cfg_env.core.scheduler_count(), 5);

        std::fs::write(
            repo.join("dreamvm.toml"),
            "[project]\nname = \"sched_default\"\nruntime = \"none\"\n\n[vm]\nschedulers = 3\n",
        )
        .expect("write explicit schedulers manifest");
        let cfg_file = VmConfig::from_project_dir_with_env(&repo, &unset_env, false, None)
            .expect("load manifest");
        assert_eq!(cfg_file.core.scheduler_count(), 3);

        let cfg_env_over_file =
            VmConfig::from_project_dir_with_env(&repo, &env_override, false, None)
                .expect("env overrides file");
        assert_eq!(cfg_env_over_file.core.scheduler_count(), 5);
    }
}

#[cfg(test)]
mod supervisor_init_scoping_tests {
    use super::*;
    #[cfg(all(feature = "fiber", feature = "tokio"))]
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::AtomicUsize;

    #[cfg(all(feature = "fiber", feature = "tokio"))]
    struct ReadyPing;

    #[cfg(all(feature = "fiber", feature = "tokio"))]
    impl BeamEncode for ReadyPing {
        fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
            &self,
            sink: &mut S,
        ) -> Result<RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
            Atom::known("ready_ping").encode_beam(sink)
        }
    }

    #[cfg(all(feature = "fiber", feature = "tokio"))]
    impl<'a> BeamDecode<'a> for ReadyPing {
        fn decode_beam<'turn>(
            dec: &dreamvm_nif::core_codec::TurnDecoder<'a, 'turn>,
            word: dreamvm_core_word::BrandWord<'turn>,
        ) -> Result<Self, dreamvm_nif::core_codec::CoreDecodeError> {
            Atom::decode_beam(dec, word).map(|_| Self)
        }
    }

    #[cfg(all(feature = "fiber", feature = "tokio"))]
    impl Request for ReadyPing {
        type Reply = Atom;
    }

    #[cfg(all(feature = "fiber", feature = "tokio"))]
    struct ReadyService;

    #[cfg(all(feature = "fiber", feature = "tokio"))]
    impl TypedGenServer for ReadyService {
        type Calls = crate::calls!(ReadyPing);
        type Cast = NoMessage;
        type Info = NoMessage;
    }

    #[cfg(all(feature = "fiber", feature = "tokio"))]
    impl HandleCall<ReadyPing> for ReadyService {
        fn handle_call(
            &mut self,
            _: ReadyPing,
            _: &mut ServiceContext<'_>,
        ) -> TypedCallReply<Atom, Self> {
            TypedCallReply::Reply(Atom::known("pong"))
        }
    }

    /// A child that traps exits and never exits by itself.
    fn stubborn_child(id: &str) -> Child {
        Child::process(Atom::known(id), || {
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                while ctx.recv::<OwnedTerm>().await.is_some() {}
                Ok(())
            })
            .trap_exit(true)
        })
        .shutdown(Shutdown::Infinity)
    }

    /// No child here ever exits by itself, and nobody but the supervisor kills
    /// them, so it answers only if its own shutdown keeps to the deadline.
    #[test]
    fn a_tree_shutdown_kills_what_is_left_at_its_deadline() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let hour = Shutdown::Timeout(Duration::from_secs(3_600));
        let spec = SupervisorSpec::new()
            .child(stubborn_child("infinity"))
            .child(stubborn_child("hour").shutdown(hour));
        let supervisor = vm.node().spawn_supervisor_blocking(spec).expect("starts");
        let (reply, replied) = mpsc::sync_channel(1);
        let deadline = ShutdownDeadline::from_timeout(Some(Duration::from_millis(50)));
        supervisor
            .cmd_tx
            .send(SupCommand::ShutdownTree { deadline, reply })
            .expect("the supervisor runs");
        let _ = supervisor.process.send_blocking(());
        replied
            .recv_timeout(Duration::from_secs(10))
            .expect("the tree shuts down at its deadline");
        assert!(
            deadline.time_left().is_zero(),
            "the children had their time"
        );
        let exited = supervisor
            .process
            .wait_timeout_blocking(Duration::from_secs(10));
        assert!(exited.is_ok(), "{exited:?}");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    /// A supervisor that blocked the only scheduler while it killed a nested
    /// tree would add half a second for each of the six.
    #[test]
    fn nested_infinity_children_keep_to_the_stop_deadline_on_one_scheduler() {
        let budget = Duration::from_millis(100);
        let config = VmConfig::new()
            .native_only()
            .schedulers(1)
            .drain_timeout(budget);
        let mut vm = Vm::start_blocking(config).expect("VM boots");
        let spec = (0..6).fold(SupervisorSpec::new(), |spec, n| {
            let inner = SupervisorSpec::new().child(stubborn_child("leaf"));
            let middle = SupervisorSpec::new()
                .child(stubborn_child("leaf"))
                .child(Child::supervisor(Atom::known("inner"), inner));
            let id = Atom::known(&format!("middle_{n}"));
            spec.child(Child::supervisor(id, middle).shutdown(Shutdown::Infinity))
        });
        vm.node().spawn_supervisor_blocking(spec).expect("starts");
        let started = Instant::now();
        assert_eq!(vm.stop_sync(true), ShutdownOutcome::TimedOut);
        let took = started.elapsed();
        assert!(took >= budget, "the children had their time: {took:?}");
        assert!(took < budget + Duration::from_secs(2), "{took:?}");
    }

    /// Only the nested supervisor is told to exit here, so nothing but its own
    /// use of the stop deadline ends its wait for the child.
    #[test]
    fn nested_supervisor_handles_its_parent_exit_by_the_stop_deadline() {
        let vm = Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).expect("VM boots");
        let node = vm.node();
        let nested = SupervisorSpec::new().child(stubborn_child("leaf"));
        let nested =
            Child::supervisor(Atom::known("nested"), nested).restart(RestartType::Temporary);
        let top = node
            .spawn_supervisor_blocking(SupervisorSpec::new().child(nested))
            .expect("starts");
        let children = top.children_blocking().expect("children");
        let SupervisorChildStatus::Running(nested) = &children[0].status else {
            panic!("the nested supervisor runs");
        };
        let deadline = ShutdownDeadline::from_timeout(Some(Duration::from_millis(50)));
        node.shutdown_track
            .stop_deadline
            .set(deadline)
            .expect("not stopping yet");
        let _ = node
            .core
            .exit_raw_from(top.process.raw_pid(), nested.raw_pid(), "shutdown");
        let exited = nested.wait_timeout_blocking(Duration::from_secs(10));
        assert!(exited.is_ok(), "{exited:?}");
        assert!(deadline.time_left().is_zero(), "the child had its time");
    }

    /// The leaf holds its own scheduler while its supervisor is killed, so a
    /// parent that did not wait would find the leaf's name still registered.
    #[cfg(feature = "fiber")]
    #[test]
    fn killed_nested_supervisor_restarts_once_its_names_are_free() {
        let vm = Vm::start_blocking(VmConfig::new().native_only().schedulers(4)).expect("VM boots");
        let node = vm.node();
        let (busy_tx, busy_rx) = mpsc::channel::<()>();
        let leaf = Child::process(Atom::known("leaf"), move || {
            let busy = busy_tx.clone();
            ProcessSpec::fiber(move |fiber| {
                let _ = fiber.recv::<OwnedTerm>();
                let _ = busy.send(());
                std::thread::sleep(Duration::from_millis(100));
                loop {
                    let _ = fiber.recv::<OwnedTerm>();
                }
            })
            .named("nested_restart_leaf")
        })
        .shutdown(Shutdown::BrutalKill);
        let nested = Child::supervisor(Atom::known("nested"), SupervisorSpec::new().child(leaf));
        let spec = SupervisorSpec::new()
            .intensity(1, Duration::from_secs(60))
            .child(nested);
        let top = node.spawn_supervisor_blocking(spec).expect("starts");
        let first = node.whereis("nested_restart_leaf").expect("leaf runs");
        let children = top.children_blocking().expect("children");
        let SupervisorChildStatus::Running(nested) = &children[0].status else {
            panic!("the nested supervisor runs");
        };
        first.send_blocking(()).expect("leaf runs");
        busy_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("leaf is busy");
        assert!(nested.exit("kill"));
        let exited = first.wait_timeout_blocking(Duration::from_secs(10));
        assert!(exited.is_ok(), "{exited:?}");
        // The supervisor answers once the restart is over.
        let counts = top.count_children_blocking().expect("top runs");
        assert_eq!(counts.active, 1);
        assert!(node.whereis("nested_restart_leaf").is_some());
        let _ = vm.stop_blocking();
    }

    /// Cloning a `Child` across two supervisors must not hold `child.starter`
    /// locked across a child's init readiness wait; otherwise starting the
    /// second instance would deadlock waiting for the first to finish init.
    #[test]
    fn supervisor_shared_child_releases_starter_lock_before_readiness_wait() {
        let vm = Vm::start_blocking(VmConfig::new().native_only().schedulers(2)).expect("VM boots");
        let node = vm.node().clone();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(Some(release_rx)));
        let (first_waiting_tx, first_waiting_rx) = mpsc::channel::<()>();
        let first_waiting_tx = Arc::new(Mutex::new(Some(first_waiting_tx)));
        let starts = Arc::new(AtomicUsize::new(0));
        let release_tx_clone = release_tx.clone();

        let shared_child = Child::process(Atom::known("shared_worker"), move || {
            let idx = starts.fetch_add(1, Ordering::SeqCst);
            let rx_holder = Arc::clone(&release_rx);
            let first_tx_holder = Arc::clone(&first_waiting_tx);
            let rel_tx = release_tx_clone.clone();
            ProcessSpec::thread(move |mut ctx| {
                if idx == 0 {
                    if let Some(tx) = first_tx_holder.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let rx = rx_holder.lock().unwrap().take().expect("release rx");
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                } else {
                    let _ = rel_tx.send(());
                }
                ctx.ready();
                let _ = ctx.recv::<OwnedTerm>();
                Ok(())
            })
        });

        let sup1_spec = SupervisorSpec::new().child(shared_child.clone());
        let sup2_spec = SupervisorSpec::new().child(shared_child);

        let node1 = node.clone();
        let t1 = std::thread::spawn(move || node1.spawn_supervisor_blocking(sup1_spec));
        first_waiting_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first child reached init wait");

        // Starting the second supervisor uses the same cloned `Child` while
        // the first supervisor is still waiting for child 0's readiness.
        let sup2 = node
            .spawn_supervisor_blocking(sup2_spec)
            .expect("second supervisor must not deadlock on child.starter");
        let sup1 = t1
            .join()
            .expect("sup1 join")
            .expect("first supervisor finishes once unblocked");

        assert_eq!(sup1.children_blocking().expect("sup1 children").len(), 1);
        assert_eq!(sup2.children_blocking().expect("sup2 children").len(), 1);
        let _ = vm.stop_blocking();
    }

    /// On a 1-scheduler VM, a fiber-hosted supervisor starting an async
    /// `ServiceSpec::typed_async` child yields across `ReadyWait::Fiber::block_on`.
    /// Thread-local `OriginSlotGuard` and `CoreResourceOwner` must not remain
    /// installed across the yield and leak to sibling processes on the same scheduler.
    #[cfg(all(feature = "fiber", feature = "tokio"))]
    #[test]
    fn fiber_supervisor_async_service_init_does_not_leak_owner_across_yield() {
        let vm = Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).expect("VM boots");
        let node = vm.node().clone();
        let (yielded_tx, yielded_rx) = mpsc::channel::<CorePid>();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel::<()>();
        let resume_rx = Arc::new(Mutex::new(Some(resume_rx)));
        let yielded_tx = Arc::new(Mutex::new(Some(yielded_tx)));

        let service_spec = ServiceSpec::typed_async(move |ctx| {
            let child_cpid = ctx.resource_owner().pid();
            let yielded_tx = Arc::clone(&yielded_tx);
            let resume_rx = Arc::clone(&resume_rx);
            Box::pin(async move {
                assert_eq!(
                    CoreResourceOwner::current().map(|o| o.pid()),
                    Some(child_cpid),
                    "child owner is active during first poll"
                );
                if let Some(tx) = yielded_tx.lock().unwrap().take() {
                    let _ = tx.send(child_cpid);
                }
                let rx = resume_rx.lock().unwrap().take();
                if let Some(rx) = rx {
                    let _ = rx.await;
                }
                assert_eq!(
                    CoreResourceOwner::current().map(|o| o.pid()),
                    Some(child_cpid),
                    "child owner is re-entered during resumed poll"
                );
                ReadyService
            })
        })
        .named("async_scoped_svc");

        let sup_spec =
            SupervisorSpec::new().child(Child::service(Atom::known("async_scoped"), service_spec));
        let node_sup = node.clone();
        let sup_thread = std::thread::spawn(move || node_sup.spawn_supervisor_blocking(sup_spec));

        let child_cpid = yielded_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("async service init yielded");

        // While the supervisor fiber is yielded waiting on `resume_rx`, run a
        // sibling fiber on the SAME single scheduler thread and verify it does
        // NOT observe the half-initialized child's `CoreResourceOwner`.
        let observed_clean = Arc::new(AtomicBool::new(false));
        let observed_cb = Arc::clone(&observed_clean);
        let (sibling_done_tx, sibling_done_rx) = mpsc::channel::<Option<CorePid>>();
        let _sibling = node
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let current_owner = CoreResourceOwner::current().map(|o| o.pid());
                let self_cpid = CorePid::from_raw(fiber.raw_pid());
                observed_cb.store(current_owner != Some(child_cpid), Ordering::Release);
                let _ = sibling_done_tx.send(current_owner.filter(|p| Some(*p) != self_cpid));
                Ok(())
            }))
            .expect("sibling fiber runs on same scheduler");

        let leaked = sibling_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("sibling fiber completed");
        assert_eq!(
            leaked, None,
            "sibling process on same scheduler must not inherit yielded child's CoreResourceOwner"
        );
        assert!(observed_clean.load(Ordering::Acquire));

        let _ = resume_tx.send(());
        let sup = sup_thread
            .join()
            .expect("supervisor thread")
            .expect("supervisor booted");
        let svc = node
            .whereis("async_scoped_svc")
            .expect("async service registered");
        let reply = svc
            .call_blocking(ReadyPing, Duration::from_secs(5))
            .expect("call ready service");
        assert_eq!(reply, Atom::known("pong"));
        assert_eq!(sup.children_blocking().expect("children").len(), 1);
        let _ = vm.stop_blocking();
    }

    /// A panicking `ServiceSpec::typed_async` initializer is contained as
    /// `SpawnError::FactoryPanicked`, releases its registered name, and leaves
    /// the supervisor alive.
    #[cfg(all(feature = "fiber", feature = "tokio"))]
    #[test]
    fn fiber_supervisor_async_service_init_panic_is_contained() {
        let vm = Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).expect("VM boots");
        let node = vm.node();
        let sup = node
            .spawn_supervisor_blocking(SupervisorSpec::new())
            .expect("empty supervisor starts");

        let panicking_child = Child::service(
            Atom::known("panicking_async_svc"),
            ServiceSpec::typed_async(|_ctx| {
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    panic!("deliberate async init panic");
                    #[allow(unreachable_code)]
                    ReadyService
                })
            })
            .named("panicking_async_svc_name"),
        );

        let err = sup
            .start_child_blocking(panicking_child)
            .expect_err("panicking async init must fail child start");
        assert!(
            matches!(
                err,
                SupervisorOperationError::StartFailed {
                    source: SupervisorChildStartError::Spawn {
                        source: SpawnError::FactoryPanicked { .. }
                    },
                    ..
                }
            ),
            "expected FactoryPanicked, got: {err:?}"
        );
        assert!(
            node.whereis("panicking_async_svc_name").is_none(),
            "registered name must be released after panicking async init"
        );
        assert!(
            sup.children_blocking()
                .expect("supervisor still alive")
                .is_empty(),
            "supervisor must remain alive after contained child init panic"
        );
        let _ = vm.stop_blocking();
    }
}

#[cfg(test)]
mod call_deadline_tests {
    use super::*;

    /// A request that takes `0` to encode, and then fails to.
    struct SlowToEncode(Duration);

    impl BeamEncode for SlowToEncode {
        fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
            &self,
            _: &mut S,
        ) -> Result<RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
            std::thread::sleep(self.0);
            Err(dreamvm_nif::core_codec::CoreEncodeError::SystemLimit)
        }
    }

    impl Request for SlowToEncode {
        type Reply = Atom;
    }

    #[test]
    fn zero_budget_node_calls_time_out_before_converting_the_destination() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let node = vm.node();
        let overlong = "x".repeat(256);
        let request = || SlowToEncode(Duration::ZERO);
        let call = |budget| {
            let blocking = node.call_blocking(overlong.as_str(), request(), budget);
            let call = node.call(overlong.as_str(), request(), budget);
            [
                blocking,
                crate::core_host::homes::block_on_host_thread(call, None),
            ]
        };
        for result in call(Duration::ZERO) {
            assert!(matches!(result, Err(CallError::Timeout)), "{result:?}");
        }
        for result in call(Duration::from_secs(10)) {
            assert!(
                matches!(result, Err(CallError::Destination(_))),
                "{result:?}"
            );
        }
        let _ = vm.stop_blocking();
    }

    /// A worker would report the encoding failure, so a timeout shows that none
    /// started.
    #[test]
    fn multi_call_starts_no_worker_once_encoding_used_the_budget() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let node = vm.node();
        let server = node
            .spawn_supervisor_blocking(SupervisorSpec::new())
            .expect("starts");
        let budget = Duration::from_millis(200);
        let dests = [NodeDest::process(server.process().clone())];
        let call = node.multi_call(dests, SlowToEncode(budget), budget);
        let outcomes = crate::core_host::homes::block_on_host_thread(call, None);
        assert_eq!(outcomes.len(), 1);
        let result = &outcomes[0].result;
        assert!(matches!(result, Err(CallError::Timeout)), "{result:?}");
        let _ = vm.stop_blocking();
    }
}

#[cfg(test)]
mod supervisor_shutdown_tests {
    use super::*;

    /// A child that traps exits and never exits by itself.
    fn stubborn_child(id: &str) -> Child {
        Child::process(Atom::known(id), || {
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                while ctx.recv::<OwnedTerm>().await.is_some() {}
                Ok(())
            })
            .trap_exit(true)
        })
        .shutdown(Shutdown::Infinity)
    }

    /// A child that stops when its supervisor asks it to.
    fn obedient_child(id: &str) -> Child {
        Child::process(Atom::known(id), || {
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                while ctx.recv::<OwnedTerm>().await.is_some() {}
                Ok(())
            })
        })
    }

    fn native_vm() -> Vm {
        Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).expect("VM boots")
    }

    /// A supervisor that finishes starting after the VM's stop took its
    /// supervisors is refused and its tree stopped, rather than recorded where
    /// nothing would stop it.
    #[test]
    fn supervisor_started_after_the_stop_took_its_supervisors_is_refused() {
        let vm = native_vm();
        let node = vm.node();
        node.shutdown_track
            .stop_deadline
            .set(ShutdownDeadline::Unbounded)
            .expect("not stopping yet");
        let live_before = node.core.inner.dir.process_count();

        let late =
            node.spawn_supervisor_blocking(SupervisorSpec::new().child(stubborn_child("leaf")));

        assert!(matches!(late, Err(SpecError::VmStopped)));
        assert!(
            node.shutdown_track
                .top_supervisors
                .lock()
                .unwrap()
                .is_empty(),
            "the drained tracker takes no supervisor"
        );
        let settle = Instant::now() + Duration::from_secs(5);
        while node.core.inner.dir.process_count() > live_before && Instant::now() < settle {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(node.core.inner.dir.process_count(), live_before);
    }

    /// Restarting a nested supervisor replaces its tracker rather than adding to it.
    #[test]
    fn nested_supervisor_restarts_leave_one_tracker() {
        let vm = native_vm();
        let node = vm.node();
        let nested = Child::supervisor(
            Atom::known("nested"),
            SupervisorSpec::new().child(obedient_child("leaf")),
        );
        let top = node
            .spawn_supervisor_blocking(SupervisorSpec::new().child(nested))
            .expect("starts");
        let nested_trackers = || top.tracker.children.lock().unwrap().len();
        assert_eq!(nested_trackers(), 1);
        for _ in 0..3 {
            top.terminate_child_blocking(Atom::known("nested"))
                .expect("terminates");
            assert_eq!(
                nested_trackers(),
                0,
                "a stopped nested supervisor is forgotten"
            );
            top.restart_child_blocking(Atom::known("nested"))
                .expect("restarts");
            assert_eq!(nested_trackers(), 1);
        }
    }

    /// A process that traps exits and never exits by itself.
    fn spawn_stubborn(node: &Node) -> ProcessHandle {
        node.spawn_process_blocking(
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                while ctx.recv::<OwnedTerm>().await.is_some() {}
                Ok(())
            })
            .trap_exit(true),
        )
        .expect("spawns")
    }

    /// A nested supervisor that exited before its parent shut its entry down may
    /// have left children running: they are killed, not forgotten with the
    /// record of their supervisor.
    #[test]
    fn shutting_down_an_exited_nested_supervisor_kills_its_leftover_children() {
        let vm = native_vm();
        let node = vm.node().clone();
        let gone = node
            .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                Ok(())
            }))
            .expect("spawns");
        gone.wait_timeout_blocking(Duration::from_secs(5))
            .expect("exits");
        let leftover = spawn_stubborn(&node);
        let leftover_raw = leftover.raw_pid();
        assert!(node.core.is_alive_raw(leftover_raw));

        let nested = SubtreeTracker::new();
        nested.record_pid(leftover_raw);
        let tracker = SubtreeTracker::new();
        tracker.record_pid(gone.raw_pid());
        tracker.record_sub(nested.clone());
        let mut entry = SupEntry {
            child: obedient_child("nested"),
            running: Some(StartedChildInstance {
                handle: gone,
                nested_tracker: Some(nested),
            }),
            restarting: false,
        };
        shutdown_sup_entry_until(
            &mut ScriptedHost(VecDeque::new()),
            &node,
            &tracker,
            &mut entry,
            &mut SupStashed::new(),
            ShutdownDeadline::Unbounded,
        );

        assert!(!node.core.is_alive_raw(leftover_raw), "the child is killed");
        assert!(tracker.children.lock().unwrap().is_empty());
    }

    /// A nested subtree with a process still alive stays recorded under its
    /// parent, which can still kill it; once nothing lives it is forgotten.
    #[test]
    fn a_nested_subtree_stays_recorded_while_any_process_of_it_lives() {
        let vm = native_vm();
        let node = vm.node().clone();
        let straggler = spawn_stubborn(&node);
        let nested = SubtreeTracker::new();
        nested.record_pid(straggler.raw_pid());
        let tracker = SubtreeTracker::new();
        let dead_supervisor = RawWord::local_pid(0, 99, 0);
        tracker.record_pid(dead_supervisor);
        tracker.record_sub(nested.clone());

        tracker.remove_instance(&node, dead_supervisor, Some(&nested));
        assert!(tracker.pids.lock().unwrap().is_empty());
        assert_eq!(tracker.children.lock().unwrap().len(), 1, "a live record");
        let mut reachable = Vec::new();
        tracker.collect_subtree_pids(&mut reachable);
        assert_eq!(reachable, [straggler.raw_pid()]);

        nested.brutal_kill_all(&node);
        wait_for_exits(&node, &[straggler.raw_pid()], ShutdownDeadline::Unbounded);
        tracker.remove_instance(&node, dead_supervisor, Some(&nested));
        assert!(tracker.children.lock().unwrap().is_empty());
    }

    /// A nested supervisor that is still alive keeps its own pid and subtree
    /// recorded, so its parent can still kill it.
    #[test]
    fn a_live_nested_supervisor_stays_recorded() {
        let vm = native_vm();
        let node = vm.node().clone();
        let live_supervisor = spawn_stubborn(&node);
        let nested = SubtreeTracker::new();
        let tracker = SubtreeTracker::new();
        tracker.record_pid(live_supervisor.raw_pid());
        tracker.record_sub(nested.clone());

        tracker.remove_instance(&node, live_supervisor.raw_pid(), Some(&nested));
        assert_eq!(*tracker.pids.lock().unwrap(), [live_supervisor.raw_pid()]);
        assert_eq!(tracker.children.lock().unwrap().len(), 1);
        assert_eq!(tracker.brutal_kill_all(&node), [live_supervisor.raw_pid()]);

        wait_for_exits(
            &node,
            &[live_supervisor.raw_pid()],
            ShutdownDeadline::Unbounded,
        );
        // When the delayed EXIT arrives after entry.running was already taken,
        // the supervisor loop retires the retained record via `retire_exited`.
        tracker.retire_exited(&node, &live_supervisor.pid());
        assert!(tracker.pids.lock().unwrap().is_empty());
        assert!(tracker.children.lock().unwrap().is_empty());
    }

    /// Once the child is gone, draining the supervisor's mailbox of what is
    /// already queued takes a bounded part of it, so a sender that keeps up
    /// cannot hold off a failed restart's retry.
    #[test]
    fn waiting_for_a_dead_child_drains_a_bounded_part_of_the_mailbox() {
        let vm = native_vm();
        let node = vm.node().clone();
        let other = node.core.inner.raw_to_erly_pid(RawWord::local_pid(0, 9, 0));
        let backlog = STASH_RECEIVED_LIMIT * 4;
        let mut host = ScriptedHost(
            (0..backlog)
                .map(|_| Delivery::Exit {
                    pid: other.clone(),
                    reason_atom: Some("shutdown".to_owned()),
                    reason: OwnedTerm::from_atom(Atom::known("shutdown")),
                })
                .collect(),
        );
        let dead_raw = RawWord::local_pid(0, 99, 0);
        let dead = node.core.inner.raw_to_erly_pid(dead_raw);
        let mut stashed = SupStashed::new();

        assert!(wait_for_child_exit(
            &mut host,
            &node,
            &dead,
            dead_raw,
            Duration::from_secs(1),
            &mut stashed
        ));
        assert_eq!(stashed.len(), STASH_RECEIVED_LIMIT);
        assert_eq!(host.0.len(), backlog - STASH_RECEIVED_LIMIT);
    }

    #[test]
    fn a_supervisor_that_exits_without_replying_is_not_a_timed_out_tree() {
        let deadline = ShutdownDeadline::from_timeout(Some(Duration::from_secs(30)));

        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(()).unwrap();
        assert_eq!(await_tree_shutdown(&rx, deadline), TreeShutdown::Replied);

        let (tx, rx) = mpsc::sync_channel::<()>(1);
        drop(tx);
        assert_eq!(await_tree_shutdown(&rx, deadline), TreeShutdown::Gone);

        let (_tx, rx) = mpsc::sync_channel::<()>(1);
        let short = ShutdownDeadline::from_timeout(Some(Duration::from_millis(20)));
        assert_eq!(await_tree_shutdown(&rx, short), TreeShutdown::TimedOut);

        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(()).unwrap();
        let expired = ShutdownDeadline::from_timeout(Some(Duration::ZERO));
        assert_eq!(
            await_tree_shutdown(&rx, expired),
            TreeShutdown::TimedOut,
            "a reply at the deadline is the supervisor killing what was left"
        );
    }

    /// Plays a fixed mailbox to a supervisor loop.
    struct ScriptedHost(VecDeque<Delivery<OwnedTerm>>);

    impl SupHost for ScriptedHost {
        fn sup_raw_pid(&self) -> RawWord {
            RawWord::local_pid(0, 1, 0)
        }
        fn sup_sleep(&mut self, duration: Duration) {
            std::thread::sleep(duration);
        }
        fn sup_try_recv(&mut self) -> Option<Delivery<OwnedTerm>> {
            self.0.pop_front()
        }
        fn sup_recv_timeout(
            &mut self,
            _timeout: Duration,
        ) -> Result<Delivery<OwnedTerm>, RecvTimeout> {
            self.0.pop_front().ok_or(RecvTimeout)
        }
        fn sup_recv(&mut self) -> Option<Delivery<OwnedTerm>> {
            self.0.pop_front()
        }
        fn with_ready_wait<R>(
            &mut self,
            _node: &Node,
            _stashed: &mut SupStashed,
            f: impl FnOnce(&mut ReadyWait<'_, '_>) -> R,
        ) -> R {
            f(&mut ReadyWait::Thread)
        }
    }

    /// A restart retry queues behind what the supervisor already received, but
    /// a backlog of commands is taken a bounded part at a time, with the
    /// mailbox's exit among the first.
    #[test]
    fn a_restart_retry_takes_a_bounded_share_of_a_command_backlog() {
        let vm = native_vm();
        let node = vm.node().clone();
        let parent = node.core.inner.raw_to_erly_pid(RawWord::local_pid(0, 9, 0));
        let exit = Delivery::Exit {
            pid: parent,
            reason_atom: Some("shutdown".to_owned()),
            reason: OwnedTerm::from_atom(Atom::known("shutdown")),
        };
        let mut host = ScriptedHost(VecDeque::from([exit]));
        let (cmd_tx, commands) = mpsc::channel();
        let backlog = STASH_RECEIVED_LIMIT * 4;
        for _ in 0..backlog {
            let (reply, _answered) = crate::oneshot::channel();
            cmd_tx
                .send(SupCommand::WhichChildren { reply })
                .expect("queued");
        }
        let inbox = SupInbox {
            commands,
            running: Arc::new(AtomicBool::new(true)),
        };
        let mut stashed = SupStashed::new();

        stash_received(&mut host, &inbox, &mut stashed);

        assert!(
            matches!(stashed[0], SupDeferred::Exit { .. }),
            "the mailbox's exit is first, not behind the commands"
        );
        let stashed_commands = stashed
            .iter()
            .filter(|d| matches!(d, SupDeferred::Command(_)))
            .count();
        assert_eq!(stashed_commands, STASH_RECEIVED_LIMIT);
        assert_eq!(
            inbox.commands.try_iter().count(),
            backlog - STASH_RECEIVED_LIMIT,
            "the rest wait their turn in the queue"
        );
    }

    /// A queue of commands does not hold off the supervisor's mailbox: its
    /// parent's exit is handled after one command, not after all fifty.
    #[test]
    fn queued_commands_do_not_starve_the_supervisor_mailbox() {
        let vm = native_vm();
        let node = vm.node().clone();
        let parent = RawWord::local_pid(0, 9, 0);
        let exit = Delivery::Exit {
            pid: node.core.inner.raw_to_erly_pid(parent),
            reason_atom: Some("shutdown".to_owned()),
            reason: OwnedTerm::from_atom(Atom::known("shutdown")),
        };
        let mut host = ScriptedHost(VecDeque::from([exit]));
        let (cmd_tx, commands) = mpsc::channel();
        let replies: Vec<_> = (0..50)
            .map(|_| {
                let (reply, answered) = crate::oneshot::channel();
                cmd_tx
                    .send(SupCommand::WhichChildren { reply })
                    .expect("queued");
                answered
            })
            .collect();
        let inbox = SupInbox {
            commands,
            running: Arc::new(AtomicBool::new(true)),
        };
        let (startup_tx, _startup_rx) = ReadySender::channel(None);

        let _ = run_supervisor(
            &mut host,
            node,
            Some(parent),
            SupervisorSpec::new(),
            SubtreeTracker::new(),
            inbox,
            startup_tx,
        );

        let answered = replies
            .into_iter()
            .map(crate::oneshot::OneshotReceiver::blocking_recv)
            .filter(Result::is_ok)
            .count();
        assert_eq!(answered, 1, "the exit is handled after the first command");
    }
}

#[cfg(test)]
mod boot_discovery_tests {
    use super::*;

    #[cfg(feature = "beam-core")]
    #[test]
    fn a_failed_sensitivity_probe_is_not_clear() {
        let key = Atom::known("$dreamvm_sensitive_probe");
        let read_back: Result<_, ()> = Ok((
            (Atom::known("dictionary"), key.clone()),
            Atom::known("true"),
        ));
        assert!(sensitivity_probe_is_clear(&read_back));
        let redacted: Result<_, ()> =
            Ok(((Atom::known("dictionary"), key), Atom::known("undefined")));
        assert!(!sensitivity_probe_is_clear(&redacted));
        assert!(!sensitivity_probe_is_clear::<()>(&Err(())));
    }

    #[cfg(feature = "beam-core")]
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dreamvm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn library_dirs_add_ebins_or_flat_beams_and_report_unreadable_roots() {
        let root = scratch("library-dirs");
        let lib = root.join("lib");
        std::fs::create_dir_all(lib.join("app_a-1/ebin")).unwrap();
        std::fs::create_dir_all(lib.join("app_b-1")).unwrap();
        let flat = root.join("flat");
        std::fs::create_dir_all(&flat).unwrap();
        std::fs::write(flat.join("m.beam"), b"").unwrap();

        let mut cp = CodePath::new();
        add_library_dir(&mut cp, &lib).unwrap();
        assert_eq!(cp.get_path(), [lib.join("app_a-1/ebin"), lib.clone()]);

        let mut cp = CodePath::new();
        add_library_dir(&mut cp, &flat).unwrap();
        assert_eq!(cp.get_path(), [flat]);

        let mut cp = CodePath::new();
        add_library_dir(&mut cp, &root.join("absent")).unwrap();
        assert!(cp.get_path().is_empty(), "an absent directory is optional");

        let file = root.join("not_a_dir");
        std::fs::write(&file, b"").unwrap();
        let err = add_library_dir(&mut cp, &file).expect_err("a file cannot be listed");
        assert_ne!(err.kind(), std::io::ErrorKind::NotFound);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn otp_root_needs_the_conventional_kernel_layout() {
        let root = |path: &str| otp_root_of_kernel_ebin(Path::new(path));
        assert_eq!(
            root("/otp/lib/kernel-10.0/ebin"),
            Some(std::path::PathBuf::from("/otp"))
        );
        assert_eq!(
            root("/a/b/c/ebin"),
            None,
            "three ancestors are not a layout"
        );
        assert_eq!(root("/otp/lib/stdlib-6.0/ebin"), None);
        assert_eq!(root("/otp/lib/kernel_backup/ebin"), None);
        assert_eq!(
            root("/otp/lib/kernel/ebin"),
            Some(std::path::PathBuf::from("/otp")),
            "an unversioned kernel directory is the kernel application"
        );
        assert_eq!(root("/otp/lib/kernel-10.0/beams"), None);
        assert_eq!(root("/otp/libs/kernel-10.0/ebin"), None);
    }

    #[test]
    fn a_stopped_services_remote_client_is_reported() {
        let nodes = dreamvm_core_word::NodeIdentityTable::new();
        let remote = Pid::new(Atom::known("other@host"), 5, 0, 3);
        let words = dreamvm_core_word::erly_bridge::erly_pid_to_external_words(&nodes, &remote);
        let mut heap = RegionOwner::with_capacity(32, 8);
        heap.reserve_young(2);
        let at = heap.young_top;
        heap.young[at] = words[0];
        heap.young[at + 1] = words[1];
        heap.young_top = at + 2;
        let client = RawWord::direct(TAG_BOXED, SPACE_YOUNG, at);
        let tag = RawWord::atom(ATOM_NORMAL);
        let from = alloc_tuple_on_owner(&mut heap, &[client, tag]);
        let gen_call = 77;
        let request = RawWord::atom(ATOM_UNDEFINED);
        let msg = alloc_tuple_on_owner(&mut heap, &[RawWord::atom(gen_call), from, request]);

        let Handled::Words([handled_request, handled_client]) =
            handled_message(&heap, msg, gen_call)
        else {
            panic!("a turn's words");
        };
        assert_eq!(handled_request, request);
        assert_eq!(
            handled_client, client,
            "the remote caller is not `undefined`"
        );

        // A boxed word that is not a pid is not a client.
        let not_pid = RawWord::direct(TAG_BOXED, SPACE_YOUNG, at);
        heap.young[at] = RawWord::local_ref_header();
        heap.young[at + 1] = RawWord(1);
        let from = alloc_tuple_on_owner(&mut heap, &[not_pid, tag]);
        let msg = alloc_tuple_on_owner(&mut heap, &[RawWord::atom(gen_call), from, request]);
        let Handled::Words([_, handled_client]) = handled_message(&heap, msg, gen_call) else {
            panic!("a turn's words");
        };
        assert_eq!(handled_client, RawWord::atom(ATOM_UNDEFINED));
    }
}
