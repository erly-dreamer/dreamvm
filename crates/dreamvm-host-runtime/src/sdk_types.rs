//! Public SDK error, destination, limit, and hibernation types for `dreamvm-host-runtime`.

use std::time::Duration;

use dreamvm_core_word::RawWord;
use dreamvm_nif::BeamException;
use dreamvm_nif::core_codec::{CoreDecodeError, CoreEncodeError, OwnedTerm};
use erly_symbols::{Atom, AtomError, Pid, Port, Ref as ErlRef};

use crate::core_host::CoreShutdownOutcome;
use crate::sdk::{NodeDest, SupervisorStartError};

/// Outcome of graceful VM shutdown (`Vm::stop` / `Vm::stop_blocking`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownOutcome {
    /// All live actors finished within the shutdown drain timeout.
    Drained,
    /// Drain deadline elapsed before all actors exited; workers were joined cleanly.
    TimedOut,
    /// Scheduler had already stopped prior to the shutdown request.
    SchedulerStopped,
    /// A scheduler worker panicked during execution.
    SchedulerPanicked,
}

impl From<CoreShutdownOutcome> for ShutdownOutcome {
    fn from(out: CoreShutdownOutcome) -> Self {
        match out {
            CoreShutdownOutcome::Drained => Self::Drained,
            CoreShutdownOutcome::TimedOut => Self::TimedOut,
        }
    }
}

/// Failure while awaiting VM shutdown on an async executor.
#[derive(Debug, thiserror::Error)]
pub enum ShutdownError {
    /// Tokio cancelled the task awaiting VM shutdown.
    #[error("Tokio cancelled DREAM's shutdown task")]
    HostTaskCancelled {
        /// Underlying Tokio join error.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The background shutdown task panicked.
    #[error("DREAM's shutdown task panicked")]
    HostTaskPanicked {
        /// Underlying Tokio join error.
        #[source]
        source: tokio::task::JoinError,
    },
}

impl From<tokio::task::JoinError> for ShutdownError {
    fn from(source: tokio::task::JoinError) -> Self {
        if source.is_cancelled() {
            Self::HostTaskCancelled { source }
        } else {
            Self::HostTaskPanicked { source }
        }
    }
}

// ============================================================================
// Checked Resource & Admission Limits
// ============================================================================

/// Checked per-VM atom table capacity (`>= 1024`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtomLimit(usize);

/// Invalid [`AtomLimit`] value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("atom limit {requested} must be between {min} and {max}")]
pub struct AtomLimitError {
    /// Requested capacity.
    pub requested: usize,
    /// Minimum allowed capacity.
    pub min: usize,
    /// Maximum allowed capacity.
    pub max: usize,
}

impl AtomLimit {
    /// Minimum atom table capacity (`1_024`).
    pub const MIN: usize = 1_024;
    /// Maximum atom table capacity (`16_777_216`).
    pub const MAX: usize = 16_777_216;

    /// Construct a checked [`AtomLimit`].
    ///
    /// # Errors
    ///
    /// Returns [`AtomLimitError`] if `limit < 1_024` or `limit > 16_777_216`.
    pub const fn new(limit: usize) -> Result<Self, AtomLimitError> {
        if limit < Self::MIN || limit > Self::MAX {
            Err(AtomLimitError {
                requested: limit,
                min: Self::MIN,
                max: Self::MAX,
            })
        } else {
            Ok(Self(limit))
        }
    }

    /// Underlying capacity.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

/// Checked per-VM concurrent process limit (`>= 16`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessLimit(usize);

/// Invalid [`ProcessLimit`] value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("process limit {requested} must be at least 16")]
pub struct ProcessLimitError {
    /// Requested limit.
    pub requested: usize,
}

impl ProcessLimit {
    /// Construct a checked [`ProcessLimit`].
    ///
    /// # Errors
    ///
    /// Returns [`ProcessLimitError`] if `limit < 16`.
    pub const fn new(limit: usize) -> Result<Self, ProcessLimitError> {
        if limit < 16 {
            Err(ProcessLimitError { requested: limit })
        } else {
            Ok(Self(limit))
        }
    }

