//! Shared registration type for process-aware BIFs.
//!
//! Process-aware BIFs (`#[bif(..., wants_process)]`) take lexical [`BifArgs`]
//! and a call-scoped [`ProcessBifContext`]. Their registrations are collected
//! at link time for the runtime's lexical dispatch table.
//!
//! ## Why this type lives in `dreamvm-process`
//!
//! The callback names process-layer [`ResidentOps`], so it lives in this
//! lower crate shared by process-aware BIF providers.

use dreamvm_term::Pid;

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome as SelectedNativeOutcome};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::ResidentOps;

/// One linked Rustler body selected by its canonical process-BIF registration.
/// Arguments stay in the call's existing root inventory until runtime detachment.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct SelectedRustlerCall {
    /// Source-free callback, never an execution-word adapter.
    pub callback: dreamvm_resources::NativeNifCallCallback,
    /// Scheduler class declared by the NIF's canonical metadata.
    pub schedule: dreamvm_bif_traits::BifSchedule,
    /// Exact BEAM-visible argument count.
    pub arity: u32,
}

/// Owned continuation for one process-aware native call into BEAM.
///
/// The runtime invokes this once after restoring the original caller task and
/// dictionary. Its recipe completes the original native call in that process.
#[doc(hidden)]
pub type SelectedProcessApplyContinuation = Box<
    dyn FnOnce(dreamvm_messaging::ProcessApplyResult) -> Box<dyn dreamvm_error::ResumeRecipe>
        + Send,
>;

/// One owned application selected by a lexical process-aware callback.
#[doc(hidden)]
pub struct SelectedProcessApply {
    pub target: dreamvm_messaging::ProcessApplyTarget,
    pub arguments: Vec<dreamvm_term::OwnedTerm>,
    pub resume: SelectedProcessApplyContinuation,
    pub disposition: SelectedProcessApplyDisposition,
}

/// Postlease handling of an owned callback application.
#[doc(hidden)]
pub enum SelectedProcessApplyDisposition {
    Ready,
    Rejected {
        incident: Option<Box<dyn std::any::Any + Send>>,
        outcome: Option<RejectedProcessApplyOutcome>,
        prior: Option<Box<SelectedProcessBifEffect>>,
    },
}

/// An owned asynchronous outcome rejected alongside the private apply marker.
#[doc(hidden)]
pub enum RejectedProcessApplyOutcome {
    Trap(dreamvm_error::TrapFuture),
    Yielding(dreamvm_error::YieldingBifStartTransfer),
    Mailbox(dreamvm_error::MailboxAwaitStart),
}

/// Closed rejection from selected process-scoped atom interning.
///
/// Atom names are validated by the lexical BIF before this capability runs.
/// Every remaining typed atom-table admission failure is therefore the same
/// catchable resource bound that OTP reports as `system_limit`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedAtomInternRejection {
    /// The configured VM cap or shared immediate-atom registry rejected admission.
    SystemLimit,
}

/// Result of the purpose-specific selected process-liveness query.
pub enum ProcessBifLiveness {
    /// The target is the current process and therefore live by construction.
    Alive,
    /// The PID names another node, which `is_process_alive/1` rejects.
    Remote,
    /// The caller must park until the target drains the ordered barrier.
    Await(dreamvm_resources::ProcessLivenessWait),
    /// The call-scoped post-call effect slot was unavailable.
    Dispatch,
}

/// Selected suspension operation, independent of target observation DTOs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedProcessSuspensionOperation {
    Suspend {
        unless_suspending: bool,
        asynchronous: bool,
    },
    Resume,
}

/// Closed post-call recipe for one selected `process_info/2` request.
///
/// Rootless snapshot keys are named directly. Request values that must cross
/// into the target are identified only by their lexical argument role; the
/// scheduler detaches that role under the caller's complete root inventory
/// after the native terminal has passed validation.
#[doc(hidden)]
pub enum SelectedIntrospectRequest {
    Debugger(dreamvm_resources::DebuggerInspection),
    TraceInfo {
        session: Option<u64>,
    },
    DefaultList,
    CurrentStacktrace,
    Dictionary,
    DictionaryKey {
        request_argument: usize,
        tuple_element: usize,
    },
    StackSize,
    CatchLevel,
    Label,
    Backtrace,
    ProcessDisplay,
    CurrentFunction,
    CurrentLocation,
    GcInfo,
    KeyList {
        request_argument: usize,
    },
    OwnerRead {
        request_argument: usize,
    },
}

/// One bounded distributed-spawn admission returned to the lexical BIF.
///
/// The scalar reference and group leader are already qualified under the
/// exact current resident. The producer is moved into the yielding
/// continuation, while the matching consumer remains in the selected
/// process-BIF effect until the scheduler publishes the queue and reply state.
#[doc(hidden)]
pub struct SelectedDistSpawnAdmission {
    pub request_ref: dreamvm_term::Ref,
    pub group_leader: Pid,
    pub producer: SelectedDistSpawnTicketProducer,
}

/// Final canonical roles produced by the bounded spawn-option continuation.
#[doc(hidden)]
pub struct SelectedDistSpawnOwnedRoles {
    args: Option<dreamvm_term::OwnedTerm>,
    wire_options: Option<dreamvm_term::OwnedTerm>,
    reply_tag: Option<dreamvm_term::OwnedTerm>,
    monitor_tag: Option<dreamvm_term::OwnedTerm>,
    retirement_incident: Arc<AtomicBool>,
}

impl SelectedDistSpawnOwnedRoles {
    #[doc(hidden)]
    pub fn new(
        args: dreamvm_term::OwnedTerm,
        wire_options: dreamvm_term::OwnedTerm,
        reply_tag: dreamvm_term::OwnedTerm,
        monitor_tag: Option<dreamvm_term::OwnedTerm>,
        retirement_incident: Arc<AtomicBool>,
    ) -> Self {
        Self {
            args: Some(args),
            wire_options: Some(wire_options),
            reply_tag: Some(reply_tag),
            monitor_tag,
            retirement_incident,
        }
    }

    /// Borrow the exact detached graphs while preparing trace-event admission.
    #[doc(hidden)]
    pub fn trace_roles(&self) -> (&dreamvm_term::OwnedTerm, &dreamvm_term::OwnedTerm) {
        (
            self.args
                .as_ref()
                .expect("completed spawn retains its arguments"),
            self.wire_options
                .as_ref()
                .expect("completed spawn retains its wire options"),
        )
    }

    #[doc(hidden)]
    pub fn into_parts(
        mut self,
    ) -> (
        dreamvm_term::OwnedTerm,
        dreamvm_term::OwnedTerm,
        dreamvm_term::OwnedTerm,
        Option<dreamvm_term::OwnedTerm>,
        bool,
    ) {
        (
            self.args
                .take()
                .expect("a completed dist-spawn ticket retains its arguments"),
            self.wire_options
                .take()
                .expect("a completed dist-spawn ticket retains its wire options"),
            self.reply_tag
                .take()
                .expect("a completed dist-spawn ticket retains its reply tag"),
            self.monitor_tag.take(),
            self.retirement_incident.load(Ordering::Acquire),
        )
    }
}

impl Drop for SelectedDistSpawnOwnedRoles {
    fn drop(&mut self) {
        let retirement = Arc::clone(&self.retirement_incident);
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.args.take());
            drop(self.wire_options.take());
            drop(self.reply_tag.take());
            drop(self.monitor_tag.take());
        }))
        .is_err()
        {
            retirement.store(true, Ordering::Release);
        }
    }
}

/// Semantics completed by one selected dist-spawn continuation.
#[doc(hidden)]
pub struct SelectedDistSpawnReady {
    pub arity: u32,
    pub no_smsg: bool,
    pub no_emsg: bool,
    pub link: bool,
    pub monitor: bool,
    /// A sender-local error reply that replaces wire publication.
    pub local_error: Option<erly_symbols::Atom>,
    pub roles: SelectedDistSpawnOwnedRoles,
}

/// Complete scalar request identity joined to its detached semantic roles.
#[doc(hidden)]
pub struct SelectedDistSpawnPublication {
    pub target_node: dreamvm_term::NodeName,
    pub from: Pid,
    pub group_leader: Pid,
    pub module: erly_symbols::Atom,
    pub function: erly_symbols::Atom,
    pub request_ref: dreamvm_term::Ref,
    pub spawn_request_tag: bool,
    pub ready: SelectedDistSpawnReady,
}

enum SelectedDistSpawnTicketState {
    Parsing,
    Ready(SelectedDistSpawnReady),
    Canceled,
}

/// Producer half retained by the CPU continuation only.
#[doc(hidden)]
pub struct SelectedDistSpawnTicketProducer {
    state: Arc<Mutex<SelectedDistSpawnTicketState>>,
    retirement_incident: Arc<AtomicBool>,
}

impl SelectedDistSpawnTicketProducer {
    /// Publish the exact canonical result after all resident roots detached.
    #[doc(hidden)]
    // Rejection returns every admitted move-only role without allocating.
    #[allow(clippy::result_large_err)]
    // This existing producer keeps scalar options beside their owned roles.
    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        &self,
        arity: u32,
        no_smsg: bool,
        no_emsg: bool,
        link: bool,
        monitor: bool,
        local_error: Option<erly_symbols::Atom>,
        args: dreamvm_term::OwnedTerm,
        wire_options: dreamvm_term::OwnedTerm,
        reply_tag: dreamvm_term::OwnedTerm,
        monitor_tag: Option<dreamvm_term::OwnedTerm>,
    ) -> Result<(), SelectedDistSpawnOwnedRoles> {
        let roles = SelectedDistSpawnOwnedRoles::new(
            args,
            wire_options,
            reply_tag,
            monitor_tag,
            Arc::clone(&self.retirement_incident),
        );
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(*state, SelectedDistSpawnTicketState::Parsing) {
            drop(state);
            return Err(roles);
        }
        *state = SelectedDistSpawnTicketState::Ready(SelectedDistSpawnReady {
            arity,
            no_smsg,
            no_emsg,
            link,
            monitor,
            local_error,
            roles,
        });
        Ok(())
    }

    /// Cancel a semantically rejected request before any scheduler effect.
    #[doc(hidden)]
    pub fn cancel(&self) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(*state, SelectedDistSpawnTicketState::Parsing) {
            return false;
        }
        *state = SelectedDistSpawnTicketState::Canceled;
        true
    }
}

/// Consumer half retained by the scheduler's selected process-BIF effect.
#[doc(hidden)]
pub struct SelectedDistSpawnTicket {
    pub target_node: dreamvm_term::NodeName,
    pub from: Pid,
    pub group_leader: Pid,
    pub module: erly_symbols::Atom,
    pub function: erly_symbols::Atom,
    pub request_ref: dreamvm_term::Ref,
    pub spawn_request_tag: bool,
    state: Arc<Mutex<SelectedDistSpawnTicketState>>,
    retirement_incident: Arc<AtomicBool>,
}

/// Terminal state observed after one selected yielding BIF completes.
#[doc(hidden)]
// Ready carries the admitted publication inline through the terminal handoff.
#[allow(clippy::large_enum_variant)]
pub enum SelectedDistSpawnTicketOutcome {
    Ready(SelectedDistSpawnPublication),
    Canceled { retirement_incident: bool },
    Pending,
}

impl SelectedDistSpawnTicket {
    #[doc(hidden)]
    pub fn take_outcome(self) -> SelectedDistSpawnTicketOutcome {
        let Self {
            target_node,
            from,
            group_leader,
            module,
            function,
            request_ref,
            spawn_request_tag,
            state,
            retirement_incident,
        } = self;
        // The guard protects only this move. Constructing publication and
        // retiring any detached role happen after the sole ticket is unlocked.
        let outcome = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut *state, SelectedDistSpawnTicketState::Canceled)
        };
        match outcome {
            SelectedDistSpawnTicketState::Ready(ready) => {
                SelectedDistSpawnTicketOutcome::Ready(SelectedDistSpawnPublication {
                    target_node,
                    from,
                    group_leader,
                    module,
                    function,
                    request_ref,
                    spawn_request_tag,
                    ready,
                })
            }
            SelectedDistSpawnTicketState::Canceled => SelectedDistSpawnTicketOutcome::Canceled {
                retirement_incident: retirement_incident.load(Ordering::Acquire),
            },
            SelectedDistSpawnTicketState::Parsing => SelectedDistSpawnTicketOutcome::Pending,
        }
    }
}

/// Select which canonical CPU topology the caller reads.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedCpuTopologyQuery {
    /// User-defined topology when present, otherwise the detected hierarchy.
    Used,
    /// The host hierarchy, ignoring any VM override.
    Detected,
    /// The user-defined topology, or `undefined` when no override exists.
    Defined,
}

/// Interpreter-owned version and word ABI metadata.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedSystemInfoIdentityQuery {
    /// Major supported OTP release as a charlist.
    OtpRelease,
    /// Full runtime identification banner as a charlist.
    SystemVersion,
    /// Compatible ERTS version as a charlist.
    ErtsVersion,
    /// Driver ABI version as a charlist.
    DriverVersion,
    /// NIF ABI version as a charlist.
    NifVersion,
    /// BEAM emulator name as a charlist.
    Machine,
    /// Internal selected term word size in bytes.
    InternalWordSize,
    /// External host word size in bytes.
    ExternalWordSize,
    /// Major supported OTP release as an integer.
    CompatRel,
}

/// Host observations that do not read VM-owned runtime state.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedSystemInfoHostQuery {
    /// Configured logical processors from the warmed host cache.
    LogicalProcessors,
    /// Logical processors visible through the caller's OS affinity mask.
    AvailableProcessors,
    /// Host OS family and name.
    OsType,
    /// Host kernel version.
    OsVersion,
    /// Compiled target byte order.
    Endian,
    /// Compiled Rust target architecture and operating system.
    SystemArchitecture,
    /// Compiler identity for the runtime.
    Compiler,
    /// The private process heap model.
    HeapType,
    /// The compiled external dynamic tracing backend.
    DynamicTrace,
    /// Whether external dynamic tracing probes are compiled in.
    DynamicTraceProbes,
    /// Decentralized counter group mapping across CPUs.
    DecentralizedCounterGroupsMap,
    /// Reader group mapping across CPUs.
    ReaderGroupsMap,
    /// Effective CPU quota or unknown.
    CpuQuota,
    /// Pollset I/O descriptor and thread state proplist.
    CheckIo,
}

