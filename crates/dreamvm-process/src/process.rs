//! `Process`, the per-process lifecycle struct.
//!
//! Holds all BEAM-observable process state except for the interpreter's
//! execution registers (those live in `dreamvm_interp::ProcessImpl<P>`).
//! The scheduler composes the lifecycle record here with that execution state.
//!
//! # Field notes
//!
//! - `pid`: provenance-bearing identity via `dreamvm_term::Pid`.
//! - `parent`: the spawning process; `None` for the first process.
//! - `heap`: per-process generational heap from `dreamvm-gc`.
//! - `inbox`: arrival-ordered messages and typed process signals.
//! - `links`: bidirectional local and distributed links.
//! - `monitors_out`: monitors *this process* placed on other processes.
//!   Key: `dreamvm_term::Ref` (the monitor ref); Value: one typed pid-or-name
//!   target.
//! - `monitors_in`: monitors other processes placed *on this process*.
//!   Key: monitor ref; Value: observer PID. Supports multiple monitors from
//!   the same observer (each with a distinct ref), matching BEAM semantics.
//! - `flags`: process flags (`trap_exit`, `min_heap_size`, `priority`).
//! - `status`: current lifecycle state.

use std::collections::{HashMap, VecDeque};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::future::Future;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;

use dreamvm_bif_traits::KernelMask;
use dreamvm_error::DeferredMessageBuilder;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::PreparedDeferredMessageBuild;
use dreamvm_gc::ProcessHeap;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_gc::{ProcessDetachedIoReplyShape, ProcessDetachedMessageRootBatch};
use dreamvm_term::{AtomIndex, Pid, Port as DreamPort, Ref as DreamRef, VmIdentityDomain};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    DetachedTerm, ExecutionWord, OwnedTerm, PreparedTermBuildPlan, RegionSetOwnerBuildRejection,
    RegionSetTermBuildRejection, SchedulerTermLease,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use erly_symbols::Pid as ErlPid;

#[cfg(feature = "term-heap-kernel-migration")]
type ProcessHeapBuildRejection = RegionSetOwnerBuildRejection;
#[cfg(not(feature = "term-heap-kernel-migration"))]
type ProcessHeapBuildRejection = std::convert::Infallible;

#[cfg(feature = "term-heap-kernel-migration")]
type ProcessBuild = ProcessAdmission;
#[cfg(not(feature = "term-heap-kernel-migration"))]
type ProcessBuild = Process;

use crate::inbox::Inbox;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::inbox::ResidentRootlessStagedFrontPreparation;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::inbox::{
    PreparedResidentInboxPublication, PreparedResidentSignalPublication,
    PreparedSchedulerResidentInboxPostcommitPublication, ResidentInboxMsgToken,
    ResidentInboxPublicationPreparationError, ResidentMailboxAwaitCandidate,
    ResidentMailboxAwaitCursor, ResidentReceiveCandidateRejection, ResidentSeqTraceMetadata,
    ResidentSeqTraceToken, ResidentSignalFoldPublicationReservation,
    ResidentSignalPublicationPreparationError, ResidentSignalPublicationRecipe,
    ResidentStagedMessage, SchedulerResidentInboxPostcommitPublication,
};
use crate::pending::PendingMessageTracker;
use crate::pending_work_limits::PendingWorkLimits;
use crate::signal_queue::Signal;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::signal_queue::{ResidentSignalRoot, SystemTaskKind};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::signals::ExitReason;

// ---------------------------------------------------------------------------
// MailboxAwaitState -- the native selective-receive park state
// ---------------------------------------------------------------------------

/// The per-process state a native selective receive
/// (`NativeOutcome::AwaitMailbox`) parks on, installed on
/// [`Process::mailbox_await`].
///
/// The `watermark` lives HERE, outside the [`Inbox`], on purpose: the inbox's
/// `remove_entry` shift-adjusts the selective-receive `save_ptr` when it removes
/// an entry below it, and the await scan must NOT disturb that (a plain
/// selective receive in progress keeps its position across an await). Keeping
/// the watermark on the state means a removal below it does not silently shift
/// it; the `removals` snapshot instead triggers a conservative full re-scan when
/// it moved, which is correct regardless of where the removal landed.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
pub struct MailboxAwaitState {
    /// The watched refs + optional deadline (the request as the native body
    /// produced it).
    pub spec: dreamvm_error::MailboxAwait,
    /// Physical inbox index the next scan starts from -- messages before it were
    /// already scanned and did not match. Reset to 0 (full re-scan) whenever the
    /// inbox's `removals` counter moved since `removals_snapshot`.
    pub watermark: usize,
    /// The inbox `removals` counter as of the last scan. A move means an entry
    /// was removed (a concurrent selective receive, a signal drain) and the
    /// watermark's physical index may no longer address the same logical
    /// position, so the next scan restarts from 0.
    pub removals_snapshot: u64,
    /// Set by an `AwaitTimeout` wheel fire (`expire_timers`) when this exact
    /// timer's deadline elapses with the await still parked. Slot-entry
    /// resolution reads it to resolve with the atom `timeout`.
    pub timed_out: bool,
    /// The armed `DeliveryKind::AwaitTimeout` wheel ref, or `None` for an
    /// `infinity` await. The `expire_timers` stale-ref guard fires the timeout
    /// ONLY when the still-parked await carries this exact ref, so a stale
    /// tombstone from a resolved earlier await never corrupts a later one.
    pub timeout_ref: Option<DreamRef>,
}

/// The outcome of one mailbox-await resolution scan
/// ([`Process::resolve_mailbox_await`]).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
pub enum MailboxAwaitResolution {
    /// A watched message matched and was removed from the inbox. `message` and
    /// `token` are retained so the caller can apply the same seq-trace semantics
    /// as the interpreter's `remove_message` opcode. Ordinary receive tracing
    /// already happened when the message entered the mailbox.
    Matched {
        /// The raw result returned for a matched message.
        reply: Term,
        /// The bare consumed message, retained for sequential trace events.
        message: Term,
        /// The three-state seq-trace token attached to the consumed entry.
        token: MsgToken,
        /// The completed await, including protocol cleanup.
        spec: dreamvm_error::MailboxAwait,
    },
    /// The deadline fired with no match.
    TimedOut {
        /// The value to return to the native caller.
        reply: Term,
        /// The completed await, including protocol cleanup.
        spec: dreamvm_error::MailboxAwait,
    },
    /// No match and no timeout yet (a spurious arrival wake): the caller must
    /// re-park `TrapWaiting`, leaving the state installed.
    StillWaiting,
}

/// Stable phase of one selected process-owned native mailbox await.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedMailboxAwaitPhase {
    Scanning,
    Matched,
    SelectingTerminal,
    PreparedTerminal,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedMailboxAwaitCommon {
    generation: core::num::NonZeroU64,
    reply_alias: DreamRef,
    monitor: DreamRef,
    target: Pid,
    timeout_ref: Option<DreamRef>,
    timed_out: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedMailboxAwaitCommon {
    fn assert_gc_field_contract(&self) {
        let Self {
            generation,
            reply_alias,
            monitor,
            target,
            timeout_ref,
            timed_out,
        } = self;
        let _: &core::num::NonZeroU64 = generation;
        let _: &DreamRef = reply_alias;
        let _: &DreamRef = monitor;
        let _: &Pid = target;
        let _: &Option<DreamRef> = timeout_ref;
        let _: &bool = timed_out;
    }
}

/// Exact removal proof retained after a selected native mailbox match.
#[cfg(feature = "term-heap-kernel-migration")]
struct PreparedResidentMailboxAwaitRemoval {
    candidate: ResidentMailboxAwaitCandidate,
    live_token: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentMailboxAwaitRemoval {
    fn assert_gc_field_contract(&self) {
        let Self {
            candidate,
            live_token,
        } = self;
        let _: &ResidentMailboxAwaitCandidate = candidate;
        let _: &bool = live_token;
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedMailboxAwaitMessage {
    removal: Option<PreparedResidentMailboxAwaitRemoval>,
    message: ExecutionWord,
    receive_trace_prepared: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedMailboxAwaitMessage {
    fn assert_gc_field_contract(&self) {
        let Self {
            removal,
            message,
            receive_trace_prepared,
        } = self;
        let _: &Option<PreparedResidentMailboxAwaitRemoval> = removal;
        let _: &ExecutionWord = message;
        let _: &bool = receive_trace_prepared;
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedMailboxAwaitSource {
    Message(SelectedMailboxAwaitMessage),
    Rootless,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedMailboxAwaitSource {
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Message(message) => {
                let _: &SelectedMailboxAwaitMessage = message;
            }
            Self::Rootless => {}
        }
    }

    fn message_root_count(&self) -> usize {
        usize::from(matches!(self, Self::Message(_)))
    }

    fn message_root_mut(&mut self) -> Option<&mut ExecutionWord> {
        match self {
            Self::Message(message) => Some(&mut message.message),
            Self::Rootless => None,
        }
    }
}

/// Process-owned selected mailbox-await state.
///
/// Only the matched form owns a process word. The recipe and frozen terminal
/// request remain rootless, move-only owners. Once terminal selection starts,
/// the recipe can never be invoked again.
#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedMailboxAwaitState {
    Scanning {
        common: SelectedMailboxAwaitCommon,
        cursor: ResidentMailboxAwaitCursor,
        recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
    },
    Matched {
        common: SelectedMailboxAwaitCommon,
        message: SelectedMailboxAwaitMessage,
        recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
    },
    SelectingTerminal {
        common: SelectedMailboxAwaitCommon,
        source: SelectedMailboxAwaitSource,
    },
    PreparedTerminal {
        common: SelectedMailboxAwaitCommon,
        source: SelectedMailboxAwaitSource,
        request: dreamvm_error::MailboxResumeRequest,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedMailboxAwaitState {
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Scanning {
                common,
                cursor,
                recipe,
            } => {
                let _: &SelectedMailboxAwaitCommon = common;
                let _: &ResidentMailboxAwaitCursor = cursor;
                let _: &Box<dyn dreamvm_error::MailboxResumeRecipe + Send> = recipe;
            }
            Self::Matched {
                common,
                message,
                recipe,
            } => {
                let _: &SelectedMailboxAwaitCommon = common;
                let _: &SelectedMailboxAwaitMessage = message;
                let _: &Box<dyn dreamvm_error::MailboxResumeRecipe + Send> = recipe;
            }
            Self::SelectingTerminal { common, source } => {
                let _: &SelectedMailboxAwaitCommon = common;
                let _: &SelectedMailboxAwaitSource = source;
            }
            Self::PreparedTerminal {
                common,
                source,
                request,
            } => {
                let _: &SelectedMailboxAwaitCommon = common;
                let _: &SelectedMailboxAwaitSource = source;
                let _: &dreamvm_error::MailboxResumeRequest = request;
            }
        }
        let _: fn(&SelectedMailboxAwaitCommon) =
            SelectedMailboxAwaitCommon::assert_gc_field_contract;
        let _: fn(&SelectedMailboxAwaitMessage) =
            SelectedMailboxAwaitMessage::assert_gc_field_contract;
        let _: fn(&PreparedResidentMailboxAwaitRemoval) =
            PreparedResidentMailboxAwaitRemoval::assert_gc_field_contract;
        let _: fn(&SelectedMailboxAwaitSource) =
            SelectedMailboxAwaitSource::assert_gc_field_contract;
    }

    fn common(&self) -> &SelectedMailboxAwaitCommon {
        match self {
            Self::Scanning { common, .. }
            | Self::Matched { common, .. }
            | Self::SelectingTerminal { common, .. }
            | Self::PreparedTerminal { common, .. } => common,
        }
    }

    fn phase(&self) -> SelectedMailboxAwaitPhase {
        match self {
            Self::Scanning { .. } => SelectedMailboxAwaitPhase::Scanning,
            Self::Matched { .. } => SelectedMailboxAwaitPhase::Matched,
            Self::SelectingTerminal { .. } => SelectedMailboxAwaitPhase::SelectingTerminal,
            Self::PreparedTerminal { .. } => SelectedMailboxAwaitPhase::PreparedTerminal,
        }
    }

    fn message_root_count(&self) -> usize {
        match self {
            Self::Scanning { .. } => 0,
            Self::Matched { .. } => 1,
            Self::SelectingTerminal { source, .. } | Self::PreparedTerminal { source, .. } => {
                source.message_root_count()
            }
        }
    }

    fn message_root_mut(&mut self) -> Option<&mut ExecutionWord> {
        match self {
            Self::Scanning { .. } => None,
            Self::Matched { message, .. } => Some(&mut message.message),
            Self::SelectingTerminal { source, .. } | Self::PreparedTerminal { source, .. } => {
                source.message_root_mut()
            }
        }
    }

    fn into_cleanup(self) -> SelectedMailboxAwaitCleanup {
        let common = match self {
            Self::Scanning { common, .. }
            | Self::Matched { common, .. }
            | Self::SelectingTerminal { common, .. }
            | Self::PreparedTerminal { common, .. } => common,
        };
        SelectedMailboxAwaitCleanup {
            reply_alias: common.reply_alias,
            monitor: common.monitor,
            target: common.target,
            timeout_ref: common.timeout_ref,
        }
    }
}

/// Rootless identities released by any selected mailbox-await terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedMailboxAwaitCleanup {
    pub reply_alias: DreamRef,
    pub monitor: DreamRef,
    pub target: Pid,
    pub timeout_ref: Option<DreamRef>,
}

/// Cloned scalar identities for selected mailbox-await terminal preflight.
///
/// This view carries no cancellation or cleanup authority. The installed
/// process state remains the sole owner until an exact terminal commit or
/// cancellation withdraws [`SelectedMailboxAwaitCleanup`].
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedMailboxAwaitCleanupSnapshot {
    pub reply_alias: DreamRef,
    pub monitor: DreamRef,
    pub target: Pid,
    pub timeout_ref: Option<DreamRef>,
}

/// Allocation-complete process-state admission for one selected await.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected mailbox-await admission must install or retire"]
pub struct SelectedMailboxAwaitAdmission {
    prepared_rare: Option<ProcessRareStateBox>,
    state: SelectedMailboxAwaitState,
}

/// Reason one selected mailbox-await process-state admission was refused.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedMailboxAwaitAdmissionFailureReason {
    Busy,
    GenerationExhausted,
    Allocation(std::collections::TryReserveError),
}

/// Prepublication failure that retains the exact once-only resume recipe.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedMailboxAwaitAdmissionFailure {
    reason: SelectedMailboxAwaitAdmissionFailureReason,
    recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedMailboxAwaitAdmissionFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedMailboxAwaitAdmissionFailure")
            .field("reason", &self.reason)
            .field("recipe", &"<retained mailbox resume recipe>")
            .finish()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedMailboxAwaitAdmissionFailure {
    fn new(
        reason: SelectedMailboxAwaitAdmissionFailureReason,
        recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
    ) -> Self {
        Self { reason, recipe }
    }

    /// Recover the refusal and the same once-only recipe for exact retry.
    pub fn into_parts(
        self,
    ) -> (
        SelectedMailboxAwaitAdmissionFailureReason,
        Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
    ) {
        (self.reason, self.recipe)
    }
}

/// Event whose exact recipe is being selected once.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedMailboxAwaitResumeEvent {
    Message,
    TimedOut,
    Interrupted,
}

/// Semantic target retained by the origin half of a process monitor.
///
/// Name targets keep their BEAM-visible `{Name, Node}` object in the same
/// entry as their routing state. A local name target also retains the exact
/// resolved pid so target-side cleanup can remove `monitors_in`; a remote name
/// has no process pid and never fabricates a placeholder one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutgoingMonitorTarget {
    /// A monitor placed directly on a process pid.
    Pid(Pid),
    /// A monitor placed through a registered name.
    Name {
        /// Registered process name shown by `process_info/2` and `DOWN`.
        name: AtomIndex,
        /// Node shown by `process_info/2` and `DOWN`.
        node: AtomIndex,
        /// Exact local process resolved when a local name monitor was placed.
        ///
        /// Remote registered-name monitors have no process pid on this VM.
        resolved_local_pid: Option<Pid>,
    },
}

impl OutgoingMonitorTarget {
    /// Compile-time ownership contract for monitor targets retained by a
    /// process. These fields are identities, never process-heap terms.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::Name {
                name,
                node,
                resolved_local_pid,
            } => {
                let _: &AtomIndex = name;
                let _: &AtomIndex = node;
                let _: &Option<Pid> = resolved_local_pid;
            }
        }
    }

    /// Exact process pid used for local relationship cleanup, when one exists.
    #[must_use]
    pub fn process_pid(&self) -> Option<&Pid> {
        match self {
            Self::Pid(pid) => Some(pid),
            Self::Name {
                resolved_local_pid, ..
            } => resolved_local_pid.as_ref(),
        }
    }

    /// Registered-name object retained by a name-target monitor.
    #[must_use]
    pub fn name_object(&self) -> Option<(&AtomIndex, &AtomIndex)> {
        match self {
            Self::Pid(_) => None,
            Self::Name { name, node, .. } => Some((name, node)),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn static_atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::known(name))
}

// ---------------------------------------------------------------------------
// FiberPark -- what a suspended fiber waits on across trap polls
// ---------------------------------------------------------------------------

/// The server identity retained while a fiber waits for a gen_call reply.
///
/// Local registered names are resolved to [`Pid`] before parking. A remote
/// registered name cannot be resolved locally: the name itself must remain the
/// target of `DOP_MONITOR_P`, `REG_SEND`, and any later `DOP_DEMONITOR_P`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FiberCallTarget {
    /// A concrete local or remote pid.
    Pid(Pid),
    /// A registered name on a remote node.
    RemoteName {
        /// The registered process name.
        name: AtomIndex,
        /// The remote node name.
        node: AtomIndex,
    },
}

impl FiberCallTarget {
    /// Compile-time ownership contract for a parked fiber's call target.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::RemoteName { name, node } => {
                let _: &AtomIndex = name;
                let _: &AtomIndex = node;
            }
        }
    }

    /// The node that owns the target.
    pub fn node(&self) -> erly_symbols::Atom {
        match self {
            Self::Pid(pid) => pid.node_atom(),
            Self::RemoteName { node, .. } => node.atom().clone(),
        }
    }

    /// The pid-shaped key used by process-local monitor bookkeeping.
    ///
    /// Distributed name monitors are keyed by ref; the placeholder's node is
    /// sufficient for local cleanup and matches the canonical monitor BIF path.
    pub fn monitor_pid(&self) -> Pid {
        match self {
            Self::Pid(pid) => pid.clone(),
            Self::RemoteName { node, .. } => {
                Pid::external(ErlPid::new(node.atom().clone(), 0, 0, 0))
            }
        }
    }

    /// The registered name to place on distribution monitor frames.
    pub fn watched_name(&self) -> Option<&erly_symbols::Atom> {
        match self {
            Self::Pid(_) => None,
            Self::RemoteName { name, .. } => Some(name.atom()),
        }
    }
}

/// The wake condition a suspended fiber is parked on, stored on
/// [`Process::fiber_park`].
///
/// A fiber IS a `Process` whose entire execution is one `FiberFuture` in
/// `pending_trap`; it resumes by RE-POLLING that future, not by running
/// bytecode. So the scheduler's fiber poll wrap owns resolution: after a fiber
/// body yields a park `Desire`, the wrap records the matching `FiberPark` here,
/// and before the next poll checks whether the condition is satisfied --
/// resuming the coroutine (with the resolved payload) only then. Deadlines are
/// stored ABSOLUTE (monotonic ms), resolved from the relative `Desire` at park
/// time.
#[derive(Debug)]
pub enum FiberPark {
    /// The child body yielded behind its exact startup transaction. Only the
    /// owner-side generation-qualified Ready terminal may release this park.
    StartupWaiting,
    /// The exact startup terminal released the parked child. The next poll
    /// consumes this state once and enters the body past its startup fence.
    StartupReleased,
    /// `sleep`: resume once monotonic `now_ms` reaches `deadline_ms`.
    Sleep {
        /// Absolute monotonic-ms deadline to resume at.
        deadline_ms: u64,
    },
    /// `recv` (any message): resume with the HEAD-of-queue message
    /// (`Inbox::try_receive`, bare term), or time out once `deadline_ms` (if
    /// any) elapses.
    RecvAny {
        /// Absolute monotonic-ms timeout, or `None` for an `infinity` recv.
        deadline_ms: Option<u64>,
    },
    /// `recv_refs`: the watched-ref await. The legacy scan state retains the
    /// refs, watermark, deadline, and timer ref; the migration build requires
    /// the scheduler's destination-scoped continuation instead.
    RecvRefs,
    /// `call`: the gen_call reply await. Like
    /// [`RecvRefs`](Self::RecvRefs) the legacy scan watches `reply_ref` from
    /// wire-out, but the poll wrap interprets the matched term as a gen_call
    /// reply vs a monitor `DOWN` rather than delivering it bare: `reply_ref`
    /// (the correlation ref, both the reply tag AND the `DOWN` ref in OTP's
    /// local-infinity form) is how it tells the `{Ref, Reply}` reply from the
    /// `{'DOWN', Ref, ..}` failure.
    GenCall {
        /// The gen_call correlation ref: the reply tag and the monitor `DOWN`
        /// ref (equal in the local-infinity plain-ref From).
        reply_ref: DreamRef,
        /// The monitored server, retained without resolving a remote
        /// registered name to a fabricated pid so cleanup uses the same target
        /// as monitor setup.
        server: FiberCallTarget,
    },
    /// A transient BEAM process is running `whereis_name/1` for this fiber.
    /// The apply-result route owns the pending send or call continuation and
    /// publishes the fiber trap when the callback exits.
    ResolverPending {
        /// The transient runner, once the target has been resolved and spawned.
        runner: Option<Pid>,
    },
    /// A transient BEAM process is evaluating an MFA for this fiber.
    EvalPending {
        /// The transient runner, once the target has been resolved and spawned.
        runner: Option<Pid>,
        /// Absolute monotonic-ms deadline.
        deadline_ms: u64,
    },
    /// An effect that resolved scheduler-side while the fiber parked one slot:
    /// resume on the next poll with the carried outcome (`self_pid`, a
    /// completed `send`, or a `call` that could not even monitor its server).
    Deliver(FiberDeliver),
    /// `multi_call`: the poller's scatter/gather accumulator. The scatter wired
    /// out one gen_call per server and armed the reference wait for each one;
    /// each poll drains one more matched reply / `DOWN` off that await into
    /// `replies` / `failed`, re-arming on the shrinking `pending` set, until it
    /// is empty (or the shared deadline fires -- the remaining `pending` then all
    /// fail). Replies are held detached off-heap so they survive the multi-slot
    /// gather regardless of GC.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    MultiCall {
        /// Input servers in caller order. Repeated pids retain separate slots.
        servers: Vec<Pid>,
        /// Slots still awaited, by input index, correlation ref, and server.
        pending: Vec<(usize, DreamRef, Pid)>,
        /// Answered slots and their detached bare reply terms.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        replies: Vec<(usize, dreamvm_term::OffHeapTerm)>,
        /// Move-only answers awaiting destination installation.
        #[cfg(feature = "term-heap-kernel-migration")]
        replies: Vec<(usize, OwnedTerm)>,
        /// Slots whose server monitor produced an exact `DOWN` reason.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        server_down: Vec<(usize, dreamvm_term::OffHeapTerm)>,
        /// Move-only monitor reasons awaiting destination installation.
        #[cfg(feature = "term-heap-kernel-migration")]
        server_down: Vec<(usize, OwnedTerm)>,
        /// Slots whose destinations could not be routed by this runtime.
        unroutable: Vec<usize>,
        /// Slots still pending when the shared deadline elapsed.
        timed_out: Vec<usize>,
        /// Absolute monotonic-ms deadline shared by the whole gather, or `None`
        /// for `infinity`. Checked per poll (like [`RecvAny`](Self::RecvAny)); on
        /// expiry every still-`pending` server fails.
        deadline_abs: Option<u64>,
    },
}

/// The resolved outcome of a non-await fiber effect, carried by
/// [`FiberPark::Deliver`] across the one-slot park the ambient-channel effect
/// route costs. The scheduler maps each arm to the matching
/// `dreamvm_fiber::Resume` when it resumes the coroutine.
#[derive(Debug)]
pub enum FiberDeliver {
    /// A `send` completed (`Resume::EffectDone`).
    EffectDone,
    /// A resolver callback was unavailable or did not return a pid.
    EffectUnroutable,
    /// A lifecycle target was absent (`Resume::EffectNoProcess`).
    EffectNoProcess,
    /// The runtime cannot route a remote lifecycle effect.
    EffectRemoteUnsupported,
    /// A demonitor completed and reports whether it was active.
    Demonitored(bool),
    /// A timer was armed, carrying the reference the owner's wheel minted.
    TimerArmed(dreamvm_term::Ref),
    /// A timer read or cancel completed with its remaining milliseconds.
    TimerAccess(Option<u64>),
    /// Node monitoring was armed, with the subscribe-then-snapshot view.
    NodeSnapshot(Vec<erly_symbols::NodeName>),
    /// A crash-isolated eval returned normally.
    EvalReturn(
        #[cfg(not(feature = "term-heap-kernel-migration"))] dreamvm_term::OffHeapTerm,
        #[cfg(feature = "term-heap-kernel-migration")] OwnedTerm,
    ),
    /// A crash-isolated eval raised with its exception parts preserved.
    EvalRaised {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        /// Whether the runner raised an `error`, `exit`, or `throw`.
        class: dreamvm_error::Class,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        /// The detached exception reason.
        reason: dreamvm_term::OffHeapTerm,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        /// The detached captured stacktrace.
        stacktrace: dreamvm_term::OffHeapTerm,
        /// Exact canonical exception class.
        #[cfg(feature = "term-heap-kernel-migration")]
        class: dreamvm_error::Class,
        /// Exact canonical exception reason.
        #[cfg(feature = "term-heap-kernel-migration")]
        reason: OwnedTerm,
        /// Exact canonical stacktrace.
        #[cfg(feature = "term-heap-kernel-migration")]
        stacktrace: OwnedTerm,
    },
    /// The eval deadline elapsed and its runner was cancelled.
    EvalTimedOut,
    /// The eval transaction could not admit or start its BEAM runner.
    EvalUnavailable,
    /// A `self_pid` query resolved to this pid (`Resume::SelfPid`).
    SelfPid(Pid),
    /// A `call`'s server was not a monitorable local process
    /// (`Resume::CallFailed(noproc)`).
    CallNoProc,
    /// A `call` names a remote destination but this runtime cannot route it
    /// (`Resume::CallUnroutable`).
    CallUnroutable,
}

impl FiberDeliver {
    /// Compile-time ownership contract for scheduler-resolved fiber results.
    /// Arbitrary values are detached before entering this record.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::EffectDone
            | Self::EffectUnroutable
            | Self::EffectNoProcess
            | Self::EffectRemoteUnsupported
            | Self::EvalTimedOut
            | Self::EvalUnavailable
            | Self::CallNoProc
            | Self::CallUnroutable => {}
            Self::Demonitored(active) => {
                let _: &bool = active;
            }
            Self::TimerArmed(reference) => {
                let _: &DreamRef = reference;
            }
            Self::TimerAccess(remaining) => {
                let _: &Option<u64> = remaining;
            }
            Self::NodeSnapshot(nodes) => {
                let _: &Vec<erly_symbols::NodeName> = nodes;
            }
            Self::EvalReturn(value) => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &dreamvm_term::OffHeapTerm = value;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &OwnedTerm = value;
            }
            Self::EvalRaised {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                class,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                reason,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                stacktrace,
                #[cfg(feature = "term-heap-kernel-migration")]
                class,
                #[cfg(feature = "term-heap-kernel-migration")]
                reason,
                #[cfg(feature = "term-heap-kernel-migration")]
                stacktrace,
            } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &dreamvm_error::Class = class;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &dreamvm_term::OffHeapTerm = reason;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &dreamvm_term::OffHeapTerm = stacktrace;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &dreamvm_error::Class = class;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &OwnedTerm = reason;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &OwnedTerm = stacktrace;
            }
            Self::SelfPid(pid) => {
                let _: &Pid = pid;
            }
        }
    }
}

impl FiberPark {
    /// Compile-time ownership contract for every parked-fiber variant.
    /// Replies that may outlive a slot use one move-only detached owner.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::StartupWaiting | Self::StartupReleased => {}
            Self::Sleep { deadline_ms } => {
                let _: &u64 = deadline_ms;
            }
            Self::RecvAny { deadline_ms } => {
                let _: &Option<u64> = deadline_ms;
            }
            Self::RecvRefs => {}
            Self::GenCall { reply_ref, server } => {
                let _: &DreamRef = reply_ref;
                let _: &FiberCallTarget = server;
            }
            Self::ResolverPending { runner } => {
                let _: &Option<Pid> = runner;
            }
            Self::EvalPending {
                runner,
                deadline_ms,
            } => {
                let _: &Option<Pid> = runner;
                let _: &u64 = deadline_ms;
            }
            Self::Deliver(delivery) => {
                let _: &FiberDeliver = delivery;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::MultiCall {
                servers,
                pending,
                replies,
                server_down,
                unroutable,
                timed_out,
                deadline_abs,
            } => {
                let _: &Vec<Pid> = servers;
                let _: &Vec<(usize, DreamRef, Pid)> = pending;
                let _: &Vec<(usize, dreamvm_term::OffHeapTerm)> = replies;
                let _: &Vec<(usize, dreamvm_term::OffHeapTerm)> = server_down;
                let _: &Vec<usize> = unroutable;
                let _: &Vec<usize> = timed_out;
                let _: &Option<u64> = deadline_abs;
            }
        }
        let _: fn(&FiberCallTarget) = FiberCallTarget::assert_gc_field_contract;
        let _: fn(&FiberDeliver) = FiberDeliver::assert_gc_field_contract;
    }
}

// ---------------------------------------------------------------------------
// TrapFuture -- the per-process async-BIF completion slot
// ---------------------------------------------------------------------------

/// A BIF future parked on a process while its async work is in flight.
///
/// The trap's future lives on [`Process::pending_trap`]; the scheduler polls it
/// at slot entry (`resume_completed_traps`) using a no-op `Waker`.
///
/// The `Result<Term, Exception>` resolution lets an async BIF inject an
/// exception at resume, which a plain term channel could not express.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type TrapFuture = Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>;
#[cfg(feature = "term-heap-kernel-migration")]
pub use dreamvm_error::TrapFuture;

/// A `TrapFuture` wrapped so that it satisfies `Debug` bounds.
///
/// `TrapFuture` is a trait-object future; trait objects do not implement
/// `Debug`. `DebugFuture` wraps one and provides a trivial `Debug`
/// implementation so that types carrying an in-flight trap future (e.g.
/// `InterpError::Trapped`) can still derive `Debug`.
pub struct DebugFuture(pub TrapFuture);

impl std::fmt::Debug for DebugFuture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TrapFuture")
    }
}

// ---------------------------------------------------------------------------
// PendingApplyFun -- HO BIF continuation slot (#54)
// ---------------------------------------------------------------------------

/// A higher-order BIF continuation retained while its callback runs.
///
/// The interpreter owns this state across scheduler slots. On normal callback
/// return, the apply-fun sentinel handler pops it and invokes the higher-order
/// BIF's resume hook. Traps and yields use their ordinary process/interpreter
/// state; they do not need a second wait-reason mirror here.
///
/// Invariant: `execution` is set by `ProcessImpl::setup_closure_entry` at
/// BIF-dispatch time. `resume_ip` is the instruction following the HO BIF call
/// site (set by the scheduler from `InterpError::ApplyFunRequested`).
#[derive(Debug)]
pub struct PendingApplyFun {
    /// The HO BIF's typed iteration state. Produced by the BIF via
    /// `NativeOutcome::ApplyFunCall { cont, execution }`; consumed at
    /// `APPLY_FUN_RETURN_SENTINEL` pop.
    pub continuation: dreamvm_error::ApplyFunContinuation,
    /// How the callback enters its scheduler slot. Bytecode carries an entry
    /// IP; a resolved static native external fun carries its immutable registry
    /// handle until the interpreter marks it in flight.
    pub execution: dreamvm_error::ApplyFunExecution,
    /// The instruction pointer to resume at after the HO BIF finishes (the
    /// instruction following the HO BIF call site in the outer function).
    /// Set by the scheduler from `InterpError::ApplyFunRequested::resume_ip`.
    pub resume_ip: usize,
    /// Whether the higher-order call consumed its outer raise-site frame.
    /// This rootless fact remains stable across every callback iteration.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub omit_raise_site_frame: bool,
}

impl PendingApplyFun {
    /// Exact immutable count of slots visited by
    /// [`Self::visit_term_roots_mut`].
    ///
    /// # Panics
    ///
    /// Panics if the continuation's combined retained collections cannot be
    /// represented by a `usize`.
    pub fn term_root_count(&self) -> usize {
        let execution = match &self.execution {
            dreamvm_error::ApplyFunExecution::AdmissionPending { args, .. } => 1 + args.len(),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            dreamvm_error::ApplyFunExecution::ExternalMfaPending { args, .. }
            | dreamvm_error::ApplyFunExecution::ExternalAutoloadPending { args, .. } => {
                1 + args.len()
            }
            _ => 0,
        };
        self.continuation
            .term_root_count()
            .saturating_add(execution)
    }

    /// Visit every mutable collectable `Term` slot the parked HO-BIF
    /// continuation holds, so a copying GC can trace and rewrite them in
    /// place. A parked continuation outlives the slot that installed it; its
    /// accumulator and input-snapshot cons spines would be reclaimed by a
    /// collection between park and resume unless the trace reaches them here.
    /// OTP roots NIF/BIF trap state the same way (`erl_gc.c`
    /// `setup_rootset` -> `erts_setup_nif_export_rootset`).
    pub fn visit_term_roots_mut<'a>(
        &'a mut self,
        mut visit: impl FnMut(&'a mut dreamvm_term::Term),
    ) {
        self.continuation.visit_term_roots_mut(&mut visit);
        self.execution.visit_term_roots_mut(visit);
    }
}

/// One admitted introspection request at its target serve point.
///
/// The target retains this request until its owning scheduler can observe the
/// exact running, parked, or taskless holder. Under the selected heap, lexical
/// BIF completion publishes one stable resident signal whose prepared reply
/// defaults to `undefined`; admission saves the target's request-position
/// status, while lexical self-inspection instead preserves OTP's `running`
/// observation across the trap transport. Caller ingress alone completes the
/// typed wait. The default heap retains its existing local or raw
/// cross-scheduler request and reply-cell transport.
///
/// In both configurations this layer-6 holder keeps the request discoverable
/// until the layer-7 target service either prepares the complete result or
/// owner exit selects the dead-target fallback.
#[derive(Debug)]
pub struct PendingIntrospect {
    /// The process that gets the reply (the trapped requester). Carried for the
    /// N>1 reply-routing (mailbox `{req_ref, Result}` via `table.send`); unused
    /// on the N=1 fast path, where `reply` is the transport.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub requester: Pid,
    /// Correlates the reply to the requester's trapped `process_info` BIF (the
    /// N>1 mailbox `{req_ref, Result}` tag; the N=1 path resolves via `reply`).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub req_ref: dreamvm_term::Ref,
    /// Which snapshot keys to compute.
    pub items: dreamvm_resources::cross_sched::IntrospectItems,
    /// The on-scheduler-thread reply transport. The trapped requester holds a
    /// clone and polls it; the serve point fills it via `reply.deliver(result)`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub reply: dreamvm_resources::cross_sched::IntrospectReply,
    /// Allocation-complete selected caller reply retained by the target.
    ///
    /// The fence defaults to OTP's `undefined` dead-target result. Successful
    /// service replaces it with one move-only `DetachedTerm` immediately
    /// before publishing through the requester's transferable arrival route.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub reply: crate::PreparedResidentSignalDelivery,
    /// Target lifecycle class selected for the request snapshot.
    ///
    /// Scheduler service may temporarily run a waiting target under system
    /// authority. Retaining this scalar prevents that implementation state
    /// from changing OTP's request-for-other `status` result. A lexical self
    /// request instead installs `Running` before target ingress can observe
    /// the caller's transport-induced trap state.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub observed_status: Option<ProcessStatus>,
}

impl PendingIntrospect {
    /// Select the successful result and split its completion from the retained
    /// request source.
    ///
    /// The caller must restore every resident lease and producer lock before
    /// retiring `source` and attempting `reply`. This ordering makes a hostile
    /// resource destructor a contained postcommit incident, while the common
    /// terminal still attempts the already selected reply exactly once.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn select_result(
        self,
        result: dreamvm_term::DetachedTerm,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        crate::SelectedIntrospectSourceRetirement,
    ) {
        let Self {
            items,
            mut reply,
            observed_status: _,
        } = self;
        reply.select_introspect_result(result);
        crate::inbox::RetiredSelectedIntrospectRequest::new(reply, items).into_reply_and_source()
    }

    /// Split an unserved request's prepared default reply from its source.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn retire_default(
        self,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        crate::SelectedIntrospectSourceRetirement,
    ) {
        let Self {
            items,
            reply,
            observed_status: _,
        } = self;
        crate::inbox::RetiredSelectedIntrospectRequest::new(reply, items).into_reply_and_source()
    }

    /// Compile-time ownership contract for a parked introspection request.
    /// The reply cell's payload is detached by its owning transport type.
    fn assert_gc_field_contract(&self) {
        let Self {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            requester,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            req_ref,
            items,
            reply,
            #[cfg(feature = "term-heap-kernel-migration")]
            observed_status,
        } = self;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Pid = requester;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &DreamRef = req_ref;
        let _: &dreamvm_resources::cross_sched::IntrospectItems = items;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &dreamvm_resources::cross_sched::IntrospectReply = reply;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &crate::PreparedResidentSignalDelivery = reply;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<ProcessStatus> = observed_status;
        let _: fn(&dreamvm_resources::cross_sched::IntrospectItems) =
            dreamvm_resources::cross_sched::IntrospectItems::assert_detached_root_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&dreamvm_resources::cross_sched::IntrospectReply) =
            dreamvm_resources::cross_sched::IntrospectReply::assert_detached_root_contract;
    }
}

/// Strength requested for an explicit process collection.
///
/// Multiple requests can arrive before the scheduler reaches the collection
/// boundary. A major request dominates a minor hint so no caller is told its
/// full sweep completed after only a young-generation pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcRequest {
    /// Collect the young generation; the collector may still escalate.
    Minor,
    /// Collect both generations.
    Major,
}

impl GcRequest {
    /// Compile-time ownership contract for a pending collection request.
    pub(crate) fn assert_gc_field_contract(&self) {
        match self {
            Self::Minor | Self::Major => {}
        }
    }

    /// Merge two pending requests, preserving the stronger requirement.
    pub fn merge(self, other: Self) -> Self {
        if matches!(self, Self::Major) || matches!(other, Self::Major) {
            Self::Major
        } else {
            Self::Minor
        }
    }
}

/// Reply metadata held between a system-GC signal drain and the scheduler's
/// actual collection boundary.
#[derive(Debug)]
pub struct PendingSystemGc {
    /// Process that receives `{garbage_collect, RequestId, Result}`.
    pub requester: Pid,
    /// Opaque caller-provided correlation value, detached from process heaps.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub request_id: dreamvm_term::OffHeapTerm,
    /// Resident request identifier retained through collection completion.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub request_id: ResidentSignalRoot,
}

impl PendingSystemGc {
    /// Compile-time ownership contract for deferred system-GC reply metadata.
    fn assert_gc_field_contract(&self) {
        let Self {
            requester,
            request_id,
        } = self;
        let _: &Pid = requester;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &dreamvm_term::OffHeapTerm = request_id;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &ResidentSignalRoot = request_id;
    }
}

/// A system-task code check waiting for the target's live interpreter state.
#[derive(Debug)]
pub struct PendingSystemCodeCheck {
    /// Process that receives `{check_process_code, RequestId, Result}`.
    pub requester: Pid,
    /// Opaque caller-provided correlation value, detached from process heaps.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub request_id: dreamvm_term::OffHeapTerm,
    /// Resident request identifier retained through code-state inspection.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub request_id: ResidentSignalRoot,
    /// Module whose old generation is being checked.
    pub module: AtomIndex,
}

/// Rootless internal code check used by the selected purge coordinator.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub struct PendingInternalSystemCodeCheck {
    /// Canonical system-task semantics executed by the target owner.
    pub kind: SystemTaskKind,
    /// Allocation-complete caller-ingress completion retained through service.
    pub reply: crate::PreparedResidentSignalDelivery,
    /// Public CPC requests accepted before this request in the same FIFO.
    pub(crate) public_predecessors: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingInternalSystemCodeCheck {
    fn assert_gc_field_contract(&self) {
        let Self {
            kind,
            reply,
            public_predecessors,
        } = self;
        let _: &SystemTaskKind = kind;
        let _: &crate::PreparedResidentSignalDelivery = reply;
        let _: &usize = public_predecessors;
    }

    /// Number of public CPC requests that precede this internal request.
    #[must_use]
    #[doc(hidden)]
    pub fn public_predecessors(&self) -> usize {
        self.public_predecessors
    }
}

impl PendingSystemCodeCheck {
    /// Compile-time ownership contract for deferred code-check metadata.
    fn assert_gc_field_contract(&self) {
        let Self {
            requester,
            request_id,
            module,
        } = self;
        let _: &Pid = requester;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &dreamvm_term::OffHeapTerm = request_id;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &ResidentSignalRoot = request_id;
        let _: &AtomIndex = module;
    }
}

/// Immutable metadata for one accepted selected system task whose reply has
/// not yet been published.
///
/// The request identifier remains rooted in the target process. Scheduler
/// code may use this snapshot only to prepare a destination-owned reply and
/// must commit removal through the matching [`Process`] method afterwards.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedPendingSystemTask {
    /// Exact target-resident request identifier.
    pub request_id: dreamvm_term::ExecutionWord,
    /// Process that receives the result tuple.
    pub requester: Pid,
    /// Validated task kind and reply tag.
    pub kind: crate::SystemTaskKind,
}

/// The in-flight fan-out state of a `soft_purge` / `purge` orchestration (ADR
/// 0016 and `docs/design/observability/observability-o4-introspection.md`).
///
/// `soft_purge` / `purge` cannot answer "does any process hold a live frame in
/// the old instance of M?" synchronously: each candidate's live frames live in
/// its own layer-7 `ProcessImpl`, reachable only when that process runs its own
/// slot. So the purge BIF parks a `CheckProcessCode` request onto every
/// candidate (the per-process `is_CP` frame scan), traps, and lets each target
/// self-serve at its next slot. This struct is parked on the orchestrator's
/// `Process` and holds the per-candidate reply cells so the trapped BIF can read
/// the collected boolean verdicts when it resumes, then act (refuse / remove /
/// kill) with the scheduler context back in hand.
///
/// The DREAM analogue of OTP's purge fan-out: OTP's `erts_code_purger` schedules
/// an `ERTS_PSTT_CPC` system task on every process and collects the per-process
/// verdicts before deciding (`erts_code_purger.erl::check_proc_code/4`). DREAM
/// retains this state on the caller. Under the selected transport, the
/// scheduler defers trappable exits aimed at either a soft-scan waiter or a
/// hard-purge victim batch until its current barrier completes, then applies
/// them before the caller's next BEAM instruction. That gives the state the
/// same effective lifetime as OTP's independent purger process.
#[derive(Debug)]
pub struct PendingPurgeScan {
    /// The module being purged. Re-read on resume to drive the code-server
    /// mutation and kills.
    ///
    /// This is canonical atom identity rather than an atom-shaped `Term`.
    /// Purge state cannot retain a process-heap pointer in this slot, so the
    /// scheduler's GC inventory can omit it by type.
    pub module: AtomIndex,
    /// `true` for a hard `purge` (kills processes with live old frames); `false`
    /// for a `soft_purge` (refuses if any live old frame exists).
    pub is_hard: bool,
    /// Typed terminal consumer of this one purge lifecycle.
    pub purpose: PendingPurgePurpose,
    /// Whether an old generation existed when the scan was fanned out. Captured
    /// at fan-out time because the resume path removes the old generation before
    /// it can be re-observed; `erts_code_purger:purge/1`'s `WasOld` element
    /// reports it.
    pub had_old: bool,
    /// One `(pid, reply-cell)` per candidate process the scan was fanned out to.
    /// Each cell is filled with the target's detached boolean result. The
    /// trapped purge BIF resumes once every cell is filled and installs the
    /// verdicts in its exact destination heap.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub replies: Vec<(Pid, dreamvm_resources::cross_sched::IntrospectReply)>,
    /// Shared rootless selected wait handles for the exact candidate cohort.
    ///
    /// Clones observe one stable caller-ingress completion. The target request
    /// retains the sole prepared producer and publishes one Boolean verdict.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub replies: Vec<(Pid, dreamvm_resources::ProcessLivenessWait)>,
    /// Hard-purge victim lifecycle state after the frame scan has completed.
    ///
    /// `None` while CPC replies are still being collected and for soft purge.
    /// Hard purge fills this once, then retains the whole `PendingPurgeScan`
    /// while it sends and reaps bounded victim batches.
    #[doc(hidden)]
    pub completion: Option<PendingPurgeCompletion>,
}

impl PendingPurgeScan {
    /// Compile-time ownership contract for a parked purge fan-out.
    /// Reply cells carry only detached results.
    fn assert_gc_field_contract(&self) {
        let Self {
            module,
            is_hard,
            purpose,
            had_old,
            replies,
            completion,
        } = self;
        let _: &AtomIndex = module;
        let _: &bool = is_hard;
        let _: &PendingPurgePurpose = purpose;
        let _: &bool = had_old;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Vec<(Pid, dreamvm_resources::cross_sched::IntrospectReply)> = replies;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Vec<(Pid, dreamvm_resources::ProcessLivenessWait)> = replies;
        let _: &Option<PendingPurgeCompletion> = completion;
        let _: fn(&PendingPurgePurpose) = PendingPurgePurpose::assert_gc_field_contract;
        let _: fn(&PendingPurgeCompletion) = PendingPurgeCompletion::assert_gc_field_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&dreamvm_resources::cross_sched::IntrospectReply) =
            dreamvm_resources::cross_sched::IntrospectReply::assert_detached_root_contract;
    }
}

/// Internal hard-purge completion state retained by the trapped purger.
///
/// OTP's `erts_code_purger` keeps at most ten monitored kills outstanding. DREAM
/// mirrors that bound with `waiting` and `in_flight`; the latter is observed
/// through the VM-wide live set until every pid has been reaped.
#[derive(Debug)]
#[doc(hidden)]
pub struct PendingPurgeCompletion {
    /// Old-code holders not yet sent the untrappable kill signal.
    pub waiting: std::collections::VecDeque<Pid>,
    /// The current bounded batch whose lifecycle removal is still pending.
    pub in_flight: Vec<Pid>,
    /// Whether the purging process itself holds an old frame and must be killed
    /// only after sibling victims are complete.
    pub kill_self: bool,
    /// The hard-purge return bit, fixed from the CPC verdicts before lifecycle
    /// races can remove a victim naturally.
    pub did_kill: bool,
}

impl PendingPurgeCompletion {
    /// Compile-time ownership contract for hard-purge lifecycle state.
    fn assert_gc_field_contract(&self) {
        let Self {
            waiting,
            in_flight,
            kill_self,
            did_kill,
        } = self;
        let _: &VecDeque<Pid> = waiting;
        let _: &Vec<Pid> = in_flight;
        let _: &bool = kill_self;
        let _: &bool = did_kill;
    }
}

/// The result shape a purge orchestration must produce: a bare `boolean()` for
/// the `code:*` entry points, or the `{WasOld, DidKill}` 2-tuple for
/// `erts_code_purger:purge/1` (which `code_server::do_purge/1` calls directly
/// during a code-load to free the old generation before installing a new one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeReturnShape {
    /// `code:purge/1` / `code:soft_purge/1`: a single `true`/`false` atom.
    Boolean,
    /// `erts_code_purger:purge/1`: `{WasOld :: boolean(), DidKill :: boolean()}`.
    HardPurgeTuple,
}

/// Terminal consumer coupled to one parked purge scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingPurgePurpose {
    /// Return the ordinary purge BIF result to BEAM.
    Return(PurgeReturnShape),
    /// Continue one validated, lane-retained `code:load_binary/3` candidate.
    ResumeLoadBinary,
}

impl PendingPurgePurpose {
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Return(shape) => shape.assert_gc_field_contract(),
            Self::ResumeLoadBinary => {}
        }
    }
}

impl PurgeReturnShape {
    /// Compile-time ownership contract for purge result selection.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Boolean | Self::HardPurgeTuple => {}
        }
    }
}

/// A point-in-time snapshot of the layer-6 GC counters reported by
/// `process_info(Pid, garbage_collection_info)`.
///
/// OTP serves `garbage_collection_info` as an 11-key proplist computed in one
/// `erts_process_gc_info` pass. Five of the eleven keys
/// (`heap_block_size`, `old_heap_block_size`, `recent_size`, `old_heap_size`,
/// `heap_size`) read the [`ProcessHeap`]; one (`stack_size`) reads the
/// interpreter Y-stack; the remaining five are binary-vheap / message-buffer
/// counters DREAM does not separately track. Because one element (`stack_size`)
/// is only reachable from the target's own dispatch context, the whole key is
/// served through one owner-routed introspection snapshot for a consistent
/// point-in-time view. This struct carries the heap-derived values gathered at
/// the serve point, where the `Process` is in hand; the interpreter
/// threads `y_top` alongside for the `stack_size` element.
///
/// # Necessarily-approximate values (flagged, never silently wrong)
///
/// DREAM's `ProcessHeap` is a generational `Vec` model, not OTP's contiguous
/// word arena, so several OTP counters have no exact DREAM analogue. Each maps
/// to the closest DREAM analogue; the differential oracle pins the 11 keys and
/// their fixed order and integer types, not the allocator-dependent exact
/// counts. The approximations are:
///
/// - `mbuf_size` -> `0`: DREAM has no off-heap message-buffer (`MBUF`) chain.
/// - `recent_size` -> `young_len`: DREAM has no `HIGH_WATER` mark; the young
///   generation is the "recently allocated" set by construction.
///
/// The exact-analogue values: `heap_block_size` = young capacity,
/// `old_heap_block_size` = old capacity, `heap_size` = young length,
/// `old_heap_size` = old length, `stack_size` = `y_top` (threaded by the interp).
///
/// The binary virtual heap is a real, tracked budget: DREAM's binaries are
/// `Arc<[u8]>`-backed off-heap payload, and [`ProcessHeap`] accumulates the
/// retained size per OTP's `orig_size / sizeof(Eterm)` rule, splits it into a
/// young and a promoted generation, and collects on it. The four keys map
/// directly onto OTP's `erts_process_gc_info` values: `bin_vheap_size` <-
/// `MSO(p).overhead`, `bin_vheap_block_size` <- `p->bin_vheap_sz`,
/// `bin_old_vheap_size` <- `p->bin_old_vheap`, `bin_old_vheap_block_size` <-
/// `p->bin_old_vheap_sz`.
/// The all-zero [`Default`] is the "no such process" reading used by callers
/// that look the process up after it may already have exited; it is never a
/// stand-in for counters that were not gathered.
#[derive(Debug, Clone, Copy, Default)]
pub struct GcInfoSnapshot {
    /// Old-generation capacity (OTP `OLD_Hend - OLD_HEAP`): `heap.old_limit()`.
    pub old_heap_block_size: usize,
    /// Young-generation capacity (OTP `HEAP_SIZE`): `heap.young_limit()`.
    pub heap_block_size: usize,
    /// Recently-allocated word count (OTP `HIGH_WATER - HEAP_START`); DREAM has
    /// no high-water mark, so the young-generation length is the analogue.
    pub recent_size: usize,
    /// Old-generation live word count (OTP `OLD_HTOP - OLD_HEAP`):
    /// `heap.old_len()`.
    pub old_heap_size: usize,
    /// Young-generation live word count (OTP `HEAP_TOP - HEAP_START`):
    /// `heap.young_len()`.
    pub heap_size: usize,
    /// Young off-heap binary payload in BEAM words (OTP `MSO(p).overhead`):
    /// `heap.bin_vheap()`.
    pub bin_vheap_size: usize,
    /// Young binary virtual-heap limit (OTP `p->bin_vheap_sz`):
    /// `heap.bin_vheap_size()`. This is the current block size, not the
    /// configured `min_bin_vheap_size` floor.
    pub bin_vheap_block_size: usize,
    /// Promoted off-heap binary payload (OTP `p->bin_old_vheap`):
    /// `heap.bin_old_vheap()`.
    pub bin_old_vheap_size: usize,
    /// Promoted binary virtual-heap limit (OTP `p->bin_old_vheap_sz`):
    /// `heap.bin_old_vheap_size()`.
    pub bin_old_vheap_block_size: usize,
}

impl GcInfoSnapshot {
    fn from_heap(heap: &ProcessHeap) -> Self {
        Self::from_gc(heap.observation())
    }

    fn from_gc(heap: dreamvm_gc::ProcessHeapObservation) -> Self {
        Self {
            old_heap_block_size: heap.old_limit,
            heap_block_size: heap.young_limit,
            recent_size: heap.young_len,
            old_heap_size: heap.old_len,
            heap_size: heap.young_len,
            bin_vheap_size: heap.bin_vheap,
            bin_vheap_block_size: heap.bin_vheap_size,
            bin_old_vheap_size: heap.bin_old_vheap,
            bin_old_vheap_block_size: heap.bin_old_vheap_size,
        }
    }
}

/// Owned scalar observation of one physical process heap.
///
/// Resident callbacks may carry this value beside a borrowed nonheap process
/// record. It contains no heap, owner, region, root, or word capability.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct ProcessHeapObservation {
    pub heap_size: usize,
    pub total_heap_size: usize,
    pub live_words: usize,
    pub heap_bytes: usize,
    pub minor_gcs: u16,
    pub fullsweep_after: u16,
    /// Process-owned floor for both binary virtual-heap limits.
    pub min_bin_vheap_size: usize,
    pub gc_info: GcInfoSnapshot,
}

/// Scalar and identity-only process-control snapshot for selected process_info.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
#[doc(hidden)]
pub struct SelectedProcessInfoSnapshot {
    pub pid: Pid,
    pub sensitive: bool,
    pub links: Vec<Pid>,
    pub monitors: Vec<OutgoingMonitorTarget>,
    pub port_monitors: Vec<PortMonitorOut>,
    pub priority: ProcessPriority,
    pub trap_exit: bool,
    pub status: SelectedProcessInfoStatus,
    pub message_queue_len: usize,
    pub heap_size: usize,
    pub total_heap_size: usize,
    pub reductions: u64,
    pub memory_bytes: usize,
    pub minor_gcs: u16,
    pub fullsweep_after: u16,
    pub min_heap_size: usize,
    pub min_bin_vheap_size: usize,
    pub max_heap_size: Option<usize>,
    pub max_heap_size_kill: bool,
    pub max_heap_size_error_logger: bool,
    pub max_heap_size_include_shared_binaries: bool,
    pub error_handler: Option<AtomIndex>,
    pub initial_call: Option<(AtomIndex, AtomIndex, u32)>,
    pub monitored_by: Vec<Pid>,
    pub save_calls_enabled: bool,
    pub last_calls: Vec<(AtomIndex, AtomIndex, u32)>,
    pub group_leader: Option<Pid>,
    pub trace_flags: u32,
    pub min_bin_vheap_current: usize,
    pub message_queue_data_off_heap: bool,
    pub parent: Option<Pid>,
    pub async_dist: bool,
    pub gc_info: GcInfoSnapshot,
}

/// Target-local selected sequential-trace snapshot with one pinned label.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SelectedProcessInfoSeqTraceSnapshot {
    pub label_pin: usize,
    pub flags: i64,
    pub serial: i64,
    pub sender: Pid,
    pub last_count: i64,
}

/// One-shot publication partition for a taskless introspection source.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedTasklessIntrospectSourcePartition<'slot> {
    slot: &'slot mut ExecutionWord,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedTasklessIntrospectSourcePartition<'_> {
    /// Publish one opaque imported value into the pre-counted holder.
    pub fn publish(self, built: dreamvm_gc::ProcessBuiltTerm) {
        built.publish_into(self.slot);
    }
}

/// Stable OTP-visible lifecycle class captured without cloning exit reasons.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedProcessInfoStatus {
    Runnable,
    Running,
    Waiting,
    Suspended,
    Exiting,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedProcessInfoStatus {
    fn from_process_status(status: &ProcessStatus) -> Self {
        match status {
            ProcessStatus::Created | ProcessStatus::Runnable => Self::Runnable,
            ProcessStatus::Running => Self::Running,
            ProcessStatus::Waiting | ProcessStatus::TrapWaiting | ProcessStatus::Hibernated => {
                Self::Waiting
            }
            ProcessStatus::Suspended => Self::Suspended,
            ProcessStatus::Exiting(_) | ProcessStatus::Exited => Self::Exiting,
        }
    }
}

impl ProcessHeapObservation {
    #[doc(hidden)]
    pub fn from_heap(heap: &ProcessHeap) -> Self {
        Self::from_gc(heap.observation())
    }

    /// Project the GC-owned scalar census into process observability fields.
    #[doc(hidden)]
    pub fn from_gc(heap: dreamvm_gc::ProcessHeapObservation) -> Self {
        const WORD_BYTES: usize = 8;
        let heap_size = heap.young_limit;
        let total_heap_size = heap_size + heap.old_limit;
        Self {
            heap_size,
            total_heap_size,
            live_words: heap.young_len + heap.old_len,
            heap_bytes: total_heap_size * WORD_BYTES,
            minor_gcs: heap.minor_gcs,
            fullsweep_after: heap.max_minor_gcs,
            min_bin_vheap_size: heap.min_bin_vheap_size,
            gc_info: GcInfoSnapshot {
                old_heap_block_size: heap.old_limit,
                heap_block_size: heap.young_limit,
                recent_size: heap.young_len,
                old_heap_size: heap.old_len,
                heap_size: heap.young_len,
                bin_vheap_size: heap.bin_vheap,
                bin_vheap_block_size: heap.bin_vheap_size,
                bin_old_vheap_size: heap.bin_old_vheap,
                bin_old_vheap_block_size: heap.bin_old_vheap_size,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// ProcessStatus
// ---------------------------------------------------------------------------

/// The current lifecycle state of a DREAM process.
///
/// Corresponds to BEAM's `erts_proc_lock_t` state flags and the higher-level
/// lifecycle states visible in `process_info/1`.
///
/// OTP reference: `erl_process.h` -- `ERTS_PSFLG_*` flags (e.g.
/// `ERTS_PSFLG_RUN_Q_MASK`, `ERTS_PSFLG_EXITING`, `ERTS_PSFLG_FREE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessStatus {
    /// Created but not yet enqueued on a scheduler run queue.
    Created,
    /// Enqueued and waiting to run.
    Runnable,
    /// Currently executing on a scheduler thread.
    Running,
    /// Suspended in a `receive` expression awaiting a matching message.
    ///
    /// A message, signal, or monitor-DOWN arriving for a `Waiting` process
    /// re-enqueues it (Waiting -> Runnable): it re-checks its mailbox at the
    /// `LoopRec` boundary on resume.
    Waiting,
    /// Suspended on a blocking-I/O BIF trap (K1): `gen_tcp`/`ssl`
    /// accept/recv/send/connect spawned a tokio driver task and parked the
    /// caller. Distinct from [`Self::Waiting`] because it has the OPPOSITE
    /// wakeup semantics: the process's IP is already advanced past the BIF call
    /// and `X[0]` holds a placeholder, so it must NOT be woken by a message,
    /// signal, or monitor-DOWN -- only `Scheduler::resume_completed_traps` (when
    /// the driver task finishes) writes the real result into `X[0]` and
    /// transitions it Runnable. The wake paths all gate on
    /// [`Process::wake_eligible`] (false for a plain trap, since
    /// `trap_wants_mailbox` is unset), so they skip this state structurally;
    /// an arriving message/DOWN is still DELIVERED
    /// to the mailbox (the process sees it at its next `receive` after resume),
    /// only the premature wake is suppressed. An abnormal exit/kill still
    /// terminates a trap-parked process (the kill path sets `Exiting`
    /// unconditionally), and exit cleanup cancels the dangling trap.
    TrapWaiting,
    /// Suspended via `erlang:hibernate/3`. Heap is at minimum footprint;
    /// process wakes when a message matching the MFA arrives.
    Hibernated,
    /// Explicitly suspended via `erlang:suspend_process/1,2`.
    ///
    /// A `Suspended` process is removed from the run queue and stays off it
    /// until every process suspending it has resumed it (see the cold state's
    /// `suspenders` map). Unlike `Waiting` (which is woken by messages),
    /// a `Suspended` process does NOT respond to incoming messages or signals
    /// by transitioning to `Runnable`. Messages still accumulate in the
    /// mailbox; they are seen on resume.
    ///
    /// The per-suspender nested suspend counts live in
    /// `ProcessRareState::suspenders`; this status is the run-state projection of
    /// "total suspend count > 0". OTP keeps these as a separate
    /// `ERTS_PSFLG_SUSPENDED` flag layered over the run state plus a suspend
    /// monitor per suspender; DREAM folds `Created`, `Runnable`, `Running`, and
    /// plain receive `Waiting` into this single status while the count map
    /// carries the per-suspender accounting. `TrapWaiting` and `Hibernated`
    /// retain their distinct continuation protocols.
    ///
    /// OTP: `erts_internal_suspend_process_2` / `resume_process_1` and the
    /// `ERTS_PSFLG_SUSPENDED` flag.
    Suspended,
    /// Exit has been initiated; cleanup (link/monitor notification) in progress.
    Exiting(ExitStatusReason),
    /// Cleanup complete; PID slot released.
    Exited,
}

impl ProcessStatus {
    /// Compile-time ownership contract for process lifecycle status.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Created
            | Self::Runnable
            | Self::Running
            | Self::Waiting
            | Self::TrapWaiting
            | Self::Hibernated
            | Self::Suspended
            | Self::Exited => {}
            Self::Exiting(reason) => {
                let _: &ExitStatusReason = reason;
            }
        }
        let _: fn(&ExitStatusReason) = ExitStatusReason::assert_gc_field_contract;
    }
}

/// The DREAM-honest lowercase atom name for a [`ProcessStatus`], used by the
/// typed introspection twin. The standalone ProcessTable reference backend
/// exposes it through [`super::ProcessTable::process_summary`]. This is a
/// DREAM-native surface (not the OTP-diffed `process_info(P, status)` BIF), so
/// it names DREAM's real internal states rather than folding them onto the
/// coarser OTP status set.
pub fn process_status_atom_name(status: &ProcessStatus) -> &'static str {
    match status {
        ProcessStatus::Created => "created",
        ProcessStatus::Runnable => "runnable",
        ProcessStatus::Running => "running",
        ProcessStatus::Waiting => "waiting",
        ProcessStatus::TrapWaiting => "trap_waiting",
        ProcessStatus::Hibernated => "hibernated",
        ProcessStatus::Suspended => "suspended",
        ProcessStatus::Exiting(_) => "exiting",
        ProcessStatus::Exited => "exited",
    }
}

/// The reason carried in `ProcessStatus::Exiting`.
///
/// Separate from `ExitReason` (the public API type) to keep the status
/// enum lightweight (no `Term` clone in the common `Runnable` / `Running`
/// variants).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitStatusReason {
    /// `true` if the reason is `normal`; `false` for any abnormal exit.
    pub is_normal: bool,
}

impl ExitStatusReason {
    /// Compile-time ownership contract for a lifecycle exit marker.
    fn assert_gc_field_contract(&self) {
        let Self { is_normal } = self;
        let _: &bool = is_normal;
    }
}

// ---------------------------------------------------------------------------
// MonitorNodesOpts
// ---------------------------------------------------------------------------

/// The option set of a single `net_kernel:monitor_nodes/{1,2}` subscription.
///
/// OTP tracks each `monitor_nodes` subscription independently: every
/// `process_flag({monitor_nodes, MapOpts}, true)` call inserts a nodes-monitor
/// keyed by the normalised option bitmask, and `send_nodes_mon_msgs` emits ONE
/// message per live subscription. A process that
/// holds two subscriptions with different option maps therefore receives two
/// DISTINCT Info shapes on a single nodeup/nodedown; the counter model that
/// preceded this type could not represent that (it only knew aggregate counts,
/// so it could not tell `#{connection_id => true}` + `#{node_type => all}` apart
/// from one subscription carrying both keys).
///
/// Empirically pinned against OTP 29.0.5:
///   * two subscriptions with the *same* opts -> two messages (one per call);
///   * `monitor_nodes(false, Opts)` removes exactly one matching subscription;
///   * delivery order follows subscription order within a process.
///
/// This mirrors the emulator's `ERTS_NODES_MON_OPT_*` bitmask exactly. OTP gates
/// the message shape on `!opts` (`send_nodes_mon_msgs`): when the whole
/// bitmask is zero the message is the bare 2-tuple `{nodeup|nodedown, Node}`;
/// otherwise it is the 3-tuple `{..., Info}`. Crucially, the `INFO_MAP` bit
/// counts toward "non-zero", so an EMPTY map subscription
/// (`monitor_nodes(true, #{})`) yields `{nodeup, Node, #{}}` (3-tuple, empty
/// map) while an EMPTY list subscription (`monitor_nodes(true, [])`, which
/// net_kernel normalises to `#{list => true}`, a marker that only clears
/// `INFO_MAP` and sets no opts bit) collapses to opts=0 and yields the bare
/// 2-tuple. This is verified differentially against OTP 29.0.5.
///
/// `info_map` is the `INFO_MAP` bit (flat-map Info vs legacy proplist Info).
/// When `info_map` is clear and any other key is set, Info is a proplist.
///
/// OTP: `erts_monitor_nodes` (option parse, the `ERTS_NODES_MON_OPT_*` bits) and
/// `send_nodes_mon_msgs` (per-subscription emit, the `!opts` 2-tuple test).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MonitorNodesOpts {
    /// `ERTS_NODES_MON_OPT_INFO_MAP`. Set => flat-map Info `#{...}`; clear (with
    /// some other bit set) => legacy proplist Info `[{...}, ...]`. A subscription
    /// with `info_map` set but no other bit still emits a 3-tuple with an empty
    /// map `#{}`; OTP's `!opts` test treats `INFO_MAP` as non-zero.
    pub info_map: bool,
    /// `ERTS_NODES_MON_OPT_CONN_ID` (`connection_id => true`): include the
    /// `connection_id` association.
    pub conn_id: bool,
    /// The `node_type => visible|hidden|all` selection, one of the
    /// `ERTS_NODES_MON_OPT_TYPE_*` bit combinations. Drives BOTH the
    /// per-event delivery filter (a `Visible` subscriber must not see a hidden
    /// node up/down, and vice versa) AND whether the `node_type` association is
    /// included in the Info term (`None` => omit the key).
    ///
    /// OTP: `send_nodes_mon_msgs` (the per-subscription `type` filter) and
    /// `erts_monitor_nodes` option parse (`am_visible|am_hidden|am_all`).
    pub node_type: NodeTypeOpt,
    /// `ERTS_NODES_MON_OPT_DOWN_REASON` (`nodedown_reason => true`): include
    /// `{nodedown_reason, Reason}` on nodedown only.
    pub reason: bool,
}

/// The `node_type` selection of a `monitor_nodes` subscription.
///
/// Mirrors OTP's `ERTS_NODES_MON_OPT_TYPE_VISIBLE` / `_HIDDEN` bit pair:
/// `Visible` = visible only, `Hidden` = hidden only, `All` = both, and `None`
/// = no `node_type` option at all (which OTP treats as visible-only for the
/// delivery filter but omits the `node_type` key from the Info term).
///
/// OTP: the `ERTS_NODES_MON_OPT_TYPE_*` bit definitions, the per-subscription
/// type filter, and the reported `type` atom in `send_nodes_mon_msgs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeTypeOpt {
    /// No `node_type` option. OTP delivers to this subscription only for
    /// VISIBLE nodes (the `if (!opts) { if (type != am_visible) continue; }`
    /// and `am_visible` default arms), and omits the `node_type` Info key.
    #[default]
    None,
    /// `node_type => visible`: visible nodes only; Info key `visible`.
    Visible,
    /// `node_type => hidden`: hidden nodes only; Info key `hidden`.
    Hidden,
    /// `node_type => all`: both visible and hidden; Info key carries the
    /// node's actual type.
    All,
}

impl NodeTypeOpt {
    /// Compile-time ownership contract for the scalar node filter.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::None | Self::Visible | Self::Hidden | Self::All => {}
        }
    }

    /// Whether this subscription's `node_type` filter admits an event for a
    /// node of the given visibility (`is_hidden`). Mirrors OTP's
    /// `send_nodes_mon_msgs` per-subscription type switch.
    ///
    /// OTP: the `send_nodes_mon_msgs` per-subscription type filter.
    pub fn admits(self, is_hidden: bool) -> bool {
        match self {
            // No option -> visible nodes only (the `if (!opts)` arm requires
            // `type == am_visible`; the `am_visible` switch arm with no TYPES
            // bit set falls through to deliver).
            NodeTypeOpt::None | NodeTypeOpt::Visible => !is_hidden,
            NodeTypeOpt::Hidden => is_hidden,
            NodeTypeOpt::All => true,
        }
    }

    /// Whether the `node_type` association is included in the Info term. OTP
    /// includes it iff a `TYPE_VISIBLE | TYPE_HIDDEN` bit is set, i.e. any
    /// explicit `node_type` option (`visible`/`hidden`/`all`).
    pub fn include_key(self) -> bool {
        !matches!(self, NodeTypeOpt::None)
    }
}

impl MonitorNodesOpts {
    /// Compile-time ownership contract for a node-monitor subscription.
    fn assert_gc_field_contract(&self) {
        let Self {
            info_map,
            conn_id,
            node_type,
            reason,
        } = self;
        let _: &bool = info_map;
        let _: &bool = conn_id;
        let _: &NodeTypeOpt = node_type;
        let _: &bool = reason;
        let _: fn(&NodeTypeOpt) = NodeTypeOpt::assert_gc_field_contract;
    }

    /// The bare `monitor_nodes(true)` / `monitor_nodes(true, [])` subscription:
    /// the whole opts bitmask is zero, so the message is the 2-tuple
    /// `{nodeup|nodedown, Node}` with no Info.
    pub const BARE: Self = Self {
        info_map: false,
        conn_id: false,
        node_type: NodeTypeOpt::None,
        reason: false,
    };

    /// The subscription the native `Env::monitor_nodes` verb installs:
    /// the legacy proplist Info form with every association visible
    /// (`connection_id` + `node_type` for both visible and hidden peers +
    /// `nodedown_reason`), so a native subscriber's `Delivery::NodeUp` /
    /// `NodeDown` carries a fully-populated `NodeInfo`. Proplist (not map) form
    /// because the native classifier decodes either but the proplist is the
    /// legacy default; `node_type: All` so hidden nodes are also delivered.
    pub const NATIVE_FULL: Self = Self {
        info_map: false,
        conn_id: true,
        node_type: NodeTypeOpt::All,
        reason: true,
    };

    /// True when the whole opts bitmask is zero, OTP's `!opts` test that
    /// selects the bare 2-tuple `{nodeup|nodedown, Node}` shape.
    ///
    /// OTP: the `send_nodes_mon_msgs` `if (!opts)` test.
    pub fn is_bare(&self) -> bool {
        !self.info_map && !self.conn_id && self.node_type == NodeTypeOpt::None && !self.reason
    }
}

// ---------------------------------------------------------------------------
// ProcessFlags
// ---------------------------------------------------------------------------

/// Per-process behavioural flags.
///
/// Set by `process_flag/2`. `priority` drives the scheduler's four-level
/// resident run lanes.
#[derive(Debug)]
#[cfg_attr(
    not(feature = "term-heap-kernel-migration"),
    derive(Clone, PartialEq, Eq)
)]
pub struct ProcessFlags {
    /// Whether this process traps exit signals as messages.
    ///
    /// When `true`, exit signals from linked processes arrive in the mailbox
    /// as `{'EXIT', From, Reason}` tuples instead of killing the process.
    /// Normal exits (`reason = normal`) always deliver a message when
    /// `trap_exit = true`.
    ///
    /// OTP: `F_TRAP_EXIT` (`1 << 22`).
    pub trap_exit: bool,

    /// Minimum heap size in term slots (BEAM `min_heap_size` process flag).
    ///
    /// This sets the initial heap capacity. In the selected composition it is
    /// also an input to ordinary minor and full-sweep sizing, so a later
    /// collection does not shrink below the rounded process-local floor.
    /// Hibernate retains OTP's separate compaction rule and may shrink below
    /// this value.
    pub min_heap_size: usize,

    /// Process priority (`low | normal | high | max`).
    ///
    /// Honored by the scheduler: the resident store reads this field at each
    /// enqueue to select a lane, with strict `Max`/`High` plus the BEAM 1:8
    /// `Normal`/`Low` fairness ratio. A change via
    /// `process_flag(priority, P)` takes effect at the process's next
    /// scheduling decision, matching OTP `erts_set_process_priority`.
    pub priority: ProcessPriority,

    /// `process_flag(async_dist, Bool)` per-process flag (OTP 26+).
    ///
    /// APPLIED: when set, a distributed send over a busy (`+zdbbl`-crossed)
    /// connection does NOT suspend the sender. OTP sets `ctx->ignore_busy` for a
    /// process with `F_ASYNC_DIST`, skipping the busy-port suspend. DREAM
    /// honors it at the resident owner's busy-dist-port park seam: an
    /// `async_dist` sender is never parked off the run lanes. The standalone
    /// reference backend exposes the same rule through
    /// [`crate::ProcessTable::suspend_on_dist_port`].
    ///
    /// OTP: `F_ASYNC_DIST` (`1 << 28`) and the `process_flag_2`
    /// `am_async_dist` arm.
    pub async_dist: bool,

    /// `process_flag(sensitive, Bool)` per-process flag.
    ///
    /// APPLIED (not merely stored): a sensitive process emits no trace events
    /// and its `process_info` payload reads are scrubbed, matching OTP.
    /// - Tracing: [`ProcessFlags::effective_trace_flags`] masks the summed trace
    ///   flags to zero at every emission gate (send / receive / call / spawn /
    ///   exit / gc / `set_on_spawn` inheritance), mirroring OTP collapsing
    ///   `all_trace_flags` to `F_SENSITIVE`.
    /// - `process_info(P, messages)` -> `{messages, []}`;
    ///   `process_info(P, dictionary)` -> `{dictionary, []}`;
    ///   `process_info(P, {dictionary, Key})` -> `undefined`
    ///   (the `ERTS_IS_PROC_SENSITIVE` guards). `mq_len` is not scrubbed.
    ///   Crashdumps carry no message/stack/dictionary payloads in DREAM, so
    ///   OTP's crashdump payload-scrub has no DREAM analogue to apply.
    ///
    /// OTP: `F_SENSITIVE` and the `process_flag_2` `am_sensitive` arm.
    pub sensitive: bool,

    /// Subscription counter for the `monitor_nodes` per-process flag
    /// (`process_flag(monitor_nodes, true | false)`, the legacy per-process
    /// node-monitor surface that `net_kernel:monitor_nodes/{1,2}` wraps). OTP
    /// stores this on the process control block as `MONITOR_NODES(c_p)`;
    /// `process_flag` returns the PRIOR count as an integer, which
    /// `net_kernel:monitor_nodes/1`'s guard `case ... of N when
    /// is_integer(N) -> ok end` relies on. `true` increments, `false`
    /// decrements (saturating at 0). Reading back returns the value that was
    /// current *before* the increment / decrement, matching OTP's prior-value
    /// semantics.
    ///
    /// OTP: the `process_flag_2` `am_monitor_nodes` arm and `MONITOR_NODES`.
    /// The live `net_kernel:monitor_nodes/{1,2}` subscription option sets held
    /// by this process.
    ///
    /// OTP keeps one monitor and delivery shape per distinct normalized option
    /// set. Re-enabling the same set increments its refcount without adding a
    /// second fanout delivery. Different sets remain distinct, so two option
    /// maps can produce two different Info shapes on one nodeup/nodedown event.
    ///
    /// The default composition retains the legacy ordered-multiset model:
    /// subscribe pushes and unsubscribe removes the first matching entry. The
    /// selected composition instead keeps one delivery row per normalized
    /// option set and stores repeated-enable count in
    /// `monitor_nodes_refcounts`; disabling removes that unique row and returns
    /// its exact prior count. Distinct option sets still produce distinct event
    /// shapes in both compositions.
    ///
    /// `process_flag(monitor_nodes, _)` returns the PRIOR subscription count as
    /// an integer (the count `net_kernel:monitor_nodes/1`'s `is_integer(N)`
    /// guard requires). Default derives it from this vector. Selected reads the
    /// matching normalized-option refcount instead of total vector length.
    ///
    /// OTP: `erts_monitor_nodes` (per-subscription tree) and
    /// `send_nodes_mon_msgs` (per-subscription emit); the `process_flag_2`
    /// `am_monitor_nodes` arm (prior-count return).
    pub monitor_nodes: Vec<MonitorNodesOpts>,

    /// Selected `process_flag/2` refcounts for each normalized node-monitor
    /// option set. The delivery vector above retains one entry per option set;
    /// this scalar side table preserves OTP's repeated-enable return values.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub monitor_nodes_refcounts: Vec<(MonitorNodesOpts, usize)>,

    /// The kernel-event sources this process has opted into.
    ///
    /// One bit per source (OS signals / node topology / pg membership), set by
    /// the native `Env` verbs (`trap_signal` / `monitor_nodes` / `pg_monitor`).
    /// The native receive machinery reads it to decide whether a kernel wire
    /// shape classifies as a [`dreamvm_bif_traits::KernelMask`]-gated
    /// `Delivery` arm or falls through to the ordinary open-world path --
    /// nothing arrives unrequested (`docs/reference/rust-sdk/messaging.md`).
    ///
    /// Distinct from `monitor_nodes` above: that vec carries the OTP
    /// per-subscription Info-shape options the fan-out replays; this mask is the
    /// native-side "is the NODES source armed at all" bit the classifier reads.
    pub kernel_mask: KernelMask,

    /// Per-process trace flags set by `erlang:trace/3`.
    ///
    /// Tracks which trace event classes are active for this process.
    /// When non-zero, the tracer field below holds the tracer PID.
    ///
    /// OTP: the `F_TRACE_*` flag constants. DREAM uses a plain u32 bitmask
    /// mirroring OTP's layout.
    pub trace_flags: u32,

    /// The tracer PID receiving trace events for this process.
    ///
    /// `None` when `trace_flags == 0` or when no tracer was supplied.
    /// When `None` and trace_flags is non-zero, the calling process
    /// (the one that issued `erlang:trace/3`) acts as the tracer
    /// (OTP's "no tracer specified, use caller" rule).
    ///
    /// OTP: `ErtsTracer` on the process PCB.
    pub tracer: Option<Pid>,

    /// `process_flag(error_handler, Module)`: the module to call when an
    /// undefined function is invoked on this process.
    ///
    /// Default: `error_handler` (the OTP stdlib module `error_handler.erl`,
    /// which loads the missing module and retries, or raises `undef`).
    /// Elixir's compiler sets this to `Kernel.ErrorHandler` on each process
    /// that uses the `Code.ensure_loaded` + retrying load pattern.
    ///
    /// When an external call (`CallExt` / `CallExtOnly`) fails to resolve
    /// (the module is not loaded or the function is not exported), the
    /// interpreter falls back to `ErrorHandler:undefined_function/3` with
    /// the original `{Module, Function, Args}`. If `error_handler` is the
    /// atom `error_handler` (the default), the fallback is the OTP
    /// stdlib's `error_handler:undefined_function/3`.
    ///
    /// `None` means "use the default `error_handler` module".
    ///
    /// OTP: set by the `process_flag_2` `am_error_handler` arm.
    pub error_handler: Option<AtomIndex>,

    /// `process_flag(max_heap_size, Size)`: maximum total heap in words.
    ///
    /// When the GC determines that the total live heap (young + old) after
    /// collection exceeds this limit, it kills the process with reason
    /// `{max_heap_size, #{size => Limit, kill => true, error_logger => true}}`.
    ///
    /// `None` means "no limit" (default).
    ///
    /// OTP: `max_heap_size` on the process control block, enforced by
    /// `need_fullsweep` and `erts_garbage_collect`. BEAM's `process_flag/2`
    /// `am_max_heap_size` arm parses the value as either an integer or a map
    /// `#{ size => N, kill => bool, error_logger => bool }`. DREAM accepts the
    /// integer form; the map form is deferred (no consumer).
    pub max_heap_size: Option<usize>,

    /// Whether to kill the process when `max_heap_size` is exceeded.
    ///
    /// OTP: the `kill` key in the `max_heap_size` map option, stored in the
    /// `MAX_HEAP_SIZE_KILL` flag. When false, the GC logs a warning (if
    /// `error_logger` is set) but does not kill. Default: true (kill on
    /// exceed).
    ///
    /// OTP: `MAX_HEAP_SIZE_KILL` and `reached_max_heap_size`.
    pub max_heap_size_kill: bool,

    /// Whether to emit an error-logger message when `max_heap_size` is exceeded.
    ///
    /// OTP: the `error_logger` key in the `max_heap_size` map option, stored in
    /// the `MAX_HEAP_SIZE_LOG` bit. When true, a `heap_size_limit_reached`
    /// diagnostic is logged regardless of whether the process is also killed.
    /// Default: true (log on exceed).
    ///
    /// OTP: `MAX_HEAP_SIZE_LOG` and the `reached_max_heap_size`
    /// `MAX_HEAP_SIZE_LOG` branch.
    pub max_heap_size_error_logger: bool,

    /// Whether shared off-heap binaries participate in the maximum-heap
    /// policy. The selected scheduler charges both young and old binary virtual
    /// heap usage when this bit is set, matching OTP's opt-in accounting.
    pub max_heap_size_include_shared_binaries: bool,

    /// `process_flag(fullsweep_after, N)`: major GC after N minor GCs.
    ///
    /// Wired to `ProcessHeap::set_max_minor_gcs(N as u16)` so the GC crate
    /// auto-escalates to a major (full-sweep) collection after exactly N
    /// minor collections. Setting N=0 makes every collection a full sweep.
    ///
    /// `None` means "use the heap's current `max_minor_gcs`" (unset / default).
    ///
    /// OTP: the `process_flag_2` `am_fullsweep_after` arm and `MAX_GEN_GCS` /
    /// `erts_set_gc_state`.
    pub fullsweep_after: Option<u32>,

    /// `process_flag(message_queue_data, Mode)` -- mailbox storage policy.
    ///
    /// `on_heap` (default): messages counted against `max_heap_size`.
    /// `off_heap`: messages stored off the process heap, not counted against
    /// `max_heap_size`. Used by throughput-optimised processes (e.g.
    /// `logger_olp`) to avoid GC pressure from large mailboxes.
    ///
    /// DREAM's single-heap model stores messages in `Mailbox` (a Vec-backed
    /// FIFO), so there is no structural difference between on-heap and
    /// off-heap storage. The flag is stored for honest read-back and for
    /// the `max_heap_size` enforcement: when `on_heap`, mailbox length is
    /// counted toward the heap limit; when `off_heap`, it is not.
    ///
    /// OTP source: `erl_process.h` `F_OFF_HEAP_MSGQ` flag;
    /// `bif.c::process_flag_2` `am_message_queue_data` arm.
    pub message_queue_data_off_heap: bool,

    /// Self-GC and system-task explicit GC request.
    ///
    /// Set by `erlang:garbage_collect/0`, `erts_internal:garbage_collect/1`,
    /// or a system task to signal the scheduler that a GC should run at the
    /// next owned boundary rather than waiting for heap pressure to trigger it
    /// naturally. OTP's `erlang:garbage_collect/1` remains an Erlang wrapper
    /// over `garbage_collect/2`; remote requests therefore use the system-task
    /// path rather than setting this flag directly.
    ///
    /// The scheduler checks this flag at the GC trigger point in `run_one`.
    /// When set, it forces the heap's `gc_minor` to run even when
    /// `young_len() == 0` (i.e. the young generation has no live data yet),
    /// which mirrors OTP's `erts_garbage_collect_nobump` being called
    /// immediately in the BIF body.
    ///
    /// Cleared by the scheduler immediately before running GC so a
    /// subsequent BIF call to `garbage_collect/0` in the same slot can
    /// re-arm it.
    ///
    /// OTP: `bif.c` `garbage_collect_0` calls `erts_garbage_collect_nobump`
    /// in-place (synchronous). DREAM defers to the slot boundary because the
    /// BIF layer does not own the register set needed to form the root set.
    pub gc_request: Option<GcRequest>,

    /// `process_flag(save_calls, N)` -- enable recent-call ring buffer.
    ///
    /// When `Some(N)`, the most recent N external calls are recorded in
    /// `Process::last_calls`.  When `None` (the default), call recording is
    /// disabled and `process_info(Pid, last_calls)` returns `false`.
    ///
    /// Setting N=0 disables recording (equivalent to `None` for read-back
    /// purposes: OTP returns `false` when the depth is 0).
    ///
    /// OTP source: `bif.c::process_flag_2` `am_save_calls` arm; the value is
    /// stored in `erts_psd.h::ERTS_PSD_SAVED_CALLS_BUF`.  OTP clears the
    /// buffer on disable.  DREAM clears on `None` and resizes on change.
    pub save_calls_depth: Option<usize>,

    /// Whether this process is a system process (set at spawn time, never
    /// changed afterwards).
    ///
    /// System processes are spawned by `erts_internal:spawn_system_process/3`
    /// and are used for kernel-internal init work (e.g. `prim_file`,
    /// `prim_socket`). The flag is analogous to OTP's `ERTS_STC_FLG_SYSTEM_PROC`
    /// on `p->static_flags` (set via `SPO_SYSTEM_PROC` in
    /// `erl_spawn_system_process`).
    ///
    /// In DREAM, "static" (immutable after spawn) and "process_flag-settable"
    /// flags live together in `ProcessFlags`; the distinction is enforced by
    /// convention: `system_process` is only written by the spawn path.
    ///
    /// OTP: `ERTS_STC_FLG_SYSTEM_PROC` and `erts_internal_is_system_process_1`.
    pub system_process: bool,

    /// Per-process seq_trace token snapshot.
    ///
    /// `None` means no token is set; `seq_trace_info/1` returns `[]` for the
    /// queried component in that state. `Some(token)` carries the live token
    /// state set via `seq_trace/2`. The token is propagated through local-node
    /// send/receive automatically (see the resident delivery path and
    /// `Process::apply_inbound_seq_trace_token`). The serial pair is the most
    /// recent event/wire snapshot; the counters that produce the next snapshot
    /// live separately in the process-owned cold state, matching OTP's process
    /// record.
    ///
    /// OTP: `SEQ_TRACE_TOKEN(c_p)` and `seq_trace_2`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub seq_trace_token: Option<SeqTraceToken>,
    /// Active resident token. Its arbitrary label is one exact process-heap
    /// word visited only through the process root authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) seq_trace_token: Option<ResidentSeqTraceToken>,

    /// `system_monitor({long_message_queue, {Off, On}})` armed-HIGH edge flag.
    ///
    /// When `true`, the process is armed to fire `{monitor, Pid,
    /// long_message_queue, true}` the next time its mailbox length is observed
    /// at or above the `On` (high) limit. Firing flips the process to armed-LOW
    /// (`msgq_mon_high = false`, `msgq_mon_low = true`) so the `true` edge fires
    /// exactly once per up-crossing, the OTP edge-trigger semantics.
    ///
    /// OTP: `FS_MON_MSGQ_LEN_HIGH` (`1 << 12`); the toggle lives in
    /// `monitor_long_msgq_on`.
    pub msgq_mon_high: bool,

    /// `system_monitor({long_message_queue, {Off, On}})` armed-LOW edge flag.
    ///
    /// When `true`, the process is armed to fire `{monitor, Pid,
    /// long_message_queue, false}` the next time its mailbox length is observed
    /// at or below the `Off` (low) limit. Firing flips the process back to
    /// armed-HIGH so the `false` edge fires exactly once per down-crossing.
    ///
    /// OTP: `FS_MON_MSGQ_LEN_LOW` (`1 << 13`); the toggle lives in
    /// `monitor_long_msgq_off`.
    pub msgq_mon_low: bool,

    /// This process is a fiber: its entire execution is one `FiberFuture` in
    /// `pending_trap`, and the scheduler resumes it through the fiber-aware
    /// branch of `resume_completed_traps` (reading [`Process::fiber_park`]),
    /// never through the bytecode dispatch loop. Gates that branch with zero
    /// overhead on the non-fiber trap path.
    pub is_fiber: bool,
}

/// Sequential-trace event/wire token snapshot.
///
/// OTP's 5-tuple carries six component flags, a label, a serial pair, and a
/// sender. The pair is a snapshot copied into trace events and distribution
/// messages; it is not the process's clock state. DREAM keeps the producing
/// counters on [`Process`] and retains this shape for event/wire propagation.
///
/// OTP: the `SEQ_TRACE_TOKEN_*` macros, `seq_trace_2`, and `seq_trace_info_1`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct SeqTraceToken {
    /// `label`, an arbitrary term (OTP 21+ allows any term, not just an
    /// integer). OTP stores `SEQ_TRACE_TOKEN_LABEL(p) = arg2` verbatim
    /// (`erts_seq_trace`), so the label rides the events and the dist wire as
    /// whatever term the caller set. The default token's label is the small
    /// integer `0` (`new_seq_trace_token` seeds `make_small(0)`).
    ///
    /// When this token is embedded in a message and crosses into a receiver's
    /// arena (or to the system seq tracer), the label term is detached
    /// off-heap alongside the message in `Process::push_with_token`, so a
    /// heap-resident label never dangles after the sender GCs.
    pub label: Term,

    /// `LastCnt` value in the `{LastCnt, Serial}` pair.
    ///
    /// OTP field: `SEQ_TRACE_TOKEN_LASTCNT`. A send stamps the sending
    /// process's unchanged `seq_trace_lastcnt` into this snapshot.
    pub serial_prev: i64,
    /// `Serial` value in the `{LastCnt, Serial}` pair.
    ///
    /// OTP field: `SEQ_TRACE_TOKEN_SERIAL`. A send increments the process's
    /// `seq_trace_clock` and stamps the result into this snapshot.
    pub serial_curr: i64,

    /// `send` flag: when set, send operations emit a seq_trace SEND event.
    pub send: bool,
    /// `receive` flag: when set, receive operations emit a seq_trace RECV event.
    pub recv: bool,
    /// `print` flag: when set, `seq_trace_print/{1,2}` would emit a PRINT event.
    pub print: bool,
    /// `timestamp` flag: include monotonic timestamp in events.
    pub timestamp: bool,
    /// `monotonic_timestamp` flag: emit monotonic timestamps explicitly.
    pub monotonic_timestamp: bool,
    /// `strict_monotonic_timestamp` flag: emit strict monotonic timestamps.
    pub strict_monotonic_timestamp: bool,

    /// The token's sender pid (`SEQ_TRACE_TOKEN_SENDER`).
    ///
    /// OTP sets this to the sending process's pid on every send
    /// (`seq_trace_update_serial`: `SEQ_TRACE_TOKEN_SENDER(p) = p->common.id`)
    /// and carries it across the dist wire (index 3 of the 5-tuple). It is the
    /// `Sender` slot of every `{seq_trace, Label, {Type, Serial, Sender,
    /// Receiver, Msg}}` event. `None` until the token's first send -- a freshly
    /// `seq_trace(label, ...)`-set token has no sender until something is sent.
    pub sender: Option<Pid>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Default for SeqTraceToken {
    /// The fresh-token defaults OTP's `new_seq_trace_token` seeds: a small
    /// integer `0` label, zero serial pair, all flags clear, no sender.
    fn default() -> Self {
        Self {
            label: Term::int(0),
            serial_prev: 0,
            serial_curr: 0,
            send: false,
            recv: false,
            print: false,
            timestamp: false,
            monotonic_timestamp: false,
            strict_monotonic_timestamp: false,
            sender: None,
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl SeqTraceToken {
    /// Compile-time tripwire for the token's process-heap ownership.
    ///
    /// The label is the token's only arbitrary term. Every other field is
    /// scalar or process identity. An added field must be classified here
    /// before the active-token root authority can compile again.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self {
            label,
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        } = self;
        let _: &Term = label;
        let _: &i64 = serial_prev;
        let _: &i64 = serial_curr;
        let _: &bool = send;
        let _: &bool = recv;
        let _: &bool = print;
        let _: &bool = timestamp;
        let _: &bool = monotonic_timestamp;
        let _: &bool = strict_monotonic_timestamp;
        let _: &Option<Pid> = sender;
    }

    /// Detach this token's `label` term off-heap so the token survives
    /// independently of the process arena it was captured from.
    ///
    /// The `label` is an arbitrary term (OTP 21+) that may be heap-resident in
    /// a source process's arena. When a token is captured OUT of a process that
    /// then GCs or dies. The spawn-inheritance copy into a child and the
    /// exit-signal capture out of a dying process must not use a bare `clone`,
    /// which word-copies the
    /// source-heap label cells, which dangle once that arena is freed. This is
    /// the same ownership escape a sent token's label takes in
    /// `Process::copy_message_home`; here the destination is the heap-
    /// independent off-heap arena because the captured token outlives its source.
    /// Serial / flag / sender fields are immediates and need no copy.
    ///
    /// `OffHeapTerm` keeps the ownership transition visible in the type, even
    /// when the selected collector would make an ordinary clone sufficient.
    pub fn detach_label_off_heap(&mut self) {
        self.label = self.label.copy_into(&mut dreamvm_term::Arena::off_heap());
    }

    /// Encode the token as the BEAM `{Flags, Label, Serial, Sender, LastCnt}`
    /// 5-tuple, the single canonical term form OTP stores in
    /// `SEQ_TRACE_TOKEN(p)`.
    ///
    /// Two callers share this one shape because OTP uses one object for both:
    /// it is the 5-tuple embedded in `DOP_SEND_TT` / `DOP_SEND_SENDER_TT` /
    /// `DOP_REG_SEND_TT` control messages on the Erlang distribution wire, AND
    /// the value `process_info(P, sequential_trace_token)` /
    /// `seq_trace:get_token/0` reports (a `copy_struct` of
    /// `rp->seq_trace_token` verbatim).
    ///
    /// OTP's encoder writes the sender's `p->common.id` into position 4
    /// (`SEQ_TRACE_TOKEN_SENDER`). `owner_pid` is the fallback for a token that
    /// has not yet recorded a sender: `new_seq_trace_token` stamps the owning
    /// process's own pid as the initial `From`, so a freshly
    /// `seq_trace(label, ...)`-set token reads `From = self()`.
    ///
    /// Flag bit layout:
    /// - bit 0 (`0x01`): `SEQ_TRACE_SEND`
    /// - bit 1 (`0x02`): `SEQ_TRACE_RECEIVE`
    /// - bit 2 (`0x04`): `SEQ_TRACE_PRINT`
    /// - bits 3-5: timestamp type field (`ERTS_SEQ_TRACE_FLAGS_TS_TYPE_SHIFT = 3`):
    ///   `0x08` = `SEQ_TRACE_NOW_TS` (wall-clock), `0x10` = `SEQ_TRACE_STRICT_MON_TS`,
    ///   `0x20` = `SEQ_TRACE_MON_TS` (monotonic). These are mutually exclusive
    ///   values in the 3-bit field; each is `ERTS_TRACE_FLG_* << 3`.
    ///
    /// OTP: the `SEQ_TRACE_T_*` accessor macros, the `ERTS_TRACE_FLG_*` base
    /// values, and the `_TT` opcode emit path on the distribution wire.
    pub fn to_token_tuple(&self, owner_pid: &Pid) -> dreamvm_term::Term {
        let ts_bits: i64 = if self.timestamp {
            0x08 // SEQ_TRACE_NOW_TS
        } else if self.strict_monotonic_timestamp {
            0x10 // SEQ_TRACE_STRICT_MON_TS
        } else if self.monotonic_timestamp {
            0x20 // SEQ_TRACE_MON_TS
        } else {
            0
        };
        let flags: i64 = (if self.send { 0x01 } else { 0 })
            | (if self.recv { 0x02 } else { 0 })
            | (if self.print { 0x04 } else { 0 })
            | ts_bits;
        // Prefer the token's own sender field (stamped when the owning process
        // advances its seq-trace clock); fall back to the owner's pid for a
        // token that has not yet recorded a sender (OTP's
        // `new_seq_trace_token` initial `From = p->common.id`).
        let sender = self.sender.clone().unwrap_or_else(|| owner_pid.clone());
        dreamvm_term::Term::tuple(vec![
            dreamvm_term::Term::int(flags),
            self.label.clone(),
            dreamvm_term::Term::int(self.serial_curr),
            dreamvm_term::Term::pid(sender),
            dreamvm_term::Term::int(self.serial_prev),
        ])
    }

    /// Decode from the BEAM distribution wire tuple `{Flags, Label, Serial, Sender, LastCnt}`.
    ///
    /// Mirrors OTP's inbound decode for `DOP_SEND_TT` / `DOP_SEND_SENDER_TT`:
    /// `token = tuple[4]`, then `erts_queue_dist_message` stores the raw token
    /// in the message's `ERL_MESSAGE_TOKEN` slot. The receiver installs it on
    /// `remove_message` (`SEQ_TRACE_TOKEN(c_p) = ERL_MESSAGE_TOKEN(msgp)`).
    ///
    /// We decode the numeric fields and retain the `Sender` pid at index 4.
    /// The receiver stamps itself as the sender when its process-local clock
    /// next advances.
    ///
    /// Returns `None` if the term is not a well-formed 5-tuple with integer
    /// fields at positions 1-3 and 5 (malformed tokens are silently dropped
    /// per the resilience policy for user-supplied bytecode: the token is
    /// optional tracing metadata, not message content).
    ///
    /// OTP: the `SEQ_TRACE_T_*` accessor macros and the flag-bit layout.
    pub fn try_from_dist_term(term: &dreamvm_term::Term) -> Option<SeqTraceToken> {
        let ReprView::Tuple(fields) = term.view() else {
            return None;
        };
        if fields.len() != 5 {
            return None;
        }
        let flags = match fields[0].view() {
            ReprView::Int(v) => v,
            _ => return None,
        };
        // The label is any term (OTP 21+). Carry it through verbatim; the
        // caller detaches it off the wire-decode arena alongside the message.
        let label = fields[1].clone();
        let serial_curr = match fields[2].view() {
            ReprView::Int(v) => v,
            _ => return None,
        };
        // fields[3] is the sender pid (`SEQ_TRACE_TOKEN_SENDER`): decode it so
        // the receive event on this node reports the originating process. A
        // non-pid sender slot (malformed) decodes to `None`.
        let sender = match fields[3].view() {
            ReprView::Pid(p) => Some(p.clone()),
            _ => None,
        };
        let serial_prev = match fields[4].view() {
            ReprView::Int(v) => v,
            _ => return None,
        };
        // Timestamp-type field occupies bits 3-5 as a 3-bit value:
        //   0x08 = SEQ_TRACE_NOW_TS (wall clock)
        //   0x10 = SEQ_TRACE_STRICT_MON_TS
        //   0x20 = SEQ_TRACE_MON_TS
        // These are mutually exclusive; decode the field value, not individual bits.
        let ts_field = flags & 0x38; // mask bits 3-5
        Some(SeqTraceToken {
            label,
            serial_prev,
            serial_curr,
            send: (flags & 0x01) != 0,
            recv: (flags & 0x02) != 0,
            print: (flags & 0x04) != 0,
            timestamp: ts_field == 0x08,
            strict_monotonic_timestamp: ts_field == 0x10,
            monotonic_timestamp: ts_field == 0x20,
            sender,
        })
    }
}

/// Three-state seq_trace token carried on an inbox message, mirroring OTP's
/// tri-state `ERL_MESSAGE_TOKEN`: a message's token is one of
/// `am_undefined`, `NIL`, or a live 5-tuple. On receive, `remove_message`
/// branches on that state:
///
/// - [`MsgToken::Undefined`] (`am_undefined`): PRESERVE the receiver's active
///   token. This is the state of system-generated deliveries (monitor `DOWN`,
///   `nodeup`/`nodedown`, io replies) via `erts_queue_message`.
/// - [`MsgToken::Nil`] (`NIL`): RESET the receiver's active token to `[]`
///   (`SEQ_TRACE_TOKEN(c_p) = NIL`). This is the state of an exit signal whose
///   sender carried no token (a tokenless `exit/2`, and the port-exit hop whose
///   token is hard-coded `NIL` with `c_p == NULL`, `io.c` `erts_deliver_port_exit`
///   -> `send_gen_exit_signal`). No seq_trace RECEIVE event is emitted for a
///   reset.
/// - [`MsgToken::Token`] (a 5-tuple): INSTALL the token on the receiver and emit
///   the seq_trace RECEIVE event. This is a send (or an exit signal) under an
///   active sender token.
///
/// DREAM previously collapsed `am_undefined` and `NIL` into a single
/// `Option::None`, so the interp receive path only ever preserved or installed
/// and never performed OTP's reset branch. This enum restores the third state.
///
/// The `Token` payload is boxed so the two nullary variants stay a bare tag: an
/// inbox dominated by tokenless messages keeps a thin per-entry footprint (the
/// same reason the prior `Option<Box<SeqTraceToken>>` boxed its payload).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub enum MsgToken {
    /// `am_undefined`: preserve the receiver's active token on receive.
    Undefined,
    /// `NIL`: reset the receiver's active token to `[]` on receive.
    Nil,
    /// A live token tuple: install it (and emit the RECEIVE event) on receive.
    Token(Box<SeqTraceToken>),
}

/// Result of admitting one exact message into a resident process.
///
/// The I/O reply arm reports the monitor cleanup which must run only after the
/// process borrow has ended. This keeps nested resident operations and trace
/// hooks outside the body visitor while retaining the one-destination reply
/// rule.
#[doc(hidden)]
pub enum ResidentMessageAdmission {
    /// The message entered the mailbox.
    Mailbox {
        /// Whether the receive trace hook must run after body restoration.
        trace_receive: bool,
    },
    /// The message filled a pending I/O reply slot instead of the mailbox.
    IoReply {
        /// Exact seated observer identity.
        observer: Pid,
        /// One-shot monitor reference tied to the slot.
        monitor_ref: DreamRef,
        /// Target whose reverse monitor half must be retired, when local.
        target: Option<OutgoingMonitorTarget>,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PreparedResidentIoReplyWaiterAdmission {
    observer: Pid,
    reply_as: DreamRef,
    target: Option<OutgoingMonitorTarget>,
    slot: IoReplyCell,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentIoReplyWaiterAdmission {
    fn complete(self, batch: ProcessDetachedMessageRootBatch) -> ResidentMessageAdmission {
        let Self {
            observer,
            reply_as,
            target,
            slot,
        } = self;
        let (selected_as, reply, shape, _detach_report) = batch
            .into_selected_reply()
            .expect("a prepared I/O reply admission retains one classified body");
        assert_eq!(
            selected_as, reply_as,
            "a prepared I/O reply admission consumes its exact classified batch"
        );
        let mut ready = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            ready.is_none(),
            "a one-shot I/O reply waiter is empty before its sole completion"
        );
        *ready = Some(ResidentIoReply { reply, shape });
        ResidentMessageAdmission::IoReply {
            observer,
            monitor_ref: reply_as,
            target,
        }
    }
}

/// Source-resident classification and detached body for one I/O reply.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentIoReply {
    reply: DetachedTerm,
    shape: ProcessDetachedIoReplyShape,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentIoReply {
    /// Consume the classified body into its closed scalar shape and owner.
    #[must_use]
    pub fn into_parts(self) -> (bool, DetachedTerm) {
        (
            self.shape == ProcessDetachedIoReplyShape::PositiveInteger,
            self.reply,
        )
    }
}

/// One synchronous I/O reply rendezvous cell.
///
/// The legacy cell retains the established heap-independent reply while the
/// waiting trap is parked.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type IoReplyCell = Arc<Mutex<Option<dreamvm_term::OffHeapTerm>>>;

/// One synchronous I/O reply rendezvous cell.
///
/// The shared cell may outlive the resident call which registered it, but its
/// ready value has one move-only owner. Under migration that owner is a
/// [`DetachedTerm`] awaiting installation in the exact resumed process heap;
/// no `Term`, raw word, or heap authority crosses the async boundary.
#[doc(hidden)]
#[cfg(feature = "term-heap-kernel-migration")]
pub type IoReplyCell = Arc<Mutex<Option<ResidentIoReply>>>;

/// One cross-scheduler introspection reply rendezvous cell.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type IntrospectReplyCell = Arc<Mutex<Option<dreamvm_term::OffHeapTerm>>>;

/// One selected sibling-control reply rendezvous cell.
///
/// Selected process introspection uses its purpose-specific caller-ingress
/// fence. This older registry remains only for sibling suspend, resume, and
/// timer acknowledgements. Its ready value owns one immutable result recipe
/// until the requester installs it in its exact heap.
#[doc(hidden)]
#[cfg(feature = "term-heap-kernel-migration")]
pub type IntrospectReplyCell = Arc<Mutex<Option<OwnedTerm>>>;

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl MsgToken {
    /// Compile-time ownership contract for the three-state inbox token.
    pub(crate) fn assert_gc_field_contract(&self) {
        match self {
            Self::Undefined | Self::Nil => {}
            Self::Token(token) => {
                let _: *const Box<SeqTraceToken> = token;
            }
        }
        let _: fn(&SeqTraceToken) = SeqTraceToken::assert_gc_field_contract;
    }

    /// Classify a plain / system message's optional token. A tokenless such
    /// message carries `am_undefined` (PRESERVE) -- the receiver's active token
    /// is untouched. This is the mapping the historical two-state
    /// `push_with_token(_, None)` callers keep.
    pub fn from_opt(token: Option<SeqTraceToken>) -> Self {
        match token {
            Some(t) => MsgToken::Token(Box::new(t)),
            None => MsgToken::Undefined,
        }
    }

    /// Boxed-input variant of [`Self::from_opt`], for the cross-scheduler
    /// staging buffer which already boxes its token.
    pub fn from_opt_boxed(token: Option<Box<SeqTraceToken>>) -> Self {
        match token {
            Some(t) => MsgToken::Token(t),
            None => MsgToken::Undefined,
        }
    }

    /// Classify an EXIT signal's optional token. Unlike a plain send, an exit
    /// signal never carries `am_undefined`: OTP's `send_gen_exit_signal` sets the
    /// message token to the sender's token, which is either a live tuple
    /// (INSTALL) or `NIL` (RESET) -- there is no PRESERVE state for an exit hop.
    /// A tokenless exit (a tokenless `exit/2`, a port exit) therefore RESETS.
    pub fn from_exit_token(token: Option<SeqTraceToken>) -> Self {
        match token {
            Some(t) => MsgToken::Token(Box::new(t)),
            None => MsgToken::Nil,
        }
    }

    /// Classify a plain USER send's (`!` / `erlang:send`) optional token. OTP's
    /// `erts_send_message` initialises the message token to `NIL` and
    /// overwrites it with the sender's live token only when the sender HAS one,
    /// so a tokenless `!` attaches `NIL`: the receiver RESETS its active token to `[]` on receive. This is the intent-carrying
    /// counterpart of [`Self::from_opt`]: a user send RESETS when tokenless,
    /// whereas a system delivery (`erts_queue_message`, `am_undefined`)
    /// PRESERVES. The tri-state mapping happens to coincide with
    /// [`Self::from_exit_token`] (both model "reset when tokenless"), but the two
    /// name distinct OTP source functions so a reader tracing DREAM -> OTP lands
    /// on the right one.
    pub fn from_user_send(token: Option<SeqTraceToken>) -> Self {
        match token {
            Some(t) => MsgToken::Token(Box::new(t)),
            None => MsgToken::Nil,
        }
    }

    /// Consume the token and return only an installable tuple.
    ///
    /// This is a deliberately lossy projection: both `Undefined` and `Nil`
    /// become `None`. Cross-scheduler routing must use [`Self::into_staged`]
    /// instead, which preserves all three states.
    pub fn into_installable_boxed(self) -> Option<Box<SeqTraceToken>> {
        match self {
            MsgToken::Token(t) => Some(t),
            MsgToken::Undefined | MsgToken::Nil => None,
        }
    }

    /// The installable token (the `Token` tuple), or `None` for the two nullary
    /// states. Projects the three-state token back onto the historical
    /// two-state shape for callers that only care about "is there a token to
    /// install" (`process_info`, the system-tracer RECEIVE path).
    pub fn installable(&self) -> Option<&SeqTraceToken> {
        match self {
            MsgToken::Token(t) => Some(t),
            MsgToken::Undefined | MsgToken::Nil => None,
        }
    }

    /// Consume the token, yielding the installable tuple (owned) or `None`.
    pub fn into_installable(self) -> Option<SeqTraceToken> {
        match self {
            MsgToken::Token(t) => Some(*t),
            MsgToken::Undefined | MsgToken::Nil => None,
        }
    }

    /// Project this three-state token onto the layer-4 cross-scheduler transport
    /// shape ([`dreamvm_resources::StagedToken`]).
    ///
    /// The cross-scheduler [`dreamvm_resources::CrossSchedSignal::Send`] envelope
    /// cannot name `MsgToken` (that would invert the layer DAG -- `dreamvm-process`
    /// is layer-6, `dreamvm-resources` layer-5), so a routed send carries the
    /// token in the layer-4 `StagedToken` form and this converts at the routing
    /// site. `Undefined` -> `Preserve`, `Nil` -> `Reset`, and `Token` encodes to
    /// its canonical 5-tuple wire term, off-heap-detached so it survives the
    /// scheduler-thread hop independently of the sender's arena (the same
    /// contract the `Send` `msg` term already honours). `fallback_owner` is the
    /// `From` slot used only for a token that has not yet recorded a sender (a
    /// post-send token always has one, so it is unused in practice).
    pub fn into_staged(self, fallback_owner: &Pid) -> dreamvm_resources::StagedToken {
        use dreamvm_resources::StagedToken;
        match self {
            MsgToken::Undefined => StagedToken::Preserve,
            MsgToken::Nil => StagedToken::Reset,
            MsgToken::Token(t) => {
                let tuple = t.to_token_tuple(fallback_owner);
                StagedToken::Install(dreamvm_term::OffHeapTerm::detach(&tuple))
            }
        }
    }

    /// Reconstruct a [`MsgToken`] from the layer-4 cross-scheduler transport
    /// shape at the drain site. The inverse of [`Self::into_staged`]:
    /// `Preserve` -> `Undefined`, `Reset` -> `Nil`, `Install(term)` decodes the
    /// 5-tuple via [`SeqTraceToken::try_from_dist_term`] and installs it (a
    /// malformed tuple collapses to `Nil` -- a reset -- via [`Self::from_user_send`],
    /// never a spurious preserve, since a routed user send never preserves).
    pub fn from_staged(staged: dreamvm_resources::StagedToken) -> Self {
        use dreamvm_resources::StagedToken;
        match staged {
            StagedToken::Preserve => MsgToken::Undefined,
            StagedToken::Reset => MsgToken::Nil,
            StagedToken::Install(term) => {
                MsgToken::from_user_send(SeqTraceToken::try_from_dist_term(term.as_term()))
            }
        }
    }
}

impl Default for ProcessFlags {
    fn default() -> Self {
        Self {
            trap_exit: false,
            min_heap_size: dreamvm_gc::INITIAL_HEAP_SIZE,
            priority: ProcessPriority::Normal,
            async_dist: false,
            sensitive: false,
            monitor_nodes: Vec::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            monitor_nodes_refcounts: Vec::new(),
            kernel_mask: KernelMask::EMPTY,
            trace_flags: 0,
            tracer: None,
            error_handler: None,
            max_heap_size: None,
            max_heap_size_kill: true,
            max_heap_size_error_logger: true,
            max_heap_size_include_shared_binaries: false,
            fullsweep_after: None,
            message_queue_data_off_heap: false,
            gc_request: None,
            save_calls_depth: None,
            system_process: false,
            seq_trace_token: None,
            msgq_mon_high: false,
            msgq_mon_low: false,
            is_fiber: false,
        }
    }
}

impl ProcessFlags {
    /// Compile-time tripwire for root-bearing process flags.
    ///
    /// `seq_trace_token.label` is the only arbitrary term retained here. The
    /// exhaustive owner pattern prevents a future flag from bypassing the
    /// scheduler root inventory.
    fn assert_gc_field_contract(&self) {
        let Self {
            trap_exit,
            min_heap_size,
            priority,
            async_dist,
            sensitive,
            monitor_nodes,
            #[cfg(feature = "term-heap-kernel-migration")]
            monitor_nodes_refcounts,
            kernel_mask,
            trace_flags,
            tracer,
            error_handler,
            max_heap_size,
            max_heap_size_kill,
            max_heap_size_error_logger,
            max_heap_size_include_shared_binaries,
            fullsweep_after,
            message_queue_data_off_heap,
            gc_request,
            save_calls_depth,
            system_process,
            seq_trace_token,
            msgq_mon_high,
            msgq_mon_low,
            is_fiber,
        } = self;
        let _: &bool = trap_exit;
        let _: &usize = min_heap_size;
        let _: &ProcessPriority = priority;
        let _: &bool = async_dist;
        let _: &bool = sensitive;
        let _: &Vec<MonitorNodesOpts> = monitor_nodes;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Vec<(MonitorNodesOpts, usize)> = monitor_nodes_refcounts;
        let _: &KernelMask = kernel_mask;
        let _: &u32 = trace_flags;
        let _: &Option<Pid> = tracer;
        let _: &Option<AtomIndex> = error_handler;
        let _: &Option<usize> = max_heap_size;
        let _: &bool = max_heap_size_kill;
        let _: &bool = max_heap_size_error_logger;
        let _: &bool = max_heap_size_include_shared_binaries;
        let _: &Option<u32> = fullsweep_after;
        let _: &bool = message_queue_data_off_heap;
        let _: &Option<GcRequest> = gc_request;
        let _: &Option<usize> = save_calls_depth;
        let _: &bool = system_process;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Option<SeqTraceToken> = seq_trace_token;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<ResidentSeqTraceToken> = seq_trace_token;
        let _: &bool = msgq_mon_high;
        let _: &bool = msgq_mon_low;
        let _: &bool = is_fiber;
        let _: fn(&ProcessPriority) = ProcessPriority::assert_gc_field_contract;
        let _: fn(&MonitorNodesOpts) = MonitorNodesOpts::assert_gc_field_contract;
        let _: fn(&GcRequest) = GcRequest::assert_gc_field_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&SeqTraceToken) = SeqTraceToken::assert_gc_field_contract;
    }

    /// The trace flags in effect after honoring the `sensitive` process flag.
    ///
    /// OTP's `process_flag(sensitive, true)` collapses a tracee's summed trace
    /// flags to exactly `F_SENSITIVE` (`bif.c::process_flag_2` sets
    /// `ERTS_P_ALL_TRACE_FLAGS(p) = F_SENSITIVE`, and `erts_sum_all_trace_flags`
    /// keeps it that way while the flag is set). Because `F_SENSITIVE` shares no
    /// bit with any tracee event flag (`F_TRACE_SEND`, `F_TRACE_RECEIVE`,
    /// `F_TRACE_CALLS`, `F_TRACE_PROCS`, `F_TRACE_GC`, `F_TRACE_SO*`, ...), every
    /// `all_trace_flags & <event>` test then reads zero -- a sensitive process
    /// emits no trace events and propagates no `set_on_spawn` tracing to its
    /// children. DREAM keeps the requested `trace_flags` as the canonical store
    /// (so clearing `sensitive` restores tracing, matching OTP's re-sum) and
    /// applies the mask at each trace *emission* gate via this accessor. Clearing
    /// `sensitive` returns the raw flags, exactly OTP's `erts_sum_all_trace_flags`
    /// re-computation from the per-session refs.
    #[inline]
    pub fn effective_trace_flags(&self) -> u32 {
        if self.sensitive { 0 } else { self.trace_flags }
    }

    /// Record a new `net_kernel:monitor_nodes(true, Opts)` subscription and
    /// return the PRIOR subscription count (the value `process_flag` reports).
    ///
    /// OTP appends a nodes-monitor per call; the prior count is what the
    /// `am_monitor_nodes` arm of `process_flag_2` returns as an integer
    /// (`net_kernel:monitor_nodes/1` guards on `is_integer(N)`).
    pub fn monitor_nodes_subscribe(&mut self, opts: MonitorNodesOpts) -> usize {
        let prev = self.monitor_nodes.len();
        self.monitor_nodes.push(opts);
        prev
    }

    /// Cancel one `net_kernel:monitor_nodes(false, Opts)` subscription and
    /// return the PRIOR subscription count.
    ///
    /// Removes the FIRST entry matching `opts` (subscription order). OTP keys
    /// the per-process nodes-monitor by the normalised option bitmask, so a
    /// `false` removes a subscription with the *same* options; a `false` whose
    /// options match no live subscription is a no-op on the set but still
    /// returns the prior count (matching OTP's `old_value` read).
    pub fn monitor_nodes_unsubscribe(&mut self, opts: MonitorNodesOpts) -> usize {
        let prev = self.monitor_nodes.len();
        if let Some(idx) = self.monitor_nodes.iter().position(|o| *o == opts) {
            self.monitor_nodes.remove(idx);
        }
        prev
    }

    /// Arm a kernel-event source: set its [`KernelMask`] bit so the native
    /// receive machinery classifies that source's wire shape.
    pub fn arm_kernel(&mut self, source: KernelMask) {
        self.kernel_mask = self.kernel_mask.with(source);
    }

    /// Disarm a kernel-event source: clear its [`KernelMask`] bit.
    pub fn disarm_kernel(&mut self, source: KernelMask) {
        self.kernel_mask = self.kernel_mask.without(source);
    }
}

/// BEAM process priority levels.
///
/// Accepted by `process_flag(priority, ...)` and used by the scheduler's
/// four-level priority queues.
///
/// OTP citation: `erl_process.h` -- `PRIORITY_MAX`, `PRIORITY_HIGH`,
/// `PRIORITY_NORMAL`, `PRIORITY_LOW`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessPriority {
    /// Maximum priority. OTP: `PRIORITY_MAX`.
    Max,
    /// High priority. OTP: `PRIORITY_HIGH`.
    High,
    /// Normal priority (default). OTP: `PRIORITY_NORMAL`.
    Normal,
    /// Low priority. OTP: `PRIORITY_LOW`.
    Low,
}

impl ProcessPriority {
    /// Compile-time ownership contract for the scalar scheduler priority.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Max | Self::High | Self::Normal | Self::Low => {}
        }
    }
}

// ---------------------------------------------------------------------------
// SpawnOpts
// ---------------------------------------------------------------------------

/// Options for `Process::spawn` / `Process::spawn_link`.
///
/// `min_heap_size` and `priority` both take effect at spawn; priority places the
/// child directly in its corresponding run-queue lane.
#[derive(Debug, Clone, Default)]
pub struct SpawnOpts {
    /// Override the initial heap capacity in BEAM words. Defaults to
    /// `INITIAL_HEAP_SIZE` (233 words, BEAM default).
    pub min_heap_size: Option<usize>,

    /// Initial priority. Stored in `ProcessFlags` and used to place the child
    /// at its priority lane in the scheduler run queue at spawn.
    pub priority: Option<ProcessPriority>,

    /// Per-spawn `max_heap_size` limit in words.  When `Some`, overrides the
    /// VM-wide default.  `0` means disabled.
    ///
    /// OTP `spawn_opt` option `{max_heap_size, N | #{size=>N,...}}`.
    pub max_heap_size: Option<usize>,

    /// Per-spawn `max_heap_size_kill` flag.  `None` = use default (true).
    ///
    /// Only relevant when `max_heap_size` is `Some`.
    pub max_heap_size_kill: Option<bool>,

    /// Per-spawn `max_heap_size_error_logger` flag.  `None` = use default (true).
    ///
    /// Only relevant when `max_heap_size` is `Some`.
    pub max_heap_size_error_logger: Option<bool>,

    /// Per-spawn shared-binary accounting for `{max_heap_size, #{...}}`.
    /// Missing leaves the VM-wide setting in force.
    pub max_heap_size_include_shared_binaries: Option<bool>,

    /// Per-spawn `fullsweep_after` limit -- major GC trigger after N minor GCs.
    ///
    /// OTP `spawn_opt` option `{fullsweep_after, N}`.
    pub fullsweep_after: Option<u32>,

    /// Per-spawn minimum binary virtual heap size.
    ///
    /// OTP `spawn_opt` option `{min_bin_vheap_size, N}`.
    pub min_bin_vheap_size: Option<usize>,

    /// Per-spawn message queue data mode (off_heap vs on_heap).
    ///
    /// OTP `spawn_opt` option `{message_queue_data, off_heap | on_heap}`.
    pub message_queue_data_off_heap: Option<bool>,

    /// Per-spawn `async_dist` flag: the child starts with the per-process
    /// asynchronous-distribution flag set to this value.
    ///
    /// OTP `spawn_opt` option `{async_dist, boolean()}`, stored into
    /// `sop->flags & SPO_ASYNC_DIST` by `erts_parse_spawn_opts`
    /// (`erl_process.c:12289-12304`). `None` leaves the child at the VM-wide
    /// default (`false`), matching OTP's `+pad false` factory setting.
    ///
    /// Applied to [`ProcessFlags::async_dist`], so a child spawned with
    /// `{async_dist, true}` is already exempt from the busy-dist-port park
    /// on its first distributed send -- it does not have to call
    /// `process_flag(async_dist, true)` itself first.
    pub async_dist: Option<bool>,

    /// Pending-work limits for this process.
    ///
    /// Missing fields add no process-local constraint. Effective policy takes
    /// the tighter finite value from the live VM defaults and these limits.
    pub pending_work_limits: PendingWorkLimits,
}

// ---------------------------------------------------------------------------
// SpawnDefaults -- VM-wide spawn defaults written by erlang:system_flag/2
// ---------------------------------------------------------------------------

/// Defaults applied to processes spawned by one VM.
///
/// A [`SpawnDefaultsStore`] owns the live snapshot. Every resident owner in one
/// VM shares that store, while independently constructed VMs own different
/// stores. Standalone ProcessTable reference backends share it the same way.
///
/// OTP: `system_flag_2` stores into `erts_max_gen_gcs`, `H_MIN_SIZE`,
/// `BIN_VH_MIN_SIZE`, `erts_backtrace_depth`, and the multi-scheduling suspend
/// machinery.
#[derive(Debug, Clone)]
pub struct SpawnDefaults {
    /// Default `fullsweep_after` (major-GC trigger after N minor GCs).
    ///
    /// Corresponds to `erts_max_gen_gcs` (OTP `erl_gc.h`).
    /// Default: `u16::MAX` (BEAM default, effectively "never force a full sweep").
    pub fullsweep_after: u32,

    /// Default minimum heap size for newly spawned processes, in term slots.
    ///
    /// Corresponds to `H_MIN_SIZE` (OTP `erl_vm.h` / `erl_init.c`).
    /// Default: 233 (`dreamvm_gc::INITIAL_HEAP_SIZE`, matching OTP's
    /// `H_DEFAULT_SIZE`).
    pub min_heap_size: usize,

    /// Default minimum binary virtual heap size for newly spawned processes.
    ///
    /// Corresponds to `BIN_VH_MIN_SIZE` (OTP `erl_vm.h` / `erl_init.c`).
    /// Default: 46 422 (`H_DEFAULT_MIN_BIN_VHEAP_SIZE`).
    pub min_bin_vheap_size: usize,

    /// Stacktrace depth cap: maximum frames in a stacktrace.
    ///
    /// Corresponds to `erts_backtrace_depth` (OTP `error.h::DEFAULT_BACKTRACE_SIZE`).
    /// Default: 8.
    pub backtrace_depth: usize,

    /// VM-wide default maximum heap size (in term slots) for newly spawned
    /// processes. `0` means "no limit" (the OTP default).
    ///
    /// Corresponds to OTP `H_MAX_SIZE`, written by
    /// `erlang:system_flag(max_heap_size, V)`. A per-spawn
    /// `{max_heap_size, ...}` opt overrides this default.
    /// OTP source: `bif.c::system_flag_2` `am_max_heap_size` -> `H_MAX_SIZE`.
    pub max_heap_size: usize,

    /// VM-wide default: kill a process that exceeds `max_heap_size`.
    ///
    /// Corresponds to the `MAX_HEAP_SIZE_KILL` bit of OTP `H_MAX_FLAGS`.
    /// Default: `true`.
    pub max_heap_size_kill: bool,

    /// VM-wide default: emit an error-logger report when a process exceeds
    /// `max_heap_size`.
    ///
    /// Corresponds to the `MAX_HEAP_SIZE_LOG` bit of OTP `H_MAX_FLAGS`.
    /// Default: `true`.
    pub max_heap_size_error_logger: bool,

    /// VM-wide default: include shared/off-heap binaries in the heap-size
    /// accounting used for the `max_heap_size` check.
    ///
    /// Corresponds to the `MAX_HEAP_SIZE_INCLUDE_OH_BINS` bit of OTP
    /// `H_MAX_FLAGS`. Default: `false`.
    pub max_heap_size_include_shared_binaries: bool,
}

impl SpawnDefaults {
    /// Compile-time ownership contract for VM-wide spawn defaults.
    fn assert_gc_field_contract(&self) {
        let Self {
            fullsweep_after,
            min_heap_size,
            min_bin_vheap_size,
            backtrace_depth,
            max_heap_size,
            max_heap_size_kill,
            max_heap_size_error_logger,
            max_heap_size_include_shared_binaries,
        } = self;
        let _: &u32 = fullsweep_after;
        let _: &usize = min_heap_size;
        let _: &usize = min_bin_vheap_size;
        let _: &usize = backtrace_depth;
        let _: &usize = max_heap_size;
        let _: &bool = max_heap_size_kill;
        let _: &bool = max_heap_size_error_logger;
        let _: &bool = max_heap_size_include_shared_binaries;
    }
}

impl Default for SpawnDefaults {
    fn default() -> Self {
        Self {
            fullsweep_after: u16::MAX as u32,
            min_heap_size: dreamvm_gc::INITIAL_HEAP_SIZE,
            min_bin_vheap_size: 46_422,
            backtrace_depth: 8,
            // OTP H_MAX_SIZE default is 0 (no limit); H_MAX_FLAGS defaults to
            // MAX_HEAP_SIZE_KILL | MAX_HEAP_SIZE_LOG (kill + error_logger on),
            // include-shared-binaries off. Matches the live OTP 29 prior value
            // `#{error_logger => true, include_shared_binaries => false,
            //    kill => true, size => 0}`.
            max_heap_size: 0,
            max_heap_size_kill: true,
            max_heap_size_error_logger: true,
            max_heap_size_include_shared_binaries: false,
        }
    }
}

/// Mutable spawn defaults for one VM.
///
/// Reads take an atomic snapshot and never acquire the writer lock. Writers
/// clone and publish the complete value while holding a small mutex, so two
/// concurrent `system_flag/2` calls cannot lose each other's changes and a
/// spawning scheduler never observes a mixture of old and new fields.
pub struct SpawnDefaultsStore {
    id: u64,
    current: ArcSwap<SpawnDefaults>,
    generation: AtomicU64,
    writer: Mutex<()>,
}

struct SpawnDefaultsCache {
    store_id: u64,
    generation: u64,
    snapshot: Arc<SpawnDefaults>,
}

thread_local! {
    // This is a read cache, not a VM-state access channel. The store id and
    // generation prevent a scheduler thread that drives a different VM later
    // from reusing the prior VM's snapshot.
    static SPAWN_DEFAULTS_CACHE: std::cell::RefCell<Option<SpawnDefaultsCache>> =
        const { std::cell::RefCell::new(None) };
}

impl SpawnDefaultsStore {
    /// Compile-time ownership contract for the shared spawn-default store.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self {
            id,
            current,
            generation,
            writer,
        } = self;
        let _: &u64 = id;
        let _: &ArcSwap<SpawnDefaults> = current;
        let _: &AtomicU64 = generation;
        let _: &Mutex<()> = writer;
        let _: fn(&SpawnDefaults) = SpawnDefaults::assert_gc_field_contract;
    }

    /// Create a store with OTP's default process settings.
    pub fn new() -> Self {
        static NEXT_STORE_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_STORE_ID.fetch_add(1, Ordering::Relaxed),
            current: ArcSwap::from_pointee(SpawnDefaults::default()),
            generation: AtomicU64::new(0),
            writer: Mutex::new(()),
        }
    }

    /// Read one coherent snapshot without taking the writer lock.
    #[inline]
    pub fn get(&self) -> SpawnDefaults {
        let generation = self.generation.load(Ordering::Acquire);
        SPAWN_DEFAULTS_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if let Some(cached) = cache.as_ref()
                && cached.store_id == self.id
                && cached.generation == generation
            {
                return cached.snapshot.as_ref().clone();
            }

            let (snapshot, observed_generation) = loop {
                let before = self.generation.load(Ordering::Acquire);
                let snapshot = self.current.load_full();
                let after = self.generation.load(Ordering::Acquire);
                if before == after {
                    break (snapshot, after);
                }
            };
            *cache = Some(SpawnDefaultsCache {
                store_id: self.id,
                generation: observed_generation,
                snapshot: Arc::clone(&snapshot),
            });
            snapshot.as_ref().clone()
        })
    }

    /// Mutate and publish one coherent snapshot.
    pub fn with_mut<T>(&self, f: impl FnOnce(&mut SpawnDefaults) -> T) -> T {
        let _writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut snapshot = self.current.load_full().as_ref().clone();
        let result = f(&mut snapshot);
        self.current.store(Arc::new(snapshot));
        self.generation.fetch_add(1, Ordering::Release);
        result
    }
}

impl Default for SpawnDefaultsStore {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Trace control word -- the VM-global 32-bit word behind the match-spec
// `set_tcw` / `get_tcw` PAM opcodes and `erlang:system_flag(trace_control_word,
// _)` / `erlang:system_info(trace_control_word)`.
//
// OTP stores it as a single `Uint32` atomic (`erl_db_util.c::trace_control_word`)
// shared by the setter (`db_set_trace_control_word`, called from
// `bif.c::system_flag_2`) and the readers (`db_get_trace_control_word`, the
// PAM VM, and `system_info`). It lives here in `dreamvm-process` -- below both
// `dreamvm-bif-erlang` (the setter) and `dreamvm-interp` (the match-spec engine
// and `system_info` read side) -- so a single canonical cell backs every access.
// ---------------------------------------------------------------------------

static TRACE_CONTROL_WORD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Read the current trace control word (OTP `db_get_trace_control_word`).
///
/// The read side for `erlang:system_info(trace_control_word)` and the
/// match-spec `get_tcw` opcode.
pub fn trace_control_word() -> u32 {
    TRACE_CONTROL_WORD.load(std::sync::atomic::Ordering::Acquire)
}

/// Set the trace control word, returning the previous value
/// (OTP `db_set_trace_control_word`: `erts_atomic32_xchg_relb`).
///
/// The write side for `erlang:system_flag(trace_control_word, V)` and the
/// match-spec `set_tcw` opcode. Callers are responsible for validating that
/// `value` fits in 32 bits before calling (OTP raises `badarg` otherwise).
pub fn set_trace_control_word(value: u32) -> u32 {
    TRACE_CONTROL_WORD.swap(value, std::sync::atomic::Ordering::Release)
}

// ---------------------------------------------------------------------------
// Scheduler bind type -- the VM-global CPU-bind order behind
// `erlang:system_flag(scheduler_bind_type, _)` (the write side, in
// `dreamvm-bif-erlang`) and `erlang:system_info(scheduler_bind_type)` (the read
// side, in `dreamvm-interp`).
//
// OTP stores it as a single `ErtsCpuBindOrder` (`erl_cpu_topology.c::
// cpu_bind_order`) shared by the setter (`erts_bind_schedulers`) and the reader
// (`erts_bound_schedulers_term`). It lives here in `dreamvm-process` -- below
// both crates -- so one canonical cell backs every access, exactly like
// `trace_control_word` above.
//
// DREAM is single-scheduler with no OS-affinity binding, so the bind order is a
// stored configuration value with no observable CPU-placement effect at N=1:
// OTP's own `system_info(scheduler_bindings)` reads `{unbound}` at N=1
// regardless of the bind type (verified live vs the mise-pinned OTP 29.0.5).
// What IS observable -- and what this cell reproduces exactly -- is the
// store / return-prior / read-back of the bind-type atom.
//
// `default_bind` is normalised to `thread_no_node_processor_spread` on store:
// OTP `#define`s `ERTS_CPU_BIND_DEFAULT_BIND` as a compile-time alias of
// `ERTS_CPU_BIND_THREAD_NO_NODE_PROCESSOR_SPREAD` (erl_cpu_topology.c:82), NOT a
// topology-derived value, so a `default_bind` set is indistinguishable from a
// `thread_no_node_processor_spread` set both on read-back and on the next call's
// returned prior value (verified live: setting `default_bind` reads back as
// `thread_no_node_processor_spread`, and the subsequent call's prior is
// `thread_no_node_processor_spread`).
// ---------------------------------------------------------------------------

static SCHEDULER_BIND_TYPE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(SCHED_BIND_UNBOUND);

const SCHED_BIND_UNBOUND: u8 = 0;
const SCHED_BIND_SPREAD: u8 = 1;
const SCHED_BIND_PROCESSOR_SPREAD: u8 = 2;
const SCHED_BIND_THREAD_SPREAD: u8 = 3;
const SCHED_BIND_THREAD_NO_NODE_PROCESSOR_SPREAD: u8 = 4;
const SCHED_BIND_NO_NODE_PROCESSOR_SPREAD: u8 = 5;
const SCHED_BIND_NO_NODE_THREAD_SPREAD: u8 = 6;
const SCHED_BIND_NO_SPREAD: u8 = 7;

/// The OTP atom name for a stored bind order. `default_bind` never appears here
/// -- it is normalised to `thread_no_node_processor_spread` on store, matching
/// OTP's `bound_schedulers_term`, which has no `default_bind` case.
fn scheduler_bind_order_name(order: u8) -> &'static str {
    match order {
        SCHED_BIND_SPREAD => "spread",
        SCHED_BIND_PROCESSOR_SPREAD => "processor_spread",
        SCHED_BIND_THREAD_SPREAD => "thread_spread",
        SCHED_BIND_THREAD_NO_NODE_PROCESSOR_SPREAD => "thread_no_node_processor_spread",
        SCHED_BIND_NO_NODE_PROCESSOR_SPREAD => "no_node_processor_spread",
        SCHED_BIND_NO_NODE_THREAD_SPREAD => "no_node_thread_spread",
        SCHED_BIND_NO_SPREAD => "no_spread",
        // SCHED_BIND_UNBOUND and, defensively, any unexpected value.
        _ => "unbound",
    }
}

/// Parse an OTP bind-type atom name to its stored order, normalising
/// `default_bind` to `thread_no_node_processor_spread` (OTP's compile-time
/// alias). Returns `None` for unrecognised names, matching OTP's final `else`
/// in `erts_bind_schedulers` (a `badarg`).
fn scheduler_bind_order_from_name(name: &str) -> Option<u8> {
    Some(match name {
        "unbound" => SCHED_BIND_UNBOUND,
        "spread" => SCHED_BIND_SPREAD,
        "processor_spread" => SCHED_BIND_PROCESSOR_SPREAD,
        "thread_spread" => SCHED_BIND_THREAD_SPREAD,
        "thread_no_node_processor_spread" | "default_bind" => {
            SCHED_BIND_THREAD_NO_NODE_PROCESSOR_SPREAD
        }
        "no_node_processor_spread" => SCHED_BIND_NO_NODE_PROCESSOR_SPREAD,
        "no_node_thread_spread" => SCHED_BIND_NO_NODE_THREAD_SPREAD,
        "no_spread" => SCHED_BIND_NO_SPREAD,
        _ => return None,
    })
}

/// Read the current scheduler bind type as its OTP atom name.
///
/// The read side for `erlang:system_info(scheduler_bind_type)`. Defaults to
/// `unbound` (DREAM applies no `+stbt` scheduler binding).
pub fn scheduler_bind_type_atom_name() -> &'static str {
    scheduler_bind_order_name(SCHEDULER_BIND_TYPE.load(std::sync::atomic::Ordering::Acquire))
}

/// Set the scheduler bind type from an OTP atom name, returning the PRIOR bind
/// type's atom name.
///
/// The write side for `erlang:system_flag(scheduler_bind_type, _)`. Returns
/// `None` if `name` is not a recognised bind-type atom, in which case the
/// setter raises `badarg` and the stored value is left unchanged. `default_bind`
/// is accepted and stored as `thread_no_node_processor_spread`.
pub fn set_scheduler_bind_type(name: &str) -> Option<&'static str> {
    let new = scheduler_bind_order_from_name(name)?;
    let prev = SCHEDULER_BIND_TYPE.swap(new, std::sync::atomic::Ordering::Release);
    Some(scheduler_bind_order_name(prev))
}

/// True when a non-`unbound` scheduler bind type is in effect (i.e. `+stbt` /
/// `+sbt` or `system_flag(scheduler_bind_type, _)` selected an actual spread).
///
/// The affinity layer (`dreamvm-sched`) gates real OS pinning on this: when it
/// returns `false`, scheduler threads stay unpinned and
/// `system_info(scheduler_bindings)` reads `{unbound, ...}`, byte-identical to a
/// stock node with no bind type set.
pub fn scheduler_bind_type_is_set() -> bool {
    SCHEDULER_BIND_TYPE.load(std::sync::atomic::Ordering::Acquire) != SCHED_BIND_UNBOUND
}

// ---------------------------------------------------------------------------
// Scheduler CPU bindings -- the REALIZED per-scheduler logical-CPU assignment
// behind `erlang:system_info(scheduler_bindings)`.
//
// OTP keeps a `scheduler2cpu_map[]` indexed by scheduler number, each entry
// carrying a `bound_id` (the logical CPU the scheduler thread is actually pinned
// to, or -1 when unbound). `erts_get_schedulers_binds` walks it and returns a
// tuple whose element `i` is `make_small(bound_id)` when bound, or the `unbound`
// atom when not (erl_cpu_topology.c:930). DREAM mirrors that here: a
// scheduler thread records its ACTUAL pin into slot `scheduler_no - 1` after
// `core_affinity::set_for_current` succeeds, so the observable reflects real
// pinning, never a mere intention (the plan/actual split is OTP's
// `bind_id`/`bound_id`).
//
// The cell lives in `dreamvm-process` -- below both `dreamvm-sched` (the
// writer, at thread start) and `dreamvm-interp` (the reader, in `system_info`)
// -- so one canonical map backs both, exactly like `scheduler_bind_type` above.
// Empty (the default) means no scheduler was pinned: the reader falls back to an
// all-`unbound` tuple sized to the scheduler count, so a node with no bind type
// set is byte-identical to stock OTP.
// ---------------------------------------------------------------------------

static SCHEDULER_BINDINGS: std::sync::Mutex<Vec<Option<u32>>> = std::sync::Mutex::new(Vec::new());

/// Record that the scheduler numbered `scheduler_no` (1-based, matching OTP's
/// scheduler ids) is pinned to logical CPU `core_id`. Grows the map as needed;
/// slots never explicitly recorded read back as `unbound`.
///
/// Called by `dreamvm-sched`'s affinity layer only after the OS pin syscall
/// (`core_affinity::set_for_current`) reports success, so the map only ever
/// holds bindings that are genuinely live.
pub fn record_scheduler_binding(scheduler_no: usize, core_id: u32) {
    let Some(idx) = scheduler_no.checked_sub(1) else {
        return;
    };
    let mut map = SCHEDULER_BINDINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() <= idx {
        map.resize(idx + 1, None);
    }
    map[idx] = Some(core_id);
}

/// Snapshot the realized scheduler->CPU bindings, indexed 0-based (scheduler 1
/// at index 0). `Some(core)` = pinned to that logical CPU; `None` (or a slot
/// past the end) = unbound. Empty means no scheduler was pinned.
///
/// The read side for `erlang:system_info(scheduler_bindings)`.
pub fn scheduler_bindings() -> Vec<Option<u32>> {
    SCHEDULER_BINDINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Clear the realized scheduler bindings (test hygiene: the map is VM-global, so
/// a test that records pins must reset it to keep sibling tests isolated).
pub fn clear_scheduler_bindings() {
    SCHEDULER_BINDINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

// ---------------------------------------------------------------------------
// Time-warp mode -- the VM-global time-warp setting selected by the
// `+C no_time_warp | single_time_warp | multi_time_warp` emulator flag at boot
// and read back by `erlang:system_info(time_warp_mode)` (the read side, in
// `dreamvm-interp`). Written once from `dreamvm-cli::configure_vm_flags` when
// `+C` is present.
//
// OTP has no runtime setter: `+C` is a boot-only flag
// (`erl_init.c::early_init` parses it into the time-offset mode; there is no
// `erlang:system_flag(time_warp_mode, _)` counterpart). The cell therefore has
// a write side used only at boot and a read side used by `system_info`. It
// lives here in `dreamvm-process` -- below both `dreamvm-interp` and
// `dreamvm-cli` -- so one canonical cell backs both, exactly like
// `scheduler_bind_type` above.
//
// OTP 29's DEFAULT (no `+C`) is `multi_time_warp`, NOT `no_time_warp`:
// `erl_init.c::set_default_time_adj` sets
// `*time_warp_mode_p = ERTS_MULTI_TIME_WARP_MODE` on every platform where
// `erts_check_time_adj_support` passes (Linux/macOS do). Verified live vs the
// mise-pinned OTP 29.0.5: `erl` with no `+C` reports `multi_time_warp`. The
// cell defaults to `multi_time_warp` to match a stock node.
//
// DREAM's actual time substrate is a stable-offset node (monotonic via
// `std::time::Instant`, offset fixed at boot). Every mode PERMITS a stable
// offset -- none REQUIRES the offset to jump -- so DREAM honestly honours
// whichever label `+C` selects; the coupled `time_offset` state and
// `tolerant_timeofday` reads (derived in `dreamvm-interp`) follow the mode.
// ---------------------------------------------------------------------------

static TIME_WARP_MODE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(TIME_WARP_MULTI);

const TIME_WARP_NO: u8 = 0;
const TIME_WARP_SINGLE: u8 = 1;
const TIME_WARP_MULTI: u8 = 2;

/// The OTP atom name for a stored time-warp mode. Any unexpected value maps to
/// the OTP default (`multi_time_warp`), defensively.
fn time_warp_mode_name(mode: u8) -> &'static str {
    match mode {
        TIME_WARP_NO => "no_time_warp",
        TIME_WARP_SINGLE => "single_time_warp",
        _ => "multi_time_warp",
    }
}

/// Parse an OTP time-warp mode atom name to its stored code. Returns `None`
/// for an unrecognised name (the caller leaves the stored value unchanged),
/// matching OTP's `erl_init.c` "Invalid time warp mode" rejection.
fn time_warp_mode_from_name(name: &str) -> Option<u8> {
    Some(match name {
        "no_time_warp" => TIME_WARP_NO,
        "single_time_warp" => TIME_WARP_SINGLE,
        "multi_time_warp" => TIME_WARP_MULTI,
        _ => return None,
    })
}

/// Read the node's time-warp mode as its OTP atom name.
///
/// The read side for `erlang:system_info(time_warp_mode)`. Defaults to
/// `multi_time_warp` (OTP 29's mode when `+C` is absent).
pub fn time_warp_mode_atom_name() -> &'static str {
    time_warp_mode_name(TIME_WARP_MODE.load(std::sync::atomic::Ordering::Acquire))
}

/// Set the node's time-warp mode from an OTP atom name (the `+C` boot flag).
///
/// Returns `false` for an unrecognised name, leaving the stored value
/// unchanged. Called once from the daemon boot path; OTP has no runtime
/// `system_flag` counterpart, so there is no return-prior semantics to mirror.
pub fn set_time_warp_mode(name: &str) -> bool {
    match time_warp_mode_from_name(name) {
        Some(mode) => {
            TIME_WARP_MODE.store(mode, std::sync::atomic::Ordering::Release);
            true
        }
        None => false,
    }
}

/// The detached entry intent for a pending BEAM child.
///
/// The production scheduler retains this value in
/// `ResidentExecution::PendingSpawn(PendingPlan::Beam)` until Store activation
/// installs the child's Task and lane membership atomically. The standalone
/// `ProcessTable` reference backend retains the same value on `Process` until
/// its direct pending-intent drain runs.
#[derive(Debug)]
#[cfg_attr(not(feature = "term-heap-kernel-migration"), derive(Clone))]
pub enum SpawnIntent {
    /// Direct module-function-args dispatch: child enters
    /// `module:function(args)` on its first scheduling slot. The primary
    /// shape produced by `erlang:spawn/3`, `spawn_link/3`, `spawn_opt/4`,
    /// and the arity-0 closure path of `spawn_opt(Fun, _)`.
    Mfa {
        /// Target module atom.
        module: dreamvm_term::AtomIndex,
        /// Target function name atom.
        function: dreamvm_term::AtomIndex,
        /// Positional arguments. Arity is derived from `args.len()`.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        args: Vec<dreamvm_term::OffHeapTerm>,
        /// Canonical cross-owner arguments in call order.
        ///
        /// An exact vector is used here because a valid MFA may have arity
        /// zero, while [`OwnedTermCohort`] deliberately rejects an empty
        /// cohort. Producers still validate common backing before converting
        /// a nonempty cohort into this retained purpose holder.
        #[cfg(feature = "term-heap-kernel-migration")]
        args: Vec<OwnedTerm>,
    },
    /// Spawn-a-fun intent recorded by `spawn_opt(Fun, _)` when `Fun`'s
    /// arity does not match the empty arg list. The scheduler dispatches
    /// the child to exit with `{badarity, {Fun, []}}` on its first slot;
    /// the parent has already observed a real pid synchronously. This
    /// matches OTP's `spawn_opt(F, O) when is_function(F) -> spawn_opt(
    /// erlang, apply, [F, []], O)` lowering without depending on the
    /// `erlang:apply/2` BIF being resolvable at the time of spawn.
    BadArityFun {
        /// The original fun term; surfaces as the first element of the
        /// inner badarity tuple `{Fun, []}`.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        closure: dreamvm_term::OffHeapTerm,
        /// Shared immutable fun value awaiting child installation.
        #[cfg(feature = "term-heap-kernel-migration")]
        closure: OwnedTerm,
    },
    /// Spawn intent recorded by the legacy two-tuple `spawn({M, F})` /
    /// `spawn_opt({M, F}, _)` form. OTP lowers `spawn({M,F}=MF) when
    /// is_atom(M), is_atom(F)` to `erlang:spawn(erlang, apply, [MF, []])`
    /// in `erlang.erl`, so the child runs
    /// `erlang:apply({M,F}, [])`. A 2-tuple is not a fun, so `apply/2`
    /// raises `error:{badfun, {M,F}}`. The scheduler dispatches the child
    /// to exit with `{{badfun, {M,F}}, [{erlang, apply, 2, []}]}` on its
    /// first slot (the OTP-exact reason + stacktrace, verified live against
    /// OTP 29.0.5); the parent has already observed a real pid synchronously.
    ///
    /// Recording the intent here -- rather than dispatching `{M, F}` as a
    /// direct `M:F/0` call -- is what keeps a malformed legacy-spawn from
    /// routing the child into the interpreter's MFA path, which on a
    /// resolvable-but-mismatching target tripped the `try_case` debug-assert
    /// (a host panic on user bytecode).
    BadFunTuple {
        /// The original `{M, F}` 2-tuple; surfaces as the `badfun` payload
        /// (`{badfun, {M, F}}`).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        tuple: dreamvm_term::OffHeapTerm,
        /// Shared immutable tuple awaiting child installation.
        #[cfg(feature = "term-heap-kernel-migration")]
        tuple: OwnedTerm,
    },
}

impl SpawnIntent {
    /// Compile-time ownership contract for a child entry intent.
    /// Arguments and error payloads are detached at the parent-child boundary.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Mfa {
                module,
                function,
                args,
            } => {
                let _: &AtomIndex = module;
                let _: &AtomIndex = function;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &Vec<dreamvm_term::OffHeapTerm> = args;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &Vec<OwnedTerm> = args;
            }
            Self::BadArityFun { closure } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &dreamvm_term::OffHeapTerm = closure;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &OwnedTerm = closure;
            }
            Self::BadFunTuple { tuple } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &dreamvm_term::OffHeapTerm = tuple;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &OwnedTerm = tuple;
            }
        }
    }

    /// Retain one prepared child argument cohort until exact child admission.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[must_use]
    pub fn resident_mfa(
        module: dreamvm_term::AtomIndex,
        function: dreamvm_term::AtomIndex,
        args: Vec<OwnedTerm>,
    ) -> Self {
        Self::Mfa {
            module,
            function,
            args,
        }
    }

    /// Retain one prepared bad-arity fun until exact child admission.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[must_use]
    pub fn resident_bad_arity_fun(closure: OwnedTerm) -> Self {
        Self::BadArityFun { closure }
    }

    /// Retain one prepared bad-fun tuple until exact child admission.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[must_use]
    pub fn resident_bad_fun_tuple(tuple: OwnedTerm) -> Self {
        Self::BadFunTuple { tuple }
    }

    /// Build an [`SpawnIntent::Mfa`], DETACHING each argument into the
    /// heap-independent off-heap (`Box`-RAII) cons form.
    ///
    /// This is a cross-process boundary (the args are built in the SPAWNING
    /// process's young arena, but the intent outlives the spawner's slot and
    /// is installed into the CHILD's registers later by `drain_spawn_intents`).
    /// With the arena collector, the spawner's
    /// slot-boundary GC runs BEFORE the spawn-intent drain, so an arg left
    /// pointing into the spawner's young `Region` is relocated / bulk-reclaimed
    /// out from under the still-pending intent -- a use-after-free the child
    /// then reads as a dangling or forwarded (`TAG_MOVED`) word. Detaching
    /// off-heap at construction makes the args immortal `Box`-RAII cons cells
    /// that no process GC ever relocates, exactly the boundary discipline ETS /
    /// `persistent_term` and message sends follow. This mirrors OTP's
    /// `erl_create_process`, which `copy_struct`s the spawn args into the new
    /// process rather than aliasing the spawner's heap (`erl_process.c`).
    ///
    /// With the snapshot collector, `copy_into` is behaviorally a clone.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn mfa(
        module: dreamvm_term::AtomIndex,
        function: dreamvm_term::AtomIndex,
        args: Vec<dreamvm_term::Term>,
    ) -> SpawnIntent {
        let args = args
            .into_iter()
            .map(|arg| dreamvm_term::OffHeapTerm::detach(&arg))
            .collect();
        SpawnIntent::Mfa {
            module,
            function,
            args,
        }
    }

    /// Build the bad-arity child-exit intent with a heap-independent copy of
    /// the original fun.
    ///
    /// The intent is installed on the child while the fun belongs to the
    /// parent. It can outlive the parent's current scheduler slot, so retaining
    /// the raw word would let the parent's next collection reclaim the fun
    /// before the child constructs its `badarity` reason.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn bad_arity_fun(closure: &dreamvm_term::Term) -> SpawnIntent {
        SpawnIntent::BadArityFun {
            closure: dreamvm_term::OffHeapTerm::detach(closure),
        }
    }

    /// Build the legacy bad-fun child-exit intent with a heap-independent copy
    /// of the original `{Module, Function}` tuple.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn bad_fun_tuple(tuple: &dreamvm_term::Term) -> SpawnIntent {
        SpawnIntent::BadFunTuple {
            tuple: dreamvm_term::OffHeapTerm::detach(tuple),
        }
    }

    /// The module atom this intent targets (when one applies). Used by
    /// the code server's purge orchestration to find processes pending
    /// dispatch into a soon-to-be-replaced module. `BadArityFun` and
    /// `BadFunTuple` intents have no MFA-level target (the child will exit
    /// before dispatch), so they return `None`.
    pub fn module_atom(&self) -> Option<&dreamvm_term::AtomIndex> {
        match self {
            SpawnIntent::Mfa { module, .. } => Some(module),
            SpawnIntent::BadArityFun { .. } | SpawnIntent::BadFunTuple { .. } => None,
        }
    }
}

/// The deactivation mode of a demonitor-class `{alias, Mode}` monitor
/// (`erlang:monitor/3`, OTP 24+). Stored per alias-monitor ref in
/// `ProcessRareState::alias_monitors_out`.
///
/// Both modes deactivate the alias when the monitor fires its DOWN; they differ
/// in whether a delivered reply ALSO deactivates it. `explicit_unalias` aliases
/// are not demonitor-class and are absent from that map entirely.
///
/// Mirrors OTP's `ERTS_ML_STATE_ALIAS_*` states.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AliasMonitorMode {
    /// `ERTS_ML_STATE_ALIAS_DEMONITOR`, what `gen:call/3` mints. The alias
    /// deactivates (and the monitor is removed) only when the monitor fires its
    /// DOWN.
    Demonitor,
    /// `ERTS_ML_STATE_ALIAS_ONCE` (`{alias, reply_demonitor}`). The alias
    /// deactivates AND the monitor is auto-removed on whichever comes first: the
    /// FIRST message delivered via the alias, or the monitor's DOWN. The
    /// reply-triggered half is handled at receiver-side alias-message
    /// conversion; the DOWN half is shared with [`Self::Demonitor`].
    ReplyDemonitor,
}

impl AliasMonitorMode {
    /// Compile-time ownership contract for alias monitor state.
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Demonitor | Self::ReplyDemonitor => {}
        }
    }
}

// ---------------------------------------------------------------------------
// ProcessRareState -- the lazily-allocated cold cluster
// ---------------------------------------------------------------------------

/// The rarely-touched process state, hoisted off the hot `Process` record into
/// a lazily-allocated box.
///
/// `Process` carries many fields that are empty for the overwhelming common
/// case (a process that never suspends, never drives an async unlink, never
/// calls `io:setopts`, never traps an io_reply, never serves a cross-scheduler
/// introspect reply, never drives a `purge`, never enables `save_calls`, and
/// never draws from `rand:*`, never parks cross-process introspection, and never
/// queues a deferred process-dictionary write). Inlining empty
/// `HashMap`/`HashSet`/`Vec`
/// collections directly on `Process` taxed every spawn (zeroing the inline
/// representations) and every `Process::drop` (running each empty collection's
/// `Drop`) and pushed the hot `status`/`flags`/`reductions` reads across more
/// cache lines. OTP keeps this kind of rare state off the PCB hot path; this
/// box is DREAM's analogue.
///
/// The box is `None` until the first cold-field access. Access goes through
/// [`Process::rare_mut`], which materialises the box on demand (one heap
/// allocation, once per process lifetime, paid only by processes that actually
/// use a rare feature). A process that never touches a rare field pays zero
/// for this cluster at spawn, at every slot, and at exit.
///
/// ## What stays on `Process` (the hot path)
///
/// Identity (`pid`), the heap, the inbox, `flags`, `status`, `reductions`,
/// the trap slot, and the receive-after timer state -- all touched on the
/// per-slot hot path and kept inline. Higher-order callback continuations are
/// interpreter execution state and therefore live on `ProcessImpl`, not this
/// lifecycle record. The pdict/introspect bridge queues
/// do not stay inline; they live on this cold state because they are almost
/// always empty, and their hot checks use non-materialising helpers so a process
/// that never uses them still pays nothing. The monitor/link machinery lives
/// here too (see the
/// `links` / `monitors_*` fields below): most processes have empty
/// monitor/link sets, so the box is `None` and the per-exit walk degrades to a
/// cheap `rare_opt` None-check; a process that actually holds monitors/links
/// materialises the box and the exit walk processes them.
///
/// ## Layout guard
///
/// `process_hot_record_stays_compact` (in `tests`) pins the post-hoist
/// `size_of::<Process>()` so a future field addition lands in the right
/// cluster rather than silently re-inflating the hot record.
/// The origin half of a port monitor placed by a process
/// (`erlang:monitor(port, PortOrName)`).
///
/// Stored in `ProcessRareState`'s `port_monitors_out` map keyed by the monitor
/// ref. The port half -- the observer entry that drives
/// `port_info(monitored_by)` and the port-death DOWN -- lives in
/// `dreamvm_port::PortTable`'s `monitored_by` set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortMonitorOut {
    /// The monitored port.
    pub port: DreamPort,
    /// `Some(Name)` when the monitor was created by a registered port name: the
    /// DOWN object and the `process_info(monitors)` object are then `{Name,
    /// node()}`, not the bare port (mirroring a by-name process monitor). The
    /// node is always the local node (ports are node-local), so only the name is
    /// stored. `None` for a by-handle monitor.
    pub name: Option<AtomIndex>,
}

/// Allocation-complete selected origin half of one port monitor.
///
/// The guard keeps the exact process mutable until the port-table target half
/// has also reserved its storage. Committing then installs the already-minted
/// reference without growing the process-owned authority map.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a prepared port-monitor origin must commit before release"]
pub struct PreparedPortMonitorOrigin<'process> {
    process: &'process mut Process,
    monitor_ref: DreamRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedPortMonitorOrigin<'_> {
    /// Exact fresh monitor reference retained by this origin preparation.
    #[must_use]
    pub fn monitor_ref(&self) -> &DreamRef {
        &self.monitor_ref
    }

    /// Commit the origin half without allocation.
    pub fn commit(self, monitor: PortMonitorOut) {
        let displaced = self
            .process
            .rare_mut()
            .port_monitors_out
            .insert(self.monitor_ref, monitor);
        debug_assert!(
            displaced.is_none(),
            "a fresh selected port-monitor ref cannot displace an origin"
        );
    }
}

impl PortMonitorOut {
    /// Compile-time ownership contract for a process-owned port monitor.
    fn assert_gc_field_contract(&self) {
        let Self { port, name } = self;
        let _: &DreamPort = port;
        let _: &Option<AtomIndex> = name;
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum RefRegistryKey {
    Local(LocalRefKey),
    External(ExternalRefKey),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct LocalRefKey {
    ids: [u32; erly_symbols::REF_MAX_IDS],
    len: u8,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ExternalRefKey {
    node: erly_symbols::Atom,
    creation: u32,
    ids: [u32; erly_symbols::REF_MAX_IDS],
    len: u8,
}

fn normalized_ref_words(reference: &DreamRef) -> ([u32; erly_symbols::REF_MAX_IDS], u8) {
    let ids = reference.ids();
    let normalized_len = ids
        .iter()
        .rposition(|word| *word != 0)
        .map_or(0, |index| index + 1);
    let mut words = [0; erly_symbols::REF_MAX_IDS];
    words[..normalized_len].copy_from_slice(&ids[..normalized_len]);
    (words, normalized_len as u8)
}

impl RefRegistryKey {
    fn for_domain(reference: &DreamRef, domain: &VmIdentityDomain) -> Option<Self> {
        let (ids, len) = normalized_ref_words(reference);
        if reference.local_parts(domain).is_some() {
            return Some(Self::Local(LocalRefKey { ids, len }));
        }
        if reference.is_internal() {
            return None;
        }
        Some(Self::External(ExternalRefKey {
            node: reference.node_atom(),
            creation: reference.creation(),
            ids,
            len,
        }))
    }
}

/// Ref-keyed authority map bound to one process's exact VM domain.
///
/// The private key separates exact local provenance from external BEAM value
/// identity. The retained full wrapper remains available for DOWN terms and
/// wire projection without making its lifecycle-bearing equality the map key.
#[doc(hidden)]
#[derive(Clone)]
pub struct RefRegistryMap<V> {
    domain: VmIdentityDomain,
    entries: HashMap<RefRegistryKey, (DreamRef, V)>,
}

impl<V> RefRegistryMap<V> {
    /// Compile-time ownership contract for the registry's own storage.
    /// The caller remains responsible for linking the value type's contract.
    fn assert_gc_storage_contract(&self) {
        let Self { domain, entries } = self;
        let _: &VmIdentityDomain = domain;
        let _: &HashMap<RefRegistryKey, (DreamRef, V)> = entries;
    }

    pub(crate) fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            entries: HashMap::new(),
        }
    }

    fn domain(&self) -> &VmIdentityDomain {
        &self.domain
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.entries.try_reserve(additional)
    }

    pub fn insert(&mut self, reference: DreamRef, value: V) -> Option<V> {
        let key = RefRegistryKey::for_domain(&reference, self.domain())
            .expect("a foreign internal ref cannot enter another VM's authority map");
        self.entries
            .insert(key, (reference, value))
            .map(|(_, value)| value)
    }

    pub fn get(&self, reference: &DreamRef) -> Option<&V> {
        let key = RefRegistryKey::for_domain(reference, self.domain())?;
        self.entries.get(&key).map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, reference: &DreamRef) -> Option<&mut V> {
        let key = RefRegistryKey::for_domain(reference, self.domain())?;
        self.entries.get_mut(&key).map(|(_, value)| value)
    }

    pub fn remove(&mut self, reference: &DreamRef) -> Option<V> {
        let key = RefRegistryKey::for_domain(reference, self.domain())?;
        self.entries.remove(&key).map(|(_, value)| value)
    }

    pub fn contains_key(&self, reference: &DreamRef) -> bool {
        self.get(reference).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&DreamRef, &V)> {
        self.entries
            .values()
            .map(|(reference, value)| (reference, value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &DreamRef> {
        self.entries.values().map(|(reference, _)| reference)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.values().map(|(_, value)| value)
    }

    pub fn drain(&mut self) -> impl Iterator<Item = (DreamRef, V)> + '_ {
        self.entries
            .drain()
            .map(|(_, (reference, value))| (reference, value))
    }
}

impl<V> Extend<(DreamRef, V)> for RefRegistryMap<V> {
    fn extend<T: IntoIterator<Item = (DreamRef, V)>>(&mut self, iter: T) {
        for (reference, value) in iter {
            self.insert(reference, value);
        }
    }
}

impl<V> std::ops::Index<&DreamRef> for RefRegistryMap<V> {
    type Output = V;

    fn index(&self, reference: &DreamRef) -> &Self::Output {
        self.get(reference)
            .expect("reference authority-map entry is absent")
    }
}

/// Ref-keyed authority set bound to one process's exact VM domain.
#[doc(hidden)]
#[derive(Clone)]
pub struct RefRegistrySet {
    domain: VmIdentityDomain,
    entries: HashMap<RefRegistryKey, DreamRef>,
}

impl RefRegistrySet {
    /// Compile-time ownership contract for reference-only set storage.
    fn assert_gc_field_contract(&self) {
        let Self { domain, entries } = self;
        let _: &VmIdentityDomain = domain;
        let _: &HashMap<RefRegistryKey, DreamRef> = entries;
    }

    fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            entries: HashMap::new(),
        }
    }

    fn domain(&self) -> &VmIdentityDomain {
        &self.domain
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.entries.try_reserve(additional)
    }

    pub fn insert(&mut self, reference: DreamRef) -> bool {
        let key = RefRegistryKey::for_domain(&reference, self.domain())
            .expect("a foreign internal ref cannot enter another VM's authority set");
        self.entries.insert(key, reference).is_none()
    }

    pub fn contains(&self, reference: &DreamRef) -> bool {
        let Some(key) = RefRegistryKey::for_domain(reference, self.domain()) else {
            return false;
        };
        self.entries.contains_key(&key)
    }

    pub fn remove(&mut self, reference: &DreamRef) -> bool {
        let Some(key) = RefRegistryKey::for_domain(reference, self.domain()) else {
            return false;
        };
        self.entries.remove(&key).is_some()
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum PidRegistryKey {
    Local {
        id: u32,
        serial: u32,
    },
    External {
        node: erly_symbols::Atom,
        creation: u32,
        id: u32,
        serial: u32,
    },
}

impl PidRegistryKey {
    fn for_domain(pid: &Pid, domain: &VmIdentityDomain) -> Option<Self> {
        if let Some((id, serial)) = pid.local_parts(domain) {
            return Some(Self::Local { id, serial });
        }
        if pid.is_internal() {
            return None;
        }
        Some(Self::External {
            node: pid.node_atom(),
            creation: pid.creation(),
            id: pid.id(),
            serial: pid.serial(),
        })
    }
}

/// PID-keyed authority map bound to one process's exact VM domain.
///
/// The stable private key never changes when an internal identity domain
/// activates or stops distribution. The retained wrapper preserves exact
/// provenance and any external node-incarnation lease.
#[doc(hidden)]
pub struct PidRegistryMap<V> {
    domain: VmIdentityDomain,
    entries: HashMap<PidRegistryKey, (Pid, V)>,
}

impl<V> PidRegistryMap<V> {
    /// Compile-time ownership contract for the registry's own storage.
    /// The caller remains responsible for linking the value type's contract.
    fn assert_gc_storage_contract(&self) {
        let Self { domain, entries } = self;
        let _: &VmIdentityDomain = domain;
        let _: &HashMap<PidRegistryKey, (Pid, V)> = entries;
    }

    pub(crate) fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            entries: HashMap::new(),
        }
    }

    pub(crate) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.entries.try_reserve(additional)
    }

    pub fn insert(&mut self, pid: Pid, value: V) -> Option<V> {
        let key = PidRegistryKey::for_domain(&pid, &self.domain)
            .expect("a foreign internal pid cannot enter another VM's authority map");
        self.entries
            .insert(key, (pid, value))
            .map(|(_, value)| value)
    }

    pub fn get(&self, pid: &Pid) -> Option<&V> {
        let key = PidRegistryKey::for_domain(pid, &self.domain)?;
        self.entries.get(&key).map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, pid: &Pid) -> Option<&mut V> {
        let key = PidRegistryKey::for_domain(pid, &self.domain)?;
        self.entries.get_mut(&key).map(|(_, value)| value)
    }

    pub fn remove(&mut self, pid: &Pid) -> Option<V> {
        let key = PidRegistryKey::for_domain(pid, &self.domain)?;
        self.entries.remove(&key).map(|(_, value)| value)
    }

    pub fn contains_key(&self, pid: &Pid) -> bool {
        self.get(pid).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Pid, &V)> {
        self.entries.values().map(|(pid, value)| (pid, value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &Pid> {
        self.entries.values().map(|(pid, _)| pid)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.values().map(|(_, value)| value)
    }

    pub fn drain(&mut self) -> impl Iterator<Item = (Pid, V)> + '_ {
        self.entries.drain().map(|(_, pair)| pair)
    }
}

/// PID-keyed authority set with stable lifecycle-independent keys.
#[doc(hidden)]
pub struct PidRegistrySet(PidRegistryMap<()>);

impl PidRegistrySet {
    /// Compile-time ownership contract for pid-only set storage.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self(inner) = self;
        let _: &PidRegistryMap<()> = inner;
        let _: fn(&PidRegistryMap<()>) = PidRegistryMap::<()>::assert_gc_storage_contract;
    }

    pub(crate) fn new(domain: VmIdentityDomain) -> Self {
        Self(PidRegistryMap::new(domain))
    }

    pub(crate) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.0.try_reserve(additional)
    }

    pub fn insert(&mut self, pid: Pid) -> bool {
        self.0.insert(pid, ()).is_none()
    }

    pub fn contains(&self, pid: &Pid) -> bool {
        self.0.contains_key(pid)
    }

    pub fn remove(&mut self, pid: &Pid) -> bool {
        self.0.remove(pid).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Pid> {
        self.0.keys()
    }

    /// Clone the retained identities in current BEAM PID order.
    ///
    /// Authority storage stays hash-based on lifecycle-stable private keys;
    /// callers use this cold snapshot only where OTP exposes deterministic
    /// link-tree traversal order.
    pub fn sorted_values(&self) -> Vec<Pid> {
        let mut values: Vec<_> = self.iter().cloned().collect();
        values.sort();
        values
    }

    pub fn drain(&mut self) -> impl Iterator<Item = Pid> + '_ {
        self.0.drain().map(|(pid, ())| pid)
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum PortRegistryKey {
    Local(u64),
    External {
        node: erly_symbols::Atom,
        creation: u32,
        id: u64,
    },
}

impl PortRegistryKey {
    fn for_domain(port: &DreamPort, domain: &VmIdentityDomain) -> Option<Self> {
        if let Some(id) = port.local_parts(domain) {
            return Some(Self::Local(id));
        }
        if port.is_internal() {
            return None;
        }
        Some(Self::External {
            node: port.node_atom(),
            creation: port.creation(),
            id: port.id(),
        })
    }
}

/// Port-keyed authority set with stable lifecycle-independent keys.
#[doc(hidden)]
pub struct PortRegistryMap<V> {
    domain: VmIdentityDomain,
    entries: HashMap<PortRegistryKey, (DreamPort, V)>,
}

impl<V> PortRegistryMap<V> {
    /// Compile-time ownership contract for the registry's own storage.
    /// The caller remains responsible for linking the value type's contract.
    pub(crate) fn assert_gc_storage_contract(&self) {
        let Self { domain, entries } = self;
        let _: &VmIdentityDomain = domain;
        let _: &HashMap<PortRegistryKey, (DreamPort, V)> = entries;
    }

    pub(crate) fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            entries: HashMap::new(),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.entries.try_reserve(additional)
    }

    pub fn insert(&mut self, port: DreamPort, value: V) -> Option<V> {
        let key = PortRegistryKey::for_domain(&port, &self.domain)
            .expect("a foreign internal port cannot enter another VM's authority map");
        self.entries
            .insert(key, (port, value))
            .map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, port: &DreamPort) -> Option<&mut V> {
        let key = PortRegistryKey::for_domain(port, &self.domain)?;
        self.entries.get_mut(&key).map(|(_, value)| value)
    }

    pub fn get(&self, port: &DreamPort) -> Option<&V> {
        let key = PortRegistryKey::for_domain(port, &self.domain)?;
        self.entries.get(&key).map(|(_, value)| value)
    }

    pub fn remove(&mut self, port: &DreamPort) -> Option<V> {
        let key = PortRegistryKey::for_domain(port, &self.domain)?;
        self.entries.remove(&key).map(|(_, value)| value)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&DreamPort, &V)> {
        self.entries.values().map(|(port, value)| (port, value))
    }
}

/// Port-keyed authority set with stable lifecycle-independent keys.
#[doc(hidden)]
pub struct PortRegistrySet(PortRegistryMap<()>);

impl PortRegistrySet {
    /// Compile-time ownership contract for port-only set storage.
    fn assert_gc_field_contract(&self) {
        let Self(inner) = self;
        let _: &PortRegistryMap<()> = inner;
        let _: fn(&PortRegistryMap<()>) = PortRegistryMap::<()>::assert_gc_storage_contract;
    }

    fn new(domain: VmIdentityDomain) -> Self {
        Self(PortRegistryMap::new(domain))
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.0.try_reserve(additional)
    }

    pub fn insert(&mut self, port: DreamPort) -> bool {
        self.0.insert(port, ()).is_none()
    }

    pub fn contains(&self, port: &DreamPort) -> bool {
        self.0.get(port).is_some()
    }

    pub fn remove(&mut self, port: &DreamPort) -> bool {
        self.0.remove(port).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &DreamPort> {
        self.0.iter().map(|(port, ())| port)
    }
}

/// Exact process-local generation of one selected signal-fold transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentSignalFoldRequest {
    generation: core::num::NonZeroU64,
}

/// Admission result for the next arrival-ordered selected signal fold.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSignalFoldAdmission {
    /// The next signal is rootless control work handled synchronously.
    NotFront,
    /// The original signal is rooted in the process holder and its exact inbox
    /// position now contains the matching rootless placeholder.
    Accepted(ResidentSignalFoldRequest),
    /// Cold-state allocation or generation reservation must be retried.
    Retry,
}

/// Rootless semantic view of one retained selected signal.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSignalFoldSnapshot {
    Exit {
        from: Pid,
        origin: crate::ResidentSignalExitOrigin,
        reason: ResidentSignalFoldReason,
        link_exit: bool,
        normal_kills: bool,
        has_trace_token: bool,
        alias_priority: bool,
    },
    PortExit {
        from: DreamPort,
        reason: ResidentSignalFoldReason,
    },
    Down {
        ref_id: DreamRef,
        object: crate::MonitorObject,
        tagged: bool,
    },
    AliasMessage {
        alias: DreamRef,
        priority: bool,
    },
}

/// Rootless exit-reason class retained by a signal-fold snapshot.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSignalFoldReason {
    Normal,
    SystemLimit,
    Kill,
    Killed,
    Abnormal,
}

/// One bounded message plan whose local roots are exactly the signal-fold
/// category in holder traversal order.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentSignalFoldMessagePlan {
    plan: PreparedTermBuildPlan,
    root_count: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSignalFoldMessagePlan {
    #[doc(hidden)]
    pub fn into_parts(self) -> (PreparedTermBuildPlan, usize) {
        (self.plan, self.root_count)
    }
}

/// Original signal retained while its exact inbox slot contains a rootless
/// generation marker.
#[cfg(feature = "term-heap-kernel-migration")]
struct ResidentSignalFoldHolder {
    request: ResidentSignalFoldRequest,
    signal: Signal,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSignalFoldHolder {
    fn root_count(&self) -> usize {
        let mut count = 0usize;
        self.signal.execution_root_count(|_| {
            count = count
                .checked_add(1)
                .expect("signal-fold root count overflowed");
        });
        count
    }

    fn visit_roots_mut<'roots>(&'roots mut self, mut visit: impl FnMut(&'roots mut ExecutionWord)) {
        self.signal.visit_execution_roots_mut(|_, slot| visit(slot));
    }
}

/// The cold half of a process's state, allocated on first use.
///
/// A `Process` is one of the most numerous objects in a running VM, so state
/// that most processes never touch does not live inline. Links, monitors,
/// aliases, suspension bookkeeping, io options, pending introspection and
/// system tasks, deferred message builders, and the fiber park all live here,
/// behind a `Box` that a process only pays for once it uses one of them.
///
/// Reach it through [`Process::rare_mut`] to write, which materialises the box,
/// and [`Process::rare_opt`] or [`Process::rare_opt_mut`] to read without
/// forcing that allocation: a hot path checking whether a process has links at
/// all must not allocate the cluster for every process that has none.
///
/// The fields are public because the scheduler and interpreter maintain them
/// directly. Two of them are subsets of others and must stay that way:
/// `priority_links` of `links`, and `priority_monitors_out` of
/// `monitors_out`. Whatever removes the relationship removes its priority mark
/// in the same step.
pub struct ProcessRareState {
    /// Process-local sequential-trace Lamport clock.
    ///
    /// Materialized with the first token because tokenless processes never
    /// consult or advance it.
    pub(crate) seq_trace_clock: i64,
    /// Serial observed at the most recent token-carrying receive.
    pub(crate) seq_trace_lastcnt: i64,
    /// The process's explicit pending-work constraints.
    ///
    /// VM defaults stay in the shared table store. Keeping only an actual
    /// constraint here leaves the common process's cold-state box unallocated.
    pub(crate) pending_work_limits: Option<PendingWorkLimits>,
    /// Monotonic generation for process-owned bounded send detach slots.
    #[cfg(feature = "term-heap-kernel-migration")]
    resident_send_detach_generation: u64,
    /// Exact bounded send detach retained while its upper holder is rootless.
    #[cfg(feature = "term-heap-kernel-migration")]
    resident_send_detach: Option<(
        crate::ResidentSendSourceDetachRequest,
        crate::ResidentSendSourceDetachSession,
    )>,
    /// Monotonic generation for the distinct native-mailbox detach slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    resident_native_mailbox_detach_generation: u64,
    /// Bounded current-message detach whose inbox candidate remains installed.
    #[cfg(feature = "term-heap-kernel-migration")]
    resident_native_mailbox_detach: Option<(
        crate::ResidentNativeMailboxDetachRequest,
        crate::ResidentNativeMailboxDetachSession,
    )>,
    /// Independent rootless scan position for one native fiber `recv_refs`.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_native_ref_cursor: Option<ResidentMailboxAwaitCursor>,
    /// Monotonic generation for the arrival-ordered selected signal fold.
    #[cfg(feature = "term-heap-kernel-migration")]
    resident_signal_fold_generation: u64,
    /// Exact signal removed from its inbox box while a rootless marker keeps
    /// the original arrival position occupied.
    #[cfg(feature = "term-heap-kernel-migration")]
    resident_signal_fold: Option<ResidentSignalFoldHolder>,
    /// Monotonic identity for one selected native mailbox await.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_mailbox_await_generation: u64,
    /// Exact selected mailbox-await lifecycle, including its sole temporary
    /// resident message root after a match.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_mailbox_await: Option<SelectedMailboxAwaitState>,
    /// Messages already forwarded out of the VM inbox but not yet received by
    /// this native process body's async or thread execution home.
    pub native_pending_messages: Option<PendingMessageTracker>,
    /// Owner-heap mailbox builders keyed by the id carried in the matching
    /// arrival-ordered `Signal::DeferredMessage` placeholder.
    pub deferred_message_builders: HashMap<u64, Box<dyn DeferredMessageBuilder>>,
    /// Next process-local deferred-message id.
    pub next_deferred_message_id: u64,
    /// The nodes this process watches with `erlang:monitor_node/{2,3}`, as an
    /// ordered multiset of node names.
    ///
    /// A separate surface from `ProcessFlags::monitor_nodes`: that one is
    /// `net_kernel:monitor_nodes/{1,2}`, a subscription to *every* topology
    /// change with an Info shape; this one watches one named node and delivers
    /// only the bare `{nodedown, Node}`.
    ///
    /// OTP keeps a per-process `ERTS_MON_TYPE_NODE` monitor per node with a
    /// reference count: `monitor_node(Node, true)` increments it,
    /// `monitor_node(Node, false)` decrements it, and when the connection drops
    /// the process receives one `{nodedown, Node}` *per outstanding count*
    /// (`erl_proc_sig_queue.c::convert_to_nodedown_messages` loops
    /// `mdep->u.refc` times). A multiset of node names reproduces that exactly:
    /// push on `true`, remove one matching entry on `false`, and drain every
    /// matching entry when the node goes down.
    ///
    /// Cold: watching a node by name is rare enough that the hot record must
    /// not carry the vector (`process_hot_record_stays_compact`).
    ///
    /// OTP: `dist.c::monitor_node` (the `ERTS_MON_TYPE_NODE` tree) and
    /// `erl_proc_sig_queue.c::convert_to_nodedown_messages` (the emit).
    pub node_monitors: Vec<erly_symbols::Atom>,

    /// The bidirectional link set: pids this process is linked to. Empty for
    /// the common (unlinked) process; materialised on the first `link/1` /
    /// `spawn_link` and walked on exit to propagate exit signals.
    ///
    /// Storage uses lifecycle-stable private keys; BEAM-visible traversal
    /// takes an explicitly sorted wrapper snapshot matching C BEAM's
    /// `erts_link_tree` order.
    pub links: PidRegistrySet,

    /// Peers linked with the EEP-76 `[priority]` option. A pure additive
    /// overlay on [`Self::links`]; empty for the common path. Hoisted twin of
    /// the former inline `priority_links`.
    pub priority_links: PidRegistrySet,

    /// Monitors this process placed on other processes. Keyed by the monitor
    /// [`DreamRef`]; each value retains one typed pid-or-name target. A name
    /// target carries its visible object and any resolved local pid together,
    /// so parallel maps cannot disagree. See the `monitors_out` cleanup
    /// contract (two-half invariant) documented on the former inline field.
    pub monitors_out: RefRegistryMap<OutgoingMonitorTarget>,

    /// Selected custom DOWN tags owned by this monitor origin.
    ///
    /// The default runtime keeps detached compatibility terms in the physical
    /// resident store. Selected distributed spawn retains the exact immutable
    /// tag beside its canonical monitor origin until the matching DOWN builds
    /// under this process's destination owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub selected_monitor_tags: RefRegistryMap<OwnedTerm>,

    /// Monitor refs placed with the `[priority]` option (OTP 28+). A subset of
    /// [`Self::monitors_out`]'s keys. Hoisted twin of the former inline
    /// `priority_monitors_out`.
    pub priority_monitors_out: RefRegistrySet,

    /// Monitor refs placed with a demonitor-class `{alias, Mode}` option
    /// (OTP 24+; what `gen:call/3` mints), each mapped to its deactivation
    /// mode. A subset of [`Self::monitors_out`]'s keys. Hoisted twin of the
    /// former inline `alias_monitors_out`.
    ///
    /// Both modes deactivate the alias when the monitor fires its DOWN; the
    /// mode distinguishes what ELSE deactivates it. [`AliasMonitorMode::Demonitor`]
    /// (`gen:call/3`) deactivates only on DOWN. [`AliasMonitorMode::ReplyDemonitor`]
    /// ALSO deactivates -- and auto-removes the monitor -- on the FIRST message
    /// delivered via the alias (OTP `ERTS_ML_STATE_ALIAS_ONCE`). An
    /// `explicit_unalias` alias is absent from this map (it survives the DOWN).
    pub alias_monitors_out: RefRegistryMap<AliasMonitorMode>,

    /// Port monitors this process placed (`erlang:monitor(port, PortOrName)`),
    /// keyed by the monitor [`DreamRef`]. The origin half of a port monitor: the
    /// target half lives in the per-scheduler `dreamvm_port::PortTable`'s
    /// `monitored_by` set. Kept separate from [`Self::monitors_out`]
    /// (which is process-typed, `DreamRef -> Pid`) because a port target is a
    /// [`DreamPort`], not a [`Pid`], and the DOWN carries `port` rather than
    /// `process`.
    ///
    /// Consulted by `process_info(Pid, monitors)` -- reports `{port, Port}` for
    /// a by-handle monitor or `{port, {Name, Node}}` for a by-name one -- and by
    /// `demonitor/1,2`, which uses the stored `port` to find the port whose
    /// `monitored_by` set to clear.
    pub port_monitors_out: RefRegistryMap<PortMonitorOut>,

    /// Outstanding distributed-spawn requests initiated by this process.
    ///
    /// OTP stores the same state as pending `ERTS_MON_TYPE_DIST_PROC` entries
    /// in the requester's monitor tree. Keeping it in the process's cold state
    /// makes ownership explicit. Process teardown transfers any sent
    /// link/monitor cleanup into a VM-wide
    /// cold registry. The map is materialised only for a process that uses
    /// distributed spawn.
    pub dist_spawn_reply_state: RefRegistryMap<crate::table::DistSpawnReplyState>,

    /// Monitors other processes placed on this process. Keyed by the monitor
    /// ref; walked on exit to deliver DOWN. Hoisted twin of the former inline
    /// `monitors_in`.
    pub monitors_in: RefRegistryMap<Pid>,

    /// Registered-name override for the DOWN `Object` of a name-target monitor.
    /// A subset of [`Self::monitors_in`]'s keys. Hoisted twin of the former
    /// inline `name_monitors_in`.
    pub name_monitors_in: RefRegistryMap<AtomIndex>,

    /// Pending unlink operations initiated by this process (async unlink
    /// protocol). Maps `Target -> unlink_id`; the link is removed from this
    /// side only on receipt of `Signal::UnlinkAck`. OTP: `ErtsILink::unlinking`,
    /// set in `unlink_1` and cleared in `handle_unlink_ack`.
    pub links_unlinking: PidRegistryMap<u64>,

    /// Per-suspender nested suspend counts (`erlang:suspend_process/1,2`).
    /// Non-empty iff this process is scheduler-suspended. OTP:
    /// `erts_internal_suspend_process_2` / `resume_process_1` (the
    /// `ErtsMonitorSuspend` per-origin tree).
    pub suspenders: PidRegistryMap<u32>,

    /// Origin-side mirror of `suspenders`: targets this process is currently
    /// suspending. Kept so a suspender's exit can release its outstanding
    /// suspends without an O(N) table walk.
    pub suspending: PidRegistrySet,

    /// Cross-scheduler origin half of `suspending` (#138): targets on a
    /// sibling scheduler this process is suspending. An over-approximation
    /// drained as idempotent `CrossSchedSignal::ReleaseSuspend` on exit.
    pub suspending_remote: PidRegistrySet,

    /// Distribution controller ports this process is parked on because it
    /// drove a peer's outbound queue over the `+zdbbl` busy limit
    /// (`busy_dist_port` back-pressure). OTP: the busy-dist-port suspend and
    /// resume sites.
    pub dist_busy_ports: PortRegistrySet,

    /// Per-process IO-server option storage for `io:setopts/{1,2}` /
    /// `io:getopts/{0,1}`. Stored on the calling process as a divergence from
    /// OTP (opts live on the io_server).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub io_opts: HashMap<AtomIndex, Term>,
    /// Resident I/O option values, indexed by canonical atom identity.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) io_opts: HashMap<AtomIndex, ExecutionWord>,

    /// Pending `io_reply` waiters registered by the synchronous
    /// `io:format` round-trip (Phase B). Keyed by the minted ref; the shared
    /// slot is filled when `{io_reply, Ref, Reply}` arrives. OTP:
    /// `lib/stdlib/src/io.erl::execute_request/3`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub io_reply_waiters: RefRegistryMap<IoReplyCell>,
    /// Move-only detached replies waiting for destination-heap installation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) io_reply_waiters: RefRegistryMap<IoReplyCell>,

    /// Pending cross-scheduler `process_info` / `check_process_code` reply
    /// waiters (the N>1 RESUME leg). At N=1 this is never populated.
    pub introspect_reply_waiters: RefRegistryMap<IntrospectReplyCell>,

    /// In-flight `soft_purge` / `purge` fan-out state.
    /// `Some` only while this process is trapped mid-purge.
    pub pending_purge_scan: Option<PendingPurgeScan>,

    /// Ring buffer of the most recent external calls (`process_flag(save_calls,
    /// N)`). Non-empty only when `flags.save_calls_depth` is `Some`. OTP:
    /// `erts_psd.h::ERTS_PSD_SAVED_CALLS_BUF`.
    pub last_calls: VecDeque<(AtomIndex, AtomIndex, u32)>,

    /// Per-process PRNG state for `rand:*`. `None` until the first `rand:*`
    /// draw lazily seeds from system time + the pid hash. The boxed-slice
    /// length encodes the algorithm family (4 or 18 words).
    pub rand_state: Option<Box<[u64]>>,

    /// Deferred pdict writes produced by `rand:*` BIFs.
    ///
    /// Empty at scheduling boundaries and only populated by rare `rand:*`
    /// calls, so it lives with the cold cluster. The interpreter drains and
    /// clears it through non-materialising `Process` helpers so the usual
    /// process-BIF dispatch path does not allocate this box.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub pending_pdict_writes: Vec<(Term, Term)>,
    /// Resident process-dictionary writes awaiting the exact slot terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_pdict_writes: Vec<(ExecutionWord, ExecutionWord)>,

    /// Parked cross-process introspection requests.
    ///
    /// Empty for ordinary processes; populated only while a target must serve
    /// `process_info` / `check_process_code` from its own slot or saved state.
    /// Kept cold so ordinary processes do not carry an empty `Vec`.
    pub pending_introspect: Vec<PendingIntrospect>,

    /// Exact lifecycle holder recorded before selected introspection admission.
    ///
    /// This rootless scalar remains armed while a fallible pending-holder
    /// reservation retries with the boxed request still in the Inbox. It lives
    /// beside that rare request queue so ordinary processes pay no hot-record
    /// footprint for introspection.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_introspect_admission_status: Option<ProcessStatus>,

    /// Taskless selected process-info request role imported into this process.
    ///
    /// A task-backed target uses the interpreter holder of the same purpose.
    /// This cold process holder lets a Rust-side or ghost resident parse and
    /// build arbitrary key/list roles under its exact taskless inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) resident_introspect_source: Option<ExecutionWord>,

    /// System-GC replies waiting for the scheduler to finish the collection.
    pub pending_system_gc: Vec<PendingSystemGc>,

    /// System-task code checks waiting for this process's interpreter slot.
    pub pending_system_code_checks: Vec<PendingSystemCodeCheck>,

    /// Rootless selected purge checks waiting for this process's owner slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub pending_internal_system_code_checks: Vec<PendingInternalSystemCodeCheck>,

    /// The park state a suspended FIBER is waiting on across trap
    /// polls, or `None`. `Some` only on a fiber process (`flags.is_fiber`),
    /// which is a rare subset, so it lives in the cold cluster and does not
    /// tax the hot `Process` record. Accessed through
    /// [`Process::fiber_park`] / [`Process::set_fiber_park`] /
    /// [`Process::take_fiber_park`]. See [`FiberPark`].
    pub fiber_park: Option<FiberPark>,

    /// Timer-wheel ref that wakes an event-driven fiber park, if one is armed.
    /// Kept beside [`Self::fiber_park`] because only fiber processes use it.
    /// Expiry and early mailbox resolution both clear the ref; a fired-late
    /// wheel entry then fails the ref check and becomes a harmless tombstone.
    pub fiber_wake_timer: Option<DreamRef>,
}

impl ProcessRareState {
    /// Compile-time tripwire for the cold process state's root classification.
    ///
    /// Root-bearing collections are named explicitly for the scheduler's
    /// inventory. Every remaining field is identity-only or owns detached
    /// storage. The exhaustive pattern makes a newly added field fail to
    /// compile until its ownership is classified here.
    fn assert_gc_field_contract(&self) {
        let Self {
            seq_trace_clock,
            seq_trace_lastcnt,
            pending_work_limits,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_send_detach_generation,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_send_detach,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_native_mailbox_detach_generation,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_native_mailbox_detach,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_native_ref_cursor,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_signal_fold_generation,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_signal_fold,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_mailbox_await_generation,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_mailbox_await,
            native_pending_messages,
            deferred_message_builders,
            next_deferred_message_id,
            node_monitors,
            links,
            priority_links,
            monitors_out,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_monitor_tags,
            priority_monitors_out,
            alias_monitors_out,
            port_monitors_out,
            dist_spawn_reply_state,
            monitors_in,
            name_monitors_in,
            links_unlinking,
            suspenders,
            suspending,
            suspending_remote,
            dist_busy_ports,
            io_opts,
            io_reply_waiters,
            introspect_reply_waiters,
            pending_purge_scan,
            last_calls,
            rand_state,
            pending_pdict_writes,
            pending_introspect,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_introspect_admission_status,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_introspect_source,
            pending_system_gc,
            pending_system_code_checks,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_internal_system_code_checks,
            fiber_park,
            fiber_wake_timer,
        } = self;

        let _: &i64 = seq_trace_clock;
        let _: &i64 = seq_trace_lastcnt;
        let _: &Option<PendingWorkLimits> = pending_work_limits;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &u64 = resident_send_detach_generation;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<(
            crate::ResidentSendSourceDetachRequest,
            crate::ResidentSendSourceDetachSession,
        )> = resident_send_detach;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &u64 = resident_native_mailbox_detach_generation;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<(
            crate::ResidentNativeMailboxDetachRequest,
            crate::ResidentNativeMailboxDetachSession,
        )> = resident_native_mailbox_detach;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<ResidentMailboxAwaitCursor> = selected_native_ref_cursor;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &u64 = resident_signal_fold_generation;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<ResidentSignalFoldHolder> = resident_signal_fold;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &u64 = selected_mailbox_await_generation;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<SelectedMailboxAwaitState> = selected_mailbox_await;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: fn(&SelectedMailboxAwaitState) = SelectedMailboxAwaitState::assert_gc_field_contract;
        let _: &Option<PendingMessageTracker> = native_pending_messages;
        let _: &HashMap<u64, Box<dyn DeferredMessageBuilder>> = deferred_message_builders;
        let _: &u64 = next_deferred_message_id;
        // Interned node names only; no term roots.
        let _: &Vec<erly_symbols::Atom> = node_monitors;
        let _: &PidRegistrySet = links;
        let _: &PidRegistrySet = priority_links;
        let _: &RefRegistryMap<OutgoingMonitorTarget> = monitors_out;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &RefRegistryMap<OwnedTerm> = selected_monitor_tags;
        let _: &RefRegistrySet = priority_monitors_out;
        let _: &RefRegistryMap<AliasMonitorMode> = alias_monitors_out;
        let _: &RefRegistryMap<PortMonitorOut> = port_monitors_out;
        let _: &RefRegistryMap<crate::table::DistSpawnReplyState> = dist_spawn_reply_state;
        let _: &RefRegistryMap<Pid> = monitors_in;
        let _: &RefRegistryMap<AtomIndex> = name_monitors_in;
        let _: &PidRegistryMap<u64> = links_unlinking;
        let _: &PidRegistryMap<u32> = suspenders;
        let _: &PidRegistrySet = suspending;
        let _: &PidRegistrySet = suspending_remote;
        let _: &PortRegistrySet = dist_busy_ports;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &HashMap<AtomIndex, Term> = io_opts;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &HashMap<AtomIndex, ExecutionWord> = io_opts;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &RefRegistryMap<IoReplyCell> = io_reply_waiters;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &RefRegistryMap<IoReplyCell> = io_reply_waiters;
        let _: &RefRegistryMap<IntrospectReplyCell> = introspect_reply_waiters;
        let _: &Option<PendingPurgeScan> = pending_purge_scan;
        let _: &VecDeque<(AtomIndex, AtomIndex, u32)> = last_calls;
        let _: &Option<Box<[u64]>> = rand_state;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Vec<(Term, Term)> = pending_pdict_writes;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Vec<(ExecutionWord, ExecutionWord)> = pending_pdict_writes;
        let _: &Vec<PendingIntrospect> = pending_introspect;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<ProcessStatus> = selected_introspect_admission_status;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<ExecutionWord> = resident_introspect_source;
        let _: &Vec<PendingSystemGc> = pending_system_gc;
        let _: &Vec<PendingSystemCodeCheck> = pending_system_code_checks;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Vec<PendingInternalSystemCodeCheck> = pending_internal_system_code_checks;
        let _: &Option<FiberPark> = fiber_park;
        let _: &Option<DreamRef> = fiber_wake_timer;

        let _: fn(&PendingWorkLimits) = PendingWorkLimits::assert_gc_field_contract;
        let _: fn(&PendingMessageTracker) = PendingMessageTracker::assert_gc_field_contract;
        let _: fn(&PidRegistrySet) = PidRegistrySet::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<OutgoingMonitorTarget>) =
            RefRegistryMap::<OutgoingMonitorTarget>::assert_gc_storage_contract;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: fn(&RefRegistryMap<OwnedTerm>) =
            RefRegistryMap::<OwnedTerm>::assert_gc_storage_contract;
        let _: fn(&OutgoingMonitorTarget) = OutgoingMonitorTarget::assert_gc_field_contract;
        let _: fn(&RefRegistrySet) = RefRegistrySet::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<AliasMonitorMode>) =
            RefRegistryMap::<AliasMonitorMode>::assert_gc_storage_contract;
        let _: fn(&AliasMonitorMode) = AliasMonitorMode::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<PortMonitorOut>) =
            RefRegistryMap::<PortMonitorOut>::assert_gc_storage_contract;
        let _: fn(&PortMonitorOut) = PortMonitorOut::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<crate::table::DistSpawnReplyState>) =
            RefRegistryMap::<crate::table::DistSpawnReplyState>::assert_gc_storage_contract;
        let _: fn(&crate::table::DistSpawnReplyState) =
            crate::table::DistSpawnReplyState::assert_detached_root_contract;
        let _: fn(&RefRegistryMap<Pid>) = RefRegistryMap::<Pid>::assert_gc_storage_contract;
        let _: fn(&RefRegistryMap<AtomIndex>) =
            RefRegistryMap::<AtomIndex>::assert_gc_storage_contract;
        let _: fn(&PidRegistryMap<u64>) = PidRegistryMap::<u64>::assert_gc_storage_contract;
        let _: fn(&PidRegistryMap<u32>) = PidRegistryMap::<u32>::assert_gc_storage_contract;
        let _: fn(&PortRegistrySet) = PortRegistrySet::assert_gc_field_contract;
        let _ = RefRegistryMap::<IntrospectReplyCell>::assert_gc_storage_contract;
        let _: fn(&PendingPurgeScan) = PendingPurgeScan::assert_gc_field_contract;
        let _: fn(&PendingIntrospect) = PendingIntrospect::assert_gc_field_contract;
        let _: fn(&PendingSystemGc) = PendingSystemGc::assert_gc_field_contract;
        let _: fn(&PendingSystemCodeCheck) = PendingSystemCodeCheck::assert_gc_field_contract;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: fn(&PendingInternalSystemCodeCheck) =
            PendingInternalSystemCodeCheck::assert_gc_field_contract;
        let _: fn(&FiberPark) = FiberPark::assert_gc_field_contract;
    }

    pub(crate) fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            seq_trace_clock: 0,
            seq_trace_lastcnt: 0,
            pending_work_limits: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_send_detach_generation: 0,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_send_detach: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_native_mailbox_detach_generation: 0,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_native_mailbox_detach: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_native_ref_cursor: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_signal_fold_generation: 0,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_signal_fold: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_mailbox_await_generation: 0,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_mailbox_await: None,
            native_pending_messages: None,
            deferred_message_builders: HashMap::new(),
            next_deferred_message_id: 0,
            node_monitors: Vec::new(),
            links: PidRegistrySet::new(identity_domain.clone()),
            priority_links: PidRegistrySet::new(identity_domain.clone()),
            monitors_out: RefRegistryMap::new(identity_domain.clone()),
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_monitor_tags: RefRegistryMap::new(identity_domain.clone()),
            priority_monitors_out: RefRegistrySet::new(identity_domain.clone()),
            alias_monitors_out: RefRegistryMap::new(identity_domain.clone()),
            port_monitors_out: RefRegistryMap::new(identity_domain.clone()),
            dist_spawn_reply_state: RefRegistryMap::new(identity_domain.clone()),
            monitors_in: RefRegistryMap::new(identity_domain.clone()),
            name_monitors_in: RefRegistryMap::new(identity_domain.clone()),
            links_unlinking: PidRegistryMap::new(identity_domain.clone()),
            suspenders: PidRegistryMap::new(identity_domain.clone()),
            suspending: PidRegistrySet::new(identity_domain.clone()),
            suspending_remote: PidRegistrySet::new(identity_domain.clone()),
            dist_busy_ports: PortRegistrySet::new(identity_domain.clone()),
            io_opts: HashMap::new(),
            io_reply_waiters: RefRegistryMap::new(identity_domain.clone()),
            introspect_reply_waiters: RefRegistryMap::new(identity_domain),
            pending_purge_scan: None,
            last_calls: VecDeque::new(),
            rand_state: None,
            pending_pdict_writes: Vec::new(),
            pending_introspect: Vec::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_introspect_admission_status: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            resident_introspect_source: None,
            pending_system_gc: Vec::new(),
            pending_system_code_checks: Vec::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_internal_system_code_checks: Vec::new(),
            fiber_park: None,
            fiber_wake_timer: None,
        }
    }
}

/// One fallibly materialized selected cold-state allocation.
///
/// A one-element boxed array has the same one-pointer resident footprint as
/// `Box<ProcessRareState>`, while its exact-capacity `Vec` precursor makes
/// allocation rejection observable before a source transaction commits.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct ProcessRareStateBox(Box<[ProcessRareState; 1]>);

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessRareStateBox {
    pub(crate) fn try_new(
        identity_domain: VmIdentityDomain,
    ) -> Result<Self, std::collections::TryReserveError> {
        #[cfg(test)]
        if REJECT_NEXT_PROCESS_RARE_STATE_ALLOCATION.with(|reject| reject.replace(false)) {
            return Err(Vec::<u8>::new()
                .try_reserve(usize::MAX)
                .expect_err("an impossible reservation produces a typed rejection"));
        }

        let mut exact = Vec::new();
        exact.try_reserve_exact(1)?;
        assert_eq!(
            exact.capacity(),
            1,
            "one selected rare-state reservation has exact capacity"
        );
        exact.push(ProcessRareState::new(identity_domain));
        let exact: Box<[ProcessRareState; 1]> = exact
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one rare-state element fills one boxed array"));
        Ok(Self(exact))
    }

    #[cfg(test)]
    pub(crate) fn reject_next_allocation_for_test() {
        REJECT_NEXT_PROCESS_RARE_STATE_ALLOCATION.with(|reject| reject.set(true));
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::ops::Deref for ProcessRareStateBox {
    type Target = ProcessRareState;

    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::ops::DerefMut for ProcessRareStateBox {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
std::thread_local! {
    static REJECT_NEXT_PROCESS_RARE_STATE_ALLOCATION: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

// ---------------------------------------------------------------------------
// Process
// ---------------------------------------------------------------------------

/// Per-process lifecycle state for a DREAM process.
///
/// Owns the BEAM-observable process fields: identity, heap, mailbox,
/// link set, monitor tables, flags, status. Does NOT own interpreter
/// execution state (registers, instruction pointer); those live in
/// `dreamvm_interp::ProcessImpl<P>` and are composed by the scheduler.
///
/// ## Design decision: separate struct, not merged with ProcessImpl
///
/// Merging lifecycle state into the interpreter's `ProcessImpl<P>` would
/// require the interpreter crate to import this crate (fine) or require this
/// crate to import the interpreter (a layer violation). Keeping them separate
/// lets the scheduler compose both without any layer violation.
///
/// ## Monitor table representation
///
/// `monitors_out` is keyed by [`DreamRef`] (the ref issued at `monitor` time):
/// the observer always has the ref and needs to look up which PID it belongs
/// to for `demonitor` and for routing DOWN messages. Lookup is by ref.
///
/// `monitors_in` is keyed by the monitor [`DreamRef`]: when this process
/// exits it walks monitors_in to deliver DOWN to each observer.
/// One entry per active monitor ref, supports multiple monitors from
/// the same observer (each with a distinct ref), matching BEAM semantics.
pub struct Process {
    /// This process's provenance-bearing DREAM PID.
    pub pid: Pid,

    /// Explicit local-authority capability supplied by the owning process
    /// table. It is retained separately from `pid` so receiving a public PID
    /// wrapper never becomes a way to recover clonable minting authority.
    identity_domain: VmIdentityDomain,

    /// The spawning process's canonical PID. `None` for the root process.
    pub parent: Option<Pid>,

    /// Per-process generational heap.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub heap: ProcessHeap,

    /// Per-process unified inbound queue: messages AND non-high-priority
    /// signals in one arrival-ordered deque (BEAM selective-receive semantics
    /// over the message entries), plus the separate high-priority kill queue.
    ///
    /// Replaces the prior split of `mailbox` + positional `mailbox_tokens` +
    /// `signal_queue`. Both `push_with_token` and `push_signal` append to the
    /// same deque, so a message and a signal carry true relative arrival order
    /// by construction. See [`crate::inbox::Inbox`].
    pub inbox: Inbox,

    /// Move-only claim for the exact selected arrival generation nominated to
    /// this resident. The scheduler may take it only under the resident's
    /// `RunLease` and must restore it unchanged on a retryable destination
    /// boundary.
    #[cfg(feature = "term-heap-kernel-migration")]
    arrival_owner: Option<crate::ArrivalOwnerClaim>,

    // The monitor/link cluster (`links`, `priority_links`, `monitors_out`,
    // `priority_monitors_out`, `alias_monitors_out`, `monitors_in`,
    // `name_monitors_in`) plus the suspend / busy_dist_port /
    // async-unlink / io / introspect / introspect-reply / purge / save_calls /
    // rand / deferred-pdict-write
    // machinery live on `ProcessRareState` (the lazily-allocated cold cluster).
    // Reach them via [`Process::rare_mut`] (materialise-on-write) or
    // [`Process::rare_opt`] / [`Process::rare_opt_mut`] (non-materialising). A
    // process with no monitors/links (the common case) keeps the box `None`,
    // so the per-exit walk degrades to a cheap None-check and per-spawn pays
    // nothing for the cluster.
    /// Monotonic unlink-operation ID counter.
    ///
    /// Each call to `erlang:unlink` that initiates an async unlink increments
    /// this counter and uses the new value as the operation's `id`. The counter
    /// is per-process because unlink operations from the same process to
    /// different targets must be independently identifiable (two concurrent
    /// unlinks to different targets each get distinct IDs).
    ///
    /// Kept inline (rather than on `ProcessRareState`) because it is an
    /// `AtomicU64` accessed via `&self` (interior mutability) by
    /// [`Process::next_unlink_id`]; an `&self` read cannot materialise the rare
    /// box, and the 8-byte cost is not worth a signature churn to `&mut self`.
    ///
    /// OTP: `erts_proc_sig_new_unlink_id` uses an `AtomicU64` on the sender's
    /// `ErtsPTabElementCommon`.
    pub unlink_id_counter: AtomicU64,

    /// Process behavioural flags.
    pub flags: ProcessFlags,

    /// Current lifecycle status.
    pub status: ProcessStatus,

    // `suspenders`, `suspending`, `suspending_remote`, and `dist_busy_ports`
    // (the suspend / busy_dist_port machinery) live on `ProcessRareState`.
    // Reach them via [`Process::rare_mut`]. `has_suspend_hold` /
    // `suspend_count` / `is_suspended` below consult them through the
    // non-materialising [`Process::rare_opt`] reader so a process with no
    // suspend hold pays nothing.
    /// Entry intent set by `bif_spawn_3`.
    ///
    /// `Some(intent)` after `bif_spawn_3` records the MFA to execute.
    /// Cleared by the scheduler after it creates the corresponding `Task<P>`.
    /// `None` for the root process (which is spawned directly by the caller
    /// rather than via `erlang:spawn/3`).
    pub spawn_intent: Option<SpawnIntent>,

    /// The receive-after timer armed for this process while it is parked in a
    /// `receive ... after T` (A4 idle-timer wakeup).
    ///
    /// `Some(ref)` while the process is blocked in a timed receive: the
    /// scheduler armed a [`dreamvm_timer::DeliveryKind::ReceiveTimeout`] timer
    /// in the wheel keyed by this ref. Cleared (and cancelled in the wheel)
    /// when a matching message lets the receive complete (`RemoveMessage`), or
    /// consumed when the timer fires.
    ///
    /// OTP: `c_p`'s proc timer set by `erts_set_proc_timer_*`; cancelled by
    /// `erts_cancel_proc_timer` when the receive matches a message
    /// (`remove_message` / `timeout`).
    pub receive_timer: Option<DreamRef>,

    /// The post-receive resume IP recorded while a `ReceiveTimeout` timer is
    /// armed: the offset of the `timeout` opcode that follows `wait_timeout`.
    ///
    /// Set at arm time alongside `receive_timer`; read by `expire_timers` when
    /// the timer fires to populate `receive_timed_out`. This is the *candidate*
    /// resume point, NOT a signal that the timer has fired -- a message arrival
    /// must not consult it (it resumes at the LoopRec instead).
    ///
    /// OTP: `c_p->def_arg_reg[0]` holds `$NEXT_INSTRUCTION` (the instruction
    /// after `wait_timeout`); the proc-timer callback writes it back to
    /// `c_p->i` (`wait.src`/`wait.int`).
    pub receive_timeout_ip: Option<usize>,

    /// Set by `expire_timers` ONLY when a `receive ... after` timer actually
    /// fires: `Some(ip)` is the `timeout`-opcode offset the scheduler must
    /// resume at to run the `after` clause.
    ///
    /// Distinct from `receive_timeout_ip` so a message-arrival wakeup (which
    /// leaves this `None`) resumes at the LoopRec, while a timer-fire wakeup
    /// (which sets this) resumes past the receive. The scheduler takes
    /// (clears) it via `take_receive_timeout_resume_ip` when it re-enqueues
    /// the woken process.
    pub receive_timed_out: Option<usize>,

    /// Cross-node hot-reload canary pin onto a module's old generation.
    ///
    /// When a hot reload swaps a module to a new generation while this process
    /// is mid-execution in the old generation, BEAM keeps the process running
    /// the OLD code until it makes a fully-qualified call into the module. This
    /// records that pin: `Some(CodePin)` means "resolve calls to `CodePin.module`
    /// against the OLD generation, not the freshly-installed `curr`, until the
    /// process naturally transitions." The driver (G1) sets it at commit time for
    /// affected processes and clears it on the process's next fully-qualified
    /// entry / `code_change`; the two-version registry retains the old generation
    /// for exactly this window.
    ///
    /// The pin names only the module (the target generation is always OLD; you
    /// never pin forward), keeping `dreamvm-process` (L6) free of an upward
    /// dependency on the L7 code-server's `ModuleGeneration`.
    ///
    /// NOTE (B1b merge seam): B1b concurrently adds an application-master boot
    /// field to this struct. Both are single additive fields with `Default`
    /// initialisation in `Process::new`; the two reconcile mechanically at merge.
    pub pinned_code_gen: Option<CodePin>,

    /// The group leader PID for this process.
    ///
    /// OTP: every process has a group leader (`c_p->group_leader`) used for
    /// I/O redirection -- all `io:format` output is sent to the GL instead of
    /// directly to a port. `erlang:group_leader/0` returns this field;
    /// `erlang:group_leader/2` sets it.
    ///
    /// `None` means "inherit self as GL" (the OTP default: a root process that
    /// has never had its GL explicitly set is its own GL; new processes inherit
    /// the parent's GL at creation). `erlang:group_leader/0` returns `self()`
    /// when this is `None`.
    ///
    /// OTP: `group_leader_0` reads `BIF_P->group_leader`; `group_leader_2` sets
    /// `rp->group_leader`.
    pub group_leader: Option<Pid>,

    // `io_opts`, `io_reply_waiters`, and `introspect_reply_waiters` (the
    // io-server / synchronous-reply machinery) live on `ProcessRareState`.
    // Reach them via [`Process::rare_mut`].
    /// In-flight async-BIF future parked on this process.
    ///
    /// `Some` iff `status == ProcessStatus::TrapWaiting`. Installed by the
    /// scheduler when the interpreter raises `InterpError::Trapped { future }`;
    /// polled at slot entry by `Scheduler::resume_completed_traps` with a
    /// no-op `Waker`. Ordinary async traps remain published while pending;
    /// fibers leave the publication set after recording a park desire and are
    /// republished by the matching mailbox or timer event.
    ///
    /// The per-process slot is the multi-scheduler-ready shape: each scheduler
    /// polls only the futures on processes it owns, with no cross-scheduler
    /// lock.
    ///
    /// The `Result<Term, Exception>` lets an async BIF inject an exception at
    /// resume (the old `TrapResult = Term` channel could only return a value).
    pub pending_trap: Option<TrapFuture>,

    /// Exact reason parked while the scheduler retries selected owner-exit
    /// carrier preparation.
    ///
    /// The scheduler owns the attachment half in its resident record. Keeping
    /// the reason here makes an arbitrary resident word part of the ordinary
    /// process root census while the Exiting process remains undispatchable.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_owner_exit_reason: Option<ExitReason>,

    /// Whether this trap depends on mailbox or signal arrivals.
    ///
    /// Set for `NativeOutcome::AwaitMailbox` and for fiber parks whose next
    /// result may come from the mailbox. It lets [`Process::wake_eligible`]
    /// distinguish those waits from a plain I/O trap, which must ignore
    /// ordinary message and monitor arrivals until its future completes.
    /// Cleared whenever the await or fiber park resolves.
    pub trap_wants_mailbox: bool,

    /// The native selective-receive (`NativeOutcome::AwaitMailbox`) state this
    /// process is parked on, or `None`.
    ///
    /// `Some` iff the process parked `TrapWaiting` with `trap_wants_mailbox`
    /// set after a native body returned `NativeOutcome::AwaitMailbox`. It carries
    /// the watched refs + optional deadline (the `MailboxAwait` spec), the scan
    /// WATERMARK (a physical inbox index, kept OUTSIDE the `Inbox` so
    /// `remove_entry`'s save-pointer shift-adjust does not reach it), the
    /// `removals` snapshot that triggers a conservative full re-scan on any
    /// concurrent removal, the `timed_out` flag an `AwaitTimeout` fire sets, and
    /// the armed timer's ref (for the stale-ref guard). Cleared on resolution.
    ///
    /// The migration build omits this legacy holder. Its selected replacement
    /// lives in `ProcessRareState`, owns a rootless destination-scoped recipe,
    /// and inventories one matched resident message through a named root.
    ///
    /// BOXED so the (rare) await state costs the hot `Process` record only an
    /// 8-byte `Option<Box<..>>` slot -- the state is allocated at most once per
    /// parked native await, off the per-spawn hot path (the
    /// `process_hot_record_stays_compact` guard).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub mailbox_await: Option<Box<MailboxAwaitState>>,

    // `rand_state` (per-process PRNG state for `rand:*`) lives on
    // `ProcessRareState`; reach it via [`Process::rare_mut`].
    // `pending_pdict_writes`, `pending_introspect`, and `pending_purge_scan`
    // live on `ProcessRareState`; reach them via the non-materialising helper
    // methods below or, for purge, via [`Process::rare_mut`] /
    // [`Process::rare_opt_mut`].
    /// The MFA this process was spawned with, for `process_info(Pid, initial_call)`.
    ///
    /// OTP: `ERTS_PI_IX_INITIAL_CALL` reads `rp->u.initial` which is set by
    /// `erts_proc_set_init_call_info` at spawn time. DREAM records the
    /// `SpawnIntent::Mfa` fields here so the BIF can return
    /// `{initial_call, {M, F, A}}` without accessing the interpreter's
    /// `ProcessImpl`.
    ///
    /// `None` for the root/init process (spawned directly by the scheduler,
    /// not via `erlang:spawn/3`). `process_info` returns `undefined` in that
    /// case, which matches OTP: the root process has no recorded initial call
    /// in the same sense.
    ///
    /// OTP: `process_info_aux` `ERTS_PI_IX_INITIAL_CALL`.
    pub initial_call: Option<(AtomIndex, AtomIndex, u32)>,

    /// Cumulative reductions consumed by this process.
    ///
    /// Incremented by the scheduler at every slot boundary by
    /// `SLOT_BUDGET - max(0, fcalls)` (the amount of the reduction budget
    /// that was spent this slot).  `fcalls` counts DOWN from `SLOT_BUDGET`
    /// as instructions execute; reductions consumed = budget spent = how far
    /// `fcalls` fell.
    ///
    /// Exposed via `process_info(Pid, reductions)` at the BIF level.
    /// The `self()` case uses the live `fcalls` value from `ProcessImpl` (via
    /// the interpreter intercept) so it reflects the current slot's partial
    /// spend; cross-process reads use the last-slot snapshot here.
    ///
    /// OTP: `ERTS_PI_IX_REDUCTIONS` reads
    /// `rp->reds + erts_current_reductions(c_p, rp)`. `rp->reds` is the
    /// cumulative counter; `erts_current_reductions` adds the in-flight slot
    /// delta.  DREAM's split mirrors this: `Process::reductions` is `rp->reds`;
    /// the slot delta is added by the interp intercept for the self case.
    pub reductions: u64,

    // `last_calls` (the `save_calls` ring buffer) lives on
    // `ProcessRareState`; reach it via [`Process::rare_mut`] /
    // [`Process::rare_opt`].
    /// Lazily-allocated cold-state cluster (`suspend` / `busy_dist_port` /
    /// async-unlink / io / introspect / introspect-reply / purge /
    /// `save_calls` / `rand` / deferred-pdict-write
    /// machinery). `None` until the first cold-field access, so a process that
    /// never touches a rare feature pays nothing for the cluster at spawn, per
    /// slot, or exit. See `ProcessRareState` and [`Process::rare_mut`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub rare: Option<Box<ProcessRareState>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) rare: Option<ProcessRareStateBox>,
}

/// One private process admission before its physical owner seat publishes.
///
/// The migration build keeps the heap beside the nonheap lifecycle record so
/// active execution can lend disjoint term and lifecycle capabilities. This
/// move-only value exists only between construction and a standalone table or
/// scheduler resident transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessAdmission {
    pub(crate) process: Process,
    pub(crate) heap: ProcessHeap,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessAdmission {
    /// Borrow the still-private nonheap record.
    pub(crate) fn process(&self) -> &Process {
        &self.process
    }

    /// Borrow the still-private nonheap record mutably.
    pub(crate) fn process_mut(&mut self) -> &mut Process {
        &mut self.process
    }

    /// Split the still-private physical owner seat for its one publication.
    pub(crate) fn into_parts(self) -> (Process, ProcessHeap) {
        (self.process, self.heap)
    }

    pub(crate) fn heap_observation(&self) -> ProcessHeapObservation {
        ProcessHeapObservation::from_heap(&self.heap)
    }
}

/// Process fields borrowed by the scheduler's single GC root inventory.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub struct ProcessGcRootParts<'roots> {
    /// Process heap collected while the remaining fields are borrowed.
    pub heap: &'roots mut ProcessHeap,
    /// Arrival-ordered inbox whose on-heap entries are mutable roots.
    pub inbox: &'roots mut Inbox,
    /// Active sequential-trace token, when its label is process-owned.
    pub active_seq_trace_token: &'roots mut Option<SeqTraceToken>,
    /// Lazily materialized cold state containing rare root-bearing fields.
    pub rare: &'roots mut Option<Box<ProcessRareState>>,
    /// Owner view of opaque parked futures and native mailbox awaits.
    pub opaque: OpaqueProcessRootAuthority<'roots>,
    /// Proof for the record's detached and identity-only fields.
    pub detached: DetachedProcessRootAuthority,
}

/// Owner-minted proof for process fields whose payloads are detached or
/// identity-only at a collection boundary.
///
/// The token has no public constructor. [`Process::split_gc_roots`] mints it
/// only after exhaustively classifying the process record and the cold-state
/// record, so the scheduler cannot fabricate an empty process segment.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct DetachedProcessRootAuthority {
    _private: (),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl DetachedProcessRootAuthority {
    /// Retain the owner-minted proof through the inventory boundary.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

/// Process-owned execution-word root roles outside interpreter registers.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessExecutionRootKind {
    /// Active process sequential-trace label.
    ActiveSeqTraceLabel,
    /// Resident inbox payload.
    InboxMessage,
    /// Resident inbox sequential-trace label.
    InboxSeqTraceLabel,
    /// Abnormal reason retained by a resident signal.
    InboxSignalExitReason,
    /// Sequential-trace label retained by a resident exit signal.
    InboxSignalSeqTraceLabel,
    /// Custom first element retained by a resident monitor-down signal.
    InboxSignalDownTag,
    /// Monitor-down reason retained by a resident signal.
    InboxSignalDownReason,
    /// Opaque request identifier retained by a resident system task.
    InboxSignalSystemTaskRequestId,
    /// Opaque request identifier retained by a pending system collection.
    PendingSystemGcRequestId,
    /// Opaque request identifier retained by a pending process-code check.
    PendingSystemCodeCheckRequestId,
    /// Alias-message payload retained by a resident signal.
    InboxSignalAliasMessage,
    /// Sequential-trace label retained by a resident alias message.
    InboxSignalAliasSeqTraceLabel,
    /// Deferred message builder state.
    DeferredMessage,
    /// Pending process-dictionary key.
    PendingProcessDictionaryKey,
    /// Pending process-dictionary value.
    PendingProcessDictionaryValue,
    /// Process-local I/O option value.
    IoOption,
    /// Arbitrary reason parked for one scheduler owner-exit retry.
    PendingOwnerExitReason,
    /// Imported source for one taskless selected introspection request.
    ResidentIntrospectSource,
    /// Source roots retained by one process-owned bounded send detach.
    ResidentProcessSendDetach,
    /// Payload and label roots retained by one bounded current-message take.
    ResidentNativeMailboxDetach,
    /// Roots retained by one arrival-ordered selected signal fold.
    ResidentSignalFold,
    /// Sole message root retained by one selected native mailbox await.
    ResidentMailboxAwaitMessage,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessExecutionRootKind {
    const COUNT: usize = 22;

    const fn ordinal(self) -> usize {
        match self {
            Self::ActiveSeqTraceLabel => 0,
            Self::InboxMessage => 1,
            Self::InboxSeqTraceLabel => 2,
            Self::InboxSignalExitReason => 3,
            Self::InboxSignalSeqTraceLabel => 4,
            Self::InboxSignalDownTag => 5,
            Self::InboxSignalDownReason => 6,
            Self::InboxSignalSystemTaskRequestId => 7,
            Self::PendingSystemGcRequestId => 8,
            Self::PendingSystemCodeCheckRequestId => 9,
            Self::InboxSignalAliasMessage => 10,
            Self::InboxSignalAliasSeqTraceLabel => 11,
            Self::DeferredMessage => 12,
            Self::PendingProcessDictionaryKey => 13,
            Self::PendingProcessDictionaryValue => 14,
            Self::IoOption => 15,
            Self::PendingOwnerExitReason => 16,
            Self::ResidentIntrospectSource => 17,
            Self::ResidentProcessSendDetach => 18,
            Self::ResidentNativeMailboxDetach => 19,
            Self::ResidentSignalFold => 20,
            Self::ResidentMailboxAwaitMessage => 21,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
const fn process_inbox_root_kind(kind: crate::InboxRootKind) -> ProcessExecutionRootKind {
    match kind {
        crate::InboxRootKind::Message => ProcessExecutionRootKind::InboxMessage,
        crate::InboxRootKind::SeqTraceLabel => ProcessExecutionRootKind::InboxSeqTraceLabel,
        crate::InboxRootKind::SignalExitReason => ProcessExecutionRootKind::InboxSignalExitReason,
        crate::InboxRootKind::SignalSeqTraceLabel => {
            ProcessExecutionRootKind::InboxSignalSeqTraceLabel
        }
        crate::InboxRootKind::SignalDownTag => ProcessExecutionRootKind::InboxSignalDownTag,
        crate::InboxRootKind::SignalDownReason => ProcessExecutionRootKind::InboxSignalDownReason,
        crate::InboxRootKind::SignalSystemTaskRequestId => {
            ProcessExecutionRootKind::InboxSignalSystemTaskRequestId
        }
        crate::InboxRootKind::SignalAliasMessage => {
            ProcessExecutionRootKind::InboxSignalAliasMessage
        }
        crate::InboxRootKind::SignalAliasSeqTraceLabel => {
            ProcessExecutionRootKind::InboxSignalAliasSeqTraceLabel
        }
    }
}

/// Immutable exact process-level root counts by execution-word holder role.
///
/// The fields stay opaque so no consumer can reinterpret the holder topology.
/// [`Self::get`] is the only projection, and [`Process::visit_execution_roots_mut`]
/// reconciles one later mutable traversal against the same category snapshot.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ProcessExecutionRootCounts {
    counts: [usize; ProcessExecutionRootKind::COUNT],
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessExecutionRootCounts {
    const fn zero() -> Self {
        Self {
            counts: [0; ProcessExecutionRootKind::COUNT],
        }
    }

    /// Return the exact immutable count for one process holder role.
    #[must_use]
    #[doc(hidden)]
    pub const fn get(self, kind: ProcessExecutionRootKind) -> usize {
        self.counts[kind.ordinal()]
    }

    /// Return the checked sum of every process holder role.
    #[must_use]
    #[doc(hidden)]
    pub fn total(self) -> usize {
        self.counts
            .into_iter()
            .try_fold(0usize, usize::checked_add)
            .expect("process root count overflowed")
    }

    fn set(&mut self, kind: ProcessExecutionRootKind, count: usize) {
        self.counts[kind.ordinal()] = count;
    }

    fn increment(&mut self, kind: ProcessExecutionRootKind) {
        let count = &mut self.counts[kind.ordinal()];
        *count = count
            .checked_add(1)
            .expect("process root enumeration count overflowed");
    }
}

/// Proof that the currently selected process execution-word holders were
/// enumerated.
///
/// This is deliberately not yet the scheduler's terminal process-root
/// authority. It covers the resident inbox, including every accepted signal,
/// the active sequential-trace label, deferred message state, pending process
/// dictionary writes, and I/O options. Introspection, pending-system, fiber,
/// and spawn state now retain move-only detached or immutable owned values and
/// therefore contribute no resident roots. The selected native mailbox await
/// contributes its sole matched-message word under the dedicated
/// [`ProcessExecutionRootKind::ResidentMailboxAwaitMessage`] role. Trap
/// continuation integration, staged-signal installation, and exit settlement
/// remain explicit upper-layer seams before RootInventory may treat this
/// census as complete.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessSelectedExecutionRootCensus {
    inbox: crate::InboxFragmentRootAuthority,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessSelectedExecutionRootCensus {
    /// Retain the selected process-holder proof while testing this slice.
    #[doc(hidden)]
    pub fn retain_selected(&self) {
        self.inbox.retain();
    }
}

/// Compile-time tripwire for opaque captures before a non-owning `Term` cut.
///
/// Current trap futures and mailbox-await records retain owning,
/// heap-independent values. Rust cannot inspect an arbitrary future's capture
/// graph, so this is intentionally not a claim that closures already provide
/// a future precise-root map. Before `Term` becomes non-owning, producer APIs
/// must require detached ownership, a selected call or fragment owner, or an
/// explicit native statepoint root at construction time.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct OpaqueCaptureMigrationRequiresCompileProof {
    _private: (),
}

/// Sealed owner view of the two opaque parked process fields.
///
/// Holding the actual field borrows ties the zero-root classification to the
/// process owner. The named migration obligation above records why this
/// current owning-term contract is not sufficient for a future raw-word
/// representation.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct OpaqueProcessRootAuthority<'roots> {
    pending_trap: &'roots mut Option<TrapFuture>,
    mailbox_await: &'roots mut Option<Box<MailboxAwaitState>>,
    _migration_proof: std::marker::PhantomData<fn() -> OpaqueCaptureMigrationRequiresCompileProof>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl OpaqueProcessRootAuthority<'_> {
    /// Retain the owner view after classifying both current opaque slots.
    #[doc(hidden)]
    pub fn retain_current_owning_contract(&self) {
        let Self {
            pending_trap,
            mailbox_await,
            _migration_proof: _,
        } = self;
        let _ = pending_trap;
        let _ = mailbox_await;
    }
}

/// A per-process canary pin onto the OLD generation of a module.
///
/// See [`Process::pinned_code_gen`]. Holding only the module atom is sufficient:
/// a pin is always onto the old generation (a reload never pins a process
/// forward), so there is no generation discriminant to carry. Layer-clean: this
/// lives in `dreamvm-process` (L6) and names no L7 code-server type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodePin {
    /// The module whose OLD generation this process stays pinned to until its
    /// next fully-qualified entry.
    pub module: dreamvm_term::AtomIndex,
}

impl CodePin {
    /// Compile-time ownership contract for the old-code generation pin.
    fn assert_gc_field_contract(&self) {
        let Self { module } = self;
        let _: &AtomIndex = module;
    }
}

/// Reversible parent-side state for one still-private child admission.
#[doc(hidden)]
#[must_use = "a prepared spawn parent must be applied or discarded"]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct PreparedSpawnParent {
    parent: Pid,
    child: Pid,
    group_leader: Pid,
    inherited_token: Option<SeqTraceToken>,
    updated_parent_token: Option<SeqTraceToken>,
    prior_token: Option<SeqTraceToken>,
    prior_clock: i64,
    prior_lastcnt: i64,
    rare_was_absent: bool,
    linked: bool,
    link_existed: bool,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl PreparedSpawnParent {
    /// Configure the still-private child without changing its parent.
    #[doc(hidden)]
    pub fn configure_child(&self, child: &mut Process) {
        assert_eq!(
            child.pid, self.child,
            "a prepared spawn configures its exact child"
        );
        child.parent = Some(self.parent.clone());
        child.group_leader = Some(self.group_leader.clone());
        if let Some(token) = self.inherited_token.clone() {
            child.inherit_seq_trace_token(token);
        }
        if self.linked {
            let inserted = child.rare_mut().links.insert(self.parent.clone());
            assert!(inserted, "a fresh child has no prior parent link");
        }
    }

    /// Apply the preflighted parent mutation under an automatic rollback guard.
    #[doc(hidden)]
    pub fn apply(self, parent: &mut Process) -> AppliedSpawnParent<'_> {
        assert_eq!(
            parent.pid, self.parent,
            "a prepared spawn retains its exact parent"
        );
        if let Some(updated) = self.updated_parent_token.clone() {
            let rare = parent.rare_mut();
            rare.seq_trace_clock = updated.serial_curr;
            rare.seq_trace_lastcnt = self.prior_lastcnt;
            parent.flags.seq_trace_token = Some(updated);
        }
        if self.linked && !self.link_existed {
            let inserted = parent.rare_mut().links.insert(self.child.clone());
            assert!(inserted, "a fresh child has no prior parent backlink");
        }
        AppliedSpawnParent {
            parent,
            prepared: Some(self),
        }
    }

    /// Undo the only preflight-visible change when later seat preparation
    /// rejects the still-private child.
    #[doc(hidden)]
    pub fn discard(self, parent: &mut Process) {
        assert_eq!(
            parent.pid, self.parent,
            "a prepared spawn retains its exact parent"
        );
        if self.rare_was_absent {
            parent.rare = None;
        }
    }
}

/// Applied parent mutation that rolls back until child publication commits.
#[doc(hidden)]
#[must_use = "an applied spawn parent must commit with child publication"]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct AppliedSpawnParent<'parent> {
    parent: &'parent mut Process,
    prepared: Option<PreparedSpawnParent>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl AppliedSpawnParent<'_> {
    /// Disarm rollback after the exact child PID becomes live.
    #[doc(hidden)]
    pub fn commit(mut self) {
        self.prepared = None;
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Drop for AppliedSpawnParent<'_> {
    fn drop(&mut self) {
        let Some(prepared) = self.prepared.take() else {
            return;
        };
        if prepared.linked && !prepared.link_existed {
            let removed = self.parent.rare_mut().links.remove(&prepared.child);
            assert!(
                removed,
                "an armed spawn rollback retains its parent backlink"
            );
        }
        self.parent.flags.seq_trace_token = prepared.prior_token;
        if prepared.rare_was_absent {
            self.parent.rare = None;
        } else {
            let rare = self
                .parent
                .rare
                .as_deref_mut()
                .expect("a preexisting rare parent state remains materialized");
            rare.seq_trace_clock = prepared.prior_clock;
            rare.seq_trace_lastcnt = prepared.prior_lastcnt;
        }
    }
}

/// One selected sequence-trace exit hop prepared without source mutation.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PreparedResidentSeqTraceExit {
    token: ResidentSeqTraceToken,
    clock: i64,
}

/// One selected send token prepared without advancing process state.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PreparedResidentSeqTraceSend {
    token: ResidentSeqTraceToken,
    clock: i64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentSeqTraceSend {
    pub(crate) fn fanout_parts(&self) -> (ExecutionWord, crate::inbox::ResidentSeqTraceMetadata) {
        self.token.fanout_parts()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedResidentSeqTraceExit {
    pub(crate) fn fanout_parts(&self) -> (ExecutionWord, crate::inbox::ResidentSeqTraceMetadata) {
        self.token.fanout_parts()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Process {
    /// Install the sole selected owner claim for this resident generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn install_arrival_owner_claim(&mut self, claim: crate::RoutedArrivalOwnerClaim) -> bool {
        if self.arrival_owner.is_some() {
            return false;
        }
        self.arrival_owner = Some(claim.into());
        true
    }

    /// Append one routes-disabled local arrival to the sole resident holder.
    ///
    /// The caller has already reserved its Action seat and withdrawn this
    /// exact resident. The prepared batch therefore joins the holder without
    /// allocation; an existing local claim coalesces the Action.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_owner_local_arrival(
        &mut self,
        batch: crate::PreparedOwnerLocalArrivalBatch,
    ) -> Result<bool, crate::PreparedOwnerLocalArrivalBatch> {
        if matches!(
            self.status,
            ProcessStatus::Exiting(_) | ProcessStatus::Exited
        ) {
            return Err(batch);
        }
        if let Some(owner) = self.arrival_owner.as_mut() {
            owner.append_owner_local(&self.pid, batch)?;
            return Ok(false);
        }
        self.arrival_owner = Some(crate::ArrivalOwnerClaim::new_owner_local(
            self.pid.clone(),
            batch,
        ));
        Ok(true)
    }

    /// Take the exact arrival claim into the current `RunLease` transaction.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_arrival_owner_claim(&mut self) -> Option<crate::ArrivalOwnerClaim> {
        self.arrival_owner.take()
    }

    /// Restore an unchanged claim after a retryable destination step.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn restore_arrival_owner_claim(&mut self, claim: crate::ArrivalOwnerClaim) {
        assert!(self.arrival_owner.replace(claim).is_none());
    }

    /// Observe whether the exact claimed arrival ingress retains staged work.
    #[doc(hidden)]
    #[must_use]
    pub fn has_staged_arrival(&self) -> bool {
        self.arrival_owner
            .as_ref()
            .is_some_and(crate::ArrivalOwnerClaim::has_staged)
    }

    /// Observe whether a claimed arrival must run a high-priority signal first.
    #[doc(hidden)]
    #[must_use]
    pub fn has_staged_arrival_high_priority_signal(&self) -> bool {
        self.arrival_owner
            .as_ref()
            .is_some_and(crate::ArrivalOwnerClaim::has_staged_high_priority_signal)
    }

    /// Observe whether a claimed arrival contains a resident system task.
    #[doc(hidden)]
    #[must_use]
    pub fn has_staged_arrival_system_task_request(&self) -> bool {
        self.arrival_owner
            .as_ref()
            .is_some_and(crate::ArrivalOwnerClaim::has_staged_resident_system_task_request)
    }

    /// Count the resident mailbox root words charged beside selected heap use.
    ///
    /// The selected inbox keeps every message payload in the process RegionSet
    /// and exposes no owning-term iterator. The physical heap observation
    /// already accounts for each payload graph; this projection contributes
    /// the one root word per queued payload used by the prospective-block
    /// max-heap check without exposing inbox entries or execution words.
    #[doc(hidden)]
    pub fn selected_mailbox_root_words(&self) -> usize {
        if self.flags.message_queue_data_off_heap {
            0
        } else {
            self.inbox.resident_root_counts().0
        }
    }

    /// Capture the process-control half of one selected process-info answer.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_process_info_snapshot(
        &self,
        heap: dreamvm_gc::ProcessHeapObservation,
    ) -> SelectedProcessInfoSnapshot {
        self.selected_process_info_snapshot_at(heap, &self.status)
    }

    /// Capture process-control state using the request-position lifecycle.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_process_info_snapshot_at(
        &self,
        heap: dreamvm_gc::ProcessHeapObservation,
        observed_status: &ProcessStatus,
    ) -> SelectedProcessInfoSnapshot {
        let rare = self.rare_opt();
        let status = SelectedProcessInfoStatus::from_process_status(observed_status);
        SelectedProcessInfoSnapshot {
            pid: self.pid.clone(),
            sensitive: self.flags.sensitive,
            links: rare
                .map(|rare| rare.links.sorted_values())
                .unwrap_or_default(),
            monitors: rare
                .map(|rare| rare.monitors_out.values().cloned().collect())
                .unwrap_or_default(),
            port_monitors: rare
                .map(|rare| rare.port_monitors_out.values().cloned().collect())
                .unwrap_or_default(),
            priority: self.flags.priority,
            trap_exit: self.flags.trap_exit,
            status,
            message_queue_len: self.inbox.message_len(),
            heap_size: heap.young_limit,
            total_heap_size: heap.young_limit.saturating_add(heap.old_limit),
            reductions: self.reductions,
            memory_bytes: heap
                .young_limit
                .saturating_add(heap.old_limit)
                .saturating_mul(core::mem::size_of::<usize>())
                .saturating_add(self.inbox.message_len().saturating_mul(8)),
            minor_gcs: heap.minor_gcs,
            fullsweep_after: heap.max_minor_gcs,
            min_heap_size: self.flags.min_heap_size,
            min_bin_vheap_size: heap.min_bin_vheap_size,
            max_heap_size: self.flags.max_heap_size,
            max_heap_size_kill: self.flags.max_heap_size_kill,
            max_heap_size_error_logger: self.flags.max_heap_size_error_logger,
            max_heap_size_include_shared_binaries: self.flags.max_heap_size_include_shared_binaries,
            error_handler: self.flags.error_handler.clone(),
            initial_call: self.initial_call.clone(),
            monitored_by: rare
                .map(|rare| rare.monitors_in.values().cloned().collect())
                .unwrap_or_default(),
            save_calls_enabled: self.flags.save_calls_depth.is_some(),
            last_calls: rare
                .map(|rare| rare.last_calls.iter().cloned().collect())
                .unwrap_or_default(),
            group_leader: self.group_leader.clone(),
            trace_flags: self.flags.trace_flags,
            min_bin_vheap_current: heap.bin_vheap_size,
            message_queue_data_off_heap: self.flags.message_queue_data_off_heap,
            parent: self.parent.clone(),
            async_dist: self.flags.async_dist,
            gc_info: GcInfoSnapshot::from_gc(heap),
        }
    }

    /// Pin the exact mailbox payloads and active sequential-trace label needed
    /// by one selected process-info result plan.
    ///
    /// The caller supplies the ordinal base already occupied by request and
    /// interpreter pins. Traversal follows the process's authoritative holder
    /// visitor, so signal payloads and per-message trace labels cannot leak
    /// into the OTP `messages` result.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_process_info_pins(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        ordinal_base: usize,
        include_messages: bool,
        include_seq_trace: bool,
    ) -> Result<
        (
            Vec<dreamvm_term::RegionSetPinnedTerm>,
            Vec<usize>,
            Option<SelectedProcessInfoSeqTraceSnapshot>,
        ),
        (),
    > {
        let message_count = if include_messages {
            self.inbox.resident_root_counts().0
        } else {
            0
        };
        let mut pins = Vec::new();
        pins.try_reserve_exact(message_count + usize::from(include_seq_trace))
            .map_err(|_| ())?;
        let mut message_pins = Vec::new();
        message_pins
            .try_reserve_exact(message_count)
            .map_err(|_| ())?;
        if include_messages {
            self.inbox.visit_roots_mut(|kind, slot| {
                if kind == crate::InboxRootKind::Message {
                    let ordinal = ordinal_base + pins.len();
                    let pin = scope
                        .with_term_ref(*slot, |value| {
                            dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                        })
                        .expect("a complete process holder visitor yields an owner-valid word")
                        .expect("a validated process holder remains pinnable");
                    pins.push(pin);
                    message_pins.push(ordinal);
                }
            });
        }
        let seq_trace = if include_seq_trace {
            self.flags.seq_trace_token.as_ref().map(|token| {
                let label_pin = ordinal_base + pins.len();
                let pin = scope
                    .with_term_ref(token.label, |value| {
                        dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                    })
                    .expect("the active sequential-trace label is owner-valid")
                    .expect("a validated sequential-trace label remains pinnable");
                pins.push(pin);
                let (flags, serial, sender, last_count) =
                    token.metadata.selected_introspect_parts(self.pid.clone());
                SelectedProcessInfoSeqTraceSnapshot {
                    label_pin,
                    flags,
                    serial,
                    sender,
                    last_count,
                }
            })
        } else {
            None
        };
        Ok((pins, message_pins, seq_trace))
    }

    /// Install the pre-counted nil placeholder for one taskless request role.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn begin_selected_taskless_introspect_source(
        &mut self,
        nil: ExecutionWord,
    ) -> Result<(), ()> {
        let source = &mut self.rare_mut().resident_introspect_source;
        if source.is_some() {
            return Err(());
        }
        *source = Some(nil);
        Ok(())
    }

    /// Whether the taskless request-role holder is already populated.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn has_selected_taskless_introspect_source(&self) -> bool {
        self.rare_opt()
            .is_some_and(|rare| rare.resident_introspect_source.is_some())
    }

    /// Mint the sole postcommit partition for the taskless source holder.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_taskless_introspect_source_partition(
        &mut self,
    ) -> Result<SelectedTasklessIntrospectSourcePartition<'_>, ()> {
        let slot = self
            .rare_mut()
            .resident_introspect_source
            .as_mut()
            .ok_or(())?;
        Ok(SelectedTasklessIntrospectSourcePartition { slot })
    }

    /// Lend the imported taskless request role for one lexical read.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn with_selected_taskless_introspect_source<R>(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        read: impl for<'view> FnOnce(dreamvm_term::RegionSetTermRef<'view>) -> R,
    ) -> Result<R, dreamvm_term::RegionSetTermRefRejection> {
        let source = self
            .rare_opt()
            .and_then(|rare| rare.resident_introspect_source)
            .ok_or(dreamvm_term::RegionSetTermRefRejection::NonValue)?;
        scope.with_term_ref(source, read)
    }

    /// Retire the taskless imported source after reply preparation or exit.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn clear_selected_taskless_introspect_source(&mut self) {
        if let Some(rare) = self.rare_opt_mut() {
            rare.resident_introspect_source = None;
        }
    }

    /// Reserve and validate one rootless native arrival front.
    #[doc(hidden)]
    pub fn prepare_running_rootless_resident_inbox<'drain>(
        &mut self,
        front: crate::GuardedResidentStagedFront<'drain>,
    ) -> ResidentRootlessStagedFrontPreparation<'drain> {
        self.inbox
            .prepare_selected_rootless_staged_publication(front)
    }

    /// Publish one prevalidated rootless native arrival front.
    #[doc(hidden)]
    pub fn publish_running_rootless_resident_inbox<'drain>(
        &mut self,
        publication: crate::GuardedResidentRootlessStagedPublication<'drain>,
    ) -> Result<bool, crate::GuardedResidentRootlessStagedPublication<'drain>> {
        publication.publish_into(&mut self.inbox)
    }
}

impl Process {
    /// Seal selected arrival admission before owner-exit prefix fold.
    ///
    /// The scheduler immediately follows this with its holder-specific guarded
    /// drain. Keeping the operation purpose-bound prevents a caller from
    /// treating admission closure as a generic inbox lifecycle transition.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn seal_running_resident_inbox_admission(&mut self) {
        if let Some(claim) = self.arrival_owner.as_mut() {
            claim.seal_admission();
        }
    }

    /// Preflight rootless queued relationship cleanup before exit census.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn prepare_selected_exit_relationships(
        &self,
    ) -> Result<Vec<crate::inbox::SelectedQueuedExitRelationship>, std::collections::TryReserveError>
    {
        self.inbox.prepare_selected_exit_relationships()
    }

    /// Preflight queued selected system tasks before exit detaches their IDs.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_system_tasks(
        &self,
    ) -> Result<Vec<crate::inbox::SelectedQueuedExitSystemTask>, std::collections::TryReserveError>
    {
        self.inbox.prepare_selected_exit_system_tasks()
    }

    /// Preflight mixed queued request publication in target arrival order.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_reply_order(
        &self,
    ) -> Result<Vec<crate::inbox::SelectedQueuedExitReplyOrder>, std::collections::TryReserveError>
    {
        self.inbox.prepare_selected_exit_reply_order()
    }

    /// Preflight the exact queued ordered-liveness request count.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_process_liveness_count(&self) -> usize {
        self.inbox.prepare_selected_exit_process_liveness_count()
    }

    /// Preflight queued and already-folded selected introspection requests.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_exit_introspect_counts(&self) -> (usize, usize) {
        let queued = self.inbox.prepare_selected_exit_introspect_count();
        let pending = self
            .rare_opt()
            .map_or(0, |rare| rare.pending_introspect.len());
        (queued, pending)
    }

    /// Commit the exact preflighted queued relationship suffix.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn commit_selected_exit_relationships(
        &mut self,
        prepared: &[crate::inbox::SelectedQueuedExitRelationship],
    ) {
        self.inbox.commit_selected_exit_relationships(prepared);
    }

    /// Commit the exact queued system-task suffix selected by exit preflight.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_exit_system_tasks(
        &mut self,
        prepared: &[crate::inbox::SelectedQueuedExitSystemTask],
    ) {
        self.inbox.commit_selected_exit_system_tasks(prepared);
    }

    /// Move the exact queued liveness requests into default-false replies.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_exit_process_liveness(
        &mut self,
        queued: usize,
        pending_internal: usize,
        replies: &mut Vec<crate::PreparedResidentSignalDelivery>,
        internal_system_tasks: &mut Vec<PendingInternalSystemCodeCheck>,
    ) {
        let initial_internal = internal_system_tasks.len();
        let observed = self
            .rare_opt()
            .map_or(0, |rare| rare.pending_internal_system_code_checks.len());
        assert_eq!(
            observed, pending_internal,
            "selected exit commits the exact pending internal code-check census"
        );
        if pending_internal != 0 {
            let rare = self.rare_mut();
            internal_system_tasks.extend(std::mem::take(
                &mut rare.pending_internal_system_code_checks,
            ));
        }
        assert_eq!(
            internal_system_tasks.len() - initial_internal,
            pending_internal,
            "selected exit removes every pending internal code check exactly once"
        );
        self.inbox
            .commit_selected_exit_process_liveness(queued, replies);
    }

    /// Move queued and already-folded selected introspection requests into
    /// their default-`undefined` stable caller replies.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_exit_introspect(
        &mut self,
        queued: usize,
        pending: usize,
        retired: &mut Vec<crate::inbox::RetiredSelectedIntrospectRequest>,
    ) {
        self.inbox.commit_selected_exit_introspect(queued, retired);
        let initial_pending = retired.len();
        if pending != 0 {
            let rare = self.rare_mut();
            retired.extend(rare.pending_introspect.drain(..).map(|request| {
                crate::inbox::RetiredSelectedIntrospectRequest::new(request.reply, request.items)
            }));
        }
        assert_eq!(
            retired.len() - initial_pending,
            pending,
            "selected exit removes every folded introspection request exactly once"
        );
    }

    /// Reserve and validate one selected arrival front.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_running_resident_inbox<'drain>(
        &mut self,
        placeholder: ExecutionWord,
        mut front: crate::GuardedResidentStagedFront<'drain>,
    ) -> crate::ResidentStagedFrontPreparation<'drain> {
        if let Some(reference) = front.untagged_down_ref()
            && let Some(tag) = self
                .rare_opt()
                .and_then(|rare| rare.selected_monitor_tags.get(reference))
                .cloned()
            && front.try_attach_down_tag(tag).is_err()
        {
            return crate::ResidentStagedFrontPreparation::Retry(front);
        }
        self.inbox
            .prepare_selected_guarded_staged_publication(placeholder, front)
    }

    /// Reserve the exact inner-mailbox slot and counters for one unpublished
    /// resident message.
    ///
    /// The returned credit borrows no process field, so the scheduler may next
    /// construct the complete root inventory and install the candidate's
    /// payload and optional live label in the exact process heap.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_resident_message_publication(
        &mut self,
        placeholder: ExecutionWord,
        message: ResidentStagedMessage,
    ) -> Result<PreparedResidentInboxPublication, ResidentInboxPublicationPreparationError> {
        self.inbox
            .prepare_resident_message_publication(placeholder, message)
    }

    /// Reserve one exact resident signal publication and its inert role slots.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_resident_signal_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<PreparedResidentSignalPublication, ResidentSignalPublicationPreparationError> {
        self.inbox
            .prepare_resident_signal_publication(placeholder, recipe)
    }

    /// Bind the sole scheduler-owned postcommit token to this exact inbox.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_scheduler_resident_inbox_postcommit(
        &mut self,
        publication: SchedulerResidentInboxPostcommitPublication,
    ) -> PreparedSchedulerResidentInboxPostcommitPublication<'_> {
        self.inbox
            .prepare_scheduler_resident_inbox_postcommit(publication)
    }

    /// Seal cross-scheduler ingress and take every entry admitted first.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn close_inbox_and_take_staged(&self) -> Vec<crate::StagedEntry> {
        self.inbox.close_and_take_staged()
    }

    /// Atomically preflight exit-signal capture, close ingress, and take the
    /// exact staged batch which won admission first.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_exit_ingress(
        &mut self,
    ) -> Result<
        (Vec<crate::StagedEntry>, crate::inbox::PreparedExitSignals),
        crate::inbox::PrepareExitError,
    > {
        self.inbox.prepare_exit_and_close()
    }

    /// Fill an allocation-complete exit-signal snapshot after staged work was
    /// folded into the inner arrival queue.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn capture_exit_signals(
        &self,
        mut prepared: crate::inbox::PreparedExitSignals,
    ) -> crate::inbox::PreparedExitSignals {
        prepared.capture(&self.inbox);
        prepared
    }

    /// Preflight the parent half of one private child admission.
    ///
    /// The returned token owns the exact semantic snapshot needed to apply
    /// and, until committed, roll back the parent's sequence-trace advance and
    /// optional link. Link capacity is retained here, before either process is
    /// made visible. The child remains private while the scheduler prepares
    /// its concrete resident seat.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_spawn_parent(
        &mut self,
        child: &Pid,
        linked: bool,
    ) -> Result<PreparedSpawnParent, std::collections::TryReserveError> {
        let rare_was_absent = self.rare.is_none();
        if linked && let Err(error) = self.rare_mut().links.try_reserve(1) {
            if rare_was_absent {
                self.rare = None;
            }
            return Err(error);
        }

        let prior_token = self.flags.seq_trace_token.clone();
        if prior_token.is_some() && self.rare.is_none() {
            let _ = self.rare_mut();
        }
        let (prior_clock, prior_lastcnt) = self.rare_opt().map_or((0, 0), |rare| {
            (rare.seq_trace_clock, rare.seq_trace_lastcnt)
        });
        let mut updated_parent_token = prior_token.clone();
        if let Some(token) = updated_parent_token.as_mut() {
            token.serial_curr = prior_clock.saturating_add(1);
            token.serial_prev = prior_lastcnt;
            token.sender = Some(self.pid.clone());
        }
        let mut inherited_token = updated_parent_token.clone();
        if let Some(token) = inherited_token.as_mut() {
            token.detach_label_off_heap();
        }
        let link_existed = self
            .rare_opt()
            .is_some_and(|rare| rare.links.contains(child));
        Ok(PreparedSpawnParent {
            parent: self.pid.clone(),
            child: child.clone(),
            group_leader: self
                .group_leader
                .clone()
                .unwrap_or_else(|| self.pid.clone()),
            inherited_token,
            updated_parent_token,
            prior_token,
            prior_clock,
            prior_lastcnt,
            rare_was_absent,
            linked,
            link_existed,
        })
    }

    /// Retain capacity for one link inserted after a sibling state owner has
    /// atomically staged the peer half.
    #[doc(hidden)]
    pub fn try_reserve_ready_link(&mut self) -> Result<(), std::collections::TryReserveError> {
        let rare_was_absent = self.rare.is_none();
        if let Err(error) = self.rare_mut().links.try_reserve(1) {
            if rare_was_absent {
                self.rare = None;
            }
            return Err(error);
        }
        Ok(())
    }

    /// Split the process into its heap and the fields admitted to root
    /// inventory construction.
    ///
    /// The exhaustive process pattern is the lifecycle-record tripwire. A new
    /// field cannot silently bypass GC classification: this method stops
    /// compiling until the field is either exposed as a root or accepted as a
    /// detached or identity-only boundary. The matching cold-state tripwire is
    /// referenced here without scanning its collections.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    pub fn split_gc_roots(&mut self) -> ProcessGcRootParts<'_> {
        let Self {
            pid,
            identity_domain,
            parent,
            heap,
            inbox,
            unlink_id_counter,
            flags,
            status,
            spawn_intent,
            receive_timer,
            receive_timeout_ip,
            receive_timed_out,
            pinned_code_gen,
            group_leader,
            pending_trap,
            trap_wants_mailbox,
            mailbox_await,
            initial_call,
            reductions,
            rare,
        } = self;
        let _: &Pid = pid;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Option<Pid> = parent;
        let _: &AtomicU64 = unlink_id_counter;
        let _: &ProcessStatus = status;
        let _: &Option<SpawnIntent> = spawn_intent;
        let _: &Option<DreamRef> = receive_timer;
        let _: &Option<usize> = receive_timeout_ip;
        let _: &Option<usize> = receive_timed_out;
        let _: &Option<CodePin> = pinned_code_gen;
        let _: &Option<Pid> = group_leader;
        let _: &bool = trap_wants_mailbox;
        let _: &Option<(AtomIndex, AtomIndex, u32)> = initial_call;
        let _: &u64 = reductions;
        let _: fn(&ProcessFlags) = ProcessFlags::assert_gc_field_contract;
        let _: fn(&ProcessStatus) = ProcessStatus::assert_gc_field_contract;
        let _: fn(&SpawnIntent) = SpawnIntent::assert_gc_field_contract;
        let _: fn(&CodePin) = CodePin::assert_gc_field_contract;
        let _: fn(&ProcessRareState) = ProcessRareState::assert_gc_field_contract;
        ProcessGcRootParts {
            heap,
            inbox,
            active_seq_trace_token: &mut flags.seq_trace_token,
            rare,
            opaque: OpaqueProcessRootAuthority {
                pending_trap,
                mailbox_await,
                _migration_proof: std::marker::PhantomData,
            },
            detached: DetachedProcessRootAuthority { _private: () },
        }
    }

    /// Count the process-owned execution-word holders selected in this slice.
    ///
    /// This is not yet the scheduler's complete RootInventory plan. See
    /// [`ProcessSelectedExecutionRootCensus`] for the explicit deferred holder
    /// families.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn execution_root_counts(&self) -> ProcessExecutionRootCounts {
        let mut counts = ProcessExecutionRootCounts::zero();
        counts.set(
            ProcessExecutionRootKind::ActiveSeqTraceLabel,
            usize::from(self.flags.seq_trace_token.is_some()),
        );
        let (inbox_messages, inbox_labels) = self.inbox.resident_root_counts();
        counts.set(ProcessExecutionRootKind::InboxMessage, inbox_messages);
        counts.set(ProcessExecutionRootKind::InboxSeqTraceLabel, inbox_labels);
        self.inbox
            .resident_signal_root_counts(|kind| counts.increment(process_inbox_root_kind(kind)));
        if let Some(rare) = self.rare_opt() {
            let deferred = rare
                .deferred_message_builders
                .values()
                .map(|builder| builder.term_root_count())
                .try_fold(0usize, usize::checked_add)
                .expect("deferred-message root count overflowed");
            counts.set(ProcessExecutionRootKind::DeferredMessage, deferred);
            counts.set(
                ProcessExecutionRootKind::PendingProcessDictionaryKey,
                rare.pending_pdict_writes.len(),
            );
            counts.set(
                ProcessExecutionRootKind::PendingProcessDictionaryValue,
                rare.pending_pdict_writes.len(),
            );
            counts.set(ProcessExecutionRootKind::IoOption, rare.io_opts.len());
            counts.set(
                ProcessExecutionRootKind::PendingSystemGcRequestId,
                rare.pending_system_gc.len(),
            );
            counts.set(
                ProcessExecutionRootKind::PendingSystemCodeCheckRequestId,
                rare.pending_system_code_checks.len(),
            );
            counts.set(
                ProcessExecutionRootKind::ResidentIntrospectSource,
                usize::from(rare.resident_introspect_source.is_some()),
            );
            counts.set(
                ProcessExecutionRootKind::ResidentProcessSendDetach,
                rare.resident_send_detach
                    .as_ref()
                    .map_or(0, |(_, detach)| detach.root_count()),
            );
            counts.set(
                ProcessExecutionRootKind::ResidentNativeMailboxDetach,
                rare.resident_native_mailbox_detach
                    .as_ref()
                    .map_or(0, |(_, detach)| detach.root_count()),
            );
            counts.set(
                ProcessExecutionRootKind::ResidentSignalFold,
                rare.resident_signal_fold
                    .as_ref()
                    .map_or(0, ResidentSignalFoldHolder::root_count),
            );
            counts.set(
                ProcessExecutionRootKind::ResidentMailboxAwaitMessage,
                rare.selected_mailbox_await
                    .as_ref()
                    .map_or(0, SelectedMailboxAwaitState::message_root_count),
            );
        }
        counts.set(
            ProcessExecutionRootKind::PendingOwnerExitReason,
            usize::from(
                self.pending_owner_exit_reason
                    .as_ref()
                    .is_some_and(|reason| matches!(reason, ExitReason::Abnormal(_))),
            ),
        );
        counts
    }

    /// Aggregate capacity derived from [`Self::execution_root_counts`].
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn execution_root_capacity_hint(&self) -> usize {
        self.execution_root_counts().total()
    }

    /// Prepare the next resident sequential-trace token and borrow it only for
    /// one lexical exact-current detachment.
    ///
    /// The process clock and installed token commit only after `use_token`
    /// succeeds. A rejected source detach therefore leaves both byte-for-byte
    /// unchanged. Callers use this only after the attempt reaches OTP's lower
    /// send boundary. An alias reaches that boundary even when receiver-side
    /// validation later drops it; a dead direct PID and a missing local name
    /// do not.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_selected_seq_trace_token(&self) -> bool {
        self.flags.seq_trace_token.is_some()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn with_prepared_resident_seq_trace_for_send<R, E>(
        &mut self,
        use_token: impl for<'token> FnOnce(Option<&'token ResidentSeqTraceToken>) -> Result<R, E>,
    ) -> Result<R, E> {
        let Some(token) = self.flags.seq_trace_token.as_ref() else {
            return use_token(None);
        };
        let sender = self.pid.clone();
        let (prior_clock, lastcnt) = self.rare_opt().map_or((0, 0), |rare| {
            (rare.seq_trace_clock, rare.seq_trace_lastcnt)
        });
        let clock = prior_clock.saturating_add(1);
        let prepared = token.prepared_for_send(sender, clock, lastcnt);
        let output = use_token(Some(&prepared))?;
        self.rare_mut().seq_trace_clock = clock;
        self.flags.seq_trace_token = Some(prepared);
        Ok(output)
    }

    /// Snapshot one selected send token without committing its clock.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_resident_seq_trace_for_bounded_send(
        &self,
    ) -> Option<PreparedResidentSeqTraceSend> {
        let token = self.flags.seq_trace_token.as_ref()?;
        let sender = self.pid.clone();
        let (prior_clock, lastcnt) = self.rare_opt().map_or((0, 0), |rare| {
            (rare.seq_trace_clock, rare.seq_trace_lastcnt)
        });
        let clock = prior_clock.saturating_add(1);
        Some(PreparedResidentSeqTraceSend {
            token: token.prepared_for_send(sender, clock, lastcnt),
            clock,
        })
    }

    /// Commit a bounded send token after every immutable source role exists.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_resident_seq_trace_for_bounded_send(
        &mut self,
        prepared: PreparedResidentSeqTraceSend,
    ) {
        self.rare_mut().seq_trace_clock = prepared.clock;
        self.flags.seq_trace_token = Some(prepared.token);
    }

    /// Reserve one fresh process-owned bounded send-detach generation.
    ///
    /// The cold box is installed before any move-only source enters the
    /// process. A later source-preparation refusal therefore returns that
    /// source to its upper holder without needing to roll back allocation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_resident_send_source_detach_slot(
        &mut self,
    ) -> Result<crate::ResidentSendSourceDetachRequest, ()> {
        if self.rare.is_none() {
            self.rare =
                Some(ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?);
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("one successful send-detach reservation installs cold state");
        if rare.resident_send_detach.is_some() {
            return Err(());
        }
        rare.resident_send_detach_generation = rare
            .resident_send_detach_generation
            .checked_add(1)
            .ok_or(())?;
        let generation = core::num::NonZeroU64::new(rare.resident_send_detach_generation)
            .expect("one incremented send-detach generation is nonzero");
        Ok(crate::ResidentSendSourceDetachRequest { generation })
    }

    /// Install one prepared bounded send detach into its reserved generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn install_resident_send_source_detach(
        &mut self,
        request: crate::ResidentSendSourceDetachRequest,
        detach: crate::ResidentSendSourceDetachSession,
    ) {
        let rare = self
            .rare
            .as_deref_mut()
            .expect("one prepared send detach retains its cold-state slot");
        assert_eq!(
            rare.resident_send_detach_generation,
            request.generation.get(),
            "one bounded send detach installs only into its minted generation"
        );
        assert!(
            rare.resident_send_detach.is_none(),
            "one process owns at most one bounded send detach"
        );
        rare.resident_send_detach = Some((request, detach));
    }

    /// Whether the exact process-owned bounded send detach remains installed.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn resident_send_source_detach_installed(
        &self,
        request: crate::ResidentSendSourceDetachRequest,
    ) -> bool {
        self.rare_opt().is_some_and(|rare| {
            rare.resident_send_detach
                .as_ref()
                .is_some_and(|(installed, _)| *installed == request)
        })
    }

    /// Borrow the exact process-owned bounded send detach for one operation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn with_resident_send_source_detach_mut<R>(
        &mut self,
        request: crate::ResidentSendSourceDetachRequest,
        use_detach: impl FnOnce(&mut crate::ResidentSendSourceDetachSession) -> R,
    ) -> Result<R, ()> {
        let (installed, detach) = self
            .rare
            .as_deref_mut()
            .and_then(|rare| rare.resident_send_detach.as_mut())
            .ok_or(())?;
        if *installed != request {
            return Err(());
        }
        Ok(use_detach(detach))
    }

    /// Take the exact process-owned bounded send detach for one terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_resident_send_source_detach(
        &mut self,
        request: crate::ResidentSendSourceDetachRequest,
    ) -> Result<crate::ResidentSendSourceDetachSession, ()> {
        let rare = self.rare.as_deref_mut().ok_or(())?;
        if rare
            .resident_send_detach
            .as_ref()
            .is_none_or(|(installed, _)| *installed != request)
        {
            return Err(());
        }
        Ok(rare
            .resident_send_detach
            .take()
            .expect("one validated send detach remains installed")
            .1)
    }

    /// Cancel and retire the exact process-owned bounded send detach.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn cancel_resident_send_source_detach(
        &mut self,
        request: crate::ResidentSendSourceDetachRequest,
    ) -> bool {
        self.take_resident_send_source_detach(request).is_ok()
    }

    /// Reserve one distinct bounded native-mailbox detach generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_resident_native_mailbox_detach_slot(
        &mut self,
    ) -> Result<crate::ResidentNativeMailboxDetachRequest, crate::ResidentNativeMailboxTakeFailure>
    {
        if self.rare.is_none() {
            self.rare = Some(
                ProcessRareStateBox::try_new(self.identity_domain.clone())
                    .map_err(crate::ResidentNativeMailboxTakeFailure::ColdState)?,
            );
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("one successful mailbox-detach reservation installs cold state");
        if rare.resident_native_mailbox_detach.is_some() {
            return Err(crate::ResidentNativeMailboxTakeFailure::SlotOccupied);
        }
        rare.resident_native_mailbox_detach_generation = rare
            .resident_native_mailbox_detach_generation
            .checked_add(1)
            .ok_or(crate::ResidentNativeMailboxTakeFailure::StaleCandidate)?;
        let generation = core::num::NonZeroU64::new(rare.resident_native_mailbox_detach_generation)
            .expect("one incremented native-mailbox detach generation is nonzero");
        Ok(crate::ResidentNativeMailboxDetachRequest { generation })
    }

    /// Install one bounded current-message detach into its minted generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn install_resident_native_mailbox_detach(
        &mut self,
        request: crate::ResidentNativeMailboxDetachRequest,
        detach: crate::ResidentNativeMailboxDetachSession,
    ) {
        let rare = self
            .rare
            .as_deref_mut()
            .expect("one native-mailbox detach retains its cold-state slot");
        assert_eq!(
            rare.resident_native_mailbox_detach_generation,
            request.generation.get(),
            "one native-mailbox detach installs only into its minted generation"
        );
        assert!(
            rare.resident_native_mailbox_detach.is_none(),
            "one process owns at most one native-mailbox detach"
        );
        rare.resident_native_mailbox_detach = Some((request, detach));
    }

    /// Return the exact installed current-message detach generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn resident_native_mailbox_detach_request(
        &self,
    ) -> Option<crate::ResidentNativeMailboxDetachRequest> {
        self.rare_opt()
            .and_then(|rare| rare.resident_native_mailbox_detach.as_ref())
            .map(|(request, _)| *request)
    }

    /// Borrow one exact current-message detach for a bounded lower operation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn with_resident_native_mailbox_detach_mut<R>(
        &mut self,
        request: crate::ResidentNativeMailboxDetachRequest,
        use_detach: impl FnOnce(&mut crate::ResidentNativeMailboxDetachSession) -> R,
    ) -> Result<R, crate::ResidentNativeMailboxTakeFailure> {
        let (installed, detach) = self
            .rare
            .as_deref_mut()
            .and_then(|rare| rare.resident_native_mailbox_detach.as_mut())
            .ok_or(crate::ResidentNativeMailboxTakeFailure::StaleCandidate)?;
        if *installed != request {
            return Err(crate::ResidentNativeMailboxTakeFailure::StaleCandidate);
        }
        Ok(use_detach(detach))
    }

    /// Take the exact ready current-message detach for its one terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_resident_native_mailbox_detach(
        &mut self,
        request: crate::ResidentNativeMailboxDetachRequest,
    ) -> Result<crate::ResidentNativeMailboxDetachSession, crate::ResidentNativeMailboxTakeFailure>
    {
        let rare = self
            .rare
            .as_deref_mut()
            .ok_or(crate::ResidentNativeMailboxTakeFailure::StaleCandidate)?;
        if rare
            .resident_native_mailbox_detach
            .as_ref()
            .is_none_or(|(installed, _)| *installed != request)
        {
            return Err(crate::ResidentNativeMailboxTakeFailure::StaleCandidate);
        }
        Ok(rare
            .resident_native_mailbox_detach
            .take()
            .expect("one validated native-mailbox detach remains installed")
            .1)
    }

    /// Cancel one exact current-message detach without touching its candidate.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn cancel_resident_native_mailbox_detach(
        &mut self,
        request: crate::ResidentNativeMailboxDetachRequest,
    ) -> bool {
        self.take_resident_native_mailbox_detach(request).is_ok()
    }

    /// Select one independent native-fiber ref-scan candidate without moving
    /// any mailbox entry or changing the BEAM receive save pointers.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn next_selected_native_ref_candidate(
        &mut self,
    ) -> Result<Option<ResidentMailboxAwaitCandidate>, crate::ResidentNativeMailboxTakeFailure>
    {
        if self.rare.is_none() {
            self.rare = Some(
                ProcessRareStateBox::try_new(self.identity_domain.clone())
                    .map_err(crate::ResidentNativeMailboxTakeFailure::ColdState)?,
            );
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("one native ref scan owns its cold process state");
        if rare.selected_native_ref_cursor.is_none() {
            rare.selected_native_ref_cursor = Some(
                self.inbox
                    .resident_mailbox_await_cursor()
                    .map_err(|_| crate::ResidentNativeMailboxTakeFailure::StaleCandidate)?,
            );
        }
        self.inbox
            .next_resident_mailbox_await_candidate(
                rare.selected_native_ref_cursor
                    .as_mut()
                    .expect("one initialized native ref scan retains its cursor"),
            )
            .map_err(|_| crate::ResidentNativeMailboxTakeFailure::StaleCandidate)
    }

    /// Advance only the native-fiber ref cursor after an unrelated message.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn advance_selected_native_ref_candidate(
        &mut self,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<(), crate::ResidentNativeMailboxTakeFailure> {
        let cursor = self
            .rare
            .as_deref_mut()
            .and_then(|rare| rare.selected_native_ref_cursor.as_mut())
            .ok_or(crate::ResidentNativeMailboxTakeFailure::StaleCandidate)?;
        self.inbox
            .advance_resident_mailbox_await_candidate(cursor, candidate)
            .map_err(|_| crate::ResidentNativeMailboxTakeFailure::StaleCandidate)
    }

    /// Retire the rootless native-fiber scan position at match or timeout.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn clear_selected_native_ref_scan(&mut self) {
        if let Some(rare) = self.rare.as_deref_mut() {
            rare.selected_native_ref_cursor = None;
        }
    }

    /// Move the next term-bearing ordinary signal into the process-owned fold
    /// holder while leaving a rootless marker at its exact arrival position.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn admit_next_resident_signal_fold(&mut self) -> ResidentSignalFoldAdmission {
        if let Some(request) = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .map(|holder| holder.request)
        {
            return if self.inbox.next_resident_signal_fold_placeholder() == Some(request.generation)
            {
                ResidentSignalFoldAdmission::Accepted(request)
            } else {
                ResidentSignalFoldAdmission::Retry
            };
        }
        if !self.inbox.next_signal_is_resident_fold_candidate() {
            return ResidentSignalFoldAdmission::NotFront;
        }
        if self.rare.is_none() {
            let Ok(rare) = ProcessRareStateBox::try_new(self.identity_domain.clone()) else {
                return ResidentSignalFoldAdmission::Retry;
            };
            self.rare = Some(rare);
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("one successful signal-fold preflight installs cold state");
        let Some(next_generation) = rare.resident_signal_fold_generation.checked_add(1) else {
            return ResidentSignalFoldAdmission::Retry;
        };
        let generation = core::num::NonZeroU64::new(next_generation)
            .expect("one incremented signal-fold generation is nonzero");
        let Some(signal) = self
            .inbox
            .install_resident_signal_fold_placeholder(generation)
        else {
            return ResidentSignalFoldAdmission::NotFront;
        };
        let request = ResidentSignalFoldRequest { generation };
        rare.resident_signal_fold_generation = next_generation;
        rare.resident_signal_fold = Some(ResidentSignalFoldHolder { request, signal });
        ResidentSignalFoldAdmission::Accepted(request)
    }

    /// Return the exact installed selected signal-fold generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn resident_signal_fold_request(&self) -> Option<ResidentSignalFoldRequest> {
        self.rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .map(|holder| holder.request)
    }

    /// Borrow the original signal retained by one exact fold generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn with_resident_signal_fold<R>(
        &self,
        request: ResidentSignalFoldRequest,
        use_signal: impl FnOnce(&Signal) -> R,
    ) -> Result<R, ()> {
        let holder = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .filter(|holder| holder.request == request)
            .ok_or(())?;
        Ok(use_signal(&holder.signal))
    }

    /// Project the identity-only decision data of one retained signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn resident_signal_fold_snapshot(
        &self,
        request: ResidentSignalFoldRequest,
    ) -> Result<ResidentSignalFoldSnapshot, ()> {
        self.with_resident_signal_fold(request, |signal| match signal {
            Signal::Exit {
                from,
                origin,
                reason,
                link_exit,
                normal_kills,
                trace_token,
                priority,
            } => ResidentSignalFoldSnapshot::Exit {
                from: from.clone(),
                origin: *origin,
                reason: match reason {
                    ExitReason::Normal => ResidentSignalFoldReason::Normal,
                    ExitReason::SystemLimit => ResidentSignalFoldReason::SystemLimit,
                    ExitReason::Kill | ExitReason::LinkedKill => ResidentSignalFoldReason::Kill,
                    ExitReason::Killed => ResidentSignalFoldReason::Killed,
                    ExitReason::Abnormal(_) => ResidentSignalFoldReason::Abnormal,
                },
                link_exit: *link_exit,
                normal_kills: *normal_kills,
                has_trace_token: trace_token.is_some(),
                alias_priority: *priority,
            },
            Signal::PortExit { from, reason } => ResidentSignalFoldSnapshot::PortExit {
                from: from.clone(),
                reason: match reason {
                    ExitReason::Normal => ResidentSignalFoldReason::Normal,
                    ExitReason::SystemLimit => ResidentSignalFoldReason::SystemLimit,
                    ExitReason::Kill | ExitReason::LinkedKill => ResidentSignalFoldReason::Kill,
                    ExitReason::Killed => ResidentSignalFoldReason::Killed,
                    ExitReason::Abnormal(_) => ResidentSignalFoldReason::Abnormal,
                },
            },
            Signal::Down {
                ref_id,
                object,
                reason: _,
                tag,
            } => ResidentSignalFoldSnapshot::Down {
                ref_id: ref_id.clone(),
                object: object.clone(),
                tagged: tag.is_some(),
            },
            Signal::AliasMsg {
                alias, priority, ..
            } => ResidentSignalFoldSnapshot::AliasMessage {
                alias: alias.clone(),
                priority: *priority,
            },
            _ => unreachable!("one signal-fold holder retains a classified signal"),
        })
    }

    /// Prepare the canonical mailbox tuple for one converting signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_resident_signal_fold_message(
        &self,
        request: ResidentSignalFoldRequest,
    ) -> Result<ResidentSignalFoldMessagePlan, ()> {
        let snapshot = self.resident_signal_fold_snapshot(request)?;
        let (root_count, plan) = match snapshot {
            ResidentSignalFoldSnapshot::Down {
                ref_id,
                object,
                tagged,
            } => {
                let root_count = 1 + usize::from(tagged);
                let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
                    let tag = if tagged {
                        builder.existing(
                            roots
                                .get(0)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?
                    } else {
                        builder.atom(erly_symbols::Atom::known("DOWN"))?
                    };
                    let reference = builder.reference(ref_id)?;
                    let process = builder.atom(erly_symbols::Atom::known("process"))?;
                    let object = match object {
                        crate::MonitorObject::Pid(pid) => builder.pid(pid)?,
                        crate::MonitorObject::Name { name, node } => {
                            let name = builder.atom(name.atom().clone())?;
                            let node = builder.atom(node.atom().clone())?;
                            builder.tuple(&[name, node])?
                        }
                    };
                    let reason = builder.existing(
                        roots
                            .get(usize::from(tagged))
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let message = builder.tuple(&[tag, reference, process, object, reason])?;
                    let output = builder.tuple(&[message])?;
                    builder.select_result(output)
                })
                .map_err(|_| ())?;
                (root_count, plan)
            }
            ResidentSignalFoldSnapshot::Exit {
                from,
                reason,
                has_trace_token,
                ..
            } => {
                let root_count = usize::from(reason == ResidentSignalFoldReason::Abnormal)
                    + usize::from(has_trace_token);
                let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
                    let tag = builder.atom(erly_symbols::Atom::known("EXIT"))?;
                    let from = builder.pid(from)?;
                    let reason = match reason {
                        ResidentSignalFoldReason::Normal => {
                            builder.atom(erly_symbols::Atom::known("normal"))?
                        }
                        ResidentSignalFoldReason::SystemLimit => {
                            builder.atom(erly_symbols::Atom::known("system_limit"))?
                        }
                        ResidentSignalFoldReason::Kill => {
                            builder.atom(erly_symbols::Atom::known("kill"))?
                        }
                        ResidentSignalFoldReason::Killed => {
                            builder.atom(erly_symbols::Atom::known("killed"))?
                        }
                        ResidentSignalFoldReason::Abnormal => builder.existing(
                            roots
                                .get(0)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?,
                    };
                    let message = builder.tuple(&[tag, from, reason])?;
                    let output = builder.tuple(&[message])?;
                    builder.select_result(output)
                })
                .map_err(|_| ())?;
                (root_count, plan)
            }
            ResidentSignalFoldSnapshot::PortExit { from, reason } => {
                let root_count = usize::from(reason == ResidentSignalFoldReason::Abnormal);
                let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
                    let tag = builder.atom(erly_symbols::Atom::known("EXIT"))?;
                    let from = builder.port(from)?;
                    let reason = match reason {
                        ResidentSignalFoldReason::Normal => {
                            builder.atom(erly_symbols::Atom::known("normal"))?
                        }
                        ResidentSignalFoldReason::SystemLimit => {
                            builder.atom(erly_symbols::Atom::known("system_limit"))?
                        }
                        ResidentSignalFoldReason::Kill => {
                            builder.atom(erly_symbols::Atom::known("killed"))?
                        }
                        ResidentSignalFoldReason::Killed => {
                            builder.atom(erly_symbols::Atom::known("killed"))?
                        }
                        ResidentSignalFoldReason::Abnormal => builder.existing(
                            roots
                                .get(0)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?,
                    };
                    let message = builder.tuple(&[tag, from, reason])?;
                    let output = builder.tuple(&[message])?;
                    builder.select_result(output)
                })
                .map_err(|_| ())?;
                (root_count, plan)
            }
            ResidentSignalFoldSnapshot::AliasMessage { .. } => {
                let root_count =
                    self.with_resident_signal_fold(request, |signal| match signal {
                        Signal::AliasMsg { token, .. } => {
                            1 + usize::from(matches!(token, ResidentInboxMsgToken::Token(_)))
                        }
                        _ => unreachable!(),
                    })?;
                let plan = PreparedTermBuildPlan::build(root_count, |builder, roots| {
                    let message = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let output = builder.tuple(&[message])?;
                    builder.select_result(output)
                })
                .map_err(|_| ())?;
                (root_count, plan)
            }
        };
        Ok(ResidentSignalFoldMessagePlan { plan, root_count })
    }

    /// Cancel one exact signal fold and restore the original signal in place.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn cancel_resident_signal_fold(&mut self, request: ResidentSignalFoldRequest) -> bool {
        let Some(rare) = self.rare.as_deref_mut() else {
            return false;
        };
        if rare
            .resident_signal_fold
            .as_ref()
            .is_none_or(|holder| holder.request != request)
        {
            return false;
        }
        let holder = rare
            .resident_signal_fold
            .take()
            .expect("one validated signal-fold holder remains installed");
        self.inbox
            .restore_resident_signal_fold_placeholder(request.generation, holder.signal)
            .unwrap_or_else(|_| panic!("one signal-fold cancellation retains its placeholder"));
        true
    }

    /// Reserve one exact message terminal for the retained signal fold.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn reserve_resident_signal_fold_publication(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
    ) -> Result<ResidentSignalFoldPublicationReservation, ()> {
        let root_count = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .filter(|holder| holder.request == request)
            .map(|holder| match &holder.signal {
                Signal::Exit { trace_token, .. } => 1 + usize::from(trace_token.is_some()),
                Signal::AliasMsg { token, .. } => match token {
                    ResidentInboxMsgToken::Token(_) => 2,
                    ResidentInboxMsgToken::Undefined
                    | ResidentInboxMsgToken::Nil
                    | ResidentInboxMsgToken::MonitorDown(_) => 1,
                },
                Signal::Down { .. } | Signal::PortExit { .. } => 1,
                _ => 0,
            })
            .ok_or(())?;
        self.inbox.reserve_resident_signal_fold_publication(
            request.generation,
            priority,
            root_count,
            monitor_ref,
        )
    }

    /// Cancel one unchanged message terminal reservation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn cancel_resident_signal_fold_publication(
        &mut self,
        reservation: ResidentSignalFoldPublicationReservation,
    ) -> bool {
        self.inbox
            .cancel_resident_signal_fold_publication(reservation)
            .is_ok()
    }

    /// Publish one built signal-fold message and retire the original signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn publish_resident_signal_fold(
        &mut self,
        request: ResidentSignalFoldRequest,
        reservation: ResidentSignalFoldPublicationReservation,
        message: ExecutionWord,
    ) {
        let rare = self
            .rare
            .as_deref_mut()
            .expect("one signal-fold terminal retains cold state");
        assert!(
            rare.resident_signal_fold
                .as_ref()
                .is_some_and(|holder| holder.request == request)
        );
        let holder = rare
            .resident_signal_fold
            .take()
            .expect("one validated signal-fold terminal retains its source");
        let token = match holder.signal {
            Signal::Exit { trace_token, .. } => {
                trace_token.map_or(ResidentInboxMsgToken::Nil, ResidentInboxMsgToken::Token)
            }
            Signal::PortExit { .. } => ResidentInboxMsgToken::Nil,
            Signal::Down { ref_id, .. } => {
                rare.selected_monitor_tags.remove(&ref_id);
                ResidentInboxMsgToken::Undefined
            }
            Signal::AliasMsg { token, .. } => token,
            _ => unreachable!("only a converting signal reserves message publication"),
        };
        self.inbox
            .publish_resident_signal_fold(reservation, message, token);
    }

    /// Remove one non-converting signal-fold marker and return its source.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_discarded_resident_signal_fold(
        &mut self,
        request: ResidentSignalFoldRequest,
    ) -> Result<Signal, ()> {
        let rare = self.rare.as_deref_mut().ok_or(())?;
        if rare
            .resident_signal_fold
            .as_ref()
            .is_none_or(|holder| holder.request != request)
        {
            return Err(());
        }
        if !self
            .inbox
            .discard_resident_signal_fold_placeholder(request.generation)
        {
            return Err(());
        }
        Ok(rare
            .resident_signal_fold
            .take()
            .expect("one discarded signal fold retains its source")
            .signal)
    }

    /// Prepare one selected exit trace token without advancing process state.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_resident_seq_trace_for_exit(
        &self,
    ) -> Option<PreparedResidentSeqTraceExit> {
        let token = self.flags.seq_trace_token.as_ref()?;
        let (prior_clock, lastcnt) = self.rare_opt().map_or((0, 0), |rare| {
            (rare.seq_trace_clock, rare.seq_trace_lastcnt)
        });
        let clock = prior_clock.saturating_add(1);
        Some(PreparedResidentSeqTraceExit {
            token: token.prepared_for_send(self.pid.clone(), clock, lastcnt),
            clock,
        })
    }

    /// Commit the prepared selected exit token after reason fanout succeeds.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_resident_seq_trace_for_exit(
        &mut self,
        prepared: PreparedResidentSeqTraceExit,
    ) {
        self.rare_mut().seq_trace_clock = prepared.clock;
        self.flags.seq_trace_token = Some(prepared.token);
    }

    /// Visit every process-owned execution-word holder selected in this slice.
    ///
    /// The visitor covers the active sequential-trace label, resident inbox,
    /// deferred-message builders, pending process-dictionary writes, and I/O
    /// option values. No collection, word slice, or raw field is returned.
    ///
    /// # Panics
    ///
    /// Panics if the immutable count and mutable traversal disagree, which is
    /// an internal holder-classification invariant violation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn visit_execution_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(ProcessExecutionRootKind, &'roots mut ExecutionWord),
    ) -> ProcessSelectedExecutionRootCensus {
        let expected = self.execution_root_counts();
        let inbox = &mut self.inbox;
        let active_seq_trace_token = &mut self.flags.seq_trace_token;
        let rare = &mut self.rare;
        let pending_owner_exit_reason = &mut self.pending_owner_exit_reason;
        let mut visited = ProcessExecutionRootCounts::zero();
        if let Some(token) = active_seq_trace_token {
            visit(
                ProcessExecutionRootKind::ActiveSeqTraceLabel,
                &mut token.label,
            );
            visited.increment(ProcessExecutionRootKind::ActiveSeqTraceLabel);
        }
        let inbox_authority = inbox.visit_roots_mut(|kind, slot| {
            let kind = process_inbox_root_kind(kind);
            visit(kind, slot);
            visited.increment(kind);
        });
        if let Some(rare) = rare.as_deref_mut() {
            for builder in rare.deferred_message_builders.values_mut() {
                for slot in builder.execution_word_roots_mut() {
                    visit(ProcessExecutionRootKind::DeferredMessage, slot);
                    visited.increment(ProcessExecutionRootKind::DeferredMessage);
                }
            }
            for (key, value) in &mut rare.pending_pdict_writes {
                visit(ProcessExecutionRootKind::PendingProcessDictionaryKey, key);
                visit(
                    ProcessExecutionRootKind::PendingProcessDictionaryValue,
                    value,
                );
                visited.increment(ProcessExecutionRootKind::PendingProcessDictionaryKey);
                visited.increment(ProcessExecutionRootKind::PendingProcessDictionaryValue);
            }
            for value in rare.io_opts.values_mut() {
                visit(ProcessExecutionRootKind::IoOption, value);
                visited.increment(ProcessExecutionRootKind::IoOption);
            }
            if let Some(source) = rare.resident_introspect_source.as_mut() {
                visit(ProcessExecutionRootKind::ResidentIntrospectSource, source);
                visited.increment(ProcessExecutionRootKind::ResidentIntrospectSource);
            }
            if let Some((_, detach)) = rare.resident_send_detach.as_mut() {
                detach.visit_roots_mut(|slot| {
                    visit(ProcessExecutionRootKind::ResidentProcessSendDetach, slot);
                    visited.increment(ProcessExecutionRootKind::ResidentProcessSendDetach);
                });
            }
            if let Some((_, detach)) = rare.resident_native_mailbox_detach.as_mut() {
                detach.visit_roots_mut(|slot| {
                    visit(ProcessExecutionRootKind::ResidentNativeMailboxDetach, slot);
                    visited.increment(ProcessExecutionRootKind::ResidentNativeMailboxDetach);
                });
            }
            if let Some(holder) = rare.resident_signal_fold.as_mut() {
                holder.visit_roots_mut(|slot| {
                    visit(ProcessExecutionRootKind::ResidentSignalFold, slot);
                    visited.increment(ProcessExecutionRootKind::ResidentSignalFold);
                });
            }
            if let Some(slot) = rare
                .selected_mailbox_await
                .as_mut()
                .and_then(SelectedMailboxAwaitState::message_root_mut)
            {
                visit(ProcessExecutionRootKind::ResidentMailboxAwaitMessage, slot);
                visited.increment(ProcessExecutionRootKind::ResidentMailboxAwaitMessage);
            }
            for request in &mut rare.pending_system_gc {
                visit(
                    ProcessExecutionRootKind::PendingSystemGcRequestId,
                    request.request_id.word_mut(),
                );
                visited.increment(ProcessExecutionRootKind::PendingSystemGcRequestId);
            }
            for request in &mut rare.pending_system_code_checks {
                visit(
                    ProcessExecutionRootKind::PendingSystemCodeCheckRequestId,
                    request.request_id.word_mut(),
                );
                visited.increment(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId);
            }
        }
        if let Some(slot) = pending_owner_exit_reason
            .as_mut()
            .and_then(ExitReason::selected_root_mut)
        {
            visit(ProcessExecutionRootKind::PendingOwnerExitReason, slot);
            visited.increment(ProcessExecutionRootKind::PendingOwnerExitReason);
        }
        assert_eq!(
            expected, visited,
            "selected process execution-word root categories drifted from their visitor"
        );
        ProcessSelectedExecutionRootCensus {
            inbox: inbox_authority,
        }
    }

    /// Restore a reason withdrawn by the armed scheduler retry claim.
    ///
    /// The claim validates the empty slot before it withdraws either half and
    /// remains the sole owner until this infallible rollback tail runs.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn restore_claimed_owner_exit_reason(&mut self, reason: ExitReason) {
        self.pending_owner_exit_reason = Some(reason);
    }

    /// Whether the purpose-bound pending owner-exit root slot is occupied.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_pending_owner_exit_reason(&self) -> bool {
        self.pending_owner_exit_reason.is_some()
    }

    /// Recover the exact selected owner-exit reason for one bounded retry.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_pending_owner_exit_reason(&mut self) -> ExitReason {
        self.pending_owner_exit_reason
            .take()
            .expect("a pending owner-exit attachment retains its exact reason")
    }

    /// Materialize the default sequential-trace token without changing the
    /// process counters.
    ///
    /// OTP seeds a new token with `Serial = 0` and `LastCnt` copied from the
    /// process-local `seq_trace_lastcnt`; clearing only the token therefore
    /// differs from the global `reset_seq_trace` operation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn ensure_seq_trace_token(&mut self) -> &mut SeqTraceToken {
        let lastcnt = self.rare_opt().map_or(0, |rare| rare.seq_trace_lastcnt);
        // A process that starts using seq_trace owns its counters from this
        // point onward, even before the first send.
        let _ = self.rare_mut();
        self.flags
            .seq_trace_token
            .get_or_insert_with(|| SeqTraceToken {
                serial_prev: lastcnt,
                ..SeqTraceToken::default()
            })
    }

    /// Advance this process's seq-trace clock and return the resulting token
    /// snapshot for an event, mailbox entry, or distribution frame.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn advance_seq_trace_for_send(&mut self) -> Option<SeqTraceToken> {
        self.flags.seq_trace_token.as_ref()?;
        let sender = self.pid.clone();
        let (clock, lastcnt) = {
            let rare = self.rare_mut();
            rare.seq_trace_clock = rare.seq_trace_clock.saturating_add(1);
            (rare.seq_trace_clock, rare.seq_trace_lastcnt)
        };
        let token = self.flags.seq_trace_token.as_mut()?;
        token.serial_curr = clock;
        token.serial_prev = lastcnt;
        token.sender = Some(sender);
        Some(token.clone())
    }

    /// Set the token snapshot and its two process-local counters as one
    /// `seq_trace:set_token(serial, ...)` operation, returning the old snapshot.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn set_seq_trace_serial(&mut self, lastcnt: i64, clock: i64) -> (i64, i64) {
        let prior = {
            let token = self.ensure_seq_trace_token();
            let prior = (token.serial_prev, token.serial_curr);
            token.serial_prev = lastcnt;
            token.serial_curr = clock;
            prior
        };
        let rare = self.rare_mut();
        rare.seq_trace_lastcnt = lastcnt;
        rare.seq_trace_clock = clock;
        prior
    }

    /// Install an inherited token and initialize the child's counters as OTP's
    /// process-spawn receive does: both begin at the inherited `Serial`, while
    /// the copied token retains its parent's `LastCnt` snapshot.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn inherit_seq_trace_token(&mut self, token: SeqTraceToken) {
        let serial = token.serial_curr;
        let rare = self.rare_mut();
        rare.seq_trace_clock = serial;
        rare.seq_trace_lastcnt = serial;
        self.flags.seq_trace_token = Some(token);
    }

    /// Clear the active token and both process counters.
    ///
    /// This is the process-local part of VM-wide reset; the table owner
    /// separately scrubs tokens already queued on mailbox entries.
    pub fn reset_seq_trace_state(&mut self) {
        self.flags.seq_trace_token = None;
        if let Some(rare) = self.rare.as_deref_mut() {
            rare.seq_trace_clock = 0;
            rare.seq_trace_lastcnt = 0;
        }
    }

    /// Begin process exit and close cross-scheduler admission first.
    ///
    /// Every lifecycle path must use this transition rather than assigning the
    /// status directly. Closing first makes an `Exiting` process incapable of
    /// accepting a later relationship operation or Rustler NIF send, including
    /// through a stale default producer or selected ingress route retained by a
    /// sibling scheduler.
    pub fn transition_to_exiting(&mut self, reason: ExitStatusReason) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.inbox.close_admission();
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(claim) = self.arrival_owner.as_mut() {
            claim.seal_admission();
        }
        self.status = ProcessStatus::Exiting(reason);
    }

    /// Complete process exit, preserving the admission-closed invariant.
    pub fn transition_to_exited(&mut self) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.inbox.close_admission();
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(claim) = self.arrival_owner.as_mut() {
            claim.seal_admission();
        }
        self.status = ProcessStatus::Exited;
    }

    /// Approximate total bytes this process holds, the heap arenas plus the
    /// message queue, matching `process_info(Pid, memory)`
    /// (`ERTS_PI_IX_MEMORY` -> `erts_process_memory`).
    ///
    /// DREAM's approximation: `(young_limit + old_limit)` heap words plus the
    /// message-queue length, each at the OTP 64-bit slot size (8 bytes). The
    /// value is opaque observability metadata (`process_info`, `observer_cli`,
    /// `memsup:get_memory_data/0`'s worst-process scan); no caller uses it as a
    /// hard control-flow signal. Single source of truth for the two consumers.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn memory_bytes(&self) -> usize {
        const WORD_BYTES: usize = 8;
        let heap_bytes = (self.heap.young_limit() + self.heap.old_limit()) * WORD_BYTES;
        let mailbox_bytes = self.inbox.message_len() * WORD_BYTES;
        heap_bytes + mailbox_bytes
    }

    /// Whether a message / signal / DOWN / timer arrival should wake this
    /// process (flip it `Waiting`/parked -> `Runnable`).
    ///
    /// This is the ONE predicate every wake path consults, replacing the ~20
    /// scattered `status == ProcessStatus::Waiting` gates across
    /// `dreamvm-process` and `dreamvm-sched` (NIF-1 wake consolidation). A wake
    /// path that hand-rolls `== Waiting` structurally skips any
    /// mailbox-eligible trap state and silently drops that arrival kind; routing
    /// them all through here makes the eligibility rule single-sourced.
    ///
    /// - [`ProcessStatus::Waiting`] -- a `receive` parked on the mailbox; any
    ///   arrival wakes it (BEAM `Waiting -> Runnable` at the `LoopRec`
    ///   boundary).
    /// - [`ProcessStatus::TrapWaiting`] with [`Process::trap_wants_mailbox`] set
    ///   a native selective receive or fiber park that asked to wake on an
    ///   arrival.
    ///
    /// A plain I/O `TrapWaiting` (no `trap_wants_mailbox`) stays NON-eligible:
    /// only `Scheduler::resume_completed_traps` wakes it. Likewise
    /// `Hibernated`, `Suspended`, `Created`, `Running`, `Exiting`, `Exited` are
    /// never wake-eligible here.
    ///
    #[inline]
    pub fn wake_eligible(&self) -> bool {
        matches!(self.status, ProcessStatus::Waiting)
            || (matches!(self.status, ProcessStatus::TrapWaiting) && self.trap_wants_mailbox)
    }

    /// Settle a pending synchronous io_request whose io-server has just died,
    /// keyed by the monitor ref the request armed.
    ///
    /// Returns `true` when a waiter matched and was filled with
    /// `{error, terminated}`.
    ///
    /// # Why this cannot wait for the signal drain
    ///
    /// `send_io_request_to_pid` monitors the io-server with the SAME ref it
    /// uses as the request's `ReplyAs`, exactly as OTP's
    /// `io.erl::execute_request/3` does, so that a device which dies before
    /// replying resolves the caller with `terminated` instead of stranding it.
    /// OTP collects that DOWN in an ordinary `receive`. DREAM's caller is not
    /// in a `receive`: it is parked `TrapWaiting` on the reply slot, and a
    /// trap-parked process is deliberately NOT woken by an arriving signal
    /// (only its trap completing resumes it). The `Signal::Down` therefore sat
    /// in a queue nobody would ever drain, and the caller waited forever --
    /// one io-server crash wedged every later write to that device.
    ///
    /// Filling the slot here, at the point the DOWN is produced, is the same
    /// short-circuit the `{io_reply, Ref, _}` intercept in
    /// the resident delivery path already performs for success: the reply
    /// rendezvous is the trap slot, not the mailbox, so both outcomes have to
    /// reach it there. The standalone ProcessTable reference backend preserves
    /// the same rule in `send_msg_token_prio`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn settle_io_reply_on_down(&mut self, monitor_ref: &DreamRef) -> bool {
        let Some(slot) = self
            .rare_opt_mut()
            .and_then(|rare| rare.io_reply_waiters.remove(monitor_ref))
        else {
            return false;
        };
        // The same `{error, terminated}` OTP's `execute_request/3` returns from
        // its `{'DOWN', Mref, _, _, _}` clause; `io.erl::conv_reason/1` maps it
        // to the `terminated` the caller raises.
        let terminated = Term::tuple2(static_atom("error"), static_atom("terminated"));
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(dreamvm_term::OffHeapTerm::detach(&terminated));
        }
        true
    }

    /// Take the exact unresolved I/O reply cell when its device monitor goes
    /// down.
    ///
    /// The scheduler must build `{error, terminated}` through the current
    /// process heap and place the resulting [`DetachedTerm`] in this cell. The
    /// process layer cannot manufacture that resident result without the
    /// scheduler's exact heap scope.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn take_io_reply_waiter_for_resident_down(
        &mut self,
        monitor_ref: &DreamRef,
    ) -> Option<IoReplyCell> {
        self.rare_opt_mut()
            .and_then(|rare| rare.io_reply_waiters.remove(monitor_ref))
    }

    /// Resolve this process's native selective-receive
    /// ([`Self::mailbox_await`]) at slot entry.
    ///
    /// Returns `None` when no await is installed. Otherwise folds any staged
    /// cross-scheduler arrivals and scans the inbox from the await's watermark
    /// (a full re-scan first if the inbox `removals` counter moved since the last
    /// scan):
    ///
    /// - [`MailboxAwaitResolution::Matched`] -- a watched message matched and was
    ///   removed; the await state and `trap_wants_mailbox` are CLEARED, and the
    ///   returned `{ok, Msg}` term is built in the running process's own arena
    ///   (installed by the scheduler at slot entry). The armed `AwaitTimeout`
    ///   wheel entry is left to the stale-ref guard in `expire_timers`: it fires
    ///   late, finds no matching await, and no-ops.
    /// - [`MailboxAwaitResolution::TimedOut`] -- no match but the deadline fired
    ///   (`timed_out` set by the `AwaitTimeout` wheel arm); state + flag CLEARED.
    /// - [`MailboxAwaitResolution::StillWaiting`] -- no match, no timeout (a
    ///   spurious arrival wake); the state is left installed for a re-park.
    ///
    /// The scan never repositions `save_ptr` (it removes through
    /// [`Inbox::take_matching`] -> `Inbox::remove_entry`, whose only pointer
    /// effect is a shift-adjust), so a plain selective receive in progress keeps
    /// its position across an await.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn resolve_mailbox_await(&mut self) -> Option<MailboxAwaitResolution> {
        let mut state = self.mailbox_await.take()?;
        // Fold staged cross-scheduler arrivals so the scan sees them (the same
        // ingest a bytecode `receive` runs before scanning). An uninitialized
        // producer slot bypasses `InboxProducer::take_staged`; once initialized,
        // an empty producer performs one Acquire load and avoids its mutex.
        self.inbox.ingest();
        let removals_now = self.inbox.removals();
        // A removal below the watermark shifted the entry it addresses; restart
        // from 0 conservatively. Steady state (no removals) resumes at the
        // watermark -- O(new arrivals).
        let watermark = if removals_now == state.removals_snapshot {
            state.watermark
        } else {
            0
        };
        match self.inbox.take_matching(&state.spec.refs, watermark) {
            crate::inbox::TakeMatching::Matched { term: msg, token } => {
                self.trap_wants_mailbox = false;
                // `state` dropped (not restored) -> `mailbox_await` stays None.
                let reply = Term::tuple2(static_atom("ok"), msg.clone());
                Some(MailboxAwaitResolution::Matched {
                    reply,
                    message: msg,
                    token,
                    spec: state.spec,
                })
            }
            crate::inbox::TakeMatching::NoMatch { new_watermark } => {
                state.watermark = new_watermark;
                state.removals_snapshot = self.inbox.removals();
                if state.timed_out {
                    self.trap_wants_mailbox = false;
                    let reply = static_atom("timeout");
                    Some(MailboxAwaitResolution::TimedOut {
                        reply,
                        spec: state.spec,
                    })
                } else {
                    self.mailbox_await = Some(state);
                    Some(MailboxAwaitResolution::StillWaiting)
                }
            }
        }
    }

    /// Allocate a new process in `Created` state with empty mailbox and empty
    /// link/monitor sets.
    ///
    /// The caller is responsible for:
    /// 1. Setting `parent` if this is a spawned process.
    /// 2. Adding a link entry if spawned via `spawn_link`.
    /// 3. Transitioning status to `Runnable` and enqueuing on the scheduler.
    ///
    /// # Panics
    ///
    /// Panics if `pid` carries local parts from a different VM identity
    /// domain than `identity_domain`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn new(identity_domain: VmIdentityDomain, pid: Pid, opts: SpawnOpts) -> Self {
        Self::new_with_defaults_inner(identity_domain, pid, opts, &SpawnDefaults::default(), None)
            .expect("legacy process heap construction is infallible")
    }

    /// Allocate a new process under the owning scheduler's term domain.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn new_in_term_domain(
        identity_domain: VmIdentityDomain,
        pid: Pid,
        opts: SpawnOpts,
        term_domain_lease: &SchedulerTermLease,
    ) -> Result<ProcessAdmission, RegionSetOwnerBuildRejection> {
        Self::new_with_defaults_in_term_domain(
            identity_domain,
            pid,
            opts,
            &SpawnDefaults::default(),
            term_domain_lease,
        )
    }

    /// Allocate a process using a snapshot from its owning VM.
    ///
    /// Runtime process creation receives the current snapshot from its VM's
    /// [`SpawnDefaultsStore`] before ResidentStore admission. Standalone
    /// ProcessTable reference backends supply the same snapshot.
    /// [`Self::new`] remains useful for constructed processes and applies the
    /// ordinary OTP defaults.
    ///
    /// # Panics
    ///
    /// Panics if `pid` carries local parts from a different VM identity
    /// domain than `identity_domain`. Every pid a spawn path constructs a
    /// process for is minted by that same domain, so a mismatch indicates a
    /// caller bug upstream, not a reachable runtime condition.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn new_with_defaults(
        identity_domain: VmIdentityDomain,
        pid: Pid,
        opts: SpawnOpts,
        defaults: &SpawnDefaults,
    ) -> Self {
        Self::new_with_defaults_inner(identity_domain, pid, opts, defaults, None)
            .expect("legacy process heap construction is infallible")
    }

    /// Allocate a process using VM defaults and the owning scheduler's term
    /// domain.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn new_with_defaults_in_term_domain(
        identity_domain: VmIdentityDomain,
        pid: Pid,
        opts: SpawnOpts,
        defaults: &SpawnDefaults,
        term_domain_lease: &SchedulerTermLease,
    ) -> Result<ProcessAdmission, RegionSetOwnerBuildRejection> {
        Self::new_with_defaults_inner(
            identity_domain,
            pid,
            opts,
            defaults,
            Some(term_domain_lease),
        )
    }

    fn new_with_defaults_inner(
        identity_domain: VmIdentityDomain,
        pid: Pid,
        opts: SpawnOpts,
        defaults: &SpawnDefaults,
        #[cfg(feature = "term-heap-kernel-migration")] term_domain_lease: Option<
            &SchedulerTermLease,
        >,
        #[cfg(not(feature = "term-heap-kernel-migration"))] _term_domain_lease: Option<&()>,
    ) -> Result<ProcessBuild, ProcessHeapBuildRejection> {
        pid.local_parts(&identity_domain)
            .expect("a resident process pid belongs to its supplied VM domain");
        #[cfg(feature = "term-heap-kernel-migration")]
        if !term_domain_lease
            .expect("migration process construction carries its scheduler lease")
            .belongs_to_vm(&identity_domain)
        {
            return Err(RegionSetOwnerBuildRejection::VmDomainMismatch);
        }
        let pending_work_limits =
            (!opts.pending_work_limits.is_empty()).then_some(opts.pending_work_limits);
        let initial_heap = opts.min_heap_size.unwrap_or(defaults.min_heap_size);
        // Per-spawn `fullsweep_after` takes precedence over the VM-wide default.
        //
        // OTP sets `p->max_gen_gcs = so->max_gen_gcs` at spawn time
        // (`erl_process.c:12564`); `so->max_gen_gcs` is initialised from
        // `erts_max_gen_gcs` (the VM-wide default written by
        // `system_flag(fullsweep_after, N)`) at `erl_process.c:12247`, but
        // a per-spawn `{fullsweep_after, N}` opt overrides it.
        // u16::MAX is the "no override" sentinel; when the default is
        // u16::MAX the GC heap's own default already matches, so skip the
        // call to avoid a redundant write.
        let effective_fsa = opts.fullsweep_after.or_else(|| {
            (defaults.fullsweep_after != u16::MAX as u32).then_some(defaults.fullsweep_after)
        });
        // Per-spawn min_bin_vheap_size takes precedence over the VM-wide
        // default. OTP rounds the selected value before initializing both the
        // configured floor and the fresh young and old limits.
        let requested_min_bin_vheap_size = opts
            .min_bin_vheap_size
            .unwrap_or(defaults.min_bin_vheap_size);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut heap = ProcessHeap::with_capacity_and_min_bin_vheap_size(
            initial_heap,
            requested_min_bin_vheap_size,
            defaults.min_bin_vheap_size,
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut heap = ProcessHeap::with_capacity_and_min_bin_vheap_size_in_term_domain(
            term_domain_lease.expect("migration process construction carries its scheduler lease"),
            initial_heap,
            requested_min_bin_vheap_size,
            defaults.min_bin_vheap_size,
        )?;
        if let Some(fsa) = effective_fsa {
            heap.set_max_minor_gcs(fsa.min(u16::MAX as u32) as u16);
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let rare = pending_work_limits.map(|pending_work_limits| {
            let mut rare = ProcessRareState::new(identity_domain.clone());
            rare.pending_work_limits = Some(pending_work_limits);
            Box::new(rare)
        });
        #[cfg(feature = "term-heap-kernel-migration")]
        let rare = if let Some(pending_work_limits) = pending_work_limits {
            let mut rare = ProcessRareStateBox::try_new(identity_domain.clone())
                .map_err(|_| RegionSetOwnerBuildRejection::AllocationFailure)?;
            rare.pending_work_limits = Some(pending_work_limits);
            Some(rare)
        } else {
            None
        };
        let process = Self {
            pid,
            identity_domain: identity_domain.clone(),
            parent: None,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            heap,
            inbox: Inbox::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            arrival_owner: None,
            unlink_id_counter: AtomicU64::new(1),
            flags: ProcessFlags {
                min_heap_size: initial_heap,
                fullsweep_after: effective_fsa,
                priority: opts.priority.unwrap_or(ProcessPriority::Normal),
                // Per-spawn max_heap_size takes precedence; otherwise fall back
                // to the VM-wide default written by
                // `erlang:system_flag(max_heap_size, V)`. A `0` VM-wide default
                // means "no limit" -> `None`, matching OTP's `H_MAX_SIZE`
                // applied to newly spawned processes (`erl_process.c` spawn init).
                max_heap_size: opts
                    .max_heap_size
                    .or_else(|| (defaults.max_heap_size != 0).then_some(defaults.max_heap_size)),
                // kill/error_logger flags: per-spawn opt wins, else the VM-wide
                // default (which itself defaults to true, so behaviour is
                // unchanged unless system_flag(max_heap_size, #{...}) altered it).
                max_heap_size_kill: opts
                    .max_heap_size_kill
                    .unwrap_or(defaults.max_heap_size_kill),
                max_heap_size_error_logger: opts
                    .max_heap_size_error_logger
                    .unwrap_or(defaults.max_heap_size_error_logger),
                max_heap_size_include_shared_binaries: opts
                    .max_heap_size_include_shared_binaries
                    .unwrap_or(defaults.max_heap_size_include_shared_binaries),
                // Per-spawn message_queue_data: off_heap if explicitly requested.
                message_queue_data_off_heap: opts.message_queue_data_off_heap.unwrap_or(false),
                // Per-spawn async_dist: OTP's `SPO_ASYNC_DIST` spawn flag. The
                // VM-wide default is `false` (`+pad false`), so an absent opt
                // leaves the child unflagged.
                async_dist: opts.async_dist.unwrap_or(false),
                ..Default::default()
            },
            status: ProcessStatus::Created,
            spawn_intent: None,
            receive_timer: None,
            receive_timeout_ip: None,
            receive_timed_out: None,
            pinned_code_gen: None,
            group_leader: None,
            pending_trap: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_owner_exit_reason: None,
            trap_wants_mailbox: false,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            mailbox_await: None,
            initial_call: None,
            reductions: 0,
            // An unconstrained process policy is the common case and keeps the
            // cold cluster unmaterialised. Only an explicit finite constraint
            // pays for the box.
            rare,
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            Ok(ProcessAdmission { process, heap })
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            Ok(process)
        }
    }

    /// Materialise the cold-state cluster on first access and return a mutable
    /// reference to it.
    ///
    /// This is the one accessor writers reach the rare fields through
    /// (`suspenders` / `suspending` / `suspending_remote` / `dist_busy_ports` /
    /// `links_unlinking` / `io_opts` / `io_reply_waiters`
    /// / `introspect_reply_waiters` / `pending_purge_scan` / `last_calls` /
    /// `rand_state`). The box is allocated once per process lifetime, paid only
    /// by a process that actually uses a rare feature; readers on a hot path
    /// that only need to check emptiness use [`Process::rare_opt`] instead so a
    /// never-touched process pays nothing.
    #[inline]
    pub fn rare_mut(&mut self) -> &mut ProcessRareState {
        let identity_domain = self.identity_domain.clone();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            self.rare
                .get_or_insert_with(|| Box::new(ProcessRareState::new(identity_domain)))
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.rare.get_or_insert_with(|| {
                ProcessRareStateBox::try_new(identity_domain)
                    .unwrap_or_else(|_| panic!("selected cold process state allocation failed"))
            })
        }
    }

    /// Preallocate and freeze one selected native mailbox-await state without
    /// changing this process.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_selected_mailbox_await(
        &self,
        reply_alias: DreamRef,
        monitor: DreamRef,
        target: Pid,
        timeout_ref: Option<DreamRef>,
        recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
    ) -> Result<SelectedMailboxAwaitAdmission, SelectedMailboxAwaitAdmissionFailure> {
        let (prior_generation, busy) = self.rare_opt().map_or((0, false), |rare| {
            (
                rare.selected_mailbox_await_generation,
                rare.selected_mailbox_await.is_some(),
            )
        });
        if busy {
            return Err(SelectedMailboxAwaitAdmissionFailure::new(
                SelectedMailboxAwaitAdmissionFailureReason::Busy,
                recipe,
            ));
        }
        let Some(generation) = prior_generation
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)
        else {
            return Err(SelectedMailboxAwaitAdmissionFailure::new(
                SelectedMailboxAwaitAdmissionFailureReason::GenerationExhausted,
                recipe,
            ));
        };
        let cursor = match self.inbox.resident_mailbox_await_cursor() {
            Ok(cursor) => cursor,
            Err(_) => {
                return Err(SelectedMailboxAwaitAdmissionFailure::new(
                    SelectedMailboxAwaitAdmissionFailureReason::GenerationExhausted,
                    recipe,
                ));
            }
        };
        let prepared_rare = if self.rare.is_none() {
            match ProcessRareStateBox::try_new(self.identity_domain.clone()) {
                Ok(rare) => Some(rare),
                Err(source) => {
                    return Err(SelectedMailboxAwaitAdmissionFailure::new(
                        SelectedMailboxAwaitAdmissionFailureReason::Allocation(source),
                        recipe,
                    ));
                }
            }
        } else {
            None
        };
        Ok(SelectedMailboxAwaitAdmission {
            prepared_rare,
            state: SelectedMailboxAwaitState::Scanning {
                common: SelectedMailboxAwaitCommon {
                    generation,
                    reply_alias,
                    monitor,
                    target,
                    timeout_ref,
                    timed_out: false,
                },
                cursor,
                recipe,
            },
        })
    }

    /// Install one allocation-complete selected mailbox-await admission.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_mailbox_await(
        &mut self,
        mut admission: SelectedMailboxAwaitAdmission,
    ) -> core::num::NonZeroU64 {
        let rare = self.rare.get_or_insert_with(|| {
            admission
                .prepared_rare
                .take()
                .expect("a missing selected rare state was preallocated")
        });
        assert!(
            rare.selected_mailbox_await.is_none(),
            "one selected mailbox await owns the process slot"
        );
        assert!(
            admission.prepared_rare.is_none(),
            "an existing selected rare state does not retain a spare allocation"
        );
        let generation = admission.state.common().generation;
        assert!(
            generation.get() > rare.selected_mailbox_await_generation,
            "selected mailbox-await generations never repeat"
        );
        rare.selected_mailbox_await_generation = generation.get();
        rare.selected_mailbox_await = Some(admission.state);
        generation
    }

    /// Return the exact selected mailbox-await identity and stable phase.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn selected_mailbox_await_status(
        &self,
    ) -> Option<(core::num::NonZeroU64, SelectedMailboxAwaitPhase)> {
        self.rare_opt()
            .and_then(|rare| rare.selected_mailbox_await.as_ref())
            .map(|state| (state.common().generation, state.phase()))
    }

    /// Clone the two watched reference identities and timeout state for one
    /// exact scanning generation. The process remains their sole lifecycle
    /// owner; this snapshot carries no cleanup or mailbox authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn selected_mailbox_await_scan_snapshot(
        &self,
        generation: core::num::NonZeroU64,
    ) -> Option<(DreamRef, DreamRef, bool)> {
        let SelectedMailboxAwaitState::Scanning { common, .. } =
            self.rare_opt()?.selected_mailbox_await.as_ref()?
        else {
            return None;
        };
        (common.generation == generation).then(|| {
            (
                common.reply_alias.clone(),
                common.monitor.clone(),
                common.timed_out,
            )
        })
    }

    /// Clone rootless cleanup identities for exact terminal preflight.
    ///
    /// The snapshot cannot remove an alias, monitor, timer, or mailbox entry.
    /// Final commit still consumes the process-owned authoritative identities.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn selected_mailbox_await_cleanup_snapshot(
        &self,
        generation: core::num::NonZeroU64,
    ) -> Option<SelectedMailboxAwaitCleanupSnapshot> {
        let common = self.rare_opt()?.selected_mailbox_await.as_ref()?.common();
        (common.generation == generation).then(|| SelectedMailboxAwaitCleanupSnapshot {
            reply_alias: common.reply_alias.clone(),
            monitor: common.monitor.clone(),
            target: common.target.clone(),
            timeout_ref: common.timeout_ref.clone(),
        })
    }

    /// Mark one exact selected mailbox-await timeout. Stale wheel entries are
    /// harmless and cannot affect a later generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn mark_selected_mailbox_await_timed_out(
        &mut self,
        generation: core::num::NonZeroU64,
        timer_ref: &DreamRef,
    ) -> bool {
        let Some(state) = self
            .rare_opt_mut()
            .and_then(|rare| rare.selected_mailbox_await.as_mut())
        else {
            return false;
        };
        let common = match state {
            SelectedMailboxAwaitState::Scanning { common, .. } => common,
            _ => return false,
        };
        if common.generation != generation || common.timeout_ref.as_ref() != Some(timer_ref) {
            return false;
        }
        common.timed_out = true;
        true
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn next_selected_mailbox_await_candidate(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Result<Option<ResidentMailboxAwaitCandidate>, ResidentReceiveCandidateRejection> {
        let rare = self
            .rare
            .as_deref_mut()
            .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        let (common, cursor) = match rare.selected_mailbox_await.as_mut() {
            Some(SelectedMailboxAwaitState::Scanning { common, cursor, .. }) => (common, cursor),
            _ => return Err(ResidentReceiveCandidateRejection::Stale),
        };
        if common.generation != generation {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        self.inbox
            .next_resident_mailbox_await_candidate(&mut *cursor)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn advance_selected_mailbox_await_candidate(
        &mut self,
        generation: core::num::NonZeroU64,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        let rare = self
            .rare
            .as_deref_mut()
            .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        let (common, cursor) = match rare.selected_mailbox_await.as_mut() {
            Some(SelectedMailboxAwaitState::Scanning { common, cursor, .. }) => (common, cursor),
            _ => return Err(ResidentReceiveCandidateRejection::Stale),
        };
        if common.generation != generation {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        self.inbox
            .advance_resident_mailbox_await_candidate(&mut *cursor, candidate)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn claim_selected_mailbox_await_candidate(
        &mut self,
        generation: core::num::NonZeroU64,
        candidate: ResidentMailboxAwaitCandidate,
        live_token: bool,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        let valid_state = self
            .rare_opt()
            .and_then(|rare| rare.selected_mailbox_await.as_ref())
            .is_some_and(|state| {
                state.common().generation == generation
                    && matches!(state, SelectedMailboxAwaitState::Scanning { .. })
            });
        if !valid_state {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let message = self
            .inbox
            .claim_resident_mailbox_await_candidate(&candidate)?;
        let state = self
            .rare
            .as_deref_mut()
            .and_then(|rare| rare.selected_mailbox_await.take())
            .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        let SelectedMailboxAwaitState::Scanning { common, recipe, .. } = state else {
            unreachable!("one mailbox-await claim starts only from scanning")
        };
        debug_assert_eq!(common.generation, generation);
        self.rare
            .as_deref_mut()
            .expect("one mailbox-await claim retains cold state")
            .selected_mailbox_await = Some(SelectedMailboxAwaitState::Matched {
            common,
            message: SelectedMailboxAwaitMessage {
                removal: Some(PreparedResidentMailboxAwaitRemoval {
                    candidate,
                    live_token,
                }),
                message,
                receive_trace_prepared: false,
            },
            recipe,
        });
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn with_selected_mailbox_await_receive_trace_words<R>(
        &self,
        generation: core::num::NonZeroU64,
        lend: impl FnOnce(ExecutionWord, Option<(ExecutionWord, ResidentSeqTraceMetadata)>) -> R,
    ) -> Result<R, ResidentReceiveCandidateRejection> {
        let state = self
            .rare_opt()
            .and_then(|rare| rare.selected_mailbox_await.as_ref())
            .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        let SelectedMailboxAwaitState::Matched {
            common, message, ..
        } = state
        else {
            return Err(ResidentReceiveCandidateRejection::Stale);
        };
        if common.generation != generation || message.receive_trace_prepared {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let removal = message
            .removal
            .as_ref()
            .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        let message_word = message.message;
        self.inbox.with_resident_mailbox_await_candidate_words(
            &removal.candidate,
            |_nil_placeholder, live_trace| lend(message_word, live_trace),
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn mark_selected_mailbox_await_receive_trace_prepared(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        let state = self
            .rare_opt_mut()
            .and_then(|rare| rare.selected_mailbox_await.as_mut())
            .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        let SelectedMailboxAwaitState::Matched {
            common, message, ..
        } = state
        else {
            return Err(ResidentReceiveCandidateRejection::Stale);
        };
        if common.generation != generation || message.receive_trace_prepared {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        message.receive_trace_prepared = true;
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn selected_mailbox_await_message_word(
        &self,
        generation: core::num::NonZeroU64,
    ) -> Option<ExecutionWord> {
        let state = self.rare_opt()?.selected_mailbox_await.as_ref()?;
        if state.common().generation != generation {
            return None;
        }
        match state {
            SelectedMailboxAwaitState::Matched { message, .. } => Some(message.message),
            SelectedMailboxAwaitState::SelectingTerminal {
                source: SelectedMailboxAwaitSource::Message(message),
                ..
            }
            | SelectedMailboxAwaitState::PreparedTerminal {
                source: SelectedMailboxAwaitSource::Message(message),
                ..
            } => Some(message.message),
            _ => None,
        }
    }

    /// Consume the exact recipe once and arm the process for terminal
    /// selection. Message projection and destination installation occur only
    /// after this transition, so retry cannot re-enter the recipe.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_selected_mailbox_await_recipe(
        &mut self,
        generation: core::num::NonZeroU64,
        event: SelectedMailboxAwaitResumeEvent,
    ) -> Option<Box<dyn dreamvm_error::MailboxResumeRecipe + Send>> {
        let rare = self.rare_opt_mut()?;
        if rare
            .selected_mailbox_await
            .as_ref()
            .is_none_or(|state| state.common().generation != generation)
        {
            return None;
        }
        let state = rare.selected_mailbox_await.take()?;
        let (common, source, recipe) = match (state, event) {
            (
                SelectedMailboxAwaitState::Matched {
                    common,
                    message,
                    recipe,
                },
                SelectedMailboxAwaitResumeEvent::Message,
            ) if message.receive_trace_prepared => {
                (common, SelectedMailboxAwaitSource::Message(message), recipe)
            }
            (
                SelectedMailboxAwaitState::Scanning { common, recipe, .. },
                SelectedMailboxAwaitResumeEvent::TimedOut,
            ) if common.timed_out => (common, SelectedMailboxAwaitSource::Rootless, recipe),
            (
                SelectedMailboxAwaitState::Scanning { common, recipe, .. },
                SelectedMailboxAwaitResumeEvent::Interrupted,
            ) => (common, SelectedMailboxAwaitSource::Rootless, recipe),
            (state, _) => {
                rare.selected_mailbox_await = Some(state);
                return None;
            }
        };
        rare.selected_mailbox_await =
            Some(SelectedMailboxAwaitState::SelectingTerminal { common, source });
        Some(recipe)
    }

    /// Retain one already selected terminal after a destination refusal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn restore_selected_mailbox_await_request(
        &mut self,
        generation: core::num::NonZeroU64,
        request: dreamvm_error::MailboxResumeRequest,
    ) -> Result<(), dreamvm_error::MailboxResumeRequest> {
        let Some(rare) = self.rare_opt_mut() else {
            return Err(request);
        };
        let Some(state) = rare.selected_mailbox_await.take() else {
            return Err(request);
        };
        let SelectedMailboxAwaitState::SelectingTerminal { common, source } = state else {
            rare.selected_mailbox_await = Some(state);
            return Err(request);
        };
        if common.generation != generation {
            rare.selected_mailbox_await =
                Some(SelectedMailboxAwaitState::SelectingTerminal { common, source });
            return Err(request);
        }
        rare.selected_mailbox_await = Some(SelectedMailboxAwaitState::PreparedTerminal {
            common,
            source,
            request,
        });
        Ok(())
    }

    /// Withdraw one frozen terminal for a destination retry. The process keeps
    /// its exact message source and cleanup identities armed.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_selected_mailbox_await_request(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Option<dreamvm_error::MailboxResumeRequest> {
        let rare = self.rare_opt_mut()?;
        let state = rare.selected_mailbox_await.take()?;
        let SelectedMailboxAwaitState::PreparedTerminal {
            common,
            source,
            request,
        } = state
        else {
            rare.selected_mailbox_await = Some(state);
            return None;
        };
        if common.generation != generation {
            rare.selected_mailbox_await = Some(SelectedMailboxAwaitState::PreparedTerminal {
                common,
                source,
                request,
            });
            return None;
        }
        rare.selected_mailbox_await =
            Some(SelectedMailboxAwaitState::SelectingTerminal { common, source });
        Some(request)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_mailbox_await_terminal(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Option<(
        SelectedMailboxAwaitCleanup,
        Option<(ResidentInboxMsgToken, bool)>,
    )> {
        let rare = self.rare_opt_mut()?;
        let state = rare.selected_mailbox_await.take()?;
        let SelectedMailboxAwaitState::SelectingTerminal { common, mut source } = state else {
            rare.selected_mailbox_await = Some(state);
            return None;
        };
        if common.generation != generation {
            rare.selected_mailbox_await =
                Some(SelectedMailboxAwaitState::SelectingTerminal { common, source });
            return None;
        }
        let token = match &mut source {
            SelectedMailboxAwaitSource::Message(message) => {
                let removal = message
                    .removal
                    .take()
                    .expect("one selected mailbox terminal removes its message once");
                Some((
                    self.inbox
                        .commit_resident_mailbox_await_candidate(removal.candidate),
                    removal.live_token,
                ))
            }
            SelectedMailboxAwaitSource::Rootless => None,
        };
        Some((
            SelectedMailboxAwaitCleanup {
                reply_alias: common.reply_alias,
                monitor: common.monitor,
                target: common.target,
                timeout_ref: common.timeout_ref,
            },
            token,
        ))
    }

    /// Cancel and withdraw one exact selected mailbox-await lifecycle.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_selected_mailbox_await_cleanup(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Option<SelectedMailboxAwaitCleanup> {
        let rare = self.rare_opt_mut()?;
        let Some(state) = rare.selected_mailbox_await.as_ref() else {
            return None;
        };
        if state.common().generation != generation || state.message_root_count() != 0 {
            return None;
        }
        rare.selected_mailbox_await
            .take()
            .map(SelectedMailboxAwaitState::into_cleanup)
    }

    /// Reserve one selected distributed-spawn reply-state entry without a
    /// panic-on-allocation cold-state fallback.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_dist_spawn_reply_state(&mut self) -> Result<(), ()> {
        if self.rare.is_none() {
            let rare =
                ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?;
            self.rare = Some(rare);
        }
        self.rare
            .as_deref_mut()
            .expect("a selected dist-spawn reservation materialized cold state")
            .dist_spawn_reply_state
            .try_reserve(1)
            .map_err(|_| ())
    }

    /// Materialize selected cold state before a `save_calls` transition.
    ///
    /// Allocation happens before the process-flag return terminal. The later
    /// commit can therefore replace the prepared ring without a fallible cold
    /// box allocation after the new flag becomes visible.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_prepare_selected_save_calls(&mut self) -> Result<(), ()> {
        if self.rare.is_none() {
            let rare =
                ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?;
            self.rare = Some(rare);
        }
        Ok(())
    }

    /// Reserve one custom selected monitor tag before publishing its origin.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_monitor_tag(&mut self) -> Result<(), ()> {
        if self.rare.is_none() {
            let rare =
                ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?;
            self.rare = Some(rare);
        }
        self.rare
            .as_deref_mut()
            .expect("a selected monitor-tag reservation materialized cold state")
            .selected_monitor_tags
            .try_reserve(1)
            .map_err(|_| ())
    }

    /// Record the complete target half of one incoming process monitor.
    pub fn record_incoming_monitor(
        &mut self,
        monitor_ref: DreamRef,
        observer: Pid,
        registered_name: Option<AtomIndex>,
    ) {
        let rare = self.rare_mut();
        rare.monitors_in.insert(monitor_ref.clone(), observer);
        match registered_name {
            Some(name) => {
                rare.name_monitors_in.insert(monitor_ref, name);
            }
            None => {
                rare.name_monitors_in.remove(&monitor_ref);
            }
        }
    }

    /// Reserve the selected process-owned half of one fresh port monitor.
    ///
    /// `Ok(None)` rejects a reference outside this process's VM domain before
    /// materializing the cold state. Storage rejection leaves the process and
    /// reference unchanged. The returned guard keeps sole mutable process
    /// authority so its commit cannot race another insertion.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_port_monitor_origin(
        &mut self,
        monitor_ref: DreamRef,
    ) -> Result<Option<PreparedPortMonitorOrigin<'_>>, std::collections::TryReserveError> {
        if RefRegistryKey::for_domain(&monitor_ref, &self.identity_domain).is_none() {
            return Ok(None);
        }
        self.rare_mut().port_monitors_out.try_reserve(1)?;
        Ok(Some(PreparedPortMonitorOrigin {
            process: self,
            monitor_ref,
        }))
    }

    /// Clone the identity-only origin metadata for one selected port monitor.
    ///
    /// This view lets the lexical demonitor frame prepare the target-table and
    /// mailbox work before it withdraws the exact process-owned origin. It
    /// never projects a process-local term or a resident word.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[must_use]
    pub fn selected_port_monitor_origin(&self, monitor_ref: &DreamRef) -> Option<PortMonitorOut> {
        self.rare_opt()?.port_monitors_out.get(monitor_ref).cloned()
    }

    /// Withdraw the exact process-owned half of one selected port monitor.
    ///
    /// The caller prepares every target removal and optional DOWN sweep before
    /// this allocation-free commit. A foreign or absent reference is a no-op.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_selected_port_monitor_origin(
        &mut self,
        monitor_ref: &DreamRef,
    ) -> Option<PortMonitorOut> {
        self.rare_opt_mut()?.port_monitors_out.remove(monitor_ref)
    }

    /// Remove the complete target half of one incoming process monitor.
    pub fn remove_incoming_monitor(&mut self, monitor_ref: &DreamRef) {
        if let Some(rare) = self.rare_opt_mut() {
            rare.monitors_in.remove(monitor_ref);
            rare.name_monitors_in.remove(monitor_ref);
        }
    }

    /// Non-materialising read access to the cold-state cluster.
    ///
    /// Returns `None` when no rare field has ever been touched (the common
    /// case). Hot readers (the per-slot / per-exit paths) consult this so they
    /// can skip a rare-feature walk without forcing the heap allocation a
    /// materialisation would cost.
    #[inline]
    pub fn rare_opt(&self) -> Option<&ProcessRareState> {
        self.rare.as_deref()
    }

    /// Return this process's explicit pending-work constraints without
    /// materialising cold state.
    #[must_use]
    pub fn pending_work_limits(&self) -> PendingWorkLimits {
        self.rare_opt()
            .and_then(|rare| rare.pending_work_limits)
            .unwrap_or_default()
    }

    /// Attach the generation-local counter used by a channel-backed native
    /// process home. A supervised restart constructs a fresh process and a
    /// fresh tracker, so abandoned work from the old generation cannot affect
    /// its replacement.
    pub fn install_pending_message_tracker(&mut self, tracker: PendingMessageTracker) {
        self.rare_mut().native_pending_messages = Some(tracker);
    }

    /// Messages admitted to this process but not yet received by its body.
    ///
    /// This includes default-profile producer staging and native process-home
    /// bridges. Selected callers observe accepted but not yet folded arrivals
    /// through the process's arrival-owner claim under its exact lease.
    /// [`Inbox::message_len`] remains the BEAM-compatible mailbox depth.
    pub fn pending_message_len(&self) -> usize {
        let resident = self.inbox.pending_message_len();
        #[cfg(feature = "term-heap-kernel-migration")]
        let resident = resident
            .checked_add(
                self.arrival_owner
                    .as_ref()
                    .map_or(0, crate::ArrivalOwnerClaim::pending_message_len),
            )
            .expect("resident and accepted arrival message counts fit usize");
        resident
            + self
                .rare_opt()
                .and_then(|rare| rare.native_pending_messages.as_ref())
                .map_or(0, PendingMessageTracker::len)
    }

    /// Signals visible in this process's resident inbox but not yet handled.
    ///
    /// The default profile also includes producer staging. Selected callers
    /// observe accepted but not yet folded signals through the arrival-owner
    /// claim under the process's exact lease.
    pub fn pending_signal_len(&self) -> usize {
        let resident = self.inbox.pending_signal_len();
        #[cfg(feature = "term-heap-kernel-migration")]
        let resident = resident
            .checked_add(
                self.arrival_owner
                    .as_ref()
                    .map_or(0, crate::ArrivalOwnerClaim::pending_signal_len),
            )
            .expect("resident and accepted arrival signal counts fit usize");
        resident
    }

    /// Reserve an arrival-ordered inbox slot for a process-heap message build.
    ///
    /// The raw builder state stays on this lifecycle record and is dropped with
    /// it on exit. Its signal placeholder prevents later messages from
    /// overtaking a payload whose charlist is still being constructed.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_deferred_message_builder(&mut self, builder: Box<dyn DeferredMessageBuilder>) {
        let rare = self.rare_mut();
        let id = rare.next_deferred_message_id;
        rare.next_deferred_message_id = rare.next_deferred_message_id.wrapping_add(1);
        let replaced = rare.deferred_message_builders.insert(id, builder);
        debug_assert!(
            replaced.is_none(),
            "deferred message ids do not repeat while live"
        );
        self.push_signal(Signal::DeferredMessage { id });
    }

    /// Install one selected deferred builder only after its exact placeholder
    /// and cold-map seats are available.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_push_selected_deferred_message_builder(
        &mut self,
        builder: Box<dyn DeferredMessageBuilder>,
    ) -> Result<(), Box<dyn DeferredMessageBuilder>> {
        if self.inbox.try_reserve_deferred_message_signal().is_err() {
            return Err(builder);
        }
        let rare = self.rare_mut();
        if rare.deferred_message_builders.try_reserve(1).is_err() {
            return Err(builder);
        }
        let id = rare.next_deferred_message_id;
        let Some(next_id) = id.checked_add(1) else {
            return Err(builder);
        };
        rare.next_deferred_message_id = next_id;
        let replaced = rare.deferred_message_builders.insert(id, builder);
        assert!(replaced.is_none(), "live deferred-message ids never repeat");
        self.push_signal(Signal::DeferredMessage { id });
        Ok(())
    }

    /// Prepare one immutable selected slice and report this builder's root
    /// offset inside the complete deferred-message category.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_selected_deferred_message_builder(
        &self,
        id: u64,
    ) -> Option<
        Result<(PreparedDeferredMessageBuild, usize), dreamvm_term::RegionSetTermBuildRejection>,
    > {
        let rare = self.rare_opt()?;
        let mut offset = 0usize;
        for (candidate, builder) in &rare.deferred_message_builders {
            if *candidate == id {
                return Some(
                    builder
                        .prepare_selected()
                        .map(|prepared| (prepared, offset)),
                );
            }
            offset = offset.checked_add(builder.term_root_count())?;
        }
        None
    }

    /// Publish one committed yielded slice into its private partial-root slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_deferred_message_yield(
        &mut self,
        id: u64,
        built: dreamvm_gc::ProcessBuiltTerm,
        reductions: u32,
    ) {
        let builder = self
            .rare_opt_mut()
            .and_then(|rare| rare.deferred_message_builders.get_mut(&id))
            .expect("a committed deferred slice retains its exact builder");
        let slot = builder
            .selected_partial_root_mut()
            .expect("a yielded deferred slice retains one partial-root slot");
        built.publish_into(slot);
        builder.commit_selected_yield();
        self.reductions = self.reductions.saturating_add(u64::from(reductions));
    }

    /// Complete one selected deferred publication after the inbox atomically
    /// replaced its retained placeholder.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn finish_selected_deferred_message_builder(&mut self, id: u64, reductions: u32) {
        let removed = self
            .rare_opt_mut()
            .and_then(|rare| rare.deferred_message_builders.remove(&id));
        assert!(
            removed.is_some(),
            "completion retires its exact deferred builder"
        );
        self.reductions = self.reductions.saturating_add(u64::from(reductions));
    }

    /// Whether this process owns unfinished mailbox construction.
    pub fn has_deferred_message_builders(&self) -> bool {
        self.rare_opt()
            .is_some_and(|rare| !rare.deferred_message_builders.is_empty())
    }

    /// Resume the builder named by an inbox placeholder.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn resume_deferred_message_builder(
        &mut self,
        id: u64,
    ) -> Option<dreamvm_error::DeferredMessageBuildStep> {
        self.rare_opt_mut()?
            .deferred_message_builders
            .get_mut(&id)
            .map(|builder| builder.resume())
    }

    /// Drop a completed builder after its placeholder has converted.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn finish_deferred_message_builder(&mut self, id: u64) {
        if let Some(rare) = self.rare_opt_mut() {
            rare.deferred_message_builders.remove(&id);
        }
    }

    /// Non-materialising mutable access to the cold-state cluster.
    ///
    /// Use for in-place mutation of fields that are already known to be
    /// materialised (e.g. inside a path that took [`Process::rare_mut`] once
    /// and cached the borrow), or when the caller wants to leave the cluster
    /// `None` rather than force it. Materialising writers use
    /// [`Process::rare_mut`].
    #[inline]
    pub fn rare_opt_mut(&mut self) -> Option<&mut ProcessRareState> {
        self.rare.as_deref_mut()
    }

    /// Mutable access to the deferred pdict-write queue, materialising the cold
    /// cluster on first real producer use (`rand:*`).
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn pending_pdict_writes_mut(&mut self) -> &mut Vec<(Term, Term)> {
        &mut self.rare_mut().pending_pdict_writes
    }

    /// The fiber park state, without materialising the cold cluster.
    /// `None` for every non-fiber process (and for a fiber not currently
    /// parked). See [`FiberPark`] and `ProcessRareState::fiber_park`.
    #[inline]
    pub fn fiber_park(&self) -> Option<&FiberPark> {
        self.rare_opt().and_then(|r| r.fiber_park.as_ref())
    }

    /// Take (removing) the fiber park state without materialising the cold
    /// cluster.
    #[inline]
    pub fn take_fiber_park(&mut self) -> Option<FiberPark> {
        self.rare_opt_mut().and_then(|r| r.fiber_park.take())
    }

    /// Record the fiber park state, materialising the cold cluster (a fiber is
    /// already a rare process, so the one-time allocation is off any hot path).
    #[inline]
    pub fn set_fiber_park(&mut self, park: FiberPark) {
        self.rare_mut().fiber_park = Some(park);
    }

    /// Current fiber wake-timer ref, without materialising cold state.
    #[inline]
    pub fn fiber_wake_timer(&self) -> Option<&DreamRef> {
        self.rare_opt()
            .and_then(|rare| rare.fiber_wake_timer.as_ref())
    }

    /// Record the timer-wheel ref that can republish this fiber's trap.
    #[inline]
    pub fn set_fiber_wake_timer(&mut self, timer_ref: DreamRef) {
        self.rare_mut().fiber_wake_timer = Some(timer_ref);
    }

    /// Clear and return the current fiber wake-timer ref, if any.
    #[inline]
    pub fn take_fiber_wake_timer(&mut self) -> Option<DreamRef> {
        self.rare_opt_mut()
            .and_then(|rare| rare.fiber_wake_timer.take())
    }

    /// Read-only view of deferred pdict writes without materialising the cold
    /// cluster.
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn pending_pdict_writes(&self) -> &[(Term, Term)] {
        self.rare_opt()
            .map_or(&[], |r| r.pending_pdict_writes.as_slice())
    }

    /// Drain deferred pdict writes without materialising the cold cluster when
    /// none were ever queued.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn drain_pending_pdict_writes(&mut self) -> Vec<(Term, Term)> {
        self.rare_opt_mut()
            .map_or_else(Vec::new, |r| r.pending_pdict_writes.drain(..).collect())
    }

    /// Clear deferred pdict writes without materialising the cold cluster.
    #[inline]
    pub fn clear_pending_pdict_writes(&mut self) {
        if let Some(r) = self.rare_opt_mut() {
            r.pending_pdict_writes.clear();
        }
    }

    /// Mutable access to parked introspection requests, materialising the cold
    /// cluster only when a request is actually parked.
    #[inline]
    pub fn pending_introspect_mut(&mut self) -> &mut Vec<PendingIntrospect> {
        &mut self.rare_mut().pending_introspect
    }

    /// Whether no parked introspection request exists, without materialising
    /// the cold cluster.
    #[inline]
    pub fn pending_introspect_is_empty(&self) -> bool {
        self.rare_opt()
            .is_none_or(|r| r.pending_introspect.is_empty())
    }

    /// Whether the oldest request interrupted executable target work.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn pending_selected_introspect_requires_resume(&self) -> bool {
        self.rare_opt()
            .and_then(|rare| rare.pending_introspect.first())
            .and_then(|request| request.observed_status.as_ref())
            .is_some_and(|status| {
                matches!(
                    status,
                    ProcessStatus::Created | ProcessStatus::Runnable | ProcessStatus::Running
                )
            })
    }

    /// Exact lifecycle holder observed when the oldest request was admitted.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn pending_selected_introspect_observed_status(&self) -> Option<ProcessStatus> {
        self.rare_opt()
            .and_then(|rare| rare.pending_introspect.first())
            .and_then(|request| request.observed_status.clone())
    }

    /// Whether the next drainable ordinary signal is process introspection.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_introspect_request(&self) -> bool {
        self.inbox.next_signal_is_selected_introspect_request()
    }

    /// Whether the next drainable signal is an internal canonical system task.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_internal_system_task(&self) -> bool {
        self.inbox.next_signal_is_selected_internal_system_task()
    }

    /// Describe the target storage needed by the next selected monitor signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_selected_monitor_has_registered_name(&self) -> Option<bool> {
        self.inbox
            .next_signal_selected_monitor_has_registered_name()
    }

    /// Read the exact selected link and in-flight unlink state without
    /// materializing cold process storage.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn selected_process_link_state(&self, target: &Pid) -> (bool, bool) {
        self.rare_opt().map_or((false, false), |rare| {
            (
                rare.links.contains(target),
                rare.links_unlinking.contains_key(target),
            )
        })
    }

    /// Reserve the process-owned half of one selected link.
    ///
    /// The cold box or spare map capacity may remain after a later retry, but
    /// no link identity becomes visible until the purpose commit runs.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_process_link(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        let rare_was_absent = self.rare.is_none();
        if rare_was_absent {
            self.rare = Some(ProcessRareStateBox::try_new(self.identity_domain.clone())?);
        }
        let result = self
            .rare
            .as_deref_mut()
            .expect("a successful selected cold-state reservation installs its box")
            .links
            .try_reserve(1);
        if result.is_err() && rare_was_absent {
            self.rare = None;
        }
        result
    }

    /// Publish one selected link half from previously reserved storage.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_process_link(&mut self, target: Pid) {
        let rare = self.rare_mut();
        rare.links.insert(target.clone());
        rare.links_unlinking.remove(&target);
    }

    /// Remove one selected link half after a dead route or exact unlink.
    ///
    /// This rollback is allocation-free and clears every relationship marker
    /// attached to the same peer identity.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_selected_process_link(&mut self, target: &Pid) -> bool {
        let Some(rare) = self.rare_opt_mut() else {
            return false;
        };
        rare.links_unlinking.remove(target);
        rare.priority_links.remove(target);
        rare.links.remove(target)
    }

    /// Reserve the correlation slot for one selected asynchronous unlink.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_process_unlink(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        let rare_was_absent = self.rare.is_none();
        if rare_was_absent {
            self.rare = Some(ProcessRareStateBox::try_new(self.identity_domain.clone())?);
        }
        let result = self
            .rare
            .as_deref_mut()
            .expect("a successful selected cold-state reservation installs its box")
            .links_unlinking
            .try_reserve(1);
        if result.is_err() && rare_was_absent {
            self.rare = None;
        }
        result
    }

    /// Publish the exact unlink identifier after its destination is prepared.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_process_unlink(&mut self, target: Pid, id: u64) {
        let displaced = self.rare_mut().links_unlinking.insert(target, id);
        assert!(
            displaced.is_none(),
            "one selected peer cannot carry two concurrent unlink identifiers"
        );
    }

    /// Roll back one unpublished selected unlink identifier.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_selected_process_unlink(&mut self, target: &Pid, id: u64) -> bool {
        let Some(rare) = self.rare_opt_mut() else {
            return false;
        };
        if rare.links_unlinking.get(target).copied() != Some(id) {
            return false;
        }
        rare.links_unlinking.remove(target);
        true
    }

    /// Reserve the process-owned origin half of one selected process monitor.
    ///
    /// Allocation failure leaves monitor semantics unchanged. The cold box or
    /// spare map capacity may remain installed after a later transaction
    /// retry, but no reference becomes visible until the monitor commits.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_process_monitor_origin(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        if self.rare.is_none() {
            self.rare = Some(ProcessRareStateBox::try_new(self.identity_domain.clone())?);
        }
        self.rare
            .as_deref_mut()
            .expect("a successful selected cold-state reservation installs its box")
            .monitors_out
            .try_reserve(1)
    }

    /// Commit the already-reserved origin half of one selected PID monitor.
    ///
    /// The scheduler calls this only after the target monitor signal has won
    /// its exact resident route admission. No allocation or target lookup is
    /// permitted at this publication point.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_process_monitor_origin(&mut self, monitor_ref: DreamRef, target: Pid) {
        let displaced = self
            .rare_mut()
            .monitors_out
            .insert(monitor_ref, OutgoingMonitorTarget::Pid(target));
        assert!(
            displaced.is_none(),
            "a fresh selected process monitor cannot displace an origin"
        );
    }

    /// Commit the already-reserved origin half of one selected remote-name
    /// monitor without fabricating a process pid for the registered object.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_process_name_monitor_origin(
        &mut self,
        monitor_ref: DreamRef,
        name: AtomIndex,
        node: AtomIndex,
    ) {
        let displaced = self.rare_mut().monitors_out.insert(
            monitor_ref,
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: None,
            },
        );
        assert!(
            displaced.is_none(),
            "a fresh selected name monitor cannot displace an origin"
        );
    }

    /// Commit a name monitor resolved to a local process at creation time.
    /// Its visible DOWN object remains `{Name, Node}`, while demonitor must
    /// address the process selected before a later name reassignment.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_local_name_monitor_origin(
        &mut self,
        monitor_ref: DreamRef,
        name: AtomIndex,
        node: AtomIndex,
        resolved_local_pid: Pid,
    ) {
        let displaced = self.rare_mut().monitors_out.insert(
            monitor_ref,
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: Some(resolved_local_pid),
            },
        );
        assert!(displaced.is_none(), "a fresh local name monitor cannot displace an origin");
    }

    /// Remove one selected PID-monitor origin after its target cleanup commits.
    ///
    /// A missing reference is the ordinary dead-target and duplicate-cleanup
    /// result. This terminal never materializes cold state or allocates.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_selected_process_monitor_origin(
        &mut self,
        monitor_ref: &DreamRef,
    ) -> Option<OutgoingMonitorTarget> {
        self.rare_opt_mut()?.monitors_out.remove(monitor_ref)
    }

    /// Commit the observer half of one selected process demonitor.
    ///
    /// The scheduler prepares and publishes any target-side or distributed
    /// teardown before calling this terminal. The terminal is allocation-free:
    /// it removes the exact origin and its scalar overlays, then optionally
    /// scrubs both delivered and not-yet-folded `DOWN` forms without exposing a
    /// mailbox word.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_process_demonitor_origin(
        &mut self,
        monitor_ref: &DreamRef,
        flush: bool,
    ) -> bool {
        let active = self.rare_opt_mut().is_some_and(|rare| {
            let active = rare.monitors_out.remove(monitor_ref).is_some();
            rare.priority_monitors_out.remove(monitor_ref);
            rare.alias_monitors_out.remove(monitor_ref);
            active
        });
        if flush {
            self.inbox.remove_delivered_monitor_down(monitor_ref);
            self.inbox.flush_down_signal(monitor_ref);
        }
        active
    }

    /// Reserve the target half of one selected process monitor.
    ///
    /// A registered-name monitor reserves both maps before its signal leaves
    /// the mailbox. The later target commit is allocation-free.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_process_monitor_target(
        &mut self,
        has_registered_name: bool,
    ) -> Result<(), std::collections::TryReserveError> {
        if self.rare.is_none() {
            self.rare = Some(ProcessRareStateBox::try_new(self.identity_domain.clone())?);
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("a successful selected cold-state reservation installs its box");
        rare.monitors_in.try_reserve(1)?;
        if has_registered_name {
            rare.name_monitors_in.try_reserve(1)?;
        }
        Ok(())
    }

    /// Reserve the complete child-side relationship storage for one inbound
    /// distributed spawn before the child becomes visible.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_dist_spawn_relationships(
        &mut self,
        link: bool,
        monitor: bool,
    ) -> Result<(), std::collections::TryReserveError> {
        if !link && !monitor {
            return Ok(());
        }
        if self.rare.is_none() {
            self.rare = Some(ProcessRareStateBox::try_new(self.identity_domain.clone())?);
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("a successful distributed-spawn reservation installs cold state");
        if link {
            rare.links.try_reserve(1)?;
        }
        if monitor {
            rare.monitors_in.try_reserve(1)?;
        }
        Ok(())
    }

    /// Retain every child-side local-spawn relationship seat while private.
    ///
    /// A local child is not published until its parent backlink and the
    /// scheduler's pending execution seat are also prepared. Priority link
    /// state is an overlay on the ordinary link and needs its own capacity.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_local_spawn_relationships(
        &mut self,
        link: bool,
        priority_link: bool,
        monitor: bool,
    ) -> Result<(), std::collections::TryReserveError> {
        self.try_reserve_selected_dist_spawn_relationships(link, monitor)?;
        if priority_link {
            self.rare_mut().priority_links.try_reserve(1)?;
        }
        Ok(())
    }

    /// Reserve every parent-owned relationship seat before a local child is
    /// installed. Spare capacity may remain on rejection; semantics do not
    /// change until the caller's exact publication tail commits.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_local_spawn_parent(
        &mut self,
        link: bool,
        priority_link: bool,
        monitor: bool,
        priority_monitor: bool,
        tagged_monitor: bool,
        alias_monitor: bool,
    ) -> Result<(), ()> {
        if link {
            self.try_reserve_selected_process_link().map_err(|_| ())?;
        }
        if monitor {
            self.try_reserve_selected_process_monitor_origin()
                .map_err(|_| ())?;
        }
        if tagged_monitor {
            self.try_reserve_selected_monitor_tag()?;
        }
        if priority_link {
            self.rare_mut()
                .priority_links
                .try_reserve(1)
                .map_err(|_| ())?;
        }
        if priority_monitor {
            self.rare_mut()
                .priority_monitors_out
                .try_reserve(1)
                .map_err(|_| ())?;
        }
        if alias_monitor {
            self.rare_mut()
                .alias_monitors_out
                .try_reserve(1)
                .map_err(|_| ())?;
        }
        Ok(())
    }

    /// Publish the pre-reserved caller halves of one private local spawn.
    /// The caller's resident lease excludes concurrent mutation until the
    /// matching child directory row has committed or this state rolls back.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn commit_selected_local_spawn_parent(
        &mut self,
        child: Pid,
        link: bool,
        priority_link: bool,
        monitor_ref: Option<DreamRef>,
        priority_monitor: bool,
        monitor_tag: Option<OwnedTerm>,
        alias_mode: Option<AliasMonitorMode>,
    ) {
        if link {
            self.commit_selected_process_link(child.clone());
            if priority_link {
                self.rare_mut().priority_links.insert(child.clone());
            }
        }
        if let Some(reference) = monitor_ref {
            self.commit_selected_process_monitor_origin(reference.clone(), child);
            let rare = self.rare_mut();
            if priority_monitor {
                rare.priority_monitors_out.insert(reference.clone());
            }
            if let Some(tag) = monitor_tag {
                rare.selected_monitor_tags.insert(reference.clone(), tag);
            }
            if let Some(mode) = alias_mode {
                rare.alias_monitors_out.insert(reference, mode);
            }
        }
    }

    /// Roll back caller relationships if the still-private child cannot
    /// publish. All keys are fresh to this admission, so removal allocates no
    /// storage and cannot erase a prior relationship.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn rollback_selected_local_spawn_parent(
        &mut self,
        child: &Pid,
        link: bool,
        monitor_ref: Option<&DreamRef>,
    ) {
        if link {
            self.take_selected_process_link(child);
        }
        if let Some(reference) = monitor_ref {
            self.take_selected_process_monitor_origin(reference);
            if let Some(rare) = self.rare_opt_mut() {
                rare.priority_monitors_out.remove(reference);
                rare.selected_monitor_tags.remove(reference);
                rare.alias_monitors_out.remove(reference);
            }
        }
    }

    /// Commit the pre-reserved child halves of one inbound distributed spawn.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_dist_spawn_relationships(
        &mut self,
        remote_parent: Pid,
        request_ref: DreamRef,
        link: bool,
        monitor: bool,
    ) {
        if !link && !monitor {
            return;
        }
        let rare = self.rare_mut();
        if link {
            let inserted = rare.links.insert(remote_parent.clone());
            assert!(inserted, "one fresh distributed spawn installs one link");
        }
        if monitor {
            let displaced = rare.monitors_in.insert(request_ref, remote_parent);
            assert!(
                displaced.is_none(),
                "one fresh distributed spawn installs one monitor reference"
            );
        }
    }

    /// Remove only the child-side relationships whose spawn reply never
    /// became wire-visible.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn rollback_selected_dist_spawn_relationships(
        &mut self,
        remote_parent: &Pid,
        request_ref: &DreamRef,
        link: bool,
        monitor: bool,
    ) {
        let Some(rare) = self.rare_opt_mut() else {
            return;
        };
        if link {
            rare.links.remove(remote_parent);
        }
        if monitor && rare.monitors_in.get(request_ref) == Some(remote_parent) {
            rare.monitors_in.remove(request_ref);
        }
    }

    /// Reserve one internal CPC holder while its boxed signal remains installed.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_internal_system_task(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        self.rare_mut()
            .pending_internal_system_code_checks
            .try_reserve(1)
    }

    /// Move the preclassified internal CPC into its pre-reserved holder.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_next_selected_internal_system_task(&mut self) -> bool {
        let Some((kind, reply)) = self.inbox.take_next_selected_internal_system_task() else {
            return false;
        };
        self.push_pending_internal_system_code_check(PendingInternalSystemCodeCheck {
            kind,
            reply,
            public_predecessors: usize::MAX,
        });
        true
    }

    /// Arm the rootless request-position status before fallible admission.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_selected_introspect_admission_status(&mut self) {
        let status = self.status.clone();
        let rare = self.rare_mut();
        if rare.selected_introspect_admission_status.is_none() {
            rare.selected_introspect_admission_status = Some(status);
        }
    }

    /// Reserve one pending introspection slot while its boxed signal remains.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_reserve_selected_pending_introspect(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        self.pending_introspect_mut().try_reserve(1)
    }

    /// Move the preclassified request into its pre-reserved pending slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_next_selected_introspect_request(&mut self) -> bool {
        let observed_status = self
            .rare_opt_mut()
            .and_then(|rare| rare.selected_introspect_admission_status.take())
            .unwrap_or_else(|| self.status.clone());
        let Some(mut request) = self.inbox.take_next_selected_introspect_request() else {
            return false;
        };
        request.observed_status.get_or_insert(observed_status);
        self.pending_introspect_mut().push(request);
        true
    }

    /// Drain parked introspection requests without materialising the cold
    /// cluster when none were ever queued.
    pub fn drain_pending_introspect(&mut self) -> Vec<PendingIntrospect> {
        self.rare_opt_mut()
            .map_or_else(Vec::new, |r| r.pending_introspect.drain(..).collect())
    }

    /// Arm an explicit collection. A major request dominates queued minor ones.
    pub fn request_gc(&mut self, request: GcRequest) {
        self.flags.gc_request = Some(
            self.flags
                .gc_request
                .map_or(request, |pending| pending.merge(request)),
        );
    }

    /// Consume the collection request at the scheduler-owned GC boundary.
    pub fn take_gc_request(&mut self) -> Option<GcRequest> {
        self.flags.gc_request.take()
    }

    /// Queue the reply that becomes successful only after a real collection.
    pub fn push_pending_system_gc(&mut self, request: PendingSystemGc) {
        self.rare_mut().pending_system_gc.push(request);
    }

    /// Accept one selected system task without consulting scheduler state.
    ///
    /// Taskless owner code already holds the exact resident lease and services
    /// the request before releasing it. This narrow move avoids the ordinary
    /// callback backend, whose self-task nomination requires a current BEAM
    /// dispatcher slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn accept_selected_taskless_system_task(
        &mut self,
        requester: Pid,
        request_id: crate::signal_queue::ResidentSignalRoot,
        kind: SystemTaskKind,
    ) {
        match kind {
            SystemTaskKind::GarbageCollect { mode } => {
                self.request_gc(mode);
                self.push_pending_system_gc(PendingSystemGc {
                    requester,
                    request_id,
                });
            }
            SystemTaskKind::CheckProcessCode { module } => {
                self.push_pending_system_code_check(PendingSystemCodeCheck {
                    requester,
                    request_id,
                    module,
                });
            }
        }
    }

    /// Whether successful collection replies remain to be published.
    #[must_use]
    pub fn has_pending_system_gc(&self) -> bool {
        self.rare_opt()
            .is_some_and(|rare| !rare.pending_system_gc.is_empty())
    }

    /// Whether one selected system task remains accepted but incomplete.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_pending_selected_system_tasks(&self) -> bool {
        self.rare_opt().is_some_and(|rare| {
            !rare.pending_system_gc.is_empty()
                || !rare.pending_system_code_checks.is_empty()
                || !rare.pending_internal_system_code_checks.is_empty()
                || !rare.pending_introspect.is_empty()
        })
    }

    /// Whether selected introspection ingress awaits off-slot owner folding.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn has_pending_selected_introspect_signal(&self) -> bool {
        self.inbox.signal_iter().any(|signal| {
            matches!(
                signal,
                Signal::IntrospectRequest { .. } | Signal::IntrospectReply { .. }
            )
        })
    }

    /// Drain system-GC replies after the collection completes.
    pub fn drain_pending_system_gc(&mut self) -> Vec<PendingSystemGc> {
        self.rare_opt_mut()
            .map_or_else(Vec::new, |r| r.pending_system_gc.drain(..).collect())
    }

    /// Snapshot accepted selected collection replies without removing roots.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_selected_pending_system_gc(
        &self,
    ) -> Result<Vec<SelectedPendingSystemTask>, std::collections::TryReserveError> {
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_gc.as_slice());
        let mut prepared = Vec::new();
        prepared.try_reserve_exact(pending.len())?;
        prepared.extend(pending.iter().map(|request| SelectedPendingSystemTask {
            request_id: request.request_id.word(),
            requester: request.requester.clone(),
            kind: crate::SystemTaskKind::GarbageCollect {
                mode: crate::GcRequest::Major,
            },
        }));
        Ok(prepared)
    }

    /// Remove the exact selected collection replies after every publication
    /// carrier has been prepared.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_pending_system_gc(&mut self, prepared: &[SelectedPendingSystemTask]) {
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_gc.as_slice());
        assert_eq!(pending.len(), prepared.len());
        assert!(pending.iter().zip(prepared).all(|(request, snapshot)| {
            request.request_id.word() == snapshot.request_id
                && request.requester == snapshot.requester
                && matches!(snapshot.kind, crate::SystemTaskKind::GarbageCollect { .. })
        }));
        if let Some(rare) = self.rare_opt_mut() {
            rare.pending_system_gc.clear();
        }
    }

    /// Queue a code check to be served with this target's interpreter state.
    pub fn push_pending_system_code_check(&mut self, request: PendingSystemCodeCheck) {
        self.rare_mut().pending_system_code_checks.push(request);
    }

    /// Whether the process has code checks waiting for its interpreter slot.
    pub fn has_pending_system_code_checks(&self) -> bool {
        self.rare_opt().is_some_and(|r| {
            let public = !r.pending_system_code_checks.is_empty();
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                public || !r.pending_internal_system_code_checks.is_empty()
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                public
            }
        })
    }

    /// Drain code checks at the target-owned interpreter serve point.
    pub fn drain_pending_system_code_checks(&mut self) -> Vec<PendingSystemCodeCheck> {
        self.rare_opt_mut().map_or_else(Vec::new, |r| {
            r.pending_system_code_checks.drain(..).collect()
        })
    }

    /// Queue one rootless internal code check for owner-local service.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn push_pending_internal_system_code_check(
        &mut self,
        mut request: PendingInternalSystemCodeCheck,
    ) {
        request.public_predecessors = self
            .rare_opt()
            .map_or(0, |rare| rare.pending_system_code_checks.len());
        self.rare_mut()
            .pending_internal_system_code_checks
            .push(request);
    }

    /// Whether the selected purge coordinator has one unfinished code check.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    #[doc(hidden)]
    pub fn has_pending_internal_system_code_checks(&self) -> bool {
        self.rare_opt()
            .is_some_and(|rare| !rare.pending_internal_system_code_checks.is_empty())
    }

    /// Drain rootless internal code checks at the exact target serve point.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn drain_pending_internal_system_code_checks(
        &mut self,
    ) -> Vec<PendingInternalSystemCodeCheck> {
        self.rare_opt_mut().map_or_else(Vec::new, |rare| {
            std::mem::take(&mut rare.pending_internal_system_code_checks)
        })
    }

    /// Snapshot canonical internal code-check modules before consuming replies.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_internal_system_code_check_modules(
        &self,
    ) -> Result<Vec<(AtomIndex, usize)>, std::collections::TryReserveError> {
        let pending = self.rare_opt().map_or(&[][..], |rare| {
            rare.pending_internal_system_code_checks.as_slice()
        });
        let mut modules = Vec::new();
        modules.try_reserve_exact(pending.len())?;
        for request in pending {
            let SystemTaskKind::CheckProcessCode { module } = &request.kind else {
                unreachable!("purge fanout admits only canonical code checks")
            };
            modules.push((module.clone(), request.public_predecessors));
        }
        Ok(modules)
    }

    /// Snapshot accepted selected code-check replies without removing roots.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_selected_pending_system_code_checks(
        &self,
    ) -> Result<Vec<SelectedPendingSystemTask>, std::collections::TryReserveError> {
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_code_checks.as_slice());
        let mut prepared = Vec::new();
        prepared.try_reserve_exact(pending.len())?;
        prepared.extend(pending.iter().map(|request| SelectedPendingSystemTask {
            request_id: request.request_id.word(),
            requester: request.requester.clone(),
            kind: crate::SystemTaskKind::CheckProcessCode {
                module: request.module.clone(),
            },
        }));
        Ok(prepared)
    }

    /// Remove the exact selected code checks after every publication carrier
    /// has been prepared.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_pending_system_code_checks(
        &mut self,
        prepared: &[SelectedPendingSystemTask],
    ) {
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_code_checks.as_slice());
        assert_eq!(pending.len(), prepared.len());
        assert!(pending.iter().zip(prepared).all(|(request, snapshot)| {
            request.request_id.word() == snapshot.request_id
                && request.requester == snapshot.requester
                && matches!(
                    &snapshot.kind,
                    crate::SystemTaskKind::CheckProcessCode { module }
                        if module == &request.module
                )
        }));
        if let Some(rare) = self.rare_opt_mut() {
            rare.pending_system_code_checks.clear();
        }
    }

    /// Total suspend count across all suspenders.
    ///
    /// Zero iff no process is currently suspending this one. The process is
    /// scheduler-suspended iff this is `> 0`.
    pub fn suspend_count(&self) -> u32 {
        self.rare_opt().map_or(0, |r| r.suspenders.values().sum())
    }

    /// Whether any process is currently suspending this one.
    pub fn is_suspended(&self) -> bool {
        self.rare_opt().is_some_and(|r| !r.suspenders.is_empty())
    }

    /// Whether this process is held off the run queue by any suspend hold --
    /// either an explicit `suspend_process/1` suspender OR a `busy_dist_port`
    /// park (`ProcessRareState::dist_busy_ports`).
    ///
    /// The scheduler transitions the process back to [`ProcessStatus::Runnable`]
    /// only when this is `false`: releasing one kind of hold must not resume a
    /// process the other kind still holds. OTP layers the equivalent as separate
    /// reasons over the single `ERTS_PSFLG_SUSPENDED` flag; DREAM's single
    /// `status` field is driven by this combined predicate.
    pub fn has_suspend_hold(&self) -> bool {
        match self.rare_opt() {
            None => false,
            Some(r) => !r.suspenders.is_empty() || !r.dist_busy_ports.is_empty(),
        }
    }

    /// Whether `suspender` is currently suspending this process (count `>= 1`).
    pub fn is_suspended_by(&self, suspender: &Pid) -> bool {
        self.rare_opt()
            .is_some_and(|r| r.suspenders.contains_key(suspender))
    }

    /// Record one more suspend from `suspender`, returning the new total.
    ///
    /// Increments `suspender`'s nested count (inserting at `1` on first
    /// suspend). Transitioning the process into [`ProcessStatus::Suspended`]
    /// when the total crosses `0 -> 1` is the caller's responsibility (the BIF
    /// layer owns the scheduler-state transition + run-queue interaction).
    ///
    /// OTP: increments the caller's `ErtsMonitorSuspend` counter
    /// (`erts_atomic_inc_read_relb(&msp->state)`).
    pub fn add_suspender(&mut self, suspender: Pid) -> u32 {
        let suspenders = &mut self.rare_mut().suspenders;
        if let Some(count) = suspenders.get_mut(&suspender) {
            *count = count.saturating_add(1);
        } else {
            suspenders.insert(suspender, 1);
        }
        self.suspend_count()
    }

    /// Remove one suspend from `suspender`, returning `Some(new_total)`.
    ///
    /// Decrements `suspender`'s nested count, removing the entry when it hits
    /// zero. Returns `None` if `suspender` is not currently suspending this
    /// process (the caller maps that to `badarg`, matching OTP's
    /// "no previous suspend" `resume_process` error). The caller owns the
    /// transition back to schedulable when the returned total is `0`.
    ///
    /// OTP: decrements the caller's `ErtsMonitorSuspend` counter
    /// (`erts_atomic_dec_read_relb(&msp->state)`); deletes the monitor at
    /// zero.
    pub fn remove_suspender(&mut self, suspender: &Pid) -> Option<u32> {
        let r = self.rare_mut();
        match r.suspenders.get_mut(suspender) {
            None => None,
            Some(count) => {
                *count -= 1;
                if *count == 0 {
                    r.suspenders.remove(suspender);
                }
                Some(self.suspend_count())
            }
        }
    }

    /// Enqueue a typed signal for preemptive delivery.
    ///
    /// Called by signal-generating BIFs (F1's `exit/2`, `link/1`, `monitor/2`,
    /// etc.) instead of pushing to the message mailbox directly. The interpreter
    /// drains this queue at `LoopRec` boundaries before scanning for messages.
    ///
    /// OTP: signal enqueue corresponds to `erts_proc_sig_send_*` family
    /// in `erl_proc_sig_queue.c` (outer-queue insertion path).
    pub fn push_signal(&mut self, signal: Signal) {
        // Detach the signal's reason or request-id term off-heap so it
        // survives in the receiver's queue independent of either process's GC
        // (see `Signal::detach_terms`).
        #[cfg(all(feature = "unsafe-arena", not(feature = "term-heap-kernel-migration")))]
        let signal = {
            let mut signal = signal;
            signal.detach_terms();
            signal
        };
        self.inbox.push_signal(signal);
    }

    /// Dequeue the next pending signal for processing.
    ///
    /// Returns `None` when the signal queue is empty. The interpreter calls
    /// this in a drain loop at each `LoopRec` boundary until `None` is
    /// returned, processing each signal before proceeding to the message scan.
    ///
    /// OTP: corresponds to the middle-queue drain in
    /// `erts_proc_sig_receive_helper` / `handle_msg_trapping` path
    /// inside `erl_proc_sig_queue.c`.
    pub fn next_signal(&mut self) -> Option<Signal> {
        self.inbox.next_signal()
    }

    /// Generate the next unlink-operation identifier for async `unlink`.
    ///
    /// Returns a monotonically increasing `u64` from the per-process counter.
    /// The caller stores this ID in `links_unlinking[target]` and sends it
    /// in `Signal::Unlink { id, .. }` to the target; the target echoes it in
    /// `Signal::UnlinkAck { id, .. }` so the originator can correlate the ack.
    ///
    /// OTP: `erts_proc_sig_new_unlink_id`.
    pub fn next_unlink_id(&self) -> u64 {
        self.unlink_id_counter.fetch_add(1, Ordering::Relaxed)
    }

    /// Returns `true` if there are any pending signals.
    ///
    /// Used by the interpreter to decide whether to run the drain loop at a
    /// `LoopRec` boundary without paying the cost of a `next()` call on every
    /// empty check.
    pub fn has_pending_signals(&self) -> bool {
        !self.inbox.signal_is_empty()
    }

    /// Whether selected scheduler service must accept queued system work.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_pending_system_task_signal(&self) -> bool {
        self.inbox.has_system_task_signal()
    }

    /// Whether a direct kill must preempt selected parked owner service.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn has_high_priority_signal(&self) -> bool {
        self.inbox.has_high_priority_signal()
    }

    /// Returns `true` if a queued exit signal would be observed by this process
    /// when it drains (terminate, or `{'EXIT', ...}` message), given its current
    /// `trap_exit` flag.
    ///
    /// Used by the scheduler to decide whether a trap-parked (`TrapWaiting`)
    /// process must be interrupted: an observable exit can never be acted on
    /// while the process is parked on a never-resolving async-I/O trap, so it
    /// must abandon the trap and resume. See
    /// [`crate::inbox::Inbox::has_pending_observable_exit`].
    pub fn has_pending_observable_exit(&self) -> bool {
        self.inbox.has_pending_observable_exit(self.flags.trap_exit)
    }

    /// Whether a queued exit should interrupt this process's ordinary I/O trap.
    ///
    /// Fatal exits and direct `exit/2` requests interrupt. Trapped linked exits
    /// remain queued until the operation completes, preserving OTP's ordering
    /// between a child's last message, its linked EXIT, and the parent's I/O.
    pub fn has_pending_trap_interrupt_exit(&self) -> bool {
        self.inbox
            .has_pending_trap_interrupt_exit(self.flags.trap_exit)
    }

    /// Whether owner-served signal work owes an ordered liveness answer.
    #[doc(hidden)]
    pub fn has_pending_process_liveness_barrier(&self) -> bool {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.inbox.has_pending_process_liveness_barrier()
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            false
        }
    }

    /// Whether a queued exit signal would TERMINATE this process at its next
    /// drain (as opposed to merely being observed as an `{'EXIT', ..}` message
    /// under `trap_exit`). The narrower half of
    /// [`Self::has_pending_observable_exit`]: a direct `exit(Pid, kill)`
    /// bypasses `trap_exit` and is always fatal; an abnormal exit is fatal only
    /// when not trapped.
    ///
    /// The trap-interrupt path (`interrupt_trap_with_exit_signal`) uses this to
    /// tell a FATAL signal from a trappable one: OTP's kill is unconditional
    /// and untrappable -- no further user code runs in the target -- so a
    /// trap-parked process taking a fatal signal must DIE, never resume into
    /// its continuation. See [`crate::inbox::Inbox::pending_fatal_exit`].
    pub fn has_pending_fatal_exit(&self) -> bool {
        self.inbox.pending_fatal_exit(self.flags.trap_exit)
    }

    /// Snapshot the layer-6 GC counters for
    /// `process_info(Pid, garbage_collection_info)`.
    ///
    /// Gathers the heap-derived values from this process's [`ProcessHeap`],
    /// including both binary virtual-heap generations and their limits. The
    /// interp threads `y_top` alongside for the one element (`stack_size`) that
    /// lives at layer 7, then builds the OTP-ordered 11-key proplist. See
    /// [`GcInfoSnapshot`] for the per-key OTP mapping and the documented
    /// approximations.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn gc_info_snapshot(&self) -> GcInfoSnapshot {
        GcInfoSnapshot::from_heap(&self.heap)
    }

    /// Push an external call entry onto the `last_calls` ring buffer.
    ///
    /// Called at every `CallExt` / `CallExtOnly` dispatch site in the interpreter
    /// when `flags.save_calls_depth.is_some()`.  Evicts the oldest entry when the
    /// buffer is at capacity so the buffer never exceeds `save_calls_depth` entries.
    ///
    /// No-op (zero cost) when `save_calls_depth` is `None`.
    ///
    /// OTP: the C equivalent pushes onto `c_p->u.call_trace.ct` (a circular
    /// buffer in `erts_psd.h`) at `CallExt` sites in `erl_process_lock.h`.
    pub fn push_last_call(&mut self, module: AtomIndex, function: AtomIndex, arity: u32) {
        let Some(depth) = self.flags.save_calls_depth else {
            return;
        };
        if depth == 0 {
            return;
        }
        let buf = &mut self.rare_mut().last_calls;
        if buf.len() >= depth {
            buf.pop_front();
        }
        buf.push_back((module, function, arity));
    }

    /// Push a message + optional seq_trace token into the process mailbox.
    ///
    /// This is the primary mailbox-write entry point for all send paths that
    /// may carry a seq_trace token. The `token` argument is the sender's token
    /// snapshot **after** `seq_trace_update_serial` has been applied (i.e.
    /// `serial_curr` has already been incremented on the sender's side before
    /// this call).
    ///
    /// A `None` token is pushed for messages that carry no seq_trace context
    /// (remote sends, system messages, timer messages, etc.).
    ///
    /// OTP analogue: `erts_queue_message` attaches `ERL_MESSAGE_TOKEN(mp)` to
    /// the `ErlMessage` struct; DREAM uses a parallel `VecDeque` for the same
    /// purpose.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_with_token(&mut self, msg: dreamvm_term::Term, token: Option<SeqTraceToken>) {
        self.push_msg_token(msg, MsgToken::from_opt(token));
    }

    /// Insert a *priority message* (EEP-76) ahead of ordinary mailbox traffic,
    /// carrying an explicit three-state [`MsgToken`].
    ///
    /// The counterpart of [`Self::push_msg_token`] for a message sent via
    /// `erlang:send(PriorityAlias, Msg, [priority])`. It copies the term (and any
    /// token label) into this process's arena exactly as an ordinary push does,
    /// then inserts it at the tail of the priority prefix rather than the mailbox
    /// tail (`Inbox::push_priority_message`). Ordinary FIFO is unaffected. A
    /// tokenless priority USER send arrives as [`MsgToken::Nil`] (RESET): OTP's
    /// `erts_proc_sig_send_altact_msg` attaches `NIL` for a tokenless priority
    /// send exactly as the ordinary send path does.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_priority_msg_token(&mut self, msg: dreamvm_term::Term, token: MsgToken) {
        self.push_priority_msg_token_ref(&msg, token);
    }

    /// Borrowing form of [`Self::push_priority_msg_token`] for the SENDER-side
    /// delivery seam, where the message stays live in the sender's registers.
    /// `copy_message_home` deep-copies the payload into THIS process (a fresh box
    /// / arena copy), so it only ever borrows -- taking `&Term` lets `op_send` /
    /// the `erlang:send` BIF pass the register message directly instead of a
    /// bump-then-drop `Rc` clone (the message-payload twin of lane W's caller-pid
    /// borrow). See `docs/perf/runs/msgcopy-alloc-2026-07-10.md` sub-lever A.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_priority_msg_token_ref(&mut self, msg: &dreamvm_term::Term, token: MsgToken) {
        let off_heap = self.message_stored_off_heap();
        let (msg, token) = self.copy_message_home(msg, token);
        self.inbox
            .push_priority_message_with_residency(msg, token, off_heap);
    }

    /// Admit one message while retaining the exact I/O-reply intercept and
    /// receive-trace classification.
    ///
    /// Any monitor cleanup is returned as owned work so the caller can restore
    /// the resident body before touching a peer. This prevents a nested
    /// resident operation from reentering an active body visitor.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn admit_resident_message(
        &mut self,
        msg: &Term,
        token: MsgToken,
        priority: bool,
    ) -> ResidentMessageAdmission {
        if self
            .rare_opt()
            .is_some_and(|rare| !rare.io_reply_waiters.is_empty())
            && let ReprView::Tuple(fields) = msg.view()
            && fields.len() == 3
            && matches!(fields[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "io_reply")
            && let ReprView::Ref(reply_as) = fields[1].view()
            && let Some(slot) = self
                .rare_opt_mut()
                .and_then(|rare| rare.io_reply_waiters.remove(reply_as))
        {
            let reply = dreamvm_term::OffHeapTerm::detach(&fields[2]);
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(reply);
            }
            let target = self
                .rare_opt()
                .and_then(|rare| rare.monitors_out.get(reply_as).cloned());
            return ResidentMessageAdmission::IoReply {
                observer: self.pid.clone(),
                monitor_ref: reply_as.clone(),
                target,
            };
        }
        let trace_receive = self.flags.trace_flags != 0;
        if priority {
            self.push_priority_msg_token_ref(msg, token);
        } else {
            self.push_msg_token_ref(msg, token);
        }
        ResidentMessageAdmission::Mailbox { trace_receive }
    }

    /// Try to consume one complete classified batch into an I/O reply waiter.
    ///
    /// The waiter is removed first. Only that successful one-shot admission
    /// permits selection of the reply body. A miss returns the entire batch,
    /// including its payload and optional trace-label roles, unchanged for
    /// ordinary mailbox installation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_admit_resident_io_reply_batch(
        &mut self,
        batch: ProcessDetachedMessageRootBatch,
    ) -> Result<ResidentMessageAdmission, ProcessDetachedMessageRootBatch> {
        let Some(reply_as) = batch.io_reply_as().cloned() else {
            return Err(batch);
        };
        let Some(slot) = self
            .rare_opt_mut()
            .and_then(|rare| rare.io_reply_waiters.remove(&reply_as))
        else {
            return Err(batch);
        };
        let target = self
            .rare_opt()
            .and_then(|rare| rare.monitors_out.get(&reply_as).cloned());
        let prepared = PreparedResidentIoReplyWaiterAdmission {
            observer: self.pid.clone(),
            reply_as,
            target,
            slot,
        };
        Ok(prepared.complete(batch))
    }

    /// Whether a message delivered to this process right now is stored in an
    /// off-heap fragment rather than the young `Region` -- i.e. this process is
    /// in `message_queue_data => off_heap` mode AND the copying collector is
    /// live. This is exactly the residency
    /// [`Process::copy_message_home`] gives the term, so it is the marker the
    /// inbox records per message for the GC-rootset exclusion
    /// ([`Inbox::visit_roots_mut`]).
    ///
    /// Under the snapshot collector there is no moving young region,
    /// so every message is `Box`/pool-RAII regardless of the flag; the marker is
    /// forced `false` there to keep the rootset byte-identical.
    #[inline]
    fn message_stored_off_heap(&self) -> bool {
        #[cfg(feature = "unsafe-arena")]
        {
            self.flags.message_queue_data_off_heap
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            false
        }
    }

    /// Residency to use for a deferred mailbox builder installed right now.
    /// This is the same policy ordinary message copy observes, exposed for the
    /// scheduler-owned builder seam so construction starts in its final home.
    #[doc(hidden)]
    pub fn deferred_message_stored_off_heap(&self) -> bool {
        self.message_stored_off_heap()
    }

    /// Enqueue a message carrying a `NIL` seq_trace token (reset semantics).
    ///
    /// On receive, the receiver's active token is reset to `[]` -- OTP's
    /// `remove_message` `NIL` branch (`SEQ_TRACE_TOKEN(c_p) = NIL`). Used for the
    /// exit-signal / port-exit hops whose OTP token is hard-coded `NIL`. No
    /// seq_trace RECEIVE event is emitted for the reset.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_with_nil_token(&mut self, msg: dreamvm_term::Term) {
        self.push_msg_token(msg, MsgToken::Nil);
    }

    /// Core message enqueue: copy the message (and any token label) into this
    /// process's arena, then append it to the inbox tail with its three-state
    /// [`MsgToken`]. The public [`Self::push_with_token`] /
    /// [`Self::push_with_nil_token`] wrappers classify the token state.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_msg_token(&mut self, msg: dreamvm_term::Term, token: MsgToken) {
        self.push_msg_token_ref(&msg, token);
    }

    /// Borrowing form of [`Self::push_msg_token`] for the SENDER-side delivery
    /// seam. See [`Self::push_priority_msg_token_ref`] for the rationale.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_msg_token_ref(&mut self, msg: &dreamvm_term::Term, token: MsgToken) {
        let off_heap = self.message_stored_off_heap();
        let (msg, token) = self.copy_message_home(msg, token);
        self.inbox.push_message_with_residency(msg, token, off_heap);
    }

    /// Copy a message term and its optional seq_trace token into THIS process's
    /// message-home arena, returning the homed term and boxed token.
    ///
    /// Shared by [`Process::push_with_token`] (tail enqueue) and
    /// [`Process::convert_signal_in_place_with_token`] (the receive-time signal
    /// fold): a converted signal-message must take the same C4 copy path a sent
    /// message does, or it would dangle once the producer GCs.
    ///
    /// A message crossing into this process's mailbox is copied into the
    /// receiver's ownership domain, mirroring OTP's `copy_struct`
    /// (`erl_message.c`). The sender can then collect its heap independently.
    /// The destination depends on the mailbox mode:
    ///
    /// - ON-HEAP msgq (default): copy into THIS (receiver) process's young
    ///   `Region` -- we hold `&mut self`, so the receiver is parked and
    ///   bumping its region does not race its scheduler thread. The message is
    ///   a GC root and counts toward the heap (and `max_heap_size`), matching
    ///   OTP's on-heap msgq.
    /// - OFF-HEAP msgq: the message lives in its OWN fragment, NOT the process
    ///   heap, and is never folded into `total_heap_size` / `max_heap_size`. So
    ///   copy into the heap-independent off-heap `Box`-RAII form: a victim
    ///   flooded with
    ///   off-heap messages must NOT have them inflate its `Region` (which
    ///   would wrongly trip `max_heap_size`).
    ///
    /// With the snapshot collector, `Arena` is inert and `copy_into` clones the
    /// value, preserving the same ownership boundary.
    #[inline]
    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn copy_message_home(
        &mut self,
        msg: &dreamvm_term::Term,
        token: MsgToken,
    ) -> (dreamvm_term::Term, MsgToken) {
        #[cfg(feature = "unsafe-arena")]
        let mut dest = if self.flags.message_queue_data_off_heap {
            dreamvm_term::Arena::off_heap()
        } else {
            // SAFETY: every caller immediately installs both returned values in
            // this process's inbox before this parked process can collect. The
            // inbox and live seq-trace token are part of this heap's GC root set,
            // so collection rewrites them before reclaiming the young region.
            unsafe { self.heap.young_arena() }
        };
        #[cfg(not(feature = "unsafe-arena"))]
        let mut dest = dreamvm_term::Arena::current();
        let msg = msg.copy_into(&mut dest);
        // Only a live token tuple carries a heap term: its `label` is an
        // arbitrary term (OTP 21+); when it is a heap term it lives in the
        // SENDER's arena, so it must be copied into the same `dest` as the
        // message or it would dangle once the sender GCs (the escape every
        // other cross-process term takes). The serial / flag / sender fields are
        // immediates and need no copy. The `Undefined` / `Nil` states carry no
        // term. With the snapshot collector, `copy_into` is a clone.
        let token = match token {
            MsgToken::Token(mut t) => {
                t.label = t.label.copy_into(&mut dest);
                MsgToken::Token(t)
            }
            nullary @ (MsgToken::Undefined | MsgToken::Nil) => nullary,
        };
        (msg, token)
    }

    /// Fold a drained signal's converted Exit/Down message into the inbox at
    /// the signal's own arrival slot (`index`), instead of the tail.
    ///
    /// The receive-time counterpart of [`Process::push_with_token`]: the
    /// message takes the same C4 copy path (`Process::copy_message_home`, so
    /// it is heap-independent of the producer) but lands at `index` -- the slot
    /// [`Process::take_next_queued_signal`] vacated -- so a converted message
    /// keeps its arrival position relative to surrounding messages, matching OTP
    /// `convert_to_msg`. See `docs/design/otp-surface/signal-message-arrival-ordering.md`
    /// section D.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn convert_signal_in_place_with_token(
        &mut self,
        index: usize,
        msg: dreamvm_term::Term,
        token: MsgToken,
    ) {
        let off_heap = self.message_stored_off_heap();
        let (msg, token) = self.copy_message_home(&msg, token);
        self.inbox
            .convert_signal_in_place_with_residency(index, msg, token, off_heap);
    }

    /// Pop the next high-priority signal (a direct kill) for the receive-time
    /// drain. See [`Inbox::pop_high_prio_signal`].
    pub fn pop_high_prio_signal(&mut self) -> Option<Signal> {
        self.inbox.pop_high_prio_signal()
    }

    /// Take the first arrival-ordered signal entry (with its slot index) for the
    /// receive-time drain to fold in place. See
    /// [`Inbox::take_next_queued_signal`].
    pub fn take_next_queued_signal(&mut self) -> Option<(usize, Signal)> {
        self.inbox.take_next_queued_signal()
    }

    /// Settle a non-converting drained signal's vacated slot. See
    /// [`Inbox::discard_signal_slot`].
    pub fn discard_signal_slot(&mut self, index: usize) {
        self.inbox.discard_signal_slot(index);
    }

    /// Consume the matched message at the save pointer together with its
    /// seq_trace token.
    ///
    /// This is the receive-path counterpart of [`Process::push_with_token`]:
    /// it removes the current candidate message (the first message entry at or
    /// after the inbox save pointer -- where a selective receive matched) and
    /// returns the token that rode that entry (if any).
    ///
    /// # Token rides the message entry
    ///
    /// A selective receive that skips K non-matching messages leaves the save
    /// pointer at the K-th message, so the matched message -- and its token --
    /// is `InboxEntry::Message` at that arrival slot, not the queue head. The
    /// token is folded into the entry, so consuming the message excises the
    /// token with it; there is no parallel queue to read at a separate index
    /// and no desync to guard against (the prior `mailbox_tokens` lockstep
    /// footgun is retired).
    ///
    /// # OTP semantics
    ///
    /// OTP's `remove_message` peeks the matched message at the save pointer
    /// (`msgp = erts_msgq_peek_msg(c_p)` -> `*c_p->sig_qs.save`) and reads the
    /// token from *that* message (`SEQ_TRACE_TOKEN(c_p) = ERL_MESSAGE_TOKEN(msgp)`):
    /// the token is inline on the `ERL_MESSAGE` at the save pointer, never the
    /// queue head. DREAM's `InboxEntry::Message` carries the token inline the
    /// same way.
    ///
    /// Returns `None` when there is no current message.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn consume_current_message_token(&mut self) -> Option<SeqTraceToken> {
        // Projection of the three-state token onto the historical two-state
        // shape: only an installable token tuple yields `Some`; the `Undefined`
        // and `Nil` states both project to `None` (as the pre-three-state
        // `Option::None` did). Callers that must distinguish `Nil` (reset) from
        // `Undefined` (preserve) use [`Self::consume_current_msg_token`].
        self.consume_current_msg_token().into_installable()
    }

    /// Three-state counterpart of [`Self::consume_current_message_token`]: remove
    /// the current candidate message and return its full [`MsgToken`] state so
    /// the receive path can PRESERVE (`Undefined`), RESET (`Nil`), or INSTALL
    /// (`Token`) the receiver's active token per OTP `remove_message`. Returns
    /// `Undefined` (a no-op preserve) when there is no current message.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn consume_current_msg_token(&mut self) -> MsgToken {
        self.inbox
            .consume_current_message()
            .unwrap_or(MsgToken::Undefined)
    }

    /// Reset this process's active seq_trace token to `[]` (OTP
    /// `SEQ_TRACE_TOKEN(c_p) = NIL`). DREAM represents the empty token as
    /// `None`. Applied by the receive path on a [`MsgToken::Nil`] message.
    pub fn reset_seq_trace_token(&mut self) {
        self.flags.seq_trace_token = None;
    }

    /// Clear the armed receive-after bookkeeping and return the wheel ref (if
    /// any) so the caller can cancel it in the per-scheduler timer wheel.
    ///
    /// This is the process-local half of resident-owner receive-timer
    /// cancellation: the two receive-timeout candidate/fired fields are always
    /// cleared, and `receive_timer` is taken so the caller cancels exactly the
    /// armed entry. The standalone reference backend exposes the same split via
    /// [`ProcessTable::cancel_receive_timer`](crate::ProcessTable::cancel_receive_timer).
    pub fn take_armed_receive_timer(&mut self) -> Option<DreamRef> {
        self.receive_timeout_ip = None;
        self.receive_timed_out = None;
        self.receive_timer.take()
    }

    /// Apply a received seq_trace token to this process's own token state.
    ///
    /// Called on the receive side after a token arrives in a message. This
    /// mirrors OTP's `remove_message` token-install logic:
    ///
    /// 1. The receiver's seq_trace token is replaced by the inbound token.
    /// 2. The process-local last-count is set to the token's `serial_curr`
    ///    (OTP: `c_p->seq_trace_lastcnt =
    ///    unsigned_val(SEQ_TRACE_TOKEN_SERIAL(c_p))`). The token snapshot is
    ///    not rewritten.
    /// 3. If the token's `serial_curr` exceeds the receiver's process-local
    ///    clock, that clock is advanced (OTP:
    ///    `if (c_p->seq_trace_clock < ...) c_p->seq_trace_clock = ...`).
    ///
    /// OTP: the `remove_message` instruction's token-install logic.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn apply_inbound_seq_trace_token(&mut self, token: SeqTraceToken) {
        // OTP `msg_instrs.tab:195`: the process counter, not the token's
        // LastCnt snapshot, becomes the arriving Serial.
        let arriving_serial = token.serial_curr;
        {
            let rare = self.rare_mut();
            rare.seq_trace_lastcnt = arriving_serial;

            // OTP `msg_instrs.tab:196-198`: advance the process clock only when
            // the arriving serial is newer. Keep the token itself byte-for-byte
            // as the receive event/wire snapshot.
            if arriving_serial > rare.seq_trace_clock {
                rare.seq_trace_clock = arriving_serial;
            }
        }

        self.flags.seq_trace_token = Some(token);
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod migration_tests {
    use core::convert::Infallible;

    use super::*;
    use crate::{ProcessTermContext, ResidentSignalExitOrigin, SelectedInboundDistExitReasonKind};
    use dreamvm_term::OwnedTermCohort;

    fn publish_signal_recipe(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        recipe: ResidentSignalPublicationRecipe,
    ) {
        let placeholder = heap.with_term_scope(|scope| scope.nil());
        let prepared = process
            .prepare_resident_signal_publication(placeholder, recipe)
            .expect("the fresh inbox reserves the exact signal shape");
        let prevalidated = process
            .inbox
            .prevalidate_resident_signal_publication(prepared)
            .expect("the unchanged fresh inbox validates its reservation");
        let atoms = dreamvm_atom_table::AtomTable::default();
        let postcommit = heap.with_term_scope(|mut scope| {
            prevalidated
                .install_for_scheduler_terminal(&mut scope, lease, &atoms, |_admission| {
                    Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0))
                })
                .expect("the empty destination inventory installs the signal")
        });
        assert!(
            !process
                .prepare_scheduler_resident_inbox_postcommit(postcommit)
                .publish()
        );
    }

    fn process_admission() -> (
        ProcessAdmission,
        SchedulerTermLease,
        dreamvm_term::TermDomainOwner,
        dreamvm_term::VmIdentityRuntimeOwner,
    ) {
        let domain = VmIdentityDomain::new();
        let runtime_owner = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let (term_owner, lease) = runtime_owner
            .claim_term_domain_owner()
            .expect("a fresh runtime owner claims one term domain");
        let pid = domain
            .mint_pid(1, 0)
            .expect("the fixture pid belongs to the process VM");
        let admission = Process::new_in_term_domain(domain, pid, SpawnOpts::default(), &lease)
            .expect("the matching scheduler lease admits one process");
        (admission, lease, term_owner, runtime_owner)
    }

    #[test]
    fn signal_fold_retry_keeps_the_source_rooted_while_direct_kill_preempts() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let from = process.pid.clone();
        let reason = dreamvm_term::execution_word_proof()
            .small(73)
            .expect("one abnormal reason word");
        process.push_signal(Signal::Exit {
            from: from.clone(),
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Abnormal(ResidentSignalRoot::unpublished(reason)),
            link_exit: true,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        let ResidentSignalFoldAdmission::Accepted(request) =
            process.admit_next_resident_signal_fold()
        else {
            panic!("the front abnormal exit is admitted into the owner fold")
        };
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::ResidentSignalFold),
            1
        );

        process.push_signal(Signal::Exit {
            from,
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        assert_eq!(
            process.admit_next_resident_signal_fold(),
            ResidentSignalFoldAdmission::Retry,
            "direct kill preempts without withdrawing the ordinary marker"
        );
        assert!(matches!(
            process.pop_high_prio_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                link_exit: false,
                ..
            })
        ));
        assert!(process.cancel_resident_signal_fold(request));
        assert!(matches!(
            process.next_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Abnormal(_),
                ..
            })
        ));
    }

    #[test]
    fn signal_fold_publication_retires_the_marker_and_keeps_later_signal_order() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let from = process.pid.clone();
        let reason = dreamvm_term::execution_word_proof()
            .small(81)
            .expect("one abnormal reason word");
        process.push_signal(Signal::Exit {
            from: from.clone(),
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Abnormal(ResidentSignalRoot::unpublished(reason)),
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        process.push_signal(Signal::Link { from: from.clone() });
        let ResidentSignalFoldAdmission::Accepted(request) =
            process.admit_next_resident_signal_fold()
        else {
            panic!("the front abnormal exit is admitted into the owner fold")
        };
        let reservation = process
            .reserve_resident_signal_fold_publication(request, false, None)
            .expect("one exact ordinary publication reservation");
        let message = dreamvm_term::execution_word_proof()
            .small(99)
            .expect("one built message word");
        process.publish_resident_signal_fold(request, reservation, message);

        let counts = process.execution_root_counts();
        assert_eq!(counts.get(ProcessExecutionRootKind::ResidentSignalFold), 0);
        assert_eq!(counts.get(ProcessExecutionRootKind::InboxMessage), 1);
        assert!(matches!(process.next_signal(), Some(Signal::Link { from: peer }) if peer == from));
    }

    #[test]
    fn signal_fold_retains_validated_distribution_origin_separately_from_local_sources() {
        let mut fixture = process_admission();
        let (admission, lease, _, _) = &mut fixture;
        let external = Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("peer@origin.test"),
            47,
            0,
            1,
        ));

        let qualified = ResidentSignalPublicationRecipe::selected_inbound_dist_exit(
            external.clone(),
            SelectedInboundDistExitReasonKind::Abnormal,
            vec![OwnedTerm::portable_atom(erly_symbols::Atom::known(
                "noconnection",
            ))],
            None,
            true,
        )
        .expect("validated ingress binds one exact external exit");
        publish_signal_recipe(
            &mut admission.process,
            &mut admission.heap,
            lease,
            qualified,
        );
        let ResidentSignalFoldAdmission::Accepted(request) =
            admission.process.admit_next_resident_signal_fold()
        else {
            panic!("the qualified external exit enters the owner fold")
        };
        assert!(matches!(
            admission.process.resident_signal_fold_snapshot(request),
            Ok(ResidentSignalFoldSnapshot::Exit {
                from,
                origin: ResidentSignalExitOrigin::ValidatedInboundDistribution,
                link_exit: true,
                ..
            }) if from == external
        ));
        let _ = admission
            .process
            .take_discarded_resident_signal_fold(request)
            .expect("the fixture retires its qualified fold");

        let unqualified = ResidentSignalPublicationRecipe::selected_local_exit(
            external.clone(),
            SelectedInboundDistExitReasonKind::Abnormal,
            vec![OwnedTerm::portable_atom(erly_symbols::Atom::known(
                "noconnection",
            ))],
            None,
            true,
        )
        .expect("the local producer binds the same scalar source shape");
        publish_signal_recipe(
            &mut admission.process,
            &mut admission.heap,
            lease,
            unqualified,
        );
        let ResidentSignalFoldAdmission::Accepted(request) =
            admission.process.admit_next_resident_signal_fold()
        else {
            panic!("the unqualified external-shaped exit enters the owner fold")
        };
        assert!(matches!(
            admission.process.resident_signal_fold_snapshot(request),
            Ok(ResidentSignalFoldSnapshot::Exit {
                from,
                origin: ResidentSignalExitOrigin::LocalSource,
                link_exit: true,
                ..
            }) if from == external
        ));
    }

    #[test]
    fn bounded_send_detach_slot_is_generation_bound_and_cancelled_exactly() {
        let mut fixture = process_admission();
        let (admission, lease, _, _) = &mut fixture;
        let request = admission
            .process
            .prepare_resident_send_source_detach_slot()
            .expect("the fresh process reserves one detach generation");
        let source = OwnedTerm::portable_small(47).expect("one small integer is portable");
        let detach = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .start_owned_resident_send_source_detach(
                    &admission.process,
                    lease,
                    source,
                    0,
                    crate::ResidentSendSeqTraceEffect::AdvanceAndEmit,
                )
                .expect("a tokenless owned payload needs no resident roots")
        });
        assert_eq!(detach.root_count(), 0);
        admission
            .process
            .install_resident_send_source_detach(request, detach);
        assert!(
            admission
                .process
                .resident_send_source_detach_installed(request)
        );
        assert!(
            admission
                .process
                .prepare_resident_send_source_detach_slot()
                .is_err()
        );

        assert!(
            admission
                .process
                .cancel_resident_send_source_detach(request)
        );
        assert!(
            !admission
                .process
                .resident_send_source_detach_installed(request)
        );
        assert!(
            !admission
                .process
                .cancel_resident_send_source_detach(request)
        );
        let next = admission
            .process
            .prepare_resident_send_source_detach_slot()
            .expect("the retired slot mints a later generation");
        assert_ne!(request, next);
    }

    #[test]
    fn selected_port_monitor_origin_is_prepared_then_withdrawn_exactly() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let domain = process.identity_domain.clone();
        let monitor_ref = domain
            .mint_ref([43, 0, 0])
            .expect("valid selected monitor ref");
        let port = domain.mint_port(47).expect("valid selected monitor port");
        let name = AtomIndex::pack(erly_symbols::Atom::known("selected_port"), 0, 0);

        process
            .prepare_port_monitor_origin(monitor_ref.clone())
            .expect("origin reservation")
            .expect("local monitor ref")
            .commit(PortMonitorOut {
                port: port.clone(),
                name: Some(name.clone()),
            });

        assert_eq!(
            process.selected_port_monitor_origin(&monitor_ref),
            Some(PortMonitorOut {
                port: port.clone(),
                name: Some(name.clone()),
            })
        );
        assert_eq!(
            process.take_selected_port_monitor_origin(&monitor_ref),
            Some(PortMonitorOut {
                port,
                name: Some(name),
            })
        );
        assert_eq!(process.selected_port_monitor_origin(&monitor_ref), None);
        assert_eq!(
            process.take_selected_port_monitor_origin(&monitor_ref),
            None
        );
    }

    #[test]
    fn selected_process_demonitor_terminal_retires_origin_overlays_once() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let domain = process.identity_domain.clone();
        let monitor_ref = domain
            .mint_ref([47, 0, 0])
            .expect("valid selected monitor ref");
        let target = domain
            .mint_pid(19, 0)
            .expect("the monitor target belongs to the process VM");
        process.commit_selected_process_monitor_origin(monitor_ref.clone(), target);
        process
            .rare_mut()
            .priority_monitors_out
            .insert(monitor_ref.clone());
        process
            .rare_mut()
            .alias_monitors_out
            .insert(monitor_ref.clone(), AliasMonitorMode::Demonitor);

        assert!(process.commit_selected_process_demonitor_origin(&monitor_ref, false));
        let rare = process
            .rare_opt()
            .expect("the monitor state remains materialised");
        assert!(!rare.monitors_out.contains_key(&monitor_ref));
        assert!(!rare.priority_monitors_out.contains(&monitor_ref));
        assert!(!rare.alias_monitors_out.contains_key(&monitor_ref));
        assert!(!process.commit_selected_process_demonitor_origin(&monitor_ref, false));
    }

    #[test]
    fn selected_monitor_target_allocation_failure_preserves_the_exact_signal() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let domain = process.identity_domain.clone();
        let monitor_ref = domain
            .mint_ref([47, 0, 0])
            .expect("valid selected monitor ref");
        let observer = domain
            .mint_pid(2, 0)
            .expect("the observer belongs to the process VM");
        process.push_signal(Signal::Monitor {
            ref_id: monitor_ref.clone(),
            by: observer.clone(),
            registered_name: None,
        });

        ProcessRareStateBox::reject_next_allocation_for_test();
        assert!(
            process
                .try_reserve_selected_process_monitor_target(false)
                .is_err(),
            "cold target-state refusal must remain a retry boundary"
        );
        assert!(process.rare_opt().is_none());
        assert_eq!(
            process.next_signal_selected_monitor_has_registered_name(),
            Some(false),
            "reservation refusal must preserve the exact queued signal"
        );

        process
            .try_reserve_selected_process_monitor_target(false)
            .expect("the retry reserves target monitor storage");
        let Signal::Monitor {
            ref_id,
            by,
            registered_name,
        } = process
            .next_signal()
            .expect("the exact signal remains installed")
        else {
            unreachable!("the immutable probe retains the exact signal variant")
        };
        assert_eq!(ref_id, monitor_ref);
        assert_eq!(by, observer);
        assert_eq!(registered_name, None);
        process.record_incoming_monitor(ref_id.clone(), by.clone(), registered_name);

        let rare = process
            .rare_opt()
            .expect("successful reservation materialises target state");
        assert_eq!(rare.monitors_in.get(&ref_id), Some(&by));
        assert_eq!(rare.name_monitors_in.get(&ref_id), None);
    }

    #[test]
    fn selected_link_reservation_and_unlink_id_remain_unpublished_until_commit() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let target = process
            .identity_domain
            .mint_pid(61, 0)
            .expect("the selected link target belongs to the process VM");

        ProcessRareStateBox::reject_next_allocation_for_test();
        assert!(process.try_reserve_selected_process_link().is_err());
        assert_eq!(process.selected_process_link_state(&target), (false, false));

        process
            .try_reserve_selected_process_link()
            .expect("the retry reserves one exact link slot");
        assert_eq!(process.selected_process_link_state(&target), (false, false));
        process.commit_selected_process_link(target.clone());
        assert_eq!(process.selected_process_link_state(&target), (true, false));

        process
            .try_reserve_selected_process_unlink()
            .expect("the unlink correlation slot is preallocated");
        let id = process.next_unlink_id();
        process.commit_selected_process_unlink(target.clone(), id);
        assert_eq!(process.selected_process_link_state(&target), (true, true));
        assert!(!process.take_selected_process_unlink(&target, id + 1));
        assert_eq!(process.selected_process_link_state(&target), (true, true));
        assert!(process.take_selected_process_unlink(&target, id));
        assert_eq!(process.selected_process_link_state(&target), (true, false));
        assert!(process.take_selected_process_link(&target));
        assert_eq!(process.selected_process_link_state(&target), (false, false));
    }

    #[test]
    fn selected_registered_name_monitor_reserves_both_target_maps() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let domain = process.identity_domain.clone();
        let monitor_ref = domain
            .mint_ref([53, 0, 0])
            .expect("valid selected monitor ref");
        let observer = domain
            .mint_pid(3, 0)
            .expect("the observer belongs to the process VM");
        let name = AtomIndex::pack(erly_symbols::Atom::known("selected_server"), 0, 0);
        process.push_signal(Signal::Monitor {
            ref_id: monitor_ref.clone(),
            by: observer.clone(),
            registered_name: Some(name.clone()),
        });

        assert_eq!(
            process.next_signal_selected_monitor_has_registered_name(),
            Some(true)
        );
        process
            .try_reserve_selected_process_monitor_target(true)
            .expect("both target maps reserve before the signal leaves its slot");
        let Signal::Monitor {
            ref_id,
            by,
            registered_name,
        } = process
            .next_signal()
            .expect("the exact monitor signal is next")
        else {
            unreachable!("the immutable probe retains the exact signal variant")
        };
        process.record_incoming_monitor(ref_id.clone(), by.clone(), registered_name);

        let rare = process
            .rare_opt()
            .expect("successful reservation materialises target state");
        assert_eq!(rare.monitors_in.get(&ref_id), Some(&by));
        assert_eq!(rare.name_monitors_in.get(&ref_id), Some(&name));
    }

    #[test]
    fn selected_monitor_probe_never_skips_an_older_signal() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let domain = process.identity_domain.clone();
        let older_ref = domain
            .mint_ref([59, 0, 0])
            .expect("valid selected demonitor ref");
        let monitor_ref = domain
            .mint_ref([61, 0, 0])
            .expect("valid selected monitor ref");
        let observer = domain
            .mint_pid(4, 0)
            .expect("the observer belongs to the process VM");
        process.push_signal(Signal::Demonitor { ref_id: older_ref });
        process.push_signal(Signal::Monitor {
            ref_id: monitor_ref,
            by: observer,
            registered_name: None,
        });

        assert_eq!(
            process.next_signal_selected_monitor_has_registered_name(),
            None,
            "a later monitor cannot be preflighted across an older signal"
        );
        assert!(matches!(
            process.next_signal(),
            Some(Signal::Demonitor { .. })
        ));
        assert_eq!(
            process.next_signal_selected_monitor_has_registered_name(),
            Some(false)
        );
    }

    #[test]
    fn process_admission_rejects_a_scheduler_lease_from_another_vm() {
        let process_vm = VmIdentityDomain::new();
        let lease_vm = VmIdentityDomain::new();
        let runtime_owner = dreamvm_term::VmIdentityRuntimeOwner::new(lease_vm);
        let (_term_owner, foreign_lease) = runtime_owner
            .claim_term_domain_owner()
            .expect("a fresh runtime owner claims one term domain");
        let pid = process_vm
            .mint_pid(1, 0)
            .expect("the fixture pid belongs to the process VM");

        let result =
            Process::new_in_term_domain(process_vm, pid, SpawnOpts::default(), &foreign_lease);
        assert!(matches!(
            result,
            Err(RegionSetOwnerBuildRejection::VmDomainMismatch)
        ));
    }

    #[test]
    fn selected_introspect_status_maps_saved_parked_holders_to_otp_values() {
        for status in [
            ProcessStatus::Waiting,
            ProcessStatus::TrapWaiting,
            ProcessStatus::Hibernated,
        ] {
            assert!(matches!(
                SelectedProcessInfoStatus::from_process_status(&status),
                SelectedProcessInfoStatus::Waiting
            ));
        }
        assert!(matches!(
            SelectedProcessInfoStatus::from_process_status(&ProcessStatus::Suspended),
            SelectedProcessInfoStatus::Suspended
        ));
        assert!(matches!(
            SelectedProcessInfoStatus::from_process_status(&ProcessStatus::Running),
            SelectedProcessInfoStatus::Running
        ));
    }

    #[test]
    fn selected_introspect_admission_keeps_the_first_request_position_status() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        assert!(process.rare_opt().is_none());
        process.status = ProcessStatus::TrapWaiting;
        process.prepare_selected_introspect_admission_status();
        assert_eq!(
            process
                .rare_opt()
                .and_then(|rare| rare.selected_introspect_admission_status.clone()),
            Some(ProcessStatus::TrapWaiting)
        );

        process.status = ProcessStatus::Waiting;
        process.prepare_selected_introspect_admission_status();
        assert_eq!(
            process
                .rare_opt()
                .and_then(|rare| rare.selected_introspect_admission_status.clone()),
            Some(ProcessStatus::TrapWaiting),
            "a retry must not replace the exact request-position holder"
        );
        assert_eq!(
            process.execution_root_counts().total(),
            0,
            "the armed status is a classified rootless scalar"
        );
    }

    #[test]
    fn process_execution_root_counts_and_visitor_share_one_role_census() {
        let mut fixture = process_admission();
        let proof = dreamvm_term::execution_word_proof();
        let process = fixture.0.process_mut();
        let rare = process.rare_mut();
        rare.pending_pdict_writes.push((
            proof.small(12).expect("small key"),
            proof.small(13).expect("small value"),
        ));
        rare.io_opts.insert(
            AtomIndex::pack(erly_symbols::Atom::known("encoding"), 0, 0),
            proof.small(14).expect("small option"),
        );

        let counts = process.execution_root_counts();
        assert_eq!(counts.get(ProcessExecutionRootKind::InboxMessage), 0);
        assert_eq!(
            counts.get(ProcessExecutionRootKind::PendingProcessDictionaryKey),
            1
        );
        assert_eq!(
            counts.get(ProcessExecutionRootKind::PendingProcessDictionaryValue),
            1
        );
        assert_eq!(counts.get(ProcessExecutionRootKind::IoOption), 1);
        assert_eq!(counts.total(), 3);

        let mut roles = Vec::new();
        let authority = process.visit_execution_roots_mut(|kind, _slot| roles.push(kind));
        authority.retain_selected();
        assert_eq!(
            roles,
            vec![
                ProcessExecutionRootKind::PendingProcessDictionaryKey,
                ProcessExecutionRootKind::PendingProcessDictionaryValue,
                ProcessExecutionRootKind::IoOption,
            ]
        );
    }

    #[test]
    fn pending_abnormal_owner_exit_reason_is_counted_visited_and_withdrawn_once() {
        let mut fixture = process_admission();
        let reason_word = dreamvm_term::execution_word_proof()
            .small(73)
            .expect("the fixture reason is an exact scalar word");
        let process = fixture.0.process_mut();
        process.restore_claimed_owner_exit_reason(ExitReason::Abnormal(
            ResidentSignalRoot::unpublished(reason_word),
        ));

        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::PendingOwnerExitReason),
            1
        );
        let mut observed = Vec::new();
        let authority = process.visit_execution_roots_mut(|kind, word| {
            if kind == ProcessExecutionRootKind::PendingOwnerExitReason {
                observed.push(*word);
            }
        });
        authority.retain_selected();
        assert_eq!(observed, vec![reason_word]);

        assert!(matches!(
            process.take_pending_owner_exit_reason(),
            ExitReason::Abnormal(_)
        ));
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::PendingOwnerExitReason),
            0
        );
    }

    #[test]
    fn pending_system_task_snapshots_retain_order_and_clear_exact_roots() {
        let mut fixture = process_admission();
        let domain = fixture.0.process().identity_domain.clone();
        let gc_requester = domain.mint_pid(2, 0).expect("GC requester");
        let code_requester = domain.mint_pid(3, 0).expect("code requester");
        let proof = dreamvm_term::execution_word_proof();
        let gc_id = proof.small(41).expect("GC request identifier");
        let code_id = proof.small(42).expect("code request identifier");
        let process = fixture.0.process_mut();
        process.push_pending_system_gc(PendingSystemGc {
            requester: gc_requester.clone(),
            request_id: ResidentSignalRoot::unpublished(gc_id),
        });
        process.push_pending_system_code_check(PendingSystemCodeCheck {
            requester: code_requester.clone(),
            request_id: ResidentSignalRoot::unpublished(code_id),
            module: AtomIndex::pack(erly_symbols::Atom::known("fixture"), 0, 0),
        });

        let gc = process
            .prepare_selected_pending_system_gc()
            .expect("one GC snapshot");
        let code = process
            .prepare_selected_pending_system_code_checks()
            .expect("one code snapshot");
        assert_eq!(gc[0].request_id, gc_id);
        assert_eq!(gc[0].requester, gc_requester);
        assert!(matches!(
            gc[0].kind,
            crate::SystemTaskKind::GarbageCollect { .. }
        ));
        assert_eq!(code[0].request_id, code_id);
        assert_eq!(code[0].requester, code_requester);
        assert!(matches!(
            code[0].kind,
            crate::SystemTaskKind::CheckProcessCode { .. }
        ));
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::PendingSystemGcRequestId),
            1
        );
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId),
            1
        );

        process.commit_selected_pending_system_gc(&gc);
        process.commit_selected_pending_system_code_checks(&code);
        assert!(!process.has_pending_system_gc());
        assert!(!process.has_pending_system_code_checks());
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::PendingSystemGcRequestId),
            0
        );
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId),
            0
        );
    }

    #[test]
    fn one_root_exit_install_keeps_its_exact_process_category() {
        let fixture = process_admission();
        let (admission, lease, _term_owner, _runtime_owner) = fixture;
        let (mut process, mut heap) = admission.into_parts();
        let roots = OwnedTermCohort::new(vec![OwnedTerm::portable_small(21).unwrap()])
            .expect("one portable reason is one owned cohort");
        let recipe = ResidentSignalPublicationRecipe::abnormal_exit(
            process.pid.clone(),
            roots,
            None,
            true,
            false,
            false,
        )
        .expect("an abnormal untraced exit owns one reason");
        publish_signal_recipe(&mut process, &mut heap, &lease, recipe);

        let counts = process.execution_root_counts();
        assert_eq!(
            counts.get(ProcessExecutionRootKind::InboxSignalExitReason),
            1
        );
        assert_eq!(counts.total(), 1);
        let mut roles = Vec::new();
        process.visit_execution_roots_mut(|kind, _| roles.push(kind));
        assert_eq!(roles, vec![ProcessExecutionRootKind::InboxSignalExitReason]);
    }

    #[test]
    fn two_root_alias_install_keeps_payload_then_trace_categories() {
        let fixture = process_admission();
        let (admission, lease, _term_owner, _runtime_owner) = fixture;
        let (mut process, mut heap) = admission.into_parts();
        let proof = dreamvm_term::execution_word_proof();
        let metadata =
            ResidentSeqTraceToken::fixture(proof.small(99).expect("fixture trace label"), 7, 8)
                .metadata;
        let roots = OwnedTermCohort::new(vec![
            OwnedTerm::portable_small(31).unwrap(),
            OwnedTerm::portable_small(32).unwrap(),
        ])
        .expect("payload and trace label share one cohort");
        let alias = process
            .identity_domain
            .mint_ref([1, 2, 3])
            .expect("the fixture VM mints one alias identity");
        let recipe = ResidentSignalPublicationRecipe::alias_message(
            alias,
            roots,
            crate::inbox::ResidentStagedSeqTrace::Live(metadata),
            false,
        )
        .expect("a live-token alias owns payload then trace label");
        publish_signal_recipe(&mut process, &mut heap, &lease, recipe);

        let counts = process.execution_root_counts();
        assert_eq!(
            counts.get(ProcessExecutionRootKind::InboxSignalAliasMessage),
            1
        );
        assert_eq!(
            counts.get(ProcessExecutionRootKind::InboxSignalAliasSeqTraceLabel),
            1
        );
        assert_eq!(counts.total(), 2);
        let mut roles = Vec::new();
        process.visit_execution_roots_mut(|kind, _| roles.push(kind));
        assert_eq!(
            roles,
            vec![
                ProcessExecutionRootKind::InboxSignalAliasMessage,
                ProcessExecutionRootKind::InboxSignalAliasSeqTraceLabel,
            ]
        );
    }

    #[test]
    fn rejected_resident_message_detach_preserves_seq_trace_token_and_counters() {
        let mut fixture = process_admission();
        let proof = dreamvm_term::execution_word_proof();
        let process = fixture.0.process_mut();
        process.flags.seq_trace_token = Some(ResidentSeqTraceToken::fixture(
            proof.small(17).expect("small label"),
            7,
            11,
        ));
        {
            let rare = process.rare_mut();
            rare.seq_trace_clock = 20;
            rare.seq_trace_lastcnt = 5;
        }

        let result = process.with_prepared_resident_seq_trace_for_send(|token| {
            assert_eq!(
                token
                    .expect("the prepared detach observes the active token")
                    .serial_pair(),
                (5, 21),
                "the unpublished token carries the next sender snapshot"
            );
            Err::<(), _>("injected detach rejection")
        });

        assert_eq!(result, Err("injected detach rejection"));
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("rejection retains the installed token")
                .serial_pair(),
            (7, 11),
            "rejection must not publish the prepared token"
        );
        let rare = process
            .rare_opt()
            .expect("the preexisting counter owner remains present");
        assert_eq!(rare.seq_trace_clock, 20);
        assert_eq!(rare.seq_trace_lastcnt, 5);
    }

    #[test]
    fn no_delivery_send_detach_neither_advances_nor_emits_seq_trace() {
        let mut fixture = process_admission();
        let proof = dreamvm_term::execution_word_proof();
        let (admission, lease, _, _) = &mut fixture;
        admission.process.flags.seq_trace_token = Some(ResidentSeqTraceToken::fixture(
            proof.small(29).expect("small label"),
            7,
            11,
        ));
        {
            let rare = admission.process.rare_mut();
            rare.seq_trace_clock = 20;
            rare.seq_trace_lastcnt = 5;
        }
        let source = OwnedTerm::portable_small(47).expect("one portable payload");
        let session = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .start_owned_resident_send_source_detach(
                    &admission.process,
                    lease,
                    source,
                    0,
                    crate::ResidentSendSeqTraceEffect::SuppressBeforeDelivery,
                )
                .expect("a no-delivery send prepares no token roles")
        });
        assert_eq!(session.root_count(), 0);
        let sources = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .finish_exact_resident_send_source_detach(&mut admission.process, lease, session)
                .expect("a rootless no-delivery source finishes")
        });
        assert!(sources.seq_trace_event.is_none());
        assert!(sources.authored_trace_targets.is_empty());
        assert!(sources.ordinary_trace_messages.is_empty());
        assert_eq!(
            admission
                .process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("the no-delivery send retains its token")
                .serial_pair(),
            (7, 11)
        );
        let rare = admission
            .process
            .rare_opt()
            .expect("counters remain present");
        assert_eq!(rare.seq_trace_clock, 20);
        assert_eq!(rare.seq_trace_lastcnt, 5);
    }

    #[test]
    fn receiver_dropped_alias_effect_still_advances_and_emits_seq_trace() {
        let mut fixture = process_admission();
        let proof = dreamvm_term::execution_word_proof();
        let (admission, lease, _, _) = &mut fixture;
        admission.process.flags.seq_trace_token = Some(ResidentSeqTraceToken::fixture(
            proof.small(29).expect("small label"),
            7,
            11,
        ));
        {
            let rare = admission.process.rare_mut();
            rare.seq_trace_clock = 20;
            rare.seq_trace_lastcnt = 5;
        }
        let source = OwnedTerm::portable_small(47).expect("one portable payload");
        let mut session = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .start_owned_resident_send_source_detach(
                    &admission.process,
                    lease,
                    source,
                    0,
                    crate::ResidentSendSeqTraceEffect::AdvanceAndEmit,
                )
                .expect("an alias-attempt effect prepares both label roles")
        });
        for _ in 0..16 {
            let progress = admission.heap.with_term_scope(|mut scope| {
                ProcessTermContext::new(&mut scope)
                    .advance_exact_resident_send_source_detach(lease, &mut session)
                    .expect("portable label roles advance")
            });
            match progress {
                crate::ResidentSendSourceDetachProgress::Ready { .. } => break,
                crate::ResidentSendSourceDetachProgress::Pending { .. }
                | crate::ResidentSendSourceDetachProgress::NeedEntryAllocation { .. } => continue,
                crate::ResidentSendSourceDetachProgress::NeedCapacity { .. }
                | crate::ResidentSendSourceDetachProgress::NeedResidentSemanticRoot { .. } => {
                    panic!("portable label roles need no semantic allocation")
                }
            }
        }
        let sources = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .finish_exact_resident_send_source_detach(&mut admission.process, lease, session)
                .expect("the alias-attempt source finishes")
        });
        let (payload, ordinary, seq, authored_targets) = sources.into_parts();
        let (_, delivery_token) = payload.into_owned_parts();
        assert!(delivery_token.is_some());
        assert!(ordinary.is_empty());
        assert!(seq.is_some());
        assert!(authored_targets.is_empty());
        let rare = admission
            .process
            .rare_opt()
            .expect("the advancing effect retains its counters");
        assert_eq!(rare.seq_trace_clock, 21);
        assert_eq!(rare.seq_trace_lastcnt, 5);
    }

    #[test]
    fn invalid_send_target_detaches_as_one_named_authored_source() {
        let mut fixture = process_admission();
        let proof = dreamvm_term::execution_word_proof();
        let message = proof.small(41).expect("one resident message word");
        let target = proof.small(99).expect("one resident target word");
        let (admission, lease, _, _) = &mut fixture;
        let mut session = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .start_exact_resident_send_source_detach(
                    &admission.process,
                    lease,
                    message,
                    2,
                    crate::ResidentSendSeqTraceEffect::SuppressBeforeDelivery,
                    Some(crate::ResidentSendAuthoredTargetSource::from_inventoried_word(target)),
                )
                .expect("the inventoried target joins the bounded detach")
        });
        for _ in 0..16 {
            let progress = admission.heap.with_term_scope(|mut scope| {
                ProcessTermContext::new(&mut scope)
                    .advance_exact_resident_send_source_detach(lease, &mut session)
                    .expect("portable immediate roles advance")
            });
            match progress {
                crate::ResidentSendSourceDetachProgress::Ready { .. } => break,
                crate::ResidentSendSourceDetachProgress::Pending { .. }
                | crate::ResidentSendSourceDetachProgress::NeedEntryAllocation { .. } => continue,
                crate::ResidentSendSourceDetachProgress::NeedCapacity { .. }
                | crate::ResidentSendSourceDetachProgress::NeedResidentSemanticRoot { .. } => {
                    panic!("portable immediate roles need no semantic allocation")
                }
            }
        }
        let sources = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .finish_exact_resident_send_source_detach(&mut admission.process, lease, session)
                .expect("the ready detach finishes exactly once")
        });
        let (payload, ordinary, seq, authored_targets) = sources.into_parts();
        let (payload, delivery_token) = payload.into_owned_parts();
        assert_eq!(payload.as_portable_small(), Some(41));
        assert!(delivery_token.is_none());
        assert_eq!(ordinary.len(), 2);
        assert!(
            ordinary
                .iter()
                .all(|message| message.as_portable_small() == Some(41))
        );
        assert!(seq.is_none());
        assert_eq!(authored_targets.len(), ordinary.len());
        assert!(
            authored_targets
                .iter()
                .all(|target| target.as_portable_small() == Some(99))
        );
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use crate::pid_gen::PidGenerator;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn external_autoload_pending_counts_and_visits_fun_then_arguments() {
        let mut pending = PendingApplyFun {
            continuation: dreamvm_error::ApplyFunContinuation::MapsUpdateWith3 {
                pairs: vec![(Term::int(1), Term::int(2))],
                key: Term::int(3),
                idx: 0,
            },
            execution: dreamvm_error::ApplyFunExecution::ExternalAutoloadPending {
                target_module: AtomIndex::pack(erly_symbols::Atom::known("rooted_external"), 1, 0),
                fun_term: Term::int(41),
                args: vec![Term::int(42), Term::int(43)],
            },
            resume_ip: 7,
            omit_raise_site_frame: true,
        };
        assert_eq!(pending.term_root_count(), 6);
        let mut roots = Vec::new();
        pending.visit_term_roots_mut(|root| {
            roots.push(root.as_int().expect("fixture roots are small integers"));
        });
        assert_eq!(roots.len(), pending.term_root_count());
        assert_eq!(&roots[roots.len() - 3..], &[41, 42, 43]);
        assert!(pending.omit_raise_site_frame);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn external_mfa_pending_counts_and_visits_fun_then_ordered_arguments() {
        let mut pending = PendingApplyFun {
            continuation: dreamvm_error::ApplyFunContinuation::MapsUpdateWith3 {
                pairs: vec![(Term::int(1), Term::int(2))],
                key: Term::int(3),
                idx: 0,
            },
            execution: dreamvm_error::ApplyFunExecution::ExternalMfaPending {
                module: AtomIndex::pack(erly_symbols::Atom::known("rooted_external"), 1, 0),
                function: AtomIndex::pack(erly_symbols::Atom::known("callback"), 2, 0),
                fun_term: Term::int(41),
                args: vec![Term::int(42), Term::int(43)],
            },
            resume_ip: 7,
            omit_raise_site_frame: true,
        };
        assert_eq!(pending.term_root_count(), 6);
        let mut roots = Vec::new();
        pending.visit_term_roots_mut(|root| {
            roots.push(root.as_int().expect("fixture roots are small integers"));
        });
        assert_eq!(roots.len(), pending.term_root_count());
        assert_eq!(&roots[roots.len() - 3..], &[41, 42, 43]);
    }

    #[test]
    fn ref_registry_separates_exact_visible_external_from_local_authority() {
        let domain = VmIdentityDomain::new();
        let local = domain.mint_ref([17, 0, 0]).expect("valid local ref");
        let exact_visible_external = DreamRef::external(local.to_erly());
        let mut registry = RefRegistryMap::new(domain);
        registry.insert(local.clone(), 1_u8);

        assert_eq!(registry.get(&local), Some(&1));
        assert_eq!(registry.get(&exact_visible_external), None);
    }

    #[test]
    fn ref_registry_matches_equivalent_external_monitor_refs() {
        let domain = VmIdentityDomain::new();
        let canonical =
            erly_symbols::Ref::new(erly_symbols::Atom::known("peer@localhost"), 3, &[19, 0, 0])
                .expect("valid external ref");
        let first = DreamRef::external(canonical.clone());
        let equivalent = DreamRef::external(canonical);
        let mut registry = RefRegistryMap::new(domain);
        registry.insert(first, 2_u8);

        assert_eq!(registry.get(&equivalent), Some(&2));
    }

    fn make_pid() -> Pid {
        let pid = PidGenerator::new().next();
        test_identity_domain()
            .mint_pid(pid.id, pid.serial)
            .expect("generated local pid is valid")
    }

    fn test_identity_domain() -> &'static VmIdentityDomain {
        use std::sync::OnceLock;
        static DOMAIN: OnceLock<VmIdentityDomain> = OnceLock::new();
        DOMAIN.get_or_init(VmIdentityDomain::new)
    }

    fn make_process(opts: SpawnOpts) -> Process {
        Process::new(test_identity_domain().clone(), make_pid(), opts)
    }

    fn make_process_with_defaults(opts: SpawnOpts, defaults: &SpawnDefaults) -> Process {
        Process::new_with_defaults(test_identity_domain().clone(), make_pid(), opts, defaults)
    }

    /// A spawn intent outlives the spawning process's scheduler slot. Its
    /// payload therefore cannot retain a pointer into that process's young
    /// region, even for the bad-arity child-exit path.
    #[cfg(feature = "unsafe-arena")]
    #[test]
    #[allow(unsafe_code)]
    fn bad_arity_spawn_intent_payload_is_heap_independent() {
        let mut source_heap = ProcessHeap::new();
        let _installed = unsafe { source_heap.install_arena() };
        let parent_term = Term::cons(Term::int(1), Term::nil());
        assert!(parent_term.first_arena_resident().is_some());

        let intent = SpawnIntent::bad_arity_fun(&parent_term);
        let SpawnIntent::BadArityFun { closure } = intent else {
            unreachable!("constructed bad-arity intent")
        };
        closure
            .as_term()
            .debug_assert_off_heap("bad-arity spawn intent");
    }

    #[cfg(all(feature = "unsafe-arena", not(feature = "term-heap-kernel-migration")))]
    #[test]
    #[allow(unsafe_code)]
    fn external_mfa_pending_detaches_every_owned_callback_root() {
        let mut source_heap = ProcessHeap::new();
        let _installed = unsafe { source_heap.install_arena() };
        let fun_term = Term::cons(Term::int(1), Term::nil());
        let argument = Term::cons(Term::int(2), Term::nil());
        assert!(fun_term.first_arena_resident().is_some());
        assert!(argument.first_arena_resident().is_some());
        let mut execution = dreamvm_error::ApplyFunExecution::ExternalMfaPending {
            module: AtomIndex::pack(erly_symbols::Atom::known("rooted_external"), 1, 0),
            function: AtomIndex::pack(erly_symbols::Atom::known("callback"), 2, 0),
            fun_term,
            args: vec![argument],
        };

        execution.detach_off_heap();

        let dreamvm_error::ApplyFunExecution::ExternalMfaPending { fun_term, args, .. } = execution
        else {
            unreachable!("fixture constructs the exact carrier")
        };
        fun_term.debug_assert_off_heap("external MFA fun root");
        args[0].debug_assert_off_heap("external MFA argument root");
    }

    #[test]
    fn seq_trace_sends_advance_clock_without_moving_lastcnt() {
        let mut process = make_process(SpawnOpts::default());
        process.flags.seq_trace_token = Some(SeqTraceToken::default());
        assert_eq!(process.set_seq_trace_serial(7, 11), (0, 0));

        for expected_serial in 12..=14 {
            let snapshot = process
                .advance_seq_trace_for_send()
                .expect("active token produces a snapshot");
            assert_eq!(snapshot.serial_prev, 7, "send preserves LastCnt");
            assert_eq!(snapshot.serial_curr, expected_serial);
            assert_eq!(snapshot.sender.as_ref(), Some(&process.pid));
        }
    }

    #[test]
    fn seq_trace_receive_installs_exact_snapshot_and_updates_counters() {
        let mut process = make_process(SpawnOpts::default());
        process.flags.seq_trace_token = Some(SeqTraceToken::default());
        process.set_seq_trace_serial(3, 20);
        let arrived = SeqTraceToken {
            label: Term::int(9),
            serial_prev: 4,
            serial_curr: 8,
            ..SeqTraceToken::default()
        };

        process.apply_inbound_seq_trace_token(arrived.clone());
        assert_eq!(process.flags.seq_trace_token.as_ref(), Some(&arrived));

        let next = process
            .advance_seq_trace_for_send()
            .expect("installed token remains active");
        assert_eq!(next.serial_prev, 8, "receive moves process LastCnt");
        assert_eq!(
            next.serial_curr, 21,
            "an older arrival does not lower clock"
        );
    }

    #[test]
    fn token_clear_preserves_counters_but_global_reset_zeroes_them() {
        let mut process = make_process(SpawnOpts::default());
        process.flags.seq_trace_token = Some(SeqTraceToken::default());
        process.set_seq_trace_serial(7, 11);

        process.reset_seq_trace_token();
        assert_eq!(process.ensure_seq_trace_token().serial_prev, 7);
        assert_eq!(process.ensure_seq_trace_token().serial_curr, 0);

        process.reset_seq_trace_state();
        assert_eq!(process.ensure_seq_trace_token().serial_prev, 0);
        assert_eq!(process.ensure_seq_trace_token().serial_curr, 0);
    }

    #[test]
    fn new_process_has_empty_mailbox() {
        let p = make_process(SpawnOpts::default());
        assert!(
            p.inbox.message_is_empty(),
            "fresh process must have empty mailbox"
        );
    }

    #[test]
    fn new_process_has_empty_link_set() {
        let p = make_process(SpawnOpts::default());
        // A fresh process never touches a monitor/link field, so the rare
        // cluster stays unmaterialised (`rare_opt() == None`) -- stronger
        // than "empty", and the per-spawn / per-exit win the hoist targets.
        assert!(
            p.rare_opt().is_none(),
            "fresh process must have no materialised rare state (links live there)"
        );
    }

    #[test]
    fn only_finite_queue_constraints_materialise_rare_state() {
        let inherited = make_process(SpawnOpts {
            pending_work_limits: PendingWorkLimits::new(),
            ..SpawnOpts::default()
        });
        assert!(inherited.rare_opt().is_none());

        let process_limits = PendingWorkLimits::new().with_pending_messages(
            crate::PendingWorkLimit::new(10).expect("valid test queue limit"),
        );
        let constrained = make_process(SpawnOpts {
            pending_work_limits: process_limits,
            ..SpawnOpts::default()
        });
        assert_eq!(constrained.pending_work_limits(), process_limits);
    }

    #[test]
    fn new_process_has_empty_monitor_tables() {
        let p = make_process(SpawnOpts::default());
        assert!(
            p.rare_opt().is_none(),
            "fresh process must have no materialised rare state (monitors live there)"
        );
    }

    #[test]
    fn take_armed_receive_timer_clears_bookkeeping_and_yields_ref() {
        // Mirror an armed `receive ... after T`: the resident owner sets all
        // three fields in lockstep.
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        let timer = test_identity_domain()
            .classify_ref(
                erly_symbols::Ref::new(node, 0, &[7, 0, 0]).expect("valid ref"),
                None,
            )
            .expect("valid local ref");
        let mut p = make_process(SpawnOpts::default());
        p.receive_timer = Some(timer.clone());
        p.receive_timeout_ip = Some(42);
        p.receive_timed_out = Some(42);

        // The interp's consolidated `remove_message` relies on this returning the
        // armed ref (so it can cancel the wheel entry) AND clearing every field,
        // so a later sweep cannot resume the process a second time.
        assert_eq!(p.take_armed_receive_timer(), Some(timer));
        assert!(p.receive_timer.is_none());
        assert!(p.receive_timeout_ip.is_none());
        assert!(p.receive_timed_out.is_none());

        // Idempotent: a second call on a disarmed process is a no-op yielding None.
        assert_eq!(p.take_armed_receive_timer(), None);
    }

    #[test]
    fn new_process_status_is_created() {
        let p = make_process(SpawnOpts::default());
        assert_eq!(p.status, ProcessStatus::Created);
    }

    #[test]
    fn new_process_trap_exit_is_false() {
        let p = make_process(SpawnOpts::default());
        assert!(!p.flags.trap_exit, "trap_exit must default to false");
    }

    #[test]
    fn spawn_opts_min_heap_size_is_honoured() {
        let opts = SpawnOpts {
            min_heap_size: Some(512),
            ..Default::default()
        };
        let p = make_process(opts);
        assert_eq!(p.flags.min_heap_size, 512);
    }

    #[test]
    fn spawn_opts_min_bin_vheap_size_rounds_and_initializes_both_limits() {
        let opts = SpawnOpts {
            min_bin_vheap_size: Some(50_000),
            ..Default::default()
        };
        let p = make_process(opts);
        assert_eq!(p.heap.observation().min_bin_vheap_size, 75_113);
        assert_eq!(p.heap.bin_vheap_size(), 75_113);
        assert_eq!(p.heap.bin_old_vheap_size(), 75_113);
    }

    #[test]
    fn spawn_min_bin_vheap_size_uses_the_vm_local_floor() {
        let defaults = SpawnDefaults {
            min_bin_vheap_size: 376,
            ..SpawnDefaults::default()
        };

        let inherited = make_process_with_defaults(SpawnOpts::default(), &defaults);
        assert_eq!(inherited.heap.observation().min_bin_vheap_size, 376);
        assert_eq!(inherited.heap.bin_vheap_size(), 376);
        assert_eq!(inherited.heap.bin_old_vheap_size(), 376);

        let clamped = make_process_with_defaults(
            SpawnOpts {
                min_bin_vheap_size: Some(100),
                ..SpawnOpts::default()
            },
            &defaults,
        );
        assert_eq!(clamped.heap.observation().min_bin_vheap_size, 376);
    }

    #[test]
    fn spawn_opts_priority_is_honoured() {
        let opts = SpawnOpts {
            priority: Some(ProcessPriority::High),
            ..Default::default()
        };
        let p = make_process(opts);
        assert_eq!(p.flags.priority, ProcessPriority::High);
    }

    // -----------------------------------------------------------------------
    // SpawnDefaults: VM-wide spawn default inheritance
    // -----------------------------------------------------------------------

    /// `SpawnDefaults::default()` starts at the OTP-compatible values.
    #[test]
    fn spawn_defaults_start_at_otp_compatible_values() {
        let d = SpawnDefaults::default();
        assert_eq!(
            d.fullsweep_after,
            u16::MAX as u32,
            "default fullsweep_after must be u16::MAX (OTP MAX_GEN_GCS)"
        );
        assert_eq!(
            d.min_heap_size,
            dreamvm_gc::INITIAL_HEAP_SIZE,
            "default min_heap_size must be INITIAL_HEAP_SIZE (233)"
        );
        assert_eq!(
            d.min_bin_vheap_size, 46_422,
            "default min_bin_vheap_size must be 46 422 (OTP H_DEFAULT_MIN_BIN_VHEAP_SIZE)"
        );
        assert_eq!(
            d.backtrace_depth, 8,
            "default backtrace_depth must be 8 (OTP DEFAULT_BACKTRACE_SIZE)"
        );
    }

    /// Store mutation publishes a new snapshot and returns the closure result.
    #[test]
    fn spawn_defaults_with_mut_and_get_round_trip() {
        let store = SpawnDefaultsStore::new();
        let original = store.get();

        let returned = store.with_mut(|d| {
            let old = d.min_heap_size;
            d.min_heap_size = 1024;
            old
        });
        assert_eq!(
            returned, original.min_heap_size,
            "with_mut must return the old value"
        );
        let after = store.get();
        assert_eq!(
            after.min_heap_size, 1024,
            "get must reflect the mutated value"
        );
    }

    /// Multi-scheduler snapshot consistency: concurrent `with_mut` writers
    /// (the `process_flag`/`system_flag` write path) racing `get` readers
    /// (the per-spawn read path) must NEVER observe a torn snapshot.
    ///
    /// Each writer publishes a CORRELATED pair `(min_heap_size = V,
    /// fullsweep_after = V)` in one `with_mut` call; because `with_mut`
    /// publishes a whole immutable `SpawnDefaults` behind a fresh `Arc`, a
    /// reader must observe either the pre- or post-publish snapshot in full
    /// -- never `min_heap_size` from one write and `fullsweep_after` from
    /// another. The reader asserts that correlation on every `get`. A
    /// per-field-atomic implementation (the wrong design) would fail this
    /// under the racing writers; the `ArcSwap`-published snapshot passes by
    /// construction.
    ///
    /// This exercises the cross-scheduler race: readers and writers share one
    /// defaults store but never share resident state.
    #[test]
    fn spawn_defaults_concurrent_get_vs_with_mut_never_tears() {
        let store = Arc::new(SpawnDefaultsStore::new());

        // Seed a CORRELATED initial snapshot (min_heap_size == fullsweep_after)
        // before any worker starts. The OTP defaults (233 / u16::MAX) are not
        // correlated, so every writer below sets the pair together and every
        // reader checks the pair -- we need the pre-write baseline to satisfy
        // the same invariant so a reader racing the first write has a valid
        // correlated snapshot to observe.
        store.with_mut(|d| {
            d.min_heap_size = 300;
            d.fullsweep_after = 300;
        });

        // Writers publish the pair; readers check the pair matches. Values
        // stay in a sane heap-size range so a real spawn using the snapshot
        // stays valid.
        const READERS: usize = 4;
        const WRITERS: usize = 2;
        const ITERS: usize = 100_000;

        let readers_hit = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut handles = Vec::new();

        for _ in 0..READERS {
            let readers_hit = std::sync::Arc::clone(&readers_hit);
            let store = Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                for _ in 0..ITERS {
                    let d = store.get();
                    // The correlation invariant: a published snapshot always
                    // carries matching min_heap_size / fullsweep_after (every
                    // writer below -- and the seed above -- sets them
                    // together). A torn read would break this.
                    assert_eq!(
                        d.min_heap_size as u32, d.fullsweep_after,
                        "torn SpawnDefaults snapshot: min_heap_size={} fullsweep_after={}",
                        d.min_heap_size, d.fullsweep_after,
                    );
                    readers_hit.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }));
        }
        for w in 0..WRITERS {
            let store = Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                // Distinct correlated V per writer, cycled so each write
                // publishes a fresh pair.
                let vs = [300_u32, 400, 500, 600];
                for i in 0..ITERS {
                    let v = vs[(w + i) % vs.len()] as usize;
                    store.with_mut(|d| {
                        d.min_heap_size = v;
                        d.fullsweep_after = v as u32;
                    });
                }
            }));
        }
        for h in handles {
            h.join().expect("worker thread panicked");
        }

        // Every reader iteration observed a correlated snapshot.
        assert_eq!(
            readers_hit.load(std::sync::atomic::Ordering::Relaxed),
            (READERS * ITERS) as u64,
            "all reader iterations must complete"
        );
        // Final state is still a consistent (correlated) snapshot -- the last
        // writer's pair landed together, no torn publish.
        let final_d = store.get();
        assert_eq!(
            final_d.min_heap_size as u32, final_d.fullsweep_after,
            "final SpawnDefaults snapshot must be correlated after concurrent writes"
        );
    }

    /// A `Process::new` call picks up the active `SpawnDefaults` when
    /// `SpawnOpts::min_heap_size` is `None`.
    #[test]
    fn process_new_inherits_spawn_defaults_min_heap_size() {
        let store = SpawnDefaultsStore::new();
        store.with_mut(|d| d.min_heap_size = 777);

        let p = make_process_with_defaults(SpawnOpts::default(), &store.get());
        assert_eq!(
            p.flags.min_heap_size, 777,
            "Process::new must use the active SpawnDefaults min_heap_size"
        );
    }

    /// `SpawnOpts::min_heap_size` overrides the VM-wide default when `Some`.
    #[test]
    fn spawn_opts_min_heap_size_overrides_spawn_defaults() {
        let store = SpawnDefaultsStore::new();
        store.with_mut(|d| d.min_heap_size = 777);

        let opts = SpawnOpts {
            min_heap_size: Some(512),
            ..Default::default()
        };
        let p = make_process_with_defaults(opts, &store.get());
        assert_eq!(
            p.flags.min_heap_size, 512,
            "SpawnOpts::min_heap_size must override the VM spawn default"
        );
    }

    // -----------------------------------------------------------------------
    // fullsweep_after spawn-time wire
    //
    // OTP wires `p->max_gen_gcs = so->max_gen_gcs` at spawn time
    // (`erl_process.c:12564`).  DREAM must do the same: when
    // `system_flag(fullsweep_after, N)` has been called, newly spawned
    // processes must have their heap's `max_minor_gcs` initialised to N.
    // -----------------------------------------------------------------------

    /// A `Process::new` with the default `SpawnDefaults` leaves the heap's
    /// `max_minor_gcs` at the GC default (`u16::MAX`).
    #[test]
    fn process_new_default_fullsweep_leaves_heap_at_gc_default() {
        let store = SpawnDefaultsStore::new();

        let p = make_process_with_defaults(SpawnOpts::default(), &store.get());
        assert_eq!(
            p.heap.max_minor_gcs(),
            u16::MAX,
            "heap max_minor_gcs must remain u16::MAX when SpawnDefaults is at sentinel"
        );
    }

    /// When `system_flag(fullsweep_after, N)` has been called with a
    /// non-default value, newly spawned processes must have their heap's
    /// `max_minor_gcs` initialised to N.
    ///
    /// OTP: spawn initialises the heap's `max_minor_gcs` from the live
    /// `erts_max_gen_gcs` (`so->max_gen_gcs`).
    #[test]
    fn process_new_inherits_fullsweep_after_from_spawn_defaults() {
        let store = SpawnDefaultsStore::new();
        store.with_mut(|d| d.fullsweep_after = 5);

        let p = make_process_with_defaults(SpawnOpts::default(), &store.get());
        assert_eq!(
            p.heap.max_minor_gcs(),
            5,
            "heap max_minor_gcs must match the active SpawnDefaults fullsweep_after"
        );
        assert_eq!(
            p.flags.fullsweep_after,
            Some(5),
            "flags.fullsweep_after must also reflect the default"
        );
    }

    // -----------------------------------------------------------------------
    // Layout guard: pin the hot-record footprint so a future field addition
    // lands in the right cluster.
    // -----------------------------------------------------------------------

    /// The post-hoist `Process` record stays compact. The cold cluster
    /// (suspend / busy_dist_port / async-unlink / io / introspect /
    /// introspect-reply / purge / save_calls / rand / deferred-pdict-write
    /// machinery + the monitor/link cluster) lives on the lazily-allocated
    /// `ProcessRareState`, so a process that never touches a rare feature pays
    /// only this many bytes at spawn / per slot / at exit. A future field
    /// addition that re-inflates this number should land on `ProcessRareState`
    /// instead (cf. the `boxed_stays_at_the_ref_floor` guard in `dreamvm-term`
    /// and the `instruction_stays_dense` guard in `dreamvm-ir`).
    #[test]
    fn process_hot_record_stays_compact() {
        let size = std::mem::size_of::<Process>();
        // Historical baseline: 1688 bytes pre-hoist. Wave-1 cold-cluster hoist:
        // 1224 (default) / 1240 (unsafe-arena). The monitor/link cluster hoist
        // brought this to 864 (default) / 880 (unsafe-arena) -- a further
        // ~360-byte cut. Hoisting the two rare bridge Vecs (`pending_pdict_writes`
        // and `pending_introspect`) cut the default build to 848 bytes and the
        // unsafe-arena build to 856 bytes. Moving the higher-order callback
        // continuation stack to its interpreter owner then removed one inline
        // `Vec` (24 bytes), leaving 824 / 832 bytes. The integrated erly
        // representation compaction removed another 40 bytes from both builds,
        // leaving 784 / 792 bytes. The binary virtual heap then added five words
        // to the inline `ProcessHeap` (young and promoted payload, their two
        // limits, and the `min_bin_vheap_size` floor), taking this to 824 / 832.
        // Those are deliberately hot: the slot-boundary collect decision reads
        // them on every yield, exactly as OTP reads `off_heap.overhead` and
        // `bin_vheap_sz` in `ERTS_IS_GC_DESIRED`. Structural residency then
        // removed the movement-only pin and receive-deadline bookkeeping,
        // leaving 808 / 816 bytes. Keeping the binary virtual-heap floor only
        // in ProcessHeap rather than shadowing it in ProcessFlags leaves
        // 800 / 808 bytes. Pin the measured footprints exactly:
        // additive hot fields need an intentional update to this guard, while
        // cold fields should land behind `rare`.
        #[cfg(not(feature = "unsafe-arena"))]
        assert_eq!(
            size, 800,
            "a field changed the default Process hot-record footprint; land \
             cold state on ProcessRareState (via Process::rare_mut) rather than \
             taxing every spawn, every Process::drop, and the hot cache lines"
        );
        #[cfg(feature = "unsafe-arena")]
        assert_eq!(
            size, 808,
            "a field changed the unsafe-arena Process hot-record footprint; \
             land cold state on ProcessRareState (via Process::rare_mut) rather \
             than taxing every spawn, every Process::drop, and the hot cache lines"
        );
    }

    /// The lazily-allocated cold cluster holds all the rare fields. This guard
    /// fails if a cold field is accidentally re-inlined on `Process` or a hot
    /// field lands here. `ProcessRareState` is allocated at most once per
    /// process lifetime, so its size is off the per-spawn hot path -- but it
    /// still wants to be the rare cluster, not a dumping ground.
    #[test]
    fn rare_state_holds_the_cold_cluster() {
        let proc_size = std::mem::size_of::<Process>();
        let rare_size = std::mem::size_of::<ProcessRareState>();
        // The cold cluster (wave-1's rare fields + the monitor/link fields +
        // the bridge queues) is materially larger than the inline
        // `Option<Box<ProcessRareState>>` slot (8 bytes) that replaces it on
        // `Process`. If this ever inverts, the hoist has lost its point.
        assert!(
            rare_size > 848,
            "size_of::<ProcessRareState>() = {rare_size}: the cold cluster \
             shrank unexpectedly -- did a rare field go missing?"
        );
        // And `Process` itself must be smaller than the cold-cluster-bearing
        // record would be (the whole point of the hoist): carrying the cold
        // cluster inline would cost `proc_size + rare_size - 8` (the 8-byte
        // `Option<Box<..>>` slot is what replaces it). The hot fields
        // (heap/inbox/flags/...) dominate `Process`, so this is a one-sided
        // bound, not `proc < rare`.
        assert!(
            proc_size < rare_size + 800,
            "size_of::<Process>() = {proc_size} is close to or larger than the \
             cold-cluster-bearing record (rare = {rare_size}) -- the hoist has \
             lost its point."
        );
    }
}