    /// Underlying process limit.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

/// Checked single queue capacity for [`PendingWorkLimits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingWorkLimit(usize);

/// Invalid [`PendingWorkLimit`] value (`0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("pending work limit must be non-zero")]
pub struct PendingWorkLimitError;

impl PendingWorkLimit {
    /// Construct a non-zero [`PendingWorkLimit`].
    ///
    /// # Errors
    ///
    /// Returns [`PendingWorkLimitError`] if `limit == 0`.
    pub const fn new(limit: usize) -> Result<Self, PendingWorkLimitError> {
        if limit == 0 {
            Err(PendingWorkLimitError)
        } else {
            Ok(Self(limit))
        }
    }

    /// Underlying capacity.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

/// Per-VM or per-process pending message and signal queue bounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PendingWorkLimits {
    pub(crate) messages: Option<PendingWorkLimit>,
    pub(crate) signals: Option<PendingWorkLimit>,
}

impl PendingWorkLimits {
    /// Unbounded pending work configuration.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            messages: None,
            signals: None,
        }
    }

    /// Configure a non-zero pending message cap.
    ///
    /// # Errors
    ///
    /// Returns [`PendingWorkLimitError`] if `max == 0`.
    pub const fn try_with_pending_messages(
        mut self,
        max: usize,
    ) -> Result<Self, PendingWorkLimitError> {
        match PendingWorkLimit::new(max) {
            Ok(lim) => {
                self.messages = Some(lim);
                Ok(self)
            }
            Err(e) => Err(e),
        }
    }

    /// Configure a non-zero pending signal cap.
    ///
    /// # Errors
    ///
    /// Returns [`PendingWorkLimitError`] if `max == 0`.
    pub const fn try_with_pending_signals(
        mut self,
        max: usize,
    ) -> Result<Self, PendingWorkLimitError> {
        match PendingWorkLimit::new(max) {
            Ok(lim) => {
                self.signals = Some(lim);
                Ok(self)
            }
            Err(e) => Err(e),
        }
    }
}

/// Checked cap on retained distributed-spawn late-reply cleanup entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DistributedSpawnCleanupLimit(usize);

/// Invalid [`DistributedSpawnCleanupLimit`] (`0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("distributed spawn cleanup limit must be non-zero")]
pub struct DistributedSpawnCleanupLimitError;

impl DistributedSpawnCleanupLimit {
    /// Construct a non-zero cleanup limit.
    ///
    /// # Errors
    ///
    /// Returns [`DistributedSpawnCleanupLimitError`] if `limit == 0`.
    pub const fn new(limit: usize) -> Result<Self, DistributedSpawnCleanupLimitError> {
        if limit == 0 {
            Err(DistributedSpawnCleanupLimitError)
        } else {
            Ok(Self(limit))
        }
    }

    /// Underlying capacity.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

/// Idle hibernation policy for [`crate::ServiceSpec::hibernating_typed`] and
/// [`crate::ServiceSpec::hibernating_gen_server`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HibernateAfter {
    /// Never compact state automatically.
    #[default]
    Never,
    /// Compact state after `Duration` with no processed messages.
    After(Duration),
}

/// Idle state compaction hook for [`crate::TypedGenServer`].
pub trait TypedHibernate: crate::TypedGenServer {
    /// Compacted dormant state representation.
    type Dormant: Send + 'static;

    /// Compact `self` into `Self::Dormant`.
    fn hibernate(self) -> Self::Dormant;

    /// Restore `Self` from `dormant` before handling the next message.
    ///
    /// # Errors
    ///
    /// Returning `Err(reason)` stops the service with `reason`.
    fn resume(dormant: Self::Dormant) -> Result<Self, OwnedTerm>;
}

/// Trait converting common stop-reason forms (`&str`, `String`, `Atom`, `OwnedTerm`)
/// into an [`OwnedTerm`].
pub trait IntoStopReason {
    /// Convert into an [`OwnedTerm`] stop reason.
    fn into_stop_reason(self) -> OwnedTerm;
}

impl IntoStopReason for OwnedTerm {
    fn into_stop_reason(self) -> OwnedTerm {
        self
    }
}

impl IntoStopReason for Atom {
    fn into_stop_reason(self) -> OwnedTerm {
        OwnedTerm::portable_atom(self)
    }
}

impl IntoStopReason for &Atom {
    fn into_stop_reason(self) -> OwnedTerm {
        OwnedTerm::portable_atom(self.clone())
    }
}

impl IntoStopReason for &str {
    fn into_stop_reason(self) -> OwnedTerm {
        match Atom::from_utf8(self.as_bytes()) {
            Ok(a) => OwnedTerm::portable_atom(a),
            Err(_) => OwnedTerm::encode(&self).unwrap_or_else(|_| {
                OwnedTerm::portable_atom(Atom::known("shutdown"))
            }),
        }
    }
}

impl IntoStopReason for String {
    fn into_stop_reason(self) -> OwnedTerm {
        self.as_str().into_stop_reason()
    }
}

// ============================================================================
// Atom Interning, Process Identity, & Effect Errors
// ============================================================================

/// Reason an atom could not be admitted to a VM's [`dreamvm_core_word::AtomTable`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AtomTableError {
    /// Atom UTF-8 length exceeded OTP's 255-character maximum.
    #[error("atom length {len} exceeds maximum {max}")]
    NameTooLong {
        /// Actual length in characters/bytes.
        len: usize,
        /// Maximum permitted length (`255`).
        max: usize,
    },
    /// Per-VM atom limit reached.
    #[error("atom table limit {limit} reached")]
    LimitReached {
        /// Configured atom limit.
        limit: usize,
    },
}