/// Runtime counters and process defaults read from the calling VM.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedSystemInfoVmQuery {
    /// Non-atomic requested backing bytes of published process heaps.
    AllocatedAreas,
    /// Text diagnostic using available observations and omitted unknown totals.
    DiagnosticInfo,
    /// Current node clock mode from its canonical launcher configuration.
    TimeWarpMode,
    /// Whether this VM corrects its monotonic clock against host observations.
    TimeCorrection,
    /// Actual native monotonic clock provider and raw observation.
    OsMonotonicTimeSource,
    /// Actual native system clock provider and raw observation.
    OsSystemTimeSource,
    /// Actual preliminary, final or volatile offset state of the VM clock.
    TimeOffsetState,
    /// Current node creation from the calling VM's distribution identity.
    Creation,
    /// Configured distribution buffer busy limit in bytes from this VM.
    DistBufBusyLimit,
    /// Actual normal scheduler execution mode.
    MultiScheduling,
    /// Whether the port owner implements parallel port execution.
    PortParallelism,
    /// Whether the runtime has OS thread support.
    Threads,
    /// Whether the selected I/O runtime uses kernel polling.
    KernelPoll,
    /// Current configured scheduler binding policy.
    SchedulerBindType,
    /// Actual per-home OS scheduler bindings.
    SchedulerBindings,
    /// Configured limit on outstanding system requests.
    OutstandingSystemRequestsLimit,
    /// Current emulator report destination in the exact VM.
    SystemLogger,
    /// The calling VM's shared trace match-spec control word.
    TraceControlWord,
    /// The canonical production scheduler slot budget.
    ContextReductions,
    /// Actual current normal scheduler identity.
    SchedulerId,
    /// Validated lexical observation of the current VM's ETS directory.
    EtsCount(u64),
    /// Validated lexical observation of the effective ETS admission limit.
    EtsLimit(u64),
    /// Whether the VM forces compression on all ETS tables.
    EtsAlwaysCompress,
    /// Committed ports across every table sharing the VM's port owner.
    PortCount,
    /// The current port table's configured admission ceiling.
    PortLimit,
    /// Number of admitted live processes across every home.
    ProcessCount,
    /// Configured process admission limit.
    ProcessLimit,
    /// Number of interned atoms.
    AtomCount,
    /// Configured atom admission limit.
    AtomLimit,
    /// Configured normal scheduler count.
    Schedulers,
    /// Currently online normal schedulers.
    SchedulersOnline,
    /// Configured dirty CPU compatibility count.
    DirtyCpuSchedulers,
    /// Currently online dirty CPU compatibility count.
    DirtyCpuSchedulersOnline,
    /// Configured dirty IO execution seats, including seats not yet started.
    DirtyIoSchedulers,
    /// Actual worker count of the runtime serving this VM's async I/O.
    ThreadPoolSize,
    /// Ordered global garbage collection defaults.
    GarbageCollection,
    /// Default major collection interval.
    FullSweepAfter,
    /// Default minimum process heap size.
    MinHeapSize,
    /// Default minimum binary virtual heap size.
    MinBinVHeapSize,
    /// Complete default maximum heap size policy.
    MaxHeapSize,
    /// Delay in seconds before node table entry garbage collection.
    DelayedNodeTableGc,
    /// Whether time correction and final time offset are active.
    TolerantTimeofday,
    /// List of PIDs blocking multi-scheduling.
    MultiSchedulingBlockers,
    /// List of PIDs blocking normal multi-scheduling.
    NormalMultiSchedulingBlockers,
    /// List of tainted NIF modules.
    Taints,
    /// Fibonacci heap sizes in ascending order.
    HeapSizes,
    /// Normal scheduler total and online counts.
    SchedulersState,
    /// Detailed normal, dirty CPU, and dirty I/O scheduler counts.
    AllSchedulersState,
    /// Sequential tracer configuration.
    SequentialTracer,
    /// Formatted process table text dump.
    Procs,
    /// Formatted loaded module code size dump.
    Loaded,
    /// Formatted distribution status text dump.
    Dist,
}

/// Validated finite allocator request, with no resident term coordinates.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SelectedAllocatorRequest {
    /// Exact requesting process identity.
    pub requester: Pid,
    /// VM-internal correlation reference.
    pub reference: dreamvm_term::Ref,
    /// Catalogue indices, valid only through `len`.
    pub names: [u8; 15],
    /// Number of distinct validated catalogue names.
    pub len: u8,
    /// Request sizes rather than options.
    pub sizes: bool,
    /// Request internal allocator accounting detail.
    pub internal: bool,
}

/// Allocator names accepted by the pinned ERTS request validator.
#[doc(hidden)]
pub const SELECTED_ALLOCATOR_NAMES: [&str; 15] = [
    "temp_alloc",
    "sl_alloc",
    "std_alloc",
    "ll_alloc",
    "eheap_alloc",
    "ets_alloc",
    "fix_alloc",
    "literal_alloc",
    "binary_alloc",
    "driver_alloc",
    "test_alloc",
    "sys_alloc",
    "mseg_alloc",
    "erts_mmap",
    "alloc_util",
];

/// A system-information observation settled by the running owner.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedSystemInfoQuery {
    /// Normal scheduler observations plus the reserved auxiliary thread slot.
    AuxWorkThreads,
    /// Runtime build variant, such as `debug` or `opt`.
    BuildType,
    /// Emulator build variant, matching the runtime build variant.
    EmulatorType,
    /// Execution engine flavor of the running interpreter.
    EmulatorFlavor,
    /// Whether invariant assertion instrumentation is compiled in.
    DebugCompiled,
    /// Whether the runtime supports concurrent scheduler execution.
    SmpSupport,
    /// Whether an ERTS-compatible lock-order checker is compiled in.
    LockChecking,
    /// Whether lock-acquisition counting instrumentation is compiled in.
    LockCounting,
    /// Read the selected CPU topology from its canonical owner.
    CpuTopology(SelectedCpuTopologyQuery),
    /// Read the internal CPU topology coordinates from their canonical owner.
    InternalCpuTopology(SelectedCpuTopologyQuery),
    /// Read the interpreter's supported versions and term word ABI.
    Identity(SelectedSystemInfoIdentityQuery),
    /// Read host or compiled representation capabilities.
    Host(SelectedSystemInfoHostQuery),
    /// Read the exact VM's runtime counters and spawn defaults.
    Vm(SelectedSystemInfoVmQuery),
    /// Constant pool sharing support.
    ConstantPoolSupport,
    /// BEAM instruction jump table support.
    BeamJumpTable,
    /// Literal address-range test implementation.
    LiteralTest,
    /// Whether break (Ctrl+C) handling is ignored.
    BreakIgnored,
    /// Eager check I/O support.
    EagerCheckIo,
    /// Halt flush timeout in milliseconds or infinity.
    HaltFlushTimeout,
    /// Modified timing level setting.
    ModifiedTimingLevel,
    /// HiPE architecture string or undefined.
    HipeArchitecture,
    /// Whether ETS table reallocation moves memory.
    EtsReallocMoves,
    /// Default process message queue location policy.
    MessageQueueData,
}

/// Preadmitted scalar reply for one ordered native diagnostic observation.
#[doc(hidden)]
pub struct SelectedNativeInfoReplyFence {
    snapshot: std::sync::Arc<std::sync::Mutex<Option<crate::NativeResidentSnapshot>>>,
    fence: dreamvm_resources::ProcessLivenessReplyFence,
}

impl std::fmt::Debug for SelectedNativeInfoReplyFence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedNativeInfoReplyFence")
            .field("completion", &self.fence)
            .finish_non_exhaustive()
    }
}

/// Wait for the caller's ordered reply ingress before consuming its snapshot.
#[doc(hidden)]
pub struct SelectedNativeInfoWait {
    snapshot: std::sync::Arc<std::sync::Mutex<Option<crate::NativeResidentSnapshot>>>,
    wait: dreamvm_resources::ProcessLivenessWait,
}

impl SelectedNativeInfoReplyFence {
    /// Create one closed reply seat and its once-only caller wait.
    pub fn channel() -> (Self, SelectedNativeInfoWait) {
        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let snapshot = std::sync::Arc::new(std::sync::Mutex::new(None));
        (
            Self {
                snapshot: snapshot.clone(),
                fence: ack.into_reply_fence(),
            },
            SelectedNativeInfoWait { snapshot, wait },
        )
    }

    /// Select metadata privately, before the admitted caller reply publishes.
    pub(crate) fn select(&mut self, value: Option<crate::NativeResidentSnapshot>) {
        *self
            .snapshot
            .lock()
            .expect("native diagnostic reply lock poisoned") = value;
        self.fence.mark_alive();
    }

    /// Release the result only after its exact caller ingress has folded.
    pub fn complete(self) {
        self.fence.complete();
    }
}

impl std::future::Future for SelectedNativeInfoWait {
    type Output = Option<crate::NativeResidentSnapshot>;
    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        match std::future::Future::poll(std::pin::Pin::new(&mut this.wait), context) {
            std::task::Poll::Pending => std::task::Poll::Pending,
            std::task::Poll::Ready(delivered) => {
                let value = this
                    .snapshot
                    .lock()
                    .expect("native diagnostic reply lock poisoned")
                    .take();
                std::task::Poll::Ready(if delivered { value } else { None })
            }
        }
    }
}

/// Immutable point-in-time native enumeration owned by its continuation resource.
#[doc(hidden)]
pub struct SelectedNativeInfoSnapshot {
    domain: dreamvm_term::VmIdentityDomain,
    rows: Vec<(Pid, erly_symbols::Atom)>,
}

impl SelectedNativeInfoSnapshot {
    /// Seal already admitted scalar rows in canonical PID order.
    pub fn new(
        domain: dreamvm_term::VmIdentityDomain,
        mut rows: Vec<(Pid, erly_symbols::Atom)>,
    ) -> Self {
        rows.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Self { domain, rows }
    }

    /// Check the exact VM domain before a continuation can be resumed.
    pub fn belongs_to(&self, domain: &dreamvm_term::VmIdentityDomain) -> bool {
        &self.domain == domain
    }

    /// Borrow immutable rows while the typed resource remains open.
    pub fn rows(&self) -> &[(Pid, erly_symbols::Atom)] {
        &self.rows
    }
}

/// Closed diagnostic request, independent of generated native execution.
#[doc(hidden)]
pub enum SelectedNativeInfoQuery {
    /// Collect this VM's native identities into one immutable paged snapshot.
    Enumerate,
    /// Observe one exact local native process, or return `undefined`.
    Pid(Pid),
    /// Resume the exact immutable resource without another resident scan.
    Continue {
        /// Type-checked retained snapshot owner.
        snapshot: dreamvm_resources::Resource<SelectedNativeInfoSnapshot>,
        /// Validated nonnegative scalar position into that snapshot.
        offset: usize,
    },
}

/// VM accounting observations for destination-owned results.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedStatisticsQuery {
    /// VM elapsed milliseconds with a commit-after-return baseline.
    WallClock,
    /// Completed schedule-out reductions with an independent baseline.
    Reductions,
    /// Completed reductions plus the exact caller's current slot work.
    ExactReductions,
    /// Actual user CPU milliseconds, including current caller slot work.
    Runtime,
    /// Actual scheduling context switches, followed by zero as OTP specifies.
    ContextSwitches,
    /// Queued normal and dirty CPU work, excluding executing work.
    RunQueue,
    /// Queued work per normal home followed by the dirty CPU and IO queues.
    RunQueues,
    /// Normal and dirty CPU queue lengths, optionally including dirty IO.
    RunQueueLengths { active: bool, all: bool },
    /// Sum the selected queue families, optionally including executing calls.
    TotalRunQueueLengths { active: bool, all: bool },
    /// Scheduler wall-time observation, including dirty IO when requested.
    SchedulerWallTime { all: bool },
    /// Existing normal-scheduler microstate counters.
    MicrostateAccounting,
    /// Completed collections and reclaimed process-heap words.
    GarbageCollection,
    /// Port-driver and classic socket byte totals.
    Io,
}

/// One source-free transaction against the VM's sole debugger registry.
#[doc(hidden)]
#[derive(Debug)]
pub enum SelectedDebuggerOperation {
    /// Observe the live registered debugger without changing registry state.
    Whereis,
    /// Replace an absent or stale registration after its return is admitted.
    Register { pid: Pid },
    /// Remove only the matching PID/session registration.
    Unregister { pid: Pid, session: i64 },
}

/// Target identity for one selected `process_info` request.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectedProcessInfoTarget {
    /// The process executing the request, already projected by the scheduler.
    Current,
    /// A distinct canonical process identity.
    Pid(Pid),
}

impl SelectedProcessInfoTarget {
    /// Borrow the explicit target PID, if this is not the current process.
    #[doc(hidden)]
    pub fn pid(&self) -> Option<&Pid> {
        match self {
            Self::Current => None,
            Self::Pid(pid) => Some(pid),
        }
    }
}

/// One purpose-bound post-call effect selected by a lexical process BIF.
///
/// After panic and terminal validation, the scheduler prepares every required
/// destination carrier before publication. A root-bearing effect also records
/// the lexical argument whose role must be detached under the exact running
/// inventory. Rootless scalar effects require no carrier preparation.
#[doc(hidden)]
pub enum SelectedProcessBifEffect {
    /// Suspend the original native call while an ordinary BEAM child runs.
    Apply(SelectedProcessApply),
    /// Settle a debugger registration through the original lexical call.
    Debugger(SelectedDebuggerOperation),
    /// Duplicate an admitted socket writer's actual file resource off scheduler.
    SocketSendfileDuplication(
        dreamvm_resources::sendfile_duplication::SelectedSendfileDuplicationRequest,
    ),
    /// Observe every actual normal home before completing an allocator request.
    Allocator(SelectedAllocatorRequest),
    /// End the caller's current scheduler slot after publishing `true`.
    Yield,
    /// Collect the exact caller before its next BEAM instruction executes.
    SelfGc {
        /// Requested generational mode. A major request forces a full sweep.
        mode: crate::GcRequest,
    },
    /// Apply one fully validated current-process flag transition after its
    /// exact prior-value terminal has committed.
    ProcessFlag(SelectedProcessFlag),
    /// Apply one VM system flag after its exact prior value is installed.
    SystemFlag(SelectedSystemFlag),
    /// Return one static interpreter build capability.
    SystemInfo(SelectedSystemInfoQuery),
    /// Settle one DREAM-native diagnostic under the exact running owner.
    NativeInfo(SelectedNativeInfoQuery),
    /// Execute one Rustler body and retain its actual terminal across retries.
    RustlerCall(SelectedRustlerCall),
    /// Read the current VM's existing accounting owners.
    Statistics(SelectedStatisticsQuery),
    /// Read or replace the caller's canonical sequential-trace token.
    SeqTrace(SelectedSeqTraceOperation),
    /// Settle the pinned fast or signal/reply group-leader operation.
    GroupLeader(SelectedGroupLeaderOperation),
    /// Publish or deactivate one process alias after its exact return installs.
    Alias(SelectedProcessAliasOperation),
    /// Observe an authored link before validating or publishing its relationship.
    LinkAttempt {
        target: Result<Pid, dreamvm_bif_traits::ExceptionSpec>,
        priority: bool,
    },
    /// Observe an authored unlink before validating or withdrawing its relationship.
    UnlinkAttempt {
        target: Result<Pid, dreamvm_bif_traits::ExceptionSpec>,
    },
    /// Adjudicate a canonical registration before the caller continues.
    NameRegistry(crate::name_registry::SelectedNameRegistryOperation),
    /// Publish one purpose-specific ordered suspension request after terminal validation.
    ProcessSuspension {
        target: Pid,
        requester: Pid,
        operation: SelectedProcessSuspensionOperation,
        tag_option_index: Option<usize>,
        ack: dreamvm_resources::ProcessSuspensionAck,
    },
    /// Start one VM-wide selected call/send trace delivery barrier after the
    /// fresh reference has become visible to the caller.
    TraceDelivered(SelectedTraceDeliveredRequest),
    /// Publish one direct exit after its exact return and destination admission.
    /// The reason remains lexical argument one until scheduler detachment.
    ExitSignal {
        /// Canonical process, alias, or local port identity.
        target: SelectedProcessExitTarget,
        /// Preserve exit/2's self-suicide rule, absent from exit_signal/2.
        exit2: bool,
        /// Authored priority option, meaningful for active priority aliases.
        priority: bool,
    },
    /// Establish one process monitor after its reference terminal is prepared.
    /// Names retain their original node and resolve once during preparation.
    Monitor {
        reference: dreamvm_term::Ref,
        target: SelectedMonitorTarget,
        options: SelectedProcessMonitorOptions,
    },
    /// Withdraw one process monitor, with OTP's optional DOWN scrub.
    Demonitor {
        reference: Option<dreamvm_term::Ref>,
        flush: bool,
        info: bool,
    },
    /// Arm or remove one named-node watch after its boolean return publishes.
    MonitorNode {
        node: erly_symbols::Atom,
        enabled: bool,
        connect: Option<dreamvm_resources::connect_queue::PreparedAutoConnect>,
        /// Enter OTP's `erlang:dmonitor_node/3` connection fallback.
        fallback: bool,
    },
    /// Detach one arbitrary `pg` group argument and admit the host request only
    /// after the caller's trap is durably installed.
    PgHost {
        /// Lexical group argument, absent for scope-only operations.
        group_argument: Option<usize>,
        /// One-shot publication authority retained by the scheduler effect.
        producer: dreamvm_resources::pg_service::SelectedPgRequestProducer,
    },
    /// Queue one ordered system task or deliver its immediate false reply.
    SystemTask {
        /// Local process that must execute the task.
        target: Pid,
        /// Process that receives the tagged result.
        requester: Pid,
        /// Validated task semantics.
        kind: crate::SystemTaskKind,
        /// Lexical argument containing `{Tag, RequestId, Payload}`.
        request_argument: usize,
    },
    /// Scan this caller's retained execution frames after its trap is durable.
    SelfCodeCheck {
        /// Validated module identity, independent of the lexical argument heap.
        module: dreamvm_term::AtomIndex,
        /// Existing rootless caller-ingress completion for the system task.
        ack: dreamvm_resources::ProcessLivenessAck,
    },
    /// Queue one ordered liveness request or deliver its immediate false reply.
    ProcessLiveness {
        /// Scalar observation selected by the lexical producer.
        query: crate::ProcessBooleanQuery,
        /// Local process whose signal queue orders the observation.
        target: Pid,
        /// Current process that receives the rootless reply signal.
        requester: Pid,
        /// One-shot reply authority retained until caller-ingress completion.
        ack: dreamvm_resources::ProcessLivenessAck,
    },
    /// Issue one ordered save-calls request and an ordinary reference reply.
    ProcessFlagRequest {
        /// Original local target identity.
        target: Pid,
        /// Original caller receiving the ordinary reply.
        requester: Pid,
        /// Canonical reference already selected for the BIF return.
        reference: dreamvm_term::Ref,
        /// Valid depth or the target-ordered invalid-operation sentinel.
        save_calls: Option<usize>,
    },
    /// Execute canonical process-info under its real BEAM consumer.
    ProcessInfo {
        target: SelectedProcessInfoTarget,
        request: SelectedIntrospectRequest,
        item_reductions: u32,
        /// OTP enters send_signal before target lookup for these keys.
        force_signal: bool,
    },
    /// Queue one ordered process-introspection request or deliver the
    /// immediate `undefined` fallback.
    Introspection {
        /// Local process that owns the requested snapshot state.
        target: Pid,
        /// Current process that receives the stable reply signal.
        requester: Pid,
        /// The target is the lexical caller and must observe OTP `running`
        /// status rather than the trap transport's later parked state.
        observe_self_as_running: bool,
        /// Closed lexical recipe detached only after terminal validation.
        request: SelectedIntrospectRequest,
        /// One-shot reply authority retained until caller-ingress completion.
        ack: dreamvm_resources::ResidentIntrospectReplyAck,
    },
    /// Retain one move-only distributed-spawn ticket through a bounded
    /// yielding option traversal and publish it only after completion.
    DistSpawnRequest(SelectedDistSpawnTicket),
    /// Admit one local BEAM child from the still-rooted caller arguments.
    /// The lexical return is private until this owner effect replaces it with
    /// the admitted PID and optional monitor reference.
    LocalSpawn(SelectedLocalSpawnRequest),
    /// Start a registered Rust factory from the still-rooted arbitrary argument.
    NativeSpawn(SelectedNativeSpawnRequest),
    /// Arm one wrapped one-shot timer after its message is detached from the
    /// still-rooted lexical argument and its reference terminal is built.
    StartTimer(SelectedStartTimerRequest),
    /// Admit a direct-PID timer through the original recipient's signal owner.
    RecipientTimer {
        request: SelectedStartTimerRequest,
        ack: dreamvm_resources::SelectedTimerArmAck,
    },
    /// Resolve a wheel read or cancellation on this scheduler before building
    /// the synchronous return in the caller's exact destination.
    LocalTimerAccess {
        /// Canonical local reference to probe.
        reference: dreamvm_term::Ref,
        /// Whether to remove the timer after observing its remaining time.
        cancel: bool,
        /// Return `ok` after a valid local lookup when `{info, false}` was
        /// requested, including a lookup that finds no active timer.
        info: bool,
    },
    /// Route a synchronous wheel access to its arming scheduler after the
    /// caller's trap has been durably installed.
    RemoteTimerAccess {
        /// Encoded owner home, independent of the requester's current home.
        arming_home: usize,
        /// Canonical local timer reference.
        reference: dreamvm_term::Ref,
        /// Whether to remove the timer.
        cancel: bool,
        /// Once-only source-free result producer.
        ack: dreamvm_resources::SelectedTimerAccessAck,
    },
    /// Resolve an asynchronous timer access after the caller's `ok` return
    /// is prepared. `None` is a valid reference with no wheel authority.
    AsyncTimerAccess {
        /// Canonical local timer reference, when one can name a wheel entry.
        reference: Option<dreamvm_term::Ref>,
        /// Arming scheduler for a sibling-owned timer.
        arming_home: Option<usize>,
        /// Remove the timer when true.
        cancel: bool,
        /// Enqueue `{Tag, OriginalRef, Result}` when true.
        info: bool,
    },
}

/// Routing decision for one canonical timer reference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedTimerAccessRoute {
    /// The reference is external to this VM and cannot name a local timer.
    NoTimer,
    /// The current scheduler owns the wheel lookup.
    Local,
    /// One sibling scheduler owns the wheel lookup.
    Remote(usize),
}

/// Validated lexical request for `erlang:start_timer/{3,4}` or
/// `erlang:send_after/{3,4}`.
///
/// The message remains in the caller's complete root inventory until the
/// scheduler detaches it. The timer wheel owns that detached value thereafter.
#[derive(Clone, Debug)]
pub struct SelectedStartTimerRequest {
    /// Absolute wheel deadline in the shared monotonic millisecond epoch.
    pub deadline: u64,
    /// Local PID or atom resolved against registered names at fire time.
    pub destination: dreamvm_timer::SelectedTimerDestination,
    /// Still-rooted lexical message argument, zero-based.
    pub message_argument: usize,
    /// Wrapped timeout tuple or bare message delivery.
    pub kind: dreamvm_timer::DeliveryKind,
}

/// Lexical path to a custom tag in `spawn_opt/4`'s option argument.
///
/// Both indexes count proper-list heads from zero. The owner projects the
/// `option_index` head as `{monitor, MonitorOpts}`, then the nested
/// `monitor_option_index` head as `{tag, Tag}` under the running root inventory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectedSpawnTagPath {
    /// Zero-based index of the monitor option in the outer option list.
    pub option_index: usize,
    /// Zero-based index of the tag option in the nested monitor list.
    pub monitor_option_index: usize,
}

/// Local spawn link semantics retained from OTP's option parser.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectedLocalSpawnLink {
    /// Whether the link uses priority signal delivery.
    pub priority: bool,
}

/// Alias lifetime selected by `{monitor, [{alias, Mode}]}`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedLocalSpawnAliasMode {
    /// Withdraw the alias when its monitor is removed.
    Demonitor,
    /// Withdraw the alias and monitor after its first reply.
    ReplyDemonitor,
    /// Retain the alias until explicit unalias.
    ExplicitUnalias,
}

/// Local spawn monitor semantics retained from OTP's option parser.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectedLocalSpawnMonitor {
    /// Whether the monitor uses priority signal delivery.
    pub priority: bool,
    /// Optional alias lifetime associated with the monitor.
    pub alias: Option<SelectedLocalSpawnAliasMode>,
    /// Optional lexical path to the caller-rooted custom tag.
    pub tag_path: Option<SelectedSpawnTagPath>,
}

/// Scalar admission recipe for `erlang:spawn_opt/4`.
///
/// `args_argument` names the caller-rooted proper list; its elements are
/// detached only after the scheduler retains a private child seat. No PID or
/// monitor reference is minted by the lexical BIF body.
pub struct SelectedLocalSpawnRequest {
    /// Canonical module atom for the child entry.
    pub module: erly_symbols::Atom,
    /// Canonical function atom for the child entry.
    pub function: erly_symbols::Atom,
    /// Zero-based lexical argument containing the child argument list.
    pub args_argument: usize,
    /// Original option-list argument, or default options for spawn/3.
    pub options_argument: Option<usize>,
    /// Validated length of the child argument list.
    pub arity: usize,
    /// Classify the private child before runtime publication.
    pub system_process: bool,
    /// Validated process options applied before publication.
    pub opts: crate::SpawnOpts,
    /// Optional requested scheduler home.
    pub scheduler: Option<usize>,
    /// Optional link admitted with the child.
    pub link: Option<SelectedLocalSpawnLink>,
    /// Optional monitor admitted with the child.
    pub monitor: Option<SelectedLocalSpawnMonitor>,
    /// Asynchronous reply policy; its tag remains in the rooted options list.
    pub asynchronous: Option<SelectedLocalSpawnReply>,
}

/// Reply policy for a local asynchronous spawn transaction.
///
/// A proper invalid option list still returns a request reference. Its error
/// reply uses the last accepted tag and reply mode, without admitting a child.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct SelectedLocalSpawnReply {
    pub success: bool,
    pub error: bool,
    pub tag_option_index: Option<usize>,
    pub bad_options: bool,
}

/// Scalar monitor options; the custom tag stays in the caller's rooted argument.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct SelectedProcessMonitorOptions {
    pub priority: bool,
    pub alias: Option<SelectedLocalSpawnAliasMode>,
    pub tag_option_index: Option<usize>,
}

/// Identity-only destination of a direct BEAM exit signal.
#[doc(hidden)]
pub enum SelectedProcessExitTarget {
    /// A magic reference that cannot identify an active process alias.
    Noop,
    /// Process identity, including remote or stale incarnations.
    Pid(Pid),
    /// Process alias identity, resolved again at its destination owner.
    Alias(dreamvm_term::Ref),
    /// Exact VM-local port identity.
    Port(dreamvm_term::Port),
}

/// Canonical identity-only target of a lexical `erlang:monitor/2` call.
#[doc(hidden)]
pub enum SelectedMonitorTarget {
    Pid(Pid),
    Name {
        name: erly_symbols::Atom,
        node: erly_symbols::Atom,
    },
    /// Persistent monitor of this VM's canonical clock service.
    TimeOffset,
}

/// One fully validated `erlang:process_flag/2` transition.
///
/// The lexical BIF owns parsing. The scheduler owns current process and heap
/// state, prepares the prior-value terminal and any allocation-bearing
/// resources, then applies exactly this scalar plan after return publication.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedProcessFlag {
    Scheduler(usize),
    TrapExit(bool),
    Priority(crate::ProcessPriority),
    AsyncDist(bool),
    ErrorHandler(erly_symbols::Atom),
    MinHeapSize(usize),
    FullsweepAfter(u32),
    MinBinVheapSize(usize),
    MaxHeapSize {
        size: Option<usize>,
        kill: Option<bool>,
        error_logger: Option<bool>,
        include_shared_binaries: Option<bool>,
    },
    MessageQueueDataOffHeap(bool),
    Sensitive(bool),
    MonitorNodes {
        enabled: bool,
        options: crate::MonitorNodesOpts,
    },
    SaveCalls(usize),
}

/// Canonical group-leader request serviced by the target resident owner.
#[doc(hidden)]
pub enum SelectedGroupLeaderOperation {
    /// Try synchronous mutation under an available local owner lease.
    Fast {
        /// Canonical new leader.
        leader: Pid,
        /// Exact process whose owner adjudicates the mutation.
        target: Pid,
    },
    /// Publish the local request and its exact ordinary-reference reply.
    Request {
        /// Canonical new leader.
        leader: Pid,
        /// Local process whose ordered signal queue owns completion.
        target: Pid,
    },
}

/// Validated process-alias mutation under the calling VM's registry.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum SelectedProcessAliasOperation {
    /// Create a fresh alias with OTP's final mode and priority option.
    Create {
        reference: dreamvm_term::Ref,
        priority: bool,
        reply: bool,
    },
    /// Remove a caller-owned alias, or return false for an inactive reference.
    Remove {
        reference: Option<dreamvm_term::Ref>,
    },
}