/// Failure interning a runtime atom through [`crate::Node::intern_atom`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AtomInternError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Atom was rejected by the VM's atom table policy.
    #[error("{source}")]
    Rejected {
        /// Underlying atom-table rejection.
        #[from]
        #[source]
        source: AtomTableError,
    },
}

/// Failure minting a fresh [`ErlRef`] through [`crate::Node::make_ref`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceMintError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
}

/// Existing owner of a conflicting locally registered name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisteredNameOwner {
    /// Owned by a live process `Pid`.
    Pid(Pid),
    /// Owned by a live port `Port`.
    Port(Port),
}

/// Failure polling `try_recv` on a receive-loop context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TryRecvError {
    /// Mailbox is currently empty.
    #[error("mailbox is empty")]
    Empty,
    /// Owning process or VM has closed.
    #[error("process mailbox closed")]
    Closed,
}

/// Failure running a caller-stack [`crate::Node::with_process`] scope.
#[derive(Debug, thiserror::Error)]
pub enum ProcessScopeError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Process limit prevented admitting the scoped process.
    #[error("process limit reached")]
    ProcessLimitReached,
    /// Scoped body panicked (`{rust_panic, msg}`).
    #[error("scoped process panicked: {0}")]
    Panicked(String),
    /// Scoped process was externally killed while active.
    #[error("scoped process closed")]
    Closed,
}

/// Typed handle representing an active process monitor created on a process home or service context.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProcessMonitor {
    pub(crate) mref: ErlRef,
    pub(crate) mon_id: u64,
    pub(crate) target_raw: RawWord,
}

impl ProcessMonitor {
    /// Canonical [`ErlRef`] carried in matching `Delivery::Down` notifications.
    #[must_use]
    pub const fn reference(&self) -> &ErlRef {
        &self.mref
    }
}

/// OS signals trappable via `trap_signal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sig {
    /// `SIGINT`
    Int,
    /// `SIGTERM`
    Term,
    /// `SIGHUP`
    Hup,
    /// `SIGUSR1`
    Usr1,
    /// `SIGUSR2`
    Usr2,
    /// `SIGCHLD`
    Chld,
    /// `SIGWINCH`
    Winch,
}

/// Reason a `NodeDown` notification was emitted.
#[derive(Clone, Debug)]
pub enum NodeDownReason {
    /// Clean disconnect.
    Disconnect,
    /// Connection closed unexpectedly.
    ConnectionClosed,
    /// Tick timeout.
    NetTickTimeout,
    /// Unclassified term reason.
    Foreign(OwnedTerm),
}

/// Metadata accompanying a `monitor_nodes` event.
#[derive(Clone, Debug, Default)]
pub struct NodeInfo {
    /// Optional disconnect reason (`Some` for `nodedown`, `None` for `nodeup`).
    pub reason: Option<NodeDownReason>,
}

/// Error replying through a [`crate::ReplyTo`] capability.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("reply scope mismatch: capability belongs to another VM")]
pub struct ReplyScopeError;