/// Purpose-specific operation on the caller's existing sequential token.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedSeqTraceOperation {
    /// Return the complete active token without changing it.
    Snapshot,
    /// Replace one boolean flag and return its old value.
    SetFlag(crate::SeqTraceFlag, bool),
    /// Replace the arbitrary label from the direct call's retained argument.
    SetLabel { value_argument: usize },
    /// Replace the two validated signed sixty-bit token serials.
    SetSerial { previous: i64, current: i64 },
    /// Clear the active token and return its prior whole tuple.
    Clear,
    /// Read one validated component without materializing a token.
    Info(SelectedSeqTraceItem),
    /// Advance an active token, optionally requiring exact arbitrary-label equality.
    Print {
        match_label_argument: Option<usize>,
        message_argument: usize,
    },
}

/// Component accepted by the sequential-token read surface.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedSeqTraceItem {
    /// One boolean token flag.
    Flag(crate::SeqTraceFlag),
    /// Arbitrary current label.
    Label,
    /// Previous and current serial pair.
    Serial,
    /// OTP answers false only while no token exists.
    Spawn,
}

/// Validated scalar or lexical-role request for one VM-wide system flag.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum SelectedSystemFlag {
    /// Set the subsequent-process major collection interval.
    FullsweepAfter(u32),
    /// Set the subsequent-process minimum heap size.
    MinHeapSize(usize),
    /// Set the subsequent-process binary virtual heap floor.
    MinBinVheapSize(usize),
    /// Set the stacktrace depth cap.
    BacktraceDepth(usize),
    /// Set the subsequent-process maximum heap size and policy.
    MaxHeapSize {
        /// Zero disables the size limit.
        size: usize,
        /// Kill a process that exceeds the limit.
        kill: bool,
        /// Report limit violations to the system logger.
        error_logger: bool,
        /// Include shared binary bytes in the limit.
        include_shared_binaries: bool,
    },
    /// Return the documented multi-scheduling disposition.
    MultiScheduling(erly_symbols::Atom),
    /// Set the logical dirty CPU online count.
    DirtyCpuSchedulersOnline(usize),
    /// Set the outstanding request limit.
    OutstandingSystemRequestsLimit(usize),
    /// Set the logical normal scheduler online count.
    SchedulersOnline(usize),
    /// Replace the retained logical topology with one lexical argument.
    CpuTopology {
        /// Role of the unrestricted value to detach under running roots.
        value_argument: usize,
    },
    /// Set the scheduler binding reporting policy.
    SchedulerBindType(Option<erly_symbols::Atom>),
    /// Enable, disable, or reset microstate counters.
    MicrostateAccounting(Option<bool>),
    /// Enable or disable scheduler wall time accounting.
    SchedulerWallTime {
        /// New accounting mode.
        enable: bool,
    },
    /// Set or disable the local sequential tracer.
    SequentialTracer(Option<Pid>),
    /// Reset resident and queued sequential trace tokens.
    ResetSeqTrace,
    /// Set the canonical trace control word.
    TraceControlWord(u32),
    /// Finalize the documented time-offset policy.
    TimeOffset,
}

/// Validated target retained by one selected `trace_delivered/1` request.
///
/// A local PID remains valid after exit. The barrier therefore retains the
/// canonical identity without a liveness claim and never resolves it again.
#[derive(Clone, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedTraceDeliveredTarget {
    /// Cover selected trace traffic from every current selected tracee.
    All,
    /// Cover one current or former process from this VM identity domain.
    Process(Pid),
}

/// Rootless semantic authority for one selected trace-delivery barrier.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTraceDeliveredRequest {
    caller: Pid,
    target: SelectedTraceDeliveredTarget,
    reference: dreamvm_term::Ref,
}

impl SelectedTraceDeliveredRequest {
    /// Consume the request into the stable caller, semantic target, and exact
    /// reference returned by the BIF.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Pid, SelectedTraceDeliveredTarget, dreamvm_term::Ref) {
        (self.caller, self.target, self.reference)
    }
}

/// Stable dense index of one process-aware BIF registration.
///
/// The raw slot is private to the process dispatch table. Interpreter and
/// scheduler requests carry this value so a stateless [`dreamvm_term::BifRef`]
/// can never be confused with a process-capability target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessBifIndex(usize);

impl ProcessBifIndex {
    /// Brand one table-validated dense slot.
    #[doc(hidden)]
    #[must_use]
    pub const fn from_validated_slot(slot: usize) -> Self {
        Self(slot)
    }

    /// Recover the table-local slot after request validation.
    #[doc(hidden)]
    #[must_use]
    pub const fn slot(self) -> usize {
        self.0
    }
}

trait SelectedProcessBifResidents {
    fn local_node(&self) -> erly_symbols::Atom;
    fn intern_atom_name(
        &self,
        name: &str,
    ) -> Result<erly_symbols::Atom, SelectedAtomInternRejection>;
    fn existing_atom_name(&self, name: &str) -> Option<erly_symbols::Atom>;
    fn text_channel_atom(&self, channel: u32) -> Option<erly_symbols::Atom>;
    fn current_pid(&self) -> Option<&Pid>;
    fn current_system_process(&self) -> Option<bool>;
    fn current_suspend_origin_count(&self, target: &Pid) -> Option<u32>;
    fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain;
    fn timer_is_sibling_owned(&self, arming_home: usize) -> bool;
    fn mint_ref(&self) -> dreamvm_term::Ref;
    fn default_min_heap_size(&self) -> usize;
    fn is_local_node(&self, node: &erly_symbols::Atom) -> bool;
    fn group_leader(&self, pid: &Pid) -> Option<Pid>;
    fn whereis_name(&self, name: &erly_symbols::Atom) -> Option<crate::RegName>;
    fn selected_registered_atoms(
        &self,
    ) -> Result<Vec<erly_symbols::Atom>, crate::name_registry::SelectedNameRegistryRejection>;
    fn try_vm_live_pids(&self) -> Result<Vec<Pid>, std::collections::TryReserveError>;
    fn process_limit(&self) -> u32;
    fn try_vm_process_iterator_pids(
        &self,
        cursor: u32,
    ) -> Result<Vec<Pid>, std::collections::TryReserveError>;
    fn monitor_active(&self, reference: &dreamvm_term::Ref) -> bool;
    fn abandon_dist_spawn_request(
        &mut self,
        requester: &Pid,
        reference: &dreamvm_term::Ref,
    ) -> bool;
    fn trace_info_function_exists(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Option<bool>;
    fn current_module_exports(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> bool;
}

impl SelectedProcessBifResidents for ResidentOps<'_, '_> {
    fn local_node(&self) -> erly_symbols::Atom {
        ResidentOps::local_node(self)
    }

    fn intern_atom_name(
        &self,
        name: &str,
    ) -> Result<erly_symbols::Atom, SelectedAtomInternRejection> {
        selected_intern_atom_name(ResidentOps::atom_table(self), name)
    }

    fn existing_atom_name(&self, name: &str) -> Option<erly_symbols::Atom> {
        ResidentOps::atom_table(self)
            .existing(name)
            .map(|index| index.atom().clone())
    }

    fn text_channel_atom(&self, channel: u32) -> Option<erly_symbols::Atom> {
        let name = ResidentOps::atom_table(self).by_raw_index(channel)?;
        erly_symbols::Atom::from_utf8(name.as_bytes()).ok()
    }

    fn current_pid(&self) -> Option<&Pid> {
        ResidentOps::current_pid(self)
    }

    fn current_system_process(&self) -> Option<bool> {
        ResidentOps::current_system_process(self)
    }

    fn current_suspend_origin_count(&self, target: &Pid) -> Option<u32> {
        ResidentOps::current_suspend_origin_count(self, target)
    }

    fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        ResidentOps::identity_domain(self)
    }

    fn timer_is_sibling_owned(&self, arming_home: usize) -> bool {
        ResidentOps::timer_is_sibling_owned(self, arming_home)
    }

    fn mint_ref(&self) -> dreamvm_term::Ref {
        crate::process_services::mint_ref(ResidentOps::identity_domain(self))
    }

    fn default_min_heap_size(&self) -> usize {
        ResidentOps::default_min_heap_size(self)
    }

    fn is_local_node(&self, node: &erly_symbols::Atom) -> bool {
        ResidentOps::is_local_node(self, node)
    }

    fn group_leader(&self, pid: &Pid) -> Option<Pid> {
        ResidentOps::group_leader(self, pid)
    }

    fn whereis_name(&self, name: &erly_symbols::Atom) -> Option<crate::RegName> {
        ResidentOps::whereis_name(self, &dreamvm_term::AtomIndex::pack(name.clone(), 0, 0))
    }

    fn selected_registered_atoms(
        &self,
    ) -> Result<Vec<erly_symbols::Atom>, crate::name_registry::SelectedNameRegistryRejection> {
        ResidentOps::selected_registered_atoms(self)
    }

    fn try_vm_live_pids(&self) -> Result<Vec<Pid>, std::collections::TryReserveError> {
        ResidentOps::try_vm_live_pids(self)
    }

    fn process_limit(&self) -> u32 {
        ResidentOps::process_limit(self)
    }

    fn try_vm_process_iterator_pids(
        &self,
        cursor: u32,
    ) -> Result<Vec<Pid>, std::collections::TryReserveError> {
        ResidentOps::try_vm_process_iterator_pids(self, cursor)
    }

    fn monitor_active(&self, reference: &dreamvm_term::Ref) -> bool {
        ResidentOps::current_pid(self).is_some_and(|caller| {
            ResidentOps::outgoing_monitor_target(self, caller, reference).is_some()
        })
    }

    fn abandon_dist_spawn_request(
        &mut self,
        requester: &Pid,
        reference: &dreamvm_term::Ref,
    ) -> bool {
        if reference
            .local_parts(ResidentOps::identity_domain(self))
            .is_none()
        {
            return false;
        }
        let Some(reply_state) =
            ResidentOps::take_dist_spawn_reply_state(self, requester, reference)
        else {
            return false;
        };
        let unsent = ResidentOps::cancel_queued_dist_spawn_request(self, requester, reference);
        if !unsent && (reply_state.link || reply_state.monitor) {
            // A saturated cleanup registry quarantines the peer and closes it
            // through the transport owner for this exact connection epoch.
            ResidentOps::record_dist_spawn_cleanup(
                self,
                requester.clone(),
                reference.clone(),
                crate::DistSpawnCleanupState {
                    peer_node: reply_state.peer_node,
                    connection_epoch: reply_state.connection_epoch,
                    link: reply_state.link,
                    monitor: reply_state.monitor,
                    abandoned: true,
                    exit_reason: None,
                },
            );
        }
        true
    }

    fn trace_info_function_exists(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Option<bool> {
        ResidentOps::export_lookup(self).map(|exports| {
            exports.count_matching_functions(Some(module), Some(function), Some(arity), true) > 0
        })
    }

    fn current_module_exports(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> bool {
        ResidentOps::export_lookup(self)
            .is_some_and(|lookup| lookup.is_exported(module, function, arity))
    }
}

fn selected_intern_atom_name(
    atom_table: &dreamvm_atom_table::AtomTable,
    name: &str,
) -> Result<erly_symbols::Atom, SelectedAtomInternRejection> {
    atom_table
        .intern(name)
        .map(|index| index.atom().clone())
        .map_err(|_| SelectedAtomInternRejection::SystemLimit)
}

type SelectedVirtualFileReader = dyn Fn(&Path) -> Option<Vec<u8>> + Send + Sync;
type SelectedVirtualDirectoryReader = dyn Fn(&Path) -> Option<Option<Vec<String>>> + Send + Sync;

/// Rootless code-path state transferred from a selected loader call into its
/// yielding file continuation.
#[derive(Clone)]
pub struct SelectedLoaderFileSource {
    paths: Arc<[PathBuf]>,
    read_virtual: Arc<SelectedVirtualFileReader>,
    list_virtual: Arc<SelectedVirtualDirectoryReader>,
}

impl SelectedLoaderFileSource {
    /// Freeze the ordered loader paths and virtual archive reader for one call.
    #[must_use]
    pub fn new(
        paths: Arc<[PathBuf]>,
        read_virtual: impl Fn(&Path) -> Option<Vec<u8>> + Send + Sync + 'static,
        list_virtual: impl Fn(&Path) -> Option<Option<Vec<String>>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            paths,
            read_virtual: Arc::new(read_virtual),
            list_virtual: Arc::new(list_virtual),
        }
    }

    /// One direct host path when a VM has no code path.
    #[must_use]
    pub fn host_only() -> Self {
        Self::new(Arc::from([]), |_| None, |_| None)
    }

    /// The exact front-to-back path snapshot at call admission.
    #[must_use]
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Read one virtual candidate without a host filesystem probe.
    #[must_use]
    pub fn read_virtual_file(&self, path: &Path) -> Option<Vec<u8>> {
        (self.read_virtual)(path)
    }

    /// List an archive-owned directory on the dirty worker. The outer option
    /// distinguishes an ordinary host path from an archive-owned path.
    #[must_use]
    pub fn list_virtual_dir(&self, path: &Path) -> Option<Option<Vec<String>>> {
        (self.list_virtual)(path)
    }
}

/// Read-only query against the executing VM's callable code and registry.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum SelectedCodeVisibilityQuery {
    /// Whether a module has callable current code.
    ModuleLoaded(erly_symbols::Atom),
    /// Enumerate visible current or old module names.
    Loaded,
    /// Whether the canonical registry exposes logical old code.
    CheckOldCode(erly_symbols::Atom),
}

/// Rootless code visibility captured once for a destination-owned return build.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedCodeVisibilitySnapshot {
    /// One validated module predicate.
    Boolean(bool),
    /// Sorted, unique canonical module identities.
    Modules(Vec<erly_symbols::Atom>),
}

/// Read-only observation of the exact VM's selected ETS directory.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedEtsSystemInfoQuery {
    Count,
    Limit,
}

/// Heapless semantic process capability for one selected BIF body.
///
/// Lexical arguments and the underlying [`ResidentOps`] share the slot's one
/// `ProcessTermContext` lender. The provider surface exposes only heapless
/// identity and typed effect capabilities, so a body cannot recover a process
/// word or raw heap. Later root-bearing effects join this boundary through
/// closed staged recipes.
#[allow(
    clippy::type_complexity,
    reason = "the borrowed callbacks retain the exact selected provider signatures and resident lifetime"
)]
pub struct ProcessBifContext<'resident> {
    ets_system_info: Option<
        &'resident dyn Fn(
            SelectedEtsSystemInfoQuery,
        ) -> Result<u64, dreamvm_bif_traits::ExceptionSpec>,
    >,
    residents: &'resident mut dyn SelectedProcessBifResidents,
    local_fun_name_lookup: Option<
        &'resident dyn Fn(&dreamvm_term::RegionSetFunMetadata) -> Option<erly_symbols::Atom>,
    >,
    coverage_module_mode: Option<
        &'resident dyn Fn(
            &erly_symbols::Atom,
        )
            -> Result<dreamvm_term::CoverageMode, dreamvm_bif_traits::ExceptionSpec>,
    >,
    coverage_module_get: Option<
        &'resident dyn Fn(
            &erly_symbols::Atom,
            dreamvm_term::CoverageLevel,
        ) -> Result<
            Vec<(dreamvm_term::CoverageKey, dreamvm_term::CoverageValue)>,
            dreamvm_bif_traits::ExceptionSpec,
        >,
    >,
    coverage_module_reset: Option<
        &'resident dyn Fn(&erly_symbols::Atom) -> Result<(), dreamvm_bif_traits::ExceptionSpec>,
    >,
    code_visibility: Option<
        &'resident dyn Fn(
            SelectedCodeVisibilityQuery,
        ) -> Result<
            SelectedCodeVisibilitySnapshot,
            dreamvm_bif_traits::ExceptionSpec,
        >,
    >,
    trace_info_port_liveness: Option<&'resident dyn Fn(&dreamvm_term::Port) -> Option<bool>>,
    trace_info_state: Option<&'resident std::sync::RwLock<dreamvm_trace::registry::SessionMap>>,
    text_ref_scheduler_count: Option<u16>,
    effect: Option<SelectedProcessBifEffect>,

    loader_file_source: Option<SelectedLoaderFileSource>,
}