/// Error returned by direct `ReplyTo` reply helpers.
#[derive(Debug, thiserror::Error)]
pub enum ReplyError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// `ReplyTo` capability originated on a different VM.
    #[error("{0}")]
    Scope(#[from] ReplyScopeError),
    /// Reply value failed `BeamEncode`.
    #[error("encode error: {0}")]
    Encode(#[from] CoreEncodeError),
    /// Target caller is no longer reachable.
    #[error("caller process is no longer alive")]
    NoProcess,
}

/// Error returned by `Node::reply` / `Node::reply_blocking`.
pub type DetachedReplyError = ReplyError;

/// Failure applying a process-level effect (`link`, `unlink`, `monitor`, `demonitor`,
/// `send_after`, `trap_signal`, `exit`).
#[derive(Debug, thiserror::Error)]
pub enum ProcessEffectError {
    /// Calling process has already terminated.
    #[error("calling process is gone")]
    ProcessGone,
    /// Target process does not exist (`noproc`).
    #[error("target process does not exist")]
    NoProcess,
    /// Effect does not support remote peers in this mode.
    #[error("remote process effects are unsupported here")]
    RemoteUnsupported,
    /// Requested OS signal is unsupported on this platform/runtime.
    #[error("OS signal subscription is unsupported")]
    SignalUnsupported,
    /// Destination cannot be routed.
    #[error("unroutable destination")]
    UnroutableDestination,
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Reply capability belonged to a different VM.
    #[error("{0}")]
    ReplyScope(#[from] ReplyScopeError),
    /// Term encoding failed.
    #[error("term encoding unavailable")]
    EncodingUnavailable,
}

/// Error returned by same-PID `.beam` `apply` / `apply_caught` on `AsyncCtx` or `ThreadCtx`.
#[derive(Debug, thiserror::Error)]
pub enum ProcessApplyError {
    /// Runtime was built or booted without `.beam` execution.
    #[error("BEAM execution engine is unavailable")]
    Unavailable,
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Applied `.beam` function raised a BEAM exception (`class:reason`).
    #[error("caught BEAM exception {class}:{reason:?}")]
    Exception {
        /// Exception class atom (`error`, `exit`, or `throw`).
        class: Atom,
        /// Detached exception reason term.
        reason: OwnedTerm,
    },
    /// Argument failed `BeamEncode`.
    #[error("argument encode error: {0}")]
    Encode(#[source] CoreEncodeError),
    /// Return value failed `BeamDecode`.
    #[error("return decode error: {0}")]
    Decode(#[source] CoreDecodeError),
}

/// Error returned by `$gen_call` operations inside a process home (`AsyncCtx`, `ThreadCtx`, `ServiceInitContext`).
pub type ProcessCallError = CallError;

// ============================================================================
// `Node` Destination, Call, Send, Wait, Spawn, Eval, & Compile Errors
// ============================================================================

/// Why a [`NodeDest`] could not be used with a given [`crate::Node`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NodeDestError {
    /// `ProcessHandle` was created by a different `Vm` / `Node` instance.
    #[error("process handle {pid} belongs to a different VM instance")]
    ForeignProcessHandle {
        /// Canonical PID of the rejected handle.
        pid: Pid,
    },
    /// Raw `Pid` failed local-scope verification in `Node::try_assume_pid_scope`.
    #[error("pid {pid} does not match this node's identity")]
    UnverifiedPid {
        /// Rejected PID.
        pid: Pid,
    },
    /// Remote distribution destination is unavailable on a non-distributed VM.
    #[error("remote node destination requires distribution")]
    RemoteUnsupported,
}

/// Why an isolated `.beam` evaluation (`Node::eval*`) failed.
#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    /// Runtime was built or booted without `.beam` execution.
    #[error("BEAM execution engine is unavailable")]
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
        source: AtomError,
    },
    /// Function name is not a valid BEAM atom.
    #[error("invalid function name {name:?}: {source}")]
    InvalidFunctionName {
        /// Rejected function string.
        name: String,
        /// Underlying atom validation failure.
        #[source]
        source: AtomError,
    },
    /// Target `M:F/A` is not exported.
    #[error("undef: {module}:{function}/{arity}")]
    Undef {
        /// Module name.
        module: String,
        /// Function name.
        function: String,
        /// Arity.
        arity: u32,
    },
    /// Evaluation deadline elapsed and the runner was cancelled.
    #[error("evaluation timed out")]
    Timeout,
    /// Target function raised an uncaught BEAM exception.
    #[error("evaluation raised {0}")]
    Raised(#[source] BeamException),
    /// Argument failed `BeamEncode`.
    #[error("argument encode error: {0}")]
    Encode(#[source] CoreEncodeError),
    /// Return value failed `BeamDecode`, retaining the raw `OwnedTerm`.
    #[error("reply decode error: {error}")]
    Decode {
        /// Raw returned term that failed to decode.
        source: OwnedTerm,
        /// Underlying decode failure.
        #[source]
        error: CoreDecodeError,
    },
    /// Dynamic protocol returned an unexpected valid term.
    #[error("unexpected reply term")]
    InvalidReply(OwnedTerm),
}

/// Why resolving a `global` or `via` registry destination failed.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// Evaluating `Mod:whereis_name/1` failed.
    #[error("registry {module}:whereis_name/1 failed: {source}")]
    Eval {
        /// Registry module atom.
        module: Atom,
        /// Underlying evaluation error.
        #[source]
        source: EvalError,
    },
    /// `Mod:whereis_name/1` returned `undefined` or a non-PID term.
    #[error("registry {module}:whereis_name/1 returned a non-pid value")]
    NotPid {
        /// Registry module atom.
        module: Atom,
        /// Returned term (e.g. `:undefined`).
        returned: OwnedTerm,
    },
    /// Resolver result could not be materialized.
    #[error("registry {module} result unavailable")]
    ResultUnavailable {
        /// Registry module atom.
        module: Atom,
    },
    /// Resolver cleanup faulted.
    #[error("registry {module} result retirement faulted")]
    ResultRetirementIncident {
        /// Registry module atom.
        module: Atom,
    },
}

/// Feature-invariant error returned by `call` / `call_blocking` on [`crate::Node`],
/// [`crate::ProcessHandle`], [`crate::AsyncCtx`], and [`crate::ThreadCtx`].
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Request failed `BeamEncode` or codec resources were unavailable.
    #[error("request codec unavailable")]
    CodecUnavailable,
    /// Call deadline expired; reply alias and monitor were retired cleanly.
    #[error("call timed out")]
    Timeout,
    /// Target process was not alive (`noproc`), self-called (`calling_self`), or exited before replying.
    #[error("target server exited before replying")]
    ServerDown(OwnedTerm),
    /// Reply failed `BeamDecode`.
    #[error("reply decode error: {error}")]
    Decode {
        /// Raw reply term.
        source: OwnedTerm,
        /// Underlying decode error.
        #[source]
        error: CoreDecodeError,
    },
    /// Caller rejected a decoded or raw reply value.
    #[error("invalid reply value")]
    InvalidReply(OwnedTerm),
    /// Name or registry destination resolution failed.
    #[error("{0}")]
    Resolve(#[from] ResolveError),
    /// Destination handle belonged to another VM or was unverified.
    #[error("{0}")]
    Destination(#[from] NodeDestError),
    /// Target callback faulted during same-PID apply.
    #[error("target callback apply failed")]
    Apply(OwnedTerm),
}

/// Feature-invariant error returned by `send` / `send_blocking` / `cast` / `cast_blocking`.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Registry destination resolution failed.
    #[error("{0}")]
    Resolve(#[from] ResolveError),
    /// Destination handle belonged to another VM or was unverified.
    #[error("{0}")]
    Destination(#[from] NodeDestError),
    /// Outgoing message failed `BeamEncode` or mailbox transfer.
    #[error("message transfer failed")]
    Transfer,
}

/// Error returned by [`crate::ProcessHandle::wait`] and its blocking/timeout siblings.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WaitError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Wait deadline elapsed before the process exited; monitor was unregistered.
    #[error("wait timed out")]
    Timeout,
    /// Handle belonged to another VM.
    #[error("process handle {pid} belongs to a different VM")]
    ForeignProcessHandle {
        /// Rejected PID.
        pid: Pid,
    },
}

/// Ordered per-destination outcome returned by `Node::multi_call` / `multi_call_blocking`.
#[derive(Debug)]
pub struct MultiCallOutcome<T> {
    pub(crate) dest: NodeDest,
    pub(crate) result: Result<T, CallError>,
}

impl<T> MultiCallOutcome<T> {
    /// Decompose into `(destination, result)`.
    #[must_use]
    pub fn into_parts(self) -> (NodeDest, Result<T, CallError>) {
        (self.dest, self.result)
    }

    /// Borrow the target [`NodeDest`].
    #[must_use]
    pub const fn destination(&self) -> &NodeDest {
        &self.dest
    }

    /// Borrow the call result.
    pub const fn result(&self) -> Result<&T, &CallError> {
        self.result.as_ref()
    }
}

/// Why spawning a process or service failed.
#[derive(Debug, thiserror::Error)]
pub enum SpawnError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Requested registered name is already bound to a live process or port.
    #[error("name '{name}' is already registered")]
    AlreadyStarted {
        /// Conflicting registered name.
        name: Atom,
        /// Current live owner.
        existing: RegisteredNameOwner,
    },
    /// Process or service initialization returned an error before readiness.
    #[error("initialization failed")]
    InitFailed {
        /// Detached failure reason term.
        reason: OwnedTerm,
    },
    /// Process or service exceeded its configured `init_timeout`.
    #[error("initialization timed out after {timeout:?}")]
    InitTimeout {
        /// Configured initialization budget.
        timeout: Duration,
    },
    /// Initialization was interrupted before completion.
    #[error("initialization interrupted")]
    InitInterrupted,
    /// `ThreadTierPool` ceiling reached; admission rejected immediately (`system_limit`).
    #[error("OS thread pool saturated at ceiling {ceiling}")]
    ThreadPoolSaturated {
        /// Configured thread ceiling.
        ceiling: usize,
    },
    /// Per-VM process limit reached.
    #[error("process limit reached")]
    ProcessLimitReached,
    /// OS thread creation failed.
    #[error("OS thread creation failed: {source}")]
    ThreadCreation {
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Coroutine stack allocation failed.
    #[error("fiber stack allocation failed: {source}")]
    FiberStackAllocation {
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Service or process factory panicked (`{rust_panic, msg}`).
    #[error("factory panicked: {message}")]
    FactoryPanicked {
        /// Bounded panic message.
        message: String,
    },
    /// `link_to_parent` was given a `ProcessHandle` from a different VM.
    #[error("parent process handle {pid} belongs to a different VM")]
    ForeignProcessHandle {
        /// Rejected parent PID.
        pid: Pid,
    },
    /// `link_to_parent` was given an unverified handle.
    #[error("unverified parent process handle {pid}")]
    UnverifiedProcessHandle {
        /// Rejected parent PID.
        pid: Pid,
    },
    /// Linked parent already exited before child admission.
    #[error("linked parent process is gone")]
    LinkParentGone,
    /// Custom initialization error source.
    #[error("{source}")]
    Other {
        /// Underlying boxed error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
}

/// Top-level error returned by `Node::spawn_supervisor` / `spawn_supervisor_blocking`.
#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    /// Starting the supervisor tree failed.
    #[error("{source}")]
    StartFailed {
        /// Underlying supervisor start failure.
        #[from]
        #[source]
        source: SupervisorStartError,
    },
}

/// Why compiling Erlang source inside an embedded VM (`Node::compile_and_load*`) failed.
#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    /// Invoking the in-VM compiler helper failed.
    #[error("compile stage '{stage}' failed: {source}")]
    Eval {
        /// Stage name (`"compile_source"`).
        stage: &'static str,
        /// Underlying evaluation failure.
        #[source]
        source: EvalError,
    },
    /// `erl_scan` failed on the source text.
    #[error("Erlang scanner failed")]
    Scan {
        /// Raw `{error, {scan_error, Info}}` reply term.
        reply: OwnedTerm,
    },
    /// `erl_parse` failed on a scanned form.
    #[error("Erlang parser failed")]
    Parse {
        /// Raw `{error, {parse_error, Info}}` reply term.
        reply: OwnedTerm,
    },
    /// `compile:forms/2` reported errors.
    #[error("Erlang compiler reported errors")]
    Compiler {
        /// Compiler error list term.
        errors: OwnedTerm,
        /// Compiler warning list term.
        warnings: OwnedTerm,
    },
    /// `code:load_binary/3` rejected the compiled module.
    #[error("loading compiled module failed")]
    Load {
        /// Raw `{error, {load_error, Reason}}` reply term.
        reply: OwnedTerm,
    },
    /// Unexpected compiler helper reply shape.
    #[error("unexpected compiler reply protocol ({detail})")]
    Protocol {
        /// Diagnostic description.
        detail: &'static str,
        /// Raw reply term.
        reply: OwnedTerm,
    },
}