impl<'resident> ProcessBifContext<'resident> {
    /// Call an exported BEAM function under this callback's original pid.
    ///
    /// Arguments and the one-shot continuation are owned. The callback returns
    /// this outcome immediately; it does not borrow its lexical arguments or
    /// process context across suspension. After BEAM returns, the continuation
    /// receives its owned result or caught exception and supplies a recipe for
    /// the original native call's return or exception. The runtime restores the
    /// original task and dictionary before invoking it.
    ///
    /// Ordinary target loading and error-handler rules apply. Process exit,
    /// cancellation of an enclosing call, and VM shutdown suppress completion.
    ///
    /// # Errors
    ///
    /// Rejects a second selected effect or a refused lexical return marker.
    /// The runtime retains the owned inputs for independent retirement after
    /// the callback's lexical loan ends, without invoking the continuation.
    pub fn apply<'call>(
        &mut self,
        call: &mut NativeCall<'call>,
        lexical_arguments: BifArgs<'call>,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: Vec<dreamvm_term::OwnedTerm>,
        resume: impl FnOnce(
            dreamvm_messaging::ProcessApplyResult,
        ) -> Box<dyn dreamvm_error::ResumeRecipe>
        + Send
        + 'static,
    ) -> Result<SelectedNativeOutcome<'call>, dreamvm_bif_traits::NativeCallInstallRejection> {
        self.apply_target(
            call,
            lexical_arguments,
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            resume,
        )
    }

    /// Invoke an owned BEAM fun under this callback's original pid.
    ///
    /// Local funs use their defining code under ordinary BEAM purge rules and
    /// retain captured values; external funs use current-export resolution.
    /// The runtime
    /// qualifies the target through ordinary fun dispatch and keeps its roots
    /// while BEAM executes, including further process-aware Rust callbacks.
    /// After restoring the original caller, the one-shot continuation receives
    /// the owned result or caught exception and completes this native call.
    /// `badfun` and `badarity` reach that continuation as caught exceptions.
    ///
    /// The fun, arguments and continuation are owned; no lexical argument or
    /// process context escapes the call. Cancellation, process exit and VM
    /// shutdown retire the continuation without invoking it.
    ///
    /// # Errors
    ///
    /// Rejects a second selected effect or a refused lexical return marker.
    /// The runtime retains the owned inputs for independent retirement after
    /// the callback's lexical loan ends, without invoking the continuation.
    pub fn apply_fun<'call>(
        &mut self,
        call: &mut NativeCall<'call>,
        lexical_arguments: BifArgs<'call>,
        fun: dreamvm_term::OwnedTerm,
        arguments: Vec<dreamvm_term::OwnedTerm>,
        resume: impl FnOnce(
            dreamvm_messaging::ProcessApplyResult,
        ) -> Box<dyn dreamvm_error::ResumeRecipe>
        + Send
        + 'static,
    ) -> Result<SelectedNativeOutcome<'call>, dreamvm_bif_traits::NativeCallInstallRejection> {
        self.apply_target(
            call,
            lexical_arguments,
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            resume,
        )
    }

    fn apply_target<'call>(
        &mut self,
        call: &mut NativeCall<'call>,
        lexical_arguments: BifArgs<'call>,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: Vec<dreamvm_term::OwnedTerm>,
        resume: impl FnOnce(
            dreamvm_messaging::ProcessApplyResult,
        ) -> Box<dyn dreamvm_error::ResumeRecipe>
        + Send
        + 'static,
    ) -> Result<SelectedNativeOutcome<'call>, dreamvm_bif_traits::NativeCallInstallRejection> {
        let prior = self.effect.take();
        let refused = prior.is_some();
        // The existing cold rejection owner retains every accepted input even
        // when a callback selects another effect or already has a terminal.
        self.effect = Some(SelectedProcessBifEffect::Apply(SelectedProcessApply {
            target,
            arguments,
            resume: Box::new(resume),
            disposition: if refused {
                SelectedProcessApplyDisposition::Rejected {
                    incident: None,
                    outcome: None,
                    prior: prior.map(Box::new),
                }
            } else {
                SelectedProcessApplyDisposition::Ready
            },
        }));
        if refused {
            return Err(dreamvm_bif_traits::NativeCallInstallRejection::BackendInvariant);
        }
        // This private proof is intercepted before synchronous publication.
        // The child recipe, rather than nil, completes the original call.
        call.return_nil(lexical_arguments)
    }

    /// Select one process-group host request with an optional arbitrary group.
    ///
    /// The group is detached later by the scheduler under the complete running
    /// root inventory. The returned wait carries no process word and becomes
    /// ready only after the native trap is durably installed.
    pub fn pg_host_request(
        &mut self,
        group_argument: Option<usize>,
    ) -> Option<dreamvm_resources::pg_service::SelectedPgRequestWait> {
        if self.effect.is_some() {
            return None;
        }
        let (producer, wait) = dreamvm_resources::pg_service::SelectedPgRequestProducer::channel();
        self.effect = Some(SelectedProcessBifEffect::PgHost {
            group_argument,
            producer,
        });
        Some(wait)
    }

    /// Join one heapless resident-operation facade to a lexical native call.
    #[doc(hidden)]
    #[must_use]
    pub fn from_resident_ops(residents: &'resident mut ResidentOps<'_, '_>) -> Self {
        Self {
            residents,
            local_fun_name_lookup: None,
            coverage_module_mode: None,
            coverage_module_get: None,
            coverage_module_reset: None,
            code_visibility: None,
            ets_system_info: None,
            text_ref_scheduler_count: None,
            trace_info_state: None,
            trace_info_port_liveness: None,
            effect: None,

            loader_file_source: None,
        }
    }

    /// Bind the interpreter's rootless loader state to this exact lexical call.
    #[must_use]
    pub fn with_loader_file_source(mut self, source: SelectedLoaderFileSource) -> Self {
        self.loader_file_source = Some(source);
        self
    }

    /// Transfer the frozen loader state to its yielding BIF continuation.
    pub fn take_loader_file_source(&mut self) -> Option<SelectedLoaderFileSource> {
        self.loader_file_source.take()
    }

    /// Bind a call-scoped module coverage mode query.
    #[doc(hidden)]
    #[must_use]
    pub fn with_coverage_module_mode(
        mut self,
        observe: &'resident dyn Fn(
            &erly_symbols::Atom,
        ) -> Result<
            dreamvm_term::CoverageMode,
            dreamvm_bif_traits::ExceptionSpec,
        >,
    ) -> Self {
        self.coverage_module_mode = Some(observe);
        self
    }

    /// Bind a call-scoped module coverage data query.
    #[doc(hidden)]
    #[must_use]
    #[allow(
        clippy::type_complexity,
        reason = "the borrowed callback retains the exact selected provider signature and resident lifetime"
    )]
    pub fn with_coverage_module_get(
        mut self,
        observe: &'resident dyn Fn(
            &erly_symbols::Atom,
            dreamvm_term::CoverageLevel,
        ) -> Result<
            Vec<(dreamvm_term::CoverageKey, dreamvm_term::CoverageValue)>,
            dreamvm_bif_traits::ExceptionSpec,
        >,
    ) -> Self {
        self.coverage_module_get = Some(observe);
        self
    }

    /// Bind a call-scoped module coverage reset command.
    #[doc(hidden)]
    #[must_use]
    pub fn with_coverage_module_reset(
        mut self,
        observe: &'resident dyn Fn(
            &erly_symbols::Atom,
        ) -> Result<(), dreamvm_bif_traits::ExceptionSpec>,
    ) -> Self {
        self.coverage_module_reset = Some(observe);
        self
    }

    /// Borrow the exact interpreter code visibility observer for this lexical call.
    #[doc(hidden)]
    pub fn with_code_visibility(
        mut self,
        observe: &'resident dyn Fn(
            SelectedCodeVisibilityQuery,
        ) -> Result<
            SelectedCodeVisibilitySnapshot,
            dreamvm_bif_traits::ExceptionSpec,
        >,
    ) -> Self {
        self.code_visibility = Some(observe);
        self
    }

    /// Snapshot visibility without loading code or lending a module generation.
    #[doc(hidden)]
    pub fn code_visibility(
        &self,
        query: SelectedCodeVisibilityQuery,
    ) -> Result<SelectedCodeVisibilitySnapshot, dreamvm_bif_traits::ExceptionSpec> {
        self.code_visibility
            .ok_or(dreamvm_bif_traits::ExceptionSpec::SystemLimit)?(query)
    }

    /// Read coverage mode for a loaded module.
    ///
    /// # Errors
    ///
    /// Returns `ExceptionSpec::Badarg` if module is not loaded or code registry unavailable.
    #[doc(hidden)]
    pub fn coverage_module_mode(
        &self,
        module: &erly_symbols::Atom,
    ) -> Result<dreamvm_term::CoverageMode, dreamvm_bif_traits::ExceptionSpec> {
        self.coverage_module_mode
            .ok_or(dreamvm_bif_traits::ExceptionSpec::Badarg)?(module)
    }

    /// Read coverage data for a loaded module at the specified level.
    ///
    /// # Errors
    ///
    /// Returns `ExceptionSpec::Badarg` if module is not loaded or coverage mode/level mismatch.
    #[doc(hidden)]
    pub fn coverage_module_get(
        &self,
        module: &erly_symbols::Atom,
        level: dreamvm_term::CoverageLevel,
    ) -> Result<
        Vec<(dreamvm_term::CoverageKey, dreamvm_term::CoverageValue)>,
        dreamvm_bif_traits::ExceptionSpec,
    > {
        self.coverage_module_get
            .ok_or(dreamvm_bif_traits::ExceptionSpec::Badarg)?(module, level)
    }

    /// Reset coverage counters for a loaded module.
    ///
    /// # Errors
    ///
    /// Returns `ExceptionSpec::Badarg` if module is not loaded or coverage mode is none.
    #[doc(hidden)]
    pub fn coverage_module_reset(
        &self,
        module: &erly_symbols::Atom,
    ) -> Result<(), dreamvm_bif_traits::ExceptionSpec> {
        self.coverage_module_reset
            .ok_or(dreamvm_bif_traits::ExceptionSpec::Badarg)?(module)
    }

    /// Snapshot canonical atoms for the selected `registered/0` list builder.
    #[doc(hidden)]
    pub fn selected_registered_atoms(
        &self,
    ) -> Result<Vec<erly_symbols::Atom>, crate::name_registry::SelectedNameRegistryRejection> {
        self.residents.selected_registered_atoms()
    }

    /// Snapshot the exact VM's canonical live identities for `processes/0`.
    ///
    /// # Errors
    ///
    /// Returns scratch admission failure before the destination list is built.
    #[doc(hidden)]
    pub fn try_vm_live_pids(&self) -> Result<Vec<Pid>, std::collections::TryReserveError> {
        self.residents.try_vm_live_pids()
    }

    /// Terminal bound for the calling VM's opaque process iterator.
    #[doc(hidden)]
    #[must_use]
    pub fn vm_process_iterator_limit(&self) -> u32 {
        self.residents.process_limit()
    }

    /// Scan a cursor already validated against the calling VM's terminal bound.
    ///
    /// # Errors
    /// Returns scratch admission refusal before producing a destination page.
    #[doc(hidden)]
    pub fn try_vm_process_iterator_pids(
        &self,
        cursor: u32,
    ) -> Result<Vec<Pid>, std::collections::TryReserveError> {
        self.residents.try_vm_process_iterator_pids(cursor)
    }

    /// Return the current VM's wire-visible node atom.
    #[must_use]
    pub fn local_node(&self) -> erly_symbols::Atom {
        self.residents.local_node()
    }

    /// Whether a node atom denotes this VM's current local identity.
    ///
    /// This node check also recognizes stale creations from the local node;
    /// PID-domain membership separately requires the current creation.
    #[must_use]
    pub fn is_local_node(&self, node: &erly_symbols::Atom) -> bool {
        self.residents.is_local_node(node)
    }

    /// Intern one fully validated atom name in this VM's canonical table.
    ///
    /// The capability returns only canonical atom identity. It exposes no
    /// atom-table handle or packed registry index, and its closed rejection
    /// preserves atom-table exhaustion as a catchable `system_limit`.
    ///
    /// # Errors
    ///
    /// Returns rejection when the selected owner cannot admit this operation.
    pub fn intern_atom_name(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, SelectedAtomInternRejection> {
        self.residents.intern_atom_name(name)
    }

    /// Look up a validated name in this VM's canonical atom table without
    /// admitting a new atom. An absent name is the caller's `badarg` case.
    #[must_use]
    pub fn existing_atom_name(&self, name: &str) -> Option<erly_symbols::Atom> {
        self.residents.existing_atom_name(name)
    }

    /// Borrow the exact current process identity installed by the scheduler.
    #[must_use]
    pub fn current_pid(&self) -> Option<&Pid> {
        self.residents.current_pid()
    }

    /// Return the current process's canonical group leader for I/O routing.
    ///
    /// An unset root-process field denotes the process itself; child admission
    /// retains the parent's group leader through the same resident owner.
    #[must_use]
    pub fn current_group_leader(&self) -> Option<Pid> {
        let caller = self.residents.current_pid()?;
        Some(
            self.residents
                .group_leader(caller)
                .unwrap_or_else(|| caller.clone()),
        )
    }

    /// Resolve one canonical atom through the VM-local name registry.
    ///
    /// The result owns only the canonical PID or port identity. The selected
    /// callback receives no registry, resident, or process-storage authority.
    #[must_use]
    pub fn whereis_name(&self, name: &erly_symbols::Atom) -> Option<crate::RegName> {
        self.residents.whereis_name(name)
    }

    /// Observe the current caller's exact process monitor before demonitoring.
    #[must_use]
    pub fn monitor_active(&self, reference: &dreamvm_term::Ref) -> bool {
        self.residents.monitor_active(reference)
    }

    /// Accept only an ordinary reference from this exact VM for a group-leader reply.
    #[doc(hidden)]
    pub fn accepts_group_leader_reference(&self, reference: &dreamvm_term::Ref) -> bool {
        reference
            .local_parts(self.residents.identity_domain())
            .is_some()
    }

    /// Whether one ordinary reference is accepted by OTP's demonitor BIF.
    ///
    /// An internal reference must belong to this exact VM. A source-erased
    /// reference from an old incarnation of this node is valid but inactive;
    /// a genuinely remote reference raises `badarg` before any effect.
    #[must_use]
    pub fn accepts_demonitor_reference(&self, reference: &dreamvm_term::Ref) -> bool {
        reference
            .local_parts(self.residents.identity_domain())
            .is_some()
            || (!reference.is_internal() && self.residents.is_local_node(&reference.node_atom()))
    }

    /// Whether the active module generation exports one exact MFA.
    ///
    /// This is a synchronous observation of the installed export projection.
    /// It does not load a module and exposes neither a code owner nor the
    /// underlying export table.
    #[must_use]
    pub fn current_module_exports(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> bool {
        self.residents
            .current_module_exports(module, function, arity)
    }

    /// Bind a call-scoped observation of the exact local fun generation.
    ///
    /// The lookup returns only canonical function identity. It cannot retain
    /// a code owner, admit execution, or replace the resident fun metadata.
    #[must_use]
    pub fn with_local_fun_name_lookup(
        mut self,
        lookup: &'resident dyn Fn(
            &dreamvm_term::RegionSetFunMetadata,
        ) -> Option<erly_symbols::Atom>,
    ) -> Self {
        self.local_fun_name_lookup = Some(lookup);
        self
    }

    /// Resolve a local fun's name from its currently installed generation.
    ///
    /// Unloaded identities and generations withdrawn for purge have no name.
    #[must_use]
    pub fn local_fun_name(
        &self,
        metadata: &dreamvm_term::RegionSetFunMetadata,
    ) -> Option<erly_symbols::Atom> {
        self.local_fun_name_lookup
            .and_then(|lookup| lookup(metadata))
    }

    /// Stable local boot init identity reported by OTP's fun metadata BIF.
    #[must_use]
    pub fn fun_info_init_pid(&self) -> Pid {
        self.residents.identity_domain().init_process_pid()
    }

    /// Whether one PID belongs to this VM's canonical identity domain.
    ///
    /// OTP rejects a genuinely remote system-task target with `badarg`, while
    /// a stale PID from this VM remains a valid target that completes `false`.
    /// Keeping that distinction at the lexical BIF boundary prevents the
    /// later stable-route lookup from conflating locality with liveness.
    #[must_use]
    pub fn is_local_pid(&self, pid: &Pid) -> bool {
        pid.local_parts(self.residents.identity_domain()).is_some()
    }

    /// Query one canonical PID with OTP's signal-order liveness barrier.
    ///
    /// This is deliberately the only ordered liveness operation exposed by the
    /// selected context beyond current identity and node name. It carries no
    /// term, heap, or distribution authority.
    pub fn process_liveness(&mut self, target: &Pid) -> ProcessBifLiveness {
        if target
            .local_parts(self.residents.identity_domain())
            .is_none()
            && !self.residents.is_local_node(&target.node_atom())
        {
            return ProcessBifLiveness::Remote;
        }
        let Some(requester) = self.residents.current_pid() else {
            return ProcessBifLiveness::Dispatch;
        };
        if target.local_parts(self.residents.identity_domain())
            == requester.local_parts(self.residents.identity_domain())
        {
            return ProcessBifLiveness::Alive;
        }
        if self.effect.is_some() {
            return ProcessBifLiveness::Dispatch;
        }
        let requester = requester.clone();
        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        self.effect = Some(SelectedProcessBifEffect::ProcessLiveness {
            query: crate::ProcessBooleanQuery::Alive,
            target: target.clone(),
            requester,
            ack,
        });
        ProcessBifLiveness::Await(wait)
    }

    /// Abandon one outstanding distributed spawn request owned by this caller.
    /// A foreign or stale reference is a valid reference with no outstanding
    /// request. Late link and monitor cleanup remains in the VM registry after
    /// the process-owned reply state is consumed.
    #[must_use]
    pub fn abandon_dist_spawn_request(&mut self, reference: &dreamvm_term::Ref) -> Option<bool> {
        let requester = self.residents.current_pid()?.clone();
        Some(
            self.residents
                .abandon_dist_spawn_request(&requester, reference),
        )
    }

    /// Read static classification from the exact currently borrowed resident.
    #[doc(hidden)]
    pub fn current_system_process(&self) -> Option<bool> {
        self.residents.current_system_process()
    }

    /// Read the exact caller's admitted nested suspension count.
    ///
    /// The count includes asynchronous holds before target acknowledgement.
    /// This reads no target state and grants no relationship mutation.
    #[doc(hidden)]
    #[must_use]
    pub fn current_suspend_origin_count(&self, target: &Pid) -> Option<u32> {
        self.residents.current_suspend_origin_count(target)
    }

    /// Stage a scalar query served by the target's sole owner after older signals.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_system_process_query(
        &mut self,
        target: Pid,
    ) -> Result<dreamvm_resources::ProcessLivenessWait, ()> {
        let requester = self.residents.current_pid().cloned().ok_or(())?;
        if self.effect.is_some()
            || target
                .local_parts(self.residents.identity_domain())
                .is_none()
        {
            return Err(());
        }
        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        self.effect = Some(SelectedProcessBifEffect::ProcessLiveness {
            query: crate::ProcessBooleanQuery::SystemProcess,
            target,
            requester,
            ack,
        });
        Ok(wait)
    }

    /// Stage a self scan through the canonical internal system-task owner.
    ///
    /// Publication follows durable trap admission. The existing target scan
    /// observes the retained caller frames and charges that same process.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_self_code_check(
        &mut self,
        module: dreamvm_term::AtomIndex,
    ) -> Result<dreamvm_resources::ProcessLivenessWait, ()> {
        if self.effect.is_some() {
            return Err(());
        }
        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        self.effect = Some(SelectedProcessBifEffect::SelfCodeCheck { module, ack });
        Ok(wait)
    }

    /// Stage suspension control with a unique caller-ingress completion.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_process_suspension(
        &mut self,
        target: Pid,
        operation: SelectedProcessSuspensionOperation,
        tag_option_index: Option<usize>,
    ) -> Result<dreamvm_resources::ProcessSuspensionWait, ()> {
        let requester = self.residents.current_pid().cloned().ok_or(())?;
        if self.effect.is_some() || requester == target || !self.is_local_pid(&target) {
            return Err(());
        }
        let (ack, wait) = dreamvm_resources::ProcessSuspensionAck::channel();
        self.effect = Some(SelectedProcessBifEffect::ProcessSuspension {
            target,
            requester,
            operation,
            tag_option_index,
            ack,
        });
        Ok(wait)
    }

    /// Select the canonical synchronous marker without allocating a future.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn select_process_info(
        &mut self,
        target: SelectedProcessInfoTarget,
        request: SelectedIntrospectRequest,
        item_reductions: u32,
        force_signal: bool,
    ) -> Result<(), ()> {
        let target_is_local = match &target {
            SelectedProcessInfoTarget::Current => self.residents.current_pid().is_some(),
            SelectedProcessInfoTarget::Pid(target) => target
                .local_parts(self.residents.identity_domain())
                .is_some(),
        };
        if self.effect.is_some() || !target_is_local {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::ProcessInfo {
            target,
            request,
            item_reductions,
            force_signal,
        });
        Ok(())
    }

    /// Stage one ordered selected process-introspection request.
    ///
    /// `items` may retain immutable request values, but never a resident word.
    /// The scheduler prepares both stable routes before publishing the target
    /// request. A missing target route publishes the same default-`undefined`
    /// caller reply instead.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_introspection(
        &mut self,
        target: Pid,
        request: SelectedIntrospectRequest,
    ) -> Result<dreamvm_resources::ResidentIntrospectReplyWait, ()> {
        let Some(requester) = self.residents.current_pid().cloned() else {
            return Err(());
        };
        if target
            .local_parts(self.residents.identity_domain())
            .is_none()
        {
            return Err(());
        }
        if self.effect.is_some() {
            return Err(());
        }
        let (ack, wait) = dreamvm_resources::ResidentIntrospectReplyAck::channel();
        let observe_self_as_running = target == requester;
        self.effect = Some(SelectedProcessBifEffect::Introspection {
            target,
            requester,
            observe_self_as_running,
            request,
            ack,
        });
        Ok(wait)
    }

    /// Stage one validated system-task effect for post-call settlement.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_system_task(
        &mut self,
        target: Pid,
        requester: Pid,
        kind: crate::SystemTaskKind,
        request_argument: usize,
    ) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::SystemTask {
            target,
            requester,
            kind,
            request_argument,
        });
        Ok(())
    }

    /// Stage one synchronous self-collection after the return terminal commits.
    ///
    /// The scheduler consumes this rootless effect by arming the caller's
    /// process-owned GC request and ending the current slot. That slot's
    /// boundary therefore collects before the following BEAM instruction.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_self_gc(&mut self, mode: crate::GcRequest) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::SelfGc { mode });
        Ok(())
    }

    /// Retain one remote flag request until the reference terminal commits.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn select_remote_process_flag(
        &mut self,
        target: Pid,
        reference: dreamvm_term::Ref,
        save_calls: Option<usize>,
    ) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        let requester = self.residents.current_pid().cloned().ok_or(())?;
        self.effect = Some(SelectedProcessBifEffect::ProcessFlagRequest {
            target,
            requester,
            reference,
            save_calls,
        });
        Ok(())
    }

    /// Retain a validated group-leader operation until terminal settlement.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_group_leader(
        &mut self,
        operation: SelectedGroupLeaderOperation,
    ) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::GroupLeader(operation));
        Ok(())
    }

    /// Stage a caller-owned process-alias transaction.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_alias(&mut self, operation: SelectedProcessAliasOperation) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::Alias(operation));
        Ok(())
    }

    /// Retain a lexical relationship decision behind its authored trace event.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_relationship_attempt(
        &mut self,
        target: Result<Pid, dreamvm_bif_traits::ExceptionSpec>,
        priority: bool,
        unlink: bool,
    ) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(if unlink {
            SelectedProcessBifEffect::UnlinkAttempt { target }
        } else {
            SelectedProcessBifEffect::LinkAttempt { target, priority }
        });
        Ok(())
    }

    /// Stage one validated current-process flag transition.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_process_flag(&mut self, flag: SelectedProcessFlag) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::ProcessFlag(flag));
        Ok(())
    }

    /// Stage one validated VM-wide system flag transition.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_system_flag(&mut self, flag: SelectedSystemFlag) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::SystemFlag(flag));
        Ok(())
    }

    /// Stage one validated allocator batch after the return terminal prepares.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_allocator(&mut self, request: SelectedAllocatorRequest) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::Allocator(request));
        Ok(())
    }

    /// Stage one non-destructive accounting observation.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_statistics(&mut self, query: SelectedStatisticsQuery) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::Statistics(query));
        Ok(())
    }

    /// Borrow an exact-context ETS observation without retaining its registry.
    #[doc(hidden)]
    pub fn with_ets_system_info(
        mut self,
        observe: &'resident dyn Fn(
            SelectedEtsSystemInfoQuery,
        ) -> Result<u64, dreamvm_bif_traits::ExceptionSpec>,
    ) -> Self {
        self.ets_system_info = Some(observe);
        self
    }

    /// Read a scalar from the same-VM selected ETS authority.
    #[doc(hidden)]
    pub fn ets_system_info(
        &self,
        query: SelectedEtsSystemInfoQuery,
    ) -> Result<u64, dreamvm_bif_traits::ExceptionSpec> {
        self.ets_system_info
            .ok_or(dreamvm_bif_traits::ExceptionSpec::SystemLimit)?(query)
    }

    /// Stage one static build capability observation.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_system_info(&mut self, query: SelectedSystemInfoQuery) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::SystemInfo(query));
        Ok(())
    }

    /// Stage one closed native diagnostic after the lexical terminal validates.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_native_info(&mut self, query: SelectedNativeInfoQuery) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::NativeInfo(query));
        Ok(())
    }

    /// Select a linked callback after its internal control terminal is admitted.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_rustler_call(&mut self, call: SelectedRustlerCall) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::RustlerCall(call));
        Ok(())
    }

    /// Stage one validated operation on the caller's sequential token.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_seq_trace(&mut self, operation: SelectedSeqTraceOperation) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::SeqTrace(operation));
        Ok(())
    }

    /// Bind only the exact calling VM's existing trace query authority.
    #[doc(hidden)]
    #[must_use]
    pub fn with_trace_info_state(
        mut self,
        state: Option<&'resident std::sync::RwLock<dreamvm_trace::registry::SessionMap>>,
    ) -> Self {
        self.trace_info_state = state;
        self
    }

    /// Borrow one immutable registry snapshot for this lexical query.
    #[doc(hidden)]
    pub fn with_trace_info_snapshot<R>(
        &self,
        read: impl FnOnce(&dreamvm_trace::registry::SessionMap) -> R,
    ) -> Option<R> {
        let state = self.trace_info_state?;
        let state = state.read().ok()?;
        Some(read(&state))
    }

    /// Observe function existence including private functions of current code.
    #[doc(hidden)]
    pub fn trace_info_function_exists(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Option<bool> {
        self.residents
            .trace_info_function_exists(module, function, arity)
    }

    /// Bind only the exact VM's port-liveness observation for trace queries.
    #[doc(hidden)]
    #[must_use]
    pub fn with_trace_info_port_liveness(
        mut self,
        observe: &'resident dyn Fn(&dreamvm_term::Port) -> Option<bool>,
    ) -> Self {
        self.trace_info_port_liveness = Some(observe);
        self
    }

    /// Observe the exact current VM's port table without retaining its owner.
    #[doc(hidden)]
    pub fn trace_info_port_alive(&self, port: &dreamvm_term::Port) -> Option<bool> {
        self.trace_info_port_liveness
            .and_then(|observe| observe(port))
    }

    /// Bind the exact calling VM's configured ordinary scheduler bound.
    #[doc(hidden)]
    #[must_use]
    pub fn with_text_ref_scheduler_count(mut self, count: Option<u16>) -> Self {
        self.text_ref_scheduler_count = count;
        self
    }

    /// Return the explicitly bound ordinary scheduler count.
    #[doc(hidden)]
    #[must_use]
    pub fn text_ref_scheduler_count(&self) -> Option<u16> {
        self.text_ref_scheduler_count
    }

    /// Resolve a textual channel through this VM's admitted atom table.
    #[doc(hidden)]
    pub fn text_channel_atom(&self, channel: u32) -> Option<erly_symbols::Atom> {
        self.residents.text_channel_atom(channel)
    }

    /// Borrow canonical identity authority without exposing resident storage.
    #[doc(hidden)]
    pub fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        self.residents.identity_domain()
    }

    /// Mint one canonical reference identity in this VM domain: `make_ref/0`,
    /// a process monitor, or a trace-delivery marker.
    #[doc(hidden)]
    pub fn mint_reference(&self) -> dreamvm_term::Ref {
        self.residents.mint_ref()
    }

    /// Retain a validated direct exit while its reason stays in the call roots.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_exit_signal(
        &mut self,
        target: SelectedProcessExitTarget,
        exit2: bool,
        priority: bool,
    ) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::ExitSignal {
            target,
            exit2,
            priority,
        });
        Ok(())
    }

    /// Classify a local port exit or a stale local external port no-op.
    /// A foreign-node external port is not a valid exit target.
    #[doc(hidden)]
    #[must_use]
    pub fn classify_exit_port(&self, port: &dreamvm_term::Port) -> Option<bool> {
        if port.local_parts(self.residents.identity_domain()).is_some() {
            Some(true)
        } else if self.residents.is_local_node(&port.node_atom()) {
            Some(false)
        } else {
            None
        }
    }

    /// Stage one identity-only process monitor for post-terminal settlement.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_monitor(
        &mut self,
        reference: dreamvm_term::Ref,
        target: SelectedMonitorTarget,
        options: SelectedProcessMonitorOptions,
    ) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::Monitor {
            reference,
            target,
            options,
        });
        Ok(())
    }

    /// Stage one process demonitor after the caller's boolean terminal exists.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_demonitor(
        &mut self,
        reference: Option<dreamvm_term::Ref>,
        flush: bool,
        info: bool,
    ) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::Demonitor {
            reference,
            flush,
            info,
        });
        Ok(())
    }

    /// Stage one node watch or OTP connection fallback after preparing `true`.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_monitor_node(
        &mut self,
        node: erly_symbols::Atom,
        enabled: bool,
        connect: Option<dreamvm_resources::connect_queue::PreparedAutoConnect>,
        fallback: bool,
    ) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::MonitorNode {
            node,
            enabled,
            connect,
            fallback,
        });
        Ok(())
    }

    /// Stage one selected trace-delivery barrier.
    ///
    /// The target has already passed lexical shape validation. A PID is
    /// accepted only when it belongs to this VM identity domain, regardless of
    /// whether its resident is still live. `reference` is the exact canonical
    /// identity already installed as the lexical return and is never reminted.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_trace_delivered(
        &mut self,
        target: SelectedTraceDeliveredTarget,
        reference: dreamvm_term::Ref,
    ) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        if let SelectedTraceDeliveredTarget::Process(pid) = &target
            && pid.local_parts(self.residents.identity_domain()).is_none()
        {
            return Err(());
        }
        let caller = self.residents.current_pid().cloned().ok_or(())?;
        self.effect = Some(SelectedProcessBifEffect::TraceDelivered(
            SelectedTraceDeliveredRequest {
                caller,
                target,
                reference,
            },
        ));
        Ok(())
    }

    /// End this caller's slot after its synchronous return terminal commits.
    ///
    /// The effect is rootless. The scheduler consumes it only after it advances
    /// the exact ordinary continuation or arms deferred tail return, so
    /// `yield/0` cannot replay its callback when the process becomes runnable
    /// again.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_yield(&mut self) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::Yield);
        Ok(())
    }

    /// Select one local child admission while retaining all lexical roots.
    /// The scheduler replaces the private `ok` placeholder with the exact
    /// `Pid | {Pid, Ref}` return only after admission preparation succeeds.
    ///
    /// # Errors
    ///
    /// Returns rejection when the selected owner cannot admit this operation.
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_local_spawn(&mut self, request: SelectedLocalSpawnRequest) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::LocalSpawn(request));
        Ok(())
    }

    /// Retain a registered Rust factory request in the original process call.
    ///
    /// # Errors
    /// Returns rejection if another effect owns the call or no caller is seated.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn select_native_spawn(&mut self, request: SelectedNativeSpawnRequest) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::NativeSpawn(request));
        Ok(())
    }

    /// Retain a validated timer request through the direct BIF settlement.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_start_timer(&mut self, request: SelectedStartTimerRequest) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::StartTimer(request));
        Ok(())
    }

    /// Retain a direct-PID timer request until the recipient owner commits it.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn select_recipient_timer(
        &mut self,
        request: SelectedStartTimerRequest,
    ) -> Result<dreamvm_resources::SelectedTimerArmWait, ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        let (ack, wait) =
            dreamvm_resources::SelectedTimerArmAck::channel(self.residents.mint_ref());
        self.effect = Some(SelectedProcessBifEffect::RecipientTimer { request, ack });
        Ok(wait)
    }

    /// Classify one timer reference without reading or mutating any wheel.
    #[must_use]
    pub fn timer_access_route(&self, reference: &dreamvm_term::Ref) -> SelectedTimerAccessRoute {
        if reference
            .local_parts(self.residents.identity_domain())
            .is_none()
        {
            return SelectedTimerAccessRoute::NoTimer;
        }
        match dreamvm_timer::arming_home_of_ref(reference) {
            Some(home) if self.residents.timer_is_sibling_owned(home) => {
                SelectedTimerAccessRoute::Remote(home)
            }
            _ => SelectedTimerAccessRoute::Local,
        }
    }

    /// Retain one local wheel access until its direct return can be built.
    ///
    /// # Errors
    ///
    /// Returns rejection when the selected owner cannot admit this operation.
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_local_timer_access(
        &mut self,
        reference: dreamvm_term::Ref,
        cancel: bool,
        info: bool,
    ) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::LocalTimerAccess {
            reference,
            cancel,
            info,
        });
        Ok(())
    }

    /// Retain one sibling wheel access and its parked caller result cell.
    ///
    /// # Errors
    ///
    /// Returns rejection when the selected owner cannot admit this operation.
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_remote_timer_access(
        &mut self,
        arming_home: usize,
        reference: dreamvm_term::Ref,
        cancel: bool,
    ) -> Result<dreamvm_resources::SelectedTimerAccessWait, ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        let (ack, wait) = dreamvm_resources::SelectedTimerAccessAck::channel();
        self.effect = Some(SelectedProcessBifEffect::RemoteTimerAccess {
            arming_home,
            reference,
            cancel,
            ack,
        });
        Ok(wait)
    }

    /// Retain an asynchronous access until the caller's exact return is
    /// prepared. A no-timer access still retains the original lexical root
    /// through direct self-message construction when `info` is true.
    ///
    /// # Errors
    ///
    /// Returns rejection when the selected owner cannot admit this operation.
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_async_timer_access(
        &mut self,
        reference: Option<dreamvm_term::Ref>,
        arming_home: Option<usize>,
        cancel: bool,
        info: bool,
    ) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::AsyncTimerAccess {
            reference,
            arming_home,
            cancel,
            info,
        });
        Ok(())
    }

    /// Return OTP's table-ceiled effective minimum heap for one spawn.
    ///
    /// `erts_parse_spawn_opts` compares a finite max heap against this rounded
    /// value after all options have been parsed. The lexical BIF makes that
    /// `badarg` decision before selecting a child admission effect.
    #[must_use]
    pub fn effective_local_spawn_min_heap_size(&self, requested: Option<usize>) -> usize {
        dreamvm_gc::next_bin_vheap_size_with_floor(
            requested
                .unwrap_or(0)
                .max(self.residents.default_min_heap_size()),
            0,
        )
    }

    /// Arm one distributed-spawn ticket before the yielding option traversal.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_dist_spawn_request(
        &mut self,
        target_node: dreamvm_term::NodeName,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        spawn_request_tag: bool,
    ) -> Result<SelectedDistSpawnAdmission, ()> {
        if self.effect.is_some() {
            return Err(());
        }
        let from = self.residents.current_pid().cloned().ok_or(())?;
        let group_leader = self
            .residents
            .group_leader(&from)
            .unwrap_or_else(|| from.clone());
        let request_ref = self
            .residents
            .identity_domain()
            .mint_ref(dreamvm_term::ref_counter_words(
                dreamvm_term::next_ref_counter(),
            ))
            .map_err(|_| ())?;
        let state = Arc::new(Mutex::new(SelectedDistSpawnTicketState::Parsing));
        let retirement_incident = Arc::new(AtomicBool::new(false));
        let producer = SelectedDistSpawnTicketProducer {
            state: Arc::clone(&state),
            retirement_incident: Arc::clone(&retirement_incident),
        };
        self.effect = Some(SelectedProcessBifEffect::DistSpawnRequest(
            SelectedDistSpawnTicket {
                target_node,
                from,
                group_leader: group_leader.clone(),
                module,
                function,
                request_ref: request_ref.clone(),
                spawn_request_tag,
                state,
                retirement_incident,
            },
        ));
        Ok(SelectedDistSpawnAdmission {
            request_ref,
            group_leader,
            producer,
        })
    }

    /// Stage a debugger transaction without publishing registry state.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn select_debugger(&mut self, operation: SelectedDebuggerOperation) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::Debugger(operation));
        Ok(())
    }

    /// Stage a rootless registered-name transaction for the running scheduler.
    #[doc(hidden)]
    // The caller maps opaque admission refusal to its selected terminal.
    #[allow(clippy::result_unit_err)]
    pub fn select_name_registry(
        &mut self,
        operation: crate::name_registry::SelectedNameRegistryOperation,
    ) -> Result<(), ()> {
        if self.effect.is_some() || self.residents.current_pid().is_none() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::NameRegistry(operation));
        Ok(())
    }

    /// Select worker duplication for an already admitted socket writer.
    ///
    /// This operation is selected only after the socket provider reserves its
    /// exact writer. The provider retains that reservation in its trap.
    ///
    /// # Errors
    ///
    /// Returns the source unchanged when another effect owns the call or no
    /// current process exists.
    pub fn select_sendfile_duplication(
        &mut self,
        source: dreamvm_term::ResourceRef,
    ) -> Result<
        dreamvm_resources::sendfile_duplication::SelectedSendfileDuplicationWait,
        dreamvm_term::ResourceRef,
    > {
        if self.effect.is_some() {
            return Err(source);
        }
        let Some(caller) = self.residents.current_pid() else {
            return Err(source);
        };
        let (request, wait) =
            dreamvm_resources::sendfile_duplication::SelectedSendfileDuplicationRequest::channel(
                source,
                caller.clone(),
            );
        self.effect = Some(SelectedProcessBifEffect::SocketSendfileDuplication(request));
        Ok(wait)
    }

    /// Retain an owned application for retirement after lexical scope exit.
    ///
    /// # Panics
    ///
    /// Panics if the same application is rejected more than once.
    #[doc(hidden)]
    pub fn retain_owned_apply_failure(
        &mut self,
        incident: Option<Box<dyn std::any::Any + Send>>,
        outcome: Option<SelectedNativeOutcome<'_>>,
    ) -> bool {
        let Some(SelectedProcessBifEffect::Apply(request)) = self.effect.as_mut() else {
            return false;
        };
        let outcome = match outcome {
            Some(SelectedNativeOutcome::TrapFuture(future)) => {
                Some(RejectedProcessApplyOutcome::Trap(future))
            }
            Some(SelectedNativeOutcome::YieldingBifStart(start)) => {
                Some(RejectedProcessApplyOutcome::Yielding(start.into_transfer()))
            }
            Some(SelectedNativeOutcome::MailboxAwaitStart(start)) => {
                Some(RejectedProcessApplyOutcome::Mailbox(start))
            }
            Some(
                SelectedNativeOutcome::NotHandled
                | SelectedNativeOutcome::Return(_)
                | SelectedNativeOutcome::Except(_)
                | SelectedNativeOutcome::ExitBuild(_),
            )
            | None => None,
        };
        match &mut request.disposition {
            SelectedProcessApplyDisposition::Ready => {
                request.disposition = SelectedProcessApplyDisposition::Rejected {
                    incident,
                    outcome,
                    prior: None,
                };
            }
            SelectedProcessApplyDisposition::Rejected {
                incident: retained_incident,
                outcome: retained_outcome,
                ..
            } => {
                assert!(retained_incident.is_none() && retained_outcome.is_none());
                *retained_incident = incident;
                *retained_outcome = outcome;
            }
        }
        true
    }

    /// Take the selected effect without borrowing any heap data.
    #[doc(hidden)]
    pub fn take_effect(&mut self) -> Option<SelectedProcessBifEffect> {
        self.effect.take()
    }

    /// Validate the terminal/effect pairing before either becomes visible.
    #[doc(hidden)]
    pub fn effect_matches_outcome(&self, outcome: &SelectedNativeOutcome<'_>) -> bool {
        match (&self.effect, outcome) {
            (None, _) => true,
            (
                Some(
                    SelectedProcessBifEffect::Apply(_)
                    | SelectedProcessBifEffect::Yield
                    | SelectedProcessBifEffect::SelfGc { .. }
                    | SelectedProcessBifEffect::ProcessFlag(_)
                    | SelectedProcessBifEffect::ProcessFlagRequest { .. }
                    | SelectedProcessBifEffect::ProcessInfo { .. }
                    | SelectedProcessBifEffect::SystemFlag(_)
                    | SelectedProcessBifEffect::SystemInfo(_)
                    | SelectedProcessBifEffect::NativeInfo(_)
                    | SelectedProcessBifEffect::RustlerCall(_)
                    | SelectedProcessBifEffect::Statistics(_)
                    | SelectedProcessBifEffect::Allocator(_)
                    | SelectedProcessBifEffect::SeqTrace(_)
                    | SelectedProcessBifEffect::TraceDelivered(_)
                    | SelectedProcessBifEffect::NameRegistry(_)
                    | SelectedProcessBifEffect::Debugger(_)
                    | SelectedProcessBifEffect::GroupLeader(_)
                    | SelectedProcessBifEffect::Alias(_)
                    | SelectedProcessBifEffect::LinkAttempt { .. }
                    | SelectedProcessBifEffect::UnlinkAttempt { .. }
                    | SelectedProcessBifEffect::ExitSignal { .. }
                    | SelectedProcessBifEffect::Monitor { .. }
                    | SelectedProcessBifEffect::Demonitor { .. }
                    | SelectedProcessBifEffect::MonitorNode { .. }
                    | SelectedProcessBifEffect::SystemTask { .. }
                    | SelectedProcessBifEffect::LocalSpawn(_)
                    | SelectedProcessBifEffect::NativeSpawn(_)
                    | SelectedProcessBifEffect::StartTimer(_)
                    | SelectedProcessBifEffect::LocalTimerAccess { .. }
                    | SelectedProcessBifEffect::AsyncTimerAccess { .. },
                ),
                SelectedNativeOutcome::Return(_),
            ) => true,
            (
                Some(
                    SelectedProcessBifEffect::PgHost { .. }
                    | SelectedProcessBifEffect::SocketSendfileDuplication(_)
                    | SelectedProcessBifEffect::ProcessLiveness { .. }
                    | SelectedProcessBifEffect::SelfCodeCheck { .. }
                    | SelectedProcessBifEffect::ProcessSuspension { .. }
                    | SelectedProcessBifEffect::RecipientTimer { .. }
                    | SelectedProcessBifEffect::Introspection { .. }
                    | SelectedProcessBifEffect::RemoteTimerAccess { .. },
                ),
                SelectedNativeOutcome::TrapFuture(_),
            ) => true,
            (
                Some(SelectedProcessBifEffect::Introspection {
                    request: SelectedIntrospectRequest::TraceInfo { .. },
                    ..
                }),
                SelectedNativeOutcome::YieldingBifStart(_),
            ) => true,
            (
                Some(SelectedProcessBifEffect::DistSpawnRequest(_)),
                SelectedNativeOutcome::YieldingBifStart(_),
            ) => true,
            (Some(_), _) => false,
        }
    }
}

/// Selected lexical process-aware callback.
pub type SelectedProcessBifFn = for<'call, 'resident> fn(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'resident>,
) -> SelectedNativeOutcome<'call>;

/// One lexical process-BIF registration at the selected resident boundary.
///
#[derive(Clone, Copy)]
pub struct ProcessBifRegistration {
    /// The Erlang module name.
    pub module: &'static str,
    /// The Erlang function name.
    pub function: &'static str,
    /// The Erlang arity.
    pub arity: u32,
    /// Whether public calls or only the declaring module's NIF stub may resolve it.
    pub visibility: dreamvm_bif_traits::BifVisibility,
    /// Executable lexical reduction cost.
    pub cost_model: dreamvm_bif_traits::BifCostModel,
    /// Cold authoring metadata for cost audit and calibration tooling.
    pub cost_metadata: dreamvm_bif_traits::BifCostMetadata,
    /// Source-free Rustler body declared by this same registration, if any.
    ///
    /// This metadata grants no loaded-module authority. A consumer must also
    /// qualify the exact VM and committed NIF module generation before invocation.
    pub rustler_call: Option<SelectedRustlerCall>,
    /// The lexical process-aware body.
    pub func: SelectedProcessBifFn,
    /// Rust declaration origin used by duplicate and overlay diagnostics.
    pub origin: &'static str,
    /// Cargo package that emitted this registration.
    pub native_impl: &'static str,
}

inventory::collect!(ProcessBifRegistration);

/// Validated registered Rust factory names and the original argument role.
/// The interpreter retains the original call; only its scheduler owner detaches
/// this arbitrary graph into the factory's canonical owned argument.
#[doc(hidden)]
#[derive(Debug)]
pub struct SelectedNativeSpawnRequest {
    /// Exact canonical registered factory type.
    pub type_name: erly_symbols::Atom,
    /// Exact canonical process registration name, defaulting to the type.
    pub name: erly_symbols::Atom,
    /// Original BIF argument ordinal, not a detached or reconstructed value.
    pub arguments_argument: usize,
}

#[cfg(test)]
mod selected_spawn_abandon_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn dist_spawn_ticket_moves_producer_and_preserves_one_publication() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let from = domain.mint_pid(1, 0).unwrap();
        let request_ref = domain.mint_ref([19, 0, 0]).unwrap();
        let state = Arc::new(Mutex::new(SelectedDistSpawnTicketState::Parsing));
        let retirement_incident = Arc::new(AtomicBool::new(false));
        let producer = SelectedDistSpawnTicketProducer {
            state: Arc::clone(&state),
            retirement_incident: Arc::clone(&retirement_incident),
        };
        let ticket = SelectedDistSpawnTicket {
            target_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            from: from.clone(),
            group_leader: from.clone(),
            module: erly_symbols::Atom::known("erlang"),
            function: erly_symbols::Atom::known("self"),
            request_ref: request_ref.clone(),
            spawn_request_tag: true,
            state: Arc::clone(&state),
            retirement_incident: Arc::clone(&retirement_incident),
        };
        let producer = std::thread::spawn(move || {
            let role = || dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("ok"));
            assert!(
                producer
                    .finish(
                        0,
                        false,
                        false,
                        false,
                        false,
                        None,
                        role(),
                        role(),
                        role(),
                        None
                    )
                    .is_ok()
            );
            producer
        })
        .join()
        .unwrap();
        let SelectedDistSpawnTicketOutcome::Ready(publication) = ticket.take_outcome() else {
            panic!("the moved producer publishes one exact completed request")
        };
        assert_eq!(publication.from, from);
        assert_eq!(publication.request_ref, request_ref);
        assert!(Arc::ptr_eq(
            &publication.ready.roles.retirement_incident,
            &retirement_incident
        ));
        // Retiring the extracted publication cannot run while the ticket lock
        // is held, even when this observer holds its canonical state guard.
        let guard = state.lock().unwrap();
        drop(publication);
        assert!(!retirement_incident.load(Ordering::Acquire));
        drop(guard);
        assert!(!producer.cancel());
        let role = || dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("ok"));
        assert!(
            producer
                .finish(
                    0,
                    false,
                    false,
                    false,
                    false,
                    None,
                    role(),
                    role(),
                    role(),
                    None
                )
                .is_err()
        );
    }

    #[test]
    fn sent_link_request_moves_from_reply_owner_to_late_cleanup() {
        let mut table =
            crate::ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let reserved = table
            .reserve_direct_process(crate::SpawnOpts::default())
            .expect("requester reserves a resident seat");
        let requester = reserved.pid().clone();
        reserved.publish(&mut table);
        let request_ref = table
            .identity_domain()
            .mint_ref([19, 0, 0])
            .expect("request reference is local");
        let unknown_ref = table
            .identity_domain()
            .mint_ref([20, 0, 0])
            .expect("unknown reference is local");
        let peer_node = erly_symbols::NodeName::parse("peer@host").expect("peer name");
        // A sent request retains the exact original physical connection epoch.
        let connection = table
            .identity_domain()
            .prepare_node_entry(peer_node.as_atom().clone())
            .expect("peer node entry")
            .commit_pending()
            .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
            .expect("peer connection");
        assert!(table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            crate::DistSpawnReplyState {
                peer_node,
                connection_epoch: Some(connection.epoch()),
                reply_tag: dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "spawn_reply",
                )),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: false,
                monitor_tag: None,
            },
        ));

        let mut residents = ResidentOps::bind(&mut table, None);
        assert!(!SelectedProcessBifResidents::abandon_dist_spawn_request(
            &mut residents,
            &requester,
            &unknown_ref,
        ));
        assert!(SelectedProcessBifResidents::abandon_dist_spawn_request(
            &mut residents,
            &requester,
            &request_ref,
        ));
        assert!(!SelectedProcessBifResidents::abandon_dist_spawn_request(
            &mut residents,
            &requester,
            &request_ref,
        ));
        assert!(!table.has_dist_spawn_reply_state(&requester, &request_ref));
        assert!(table.has_dist_spawn_cleanup(&requester, &request_ref));
    }
}

#[cfg(test)]
mod selected_atom_intern_tests {
    use super::*;

    struct TestResidents {
        atoms: dreamvm_atom_table::AtomTable,
        domain: dreamvm_term::VmIdentityDomain,
    }

    impl TestResidents {
        fn new(atom_capacity: u32) -> Self {
            Self {
                atoms: dreamvm_atom_table::AtomTable::new(atom_capacity),
                domain: dreamvm_term::VmIdentityDomain::new(),
            }
        }
    }

    impl SelectedProcessBifResidents for TestResidents {
        fn local_node(&self) -> erly_symbols::Atom {
            erly_symbols::Atom::known("nonode@nohost")
        }

        fn intern_atom_name(
            &self,
            name: &str,
        ) -> Result<erly_symbols::Atom, SelectedAtomInternRejection> {
            selected_intern_atom_name(&self.atoms, name)
        }

        fn existing_atom_name(&self, name: &str) -> Option<erly_symbols::Atom> {
            self.atoms.existing(name).map(|index| index.atom().clone())
        }

        fn text_channel_atom(&self, channel: u32) -> Option<erly_symbols::Atom> {
            let name = self.atoms.by_raw_index(channel)?;
            erly_symbols::Atom::from_utf8(name.as_bytes()).ok()
        }

        fn current_pid(&self) -> Option<&Pid> {
            None
        }

        fn current_system_process(&self) -> Option<bool> {
            None
        }

        fn current_suspend_origin_count(&self, _target: &Pid) -> Option<u32> {
            None
        }

        fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
            &self.domain
        }

        fn timer_is_sibling_owned(&self, _arming_home: usize) -> bool {
            false
        }

        fn mint_ref(&self) -> dreamvm_term::Ref {
            panic!("atom-intern tests do not mint references")
        }

        fn default_min_heap_size(&self) -> usize {
            dreamvm_gc::INITIAL_HEAP_SIZE
        }

        fn is_local_node(&self, _node: &erly_symbols::Atom) -> bool {
            false
        }

        fn group_leader(&self, _pid: &Pid) -> Option<Pid> {
            None
        }

        fn whereis_name(&self, _name: &erly_symbols::Atom) -> Option<crate::RegName> {
            None
        }

        fn selected_registered_atoms(
            &self,
        ) -> Result<Vec<erly_symbols::Atom>, crate::name_registry::SelectedNameRegistryRejection>
        {
            Ok(Vec::new())
        }

        fn try_vm_live_pids(&self) -> Result<Vec<Pid>, std::collections::TryReserveError> {
            Ok(Vec::new())
        }

        fn process_limit(&self) -> u32 {
            crate::ProcessTable::DEFAULT_MAX_PROCESSES
        }

        fn try_vm_process_iterator_pids(
            &self,
            _cursor: u32,
        ) -> Result<Vec<Pid>, std::collections::TryReserveError> {
            Ok(Vec::new())
        }

        fn monitor_active(&self, _reference: &dreamvm_term::Ref) -> bool {
            false
        }

        fn abandon_dist_spawn_request(
            &mut self,
            _requester: &Pid,
            _reference: &dreamvm_term::Ref,
        ) -> bool {
            false
        }

        fn trace_info_function_exists(
            &self,
            _module: &erly_symbols::Atom,
            _function: &erly_symbols::Atom,
            _arity: u32,
        ) -> Option<bool> {
            None
        }

        fn current_module_exports(
            &self,
            _module: &erly_symbols::Atom,
            _function: &erly_symbols::Atom,
            _arity: u32,
        ) -> bool {
            false
        }
    }

    #[test]
    fn selected_context_interns_canonical_atoms_and_closes_capacity_failure() {
        let mut residents = TestResidents::new(1);
        let mut process = ProcessBifContext {
            residents: &mut residents,
            local_fun_name_lookup: None,
            coverage_module_mode: None,
            coverage_module_get: None,
            coverage_module_reset: None,
            code_visibility: None,
            ets_system_info: None,
            text_ref_scheduler_count: None,
            trace_info_state: None,
            trace_info_port_liveness: None,
            effect: None,

            loader_file_source: None,
        };

        assert!(process.existing_atom_name("selected_atom_name").is_none());

        let first = process
            .intern_atom_name("selected_atom_name")
            .expect("the first atom fits the VM table");
        assert_eq!(
            process.existing_atom_name("selected_atom_name"),
            Some(first.clone())
        );
        assert!(process.existing_atom_name("one_atom_too_many").is_none());
        let existing = process
            .intern_atom_name("selected_atom_name")
            .expect("an existing atom remains available at capacity");

        assert_eq!(first, existing);
        assert_eq!(first.as_str(), "selected_atom_name");
        assert_eq!(
            process.intern_atom_name("one_atom_too_many"),
            Err(SelectedAtomInternRejection::SystemLimit)
        );
        assert!(process.take_effect().is_none());
    }
}

/// Decode the canonical `link/2` options for PID and Port producers.
/// Invalid options retain OTP's precedence over target classification.
#[doc(hidden)]
pub fn selected_link_priority(
    args: BifArgs<'_>,
) -> Result<bool, dreamvm_bif_traits::ExceptionSpec> {
    use dreamvm_bif_traits::{BifArgAccessRejection, RegionSetListVisit, TermRefListItem};
    use dreamvm_term::RegionSetTermProjectionRejection as Projection;
    fn projection_exception(error: Projection) -> dreamvm_bif_traits::ExceptionSpec {
        match error {
            Projection::Allocation => dreamvm_bif_traits::ExceptionSpec::SystemLimit,
            Projection::OwnerStorageMalformed
            | Projection::TupleIndexOutOfBounds { .. }
            | Projection::TraversalControlMismatch => dreamvm_bif_traits::ExceptionSpec::RustPanic,
        }
    }
    fn access_exception(error: BifArgAccessRejection) -> dreamvm_bif_traits::ExceptionSpec {
        match error {
            BifArgAccessRejection::Projection(error) => projection_exception(error),
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::BackendInvariant => {
                dreamvm_bif_traits::ExceptionSpec::RustPanic
            }
        }
    }
    use dreamvm_bif_traits::ExceptionSpec;
    let mut priority = false;
    let mut failure = None;
    let end = args
        .with_term_ref(1, |options| {
            options.visit_list(usize::MAX, |item| {
                let TermRefListItem::Element(option) = item else {
                    failure = Some(ExceptionSpec::BadOption);
                    return false;
                };
                match option.as_atom() {
                    Ok(Some(atom)) if atom.as_str() == "priority" => priority = true,
                    Ok(_) => {
                        failure = Some(ExceptionSpec::BadOption);
                        return false;
                    }
                    Err(error) => {
                        failure = Some(projection_exception(error));
                        return false;
                    }
                }
                true
            })
        })
        .map_err(access_exception)?
        .map_err(projection_exception)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if !matches!(end, RegionSetListVisit::Proper { .. }) {
        return Err(ExceptionSpec::BadOption);
    }
    Ok(priority)
}
