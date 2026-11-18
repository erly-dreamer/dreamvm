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
//! - The generational heap is seated beside this nonheap lifecycle record.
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

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;

use dreamvm_bif_traits::KernelMask;
use dreamvm_error::DeferredMessageBuilder;

use dreamvm_error::PreparedDeferredMessageBuild;
use dreamvm_gc::ProcessHeap;

use dreamvm_gc::{ProcessDetachedIoReplyShape, ProcessDetachedMessageRootBatch};
use dreamvm_term::{AtomIndex, Pid, Port as DreamPort, Ref as DreamRef, VmIdentityDomain};

use dreamvm_term::{
    DetachedTerm, ExecutionWord, OwnedTerm, PreparedTermBuildPlan, RegionSetOwnerBuildRejection,
    RegionSetTermBuildRejection, RegionSetTermRef, RegionSetTermRefRejection, SchedulerTermLease,
};

use erly_symbols::Pid as ErlPid;

use crate::inbox::Inbox;

use crate::inbox::ResidentRootlessStagedFrontPreparation;

use crate::literal_release::{LiteralReleaseCompletionReceipt, RuntimeLiteralReleaseKind};

use crate::inbox::{
    PreparedResidentInboxPublication, PreparedResidentSignalPublication,
    PreparedSchedulerResidentInboxPostcommitPublication, ResidentInboxMsgToken,
    ResidentInboxPublicationPreparationError, ResidentMailboxAwaitCandidate,
    ResidentMailboxAwaitCursor, ResidentReceiveCandidateRejection, ResidentSeqTraceMetadata,
    ResidentSeqTraceToken, ResidentSignalFoldPublicationReservation,
    ResidentSignalPublicationPreparationError, ResidentSignalPublicationRecipe,
    ResidentStagedMessage, SchedulerResidentInboxPostcommitPublication,
    SelectedInboxMessageBookmark,
};
use crate::pending::PendingMessageTracker;
use crate::pending_work_limits::PendingWorkLimits;
use crate::signal_queue::Signal;

use crate::signal_queue::{ResidentSignalRoot, SystemTaskKind};

use crate::signals::ExitReason;

// ---------------------------------------------------------------------------
// MailboxAwaitState -- the native selective-receive park state
// ---------------------------------------------------------------------------

/// Stable phase of one selected process-owned native mailbox await.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedMailboxAwaitPhase {
    Scanning,
    Interrupted,
    Matched,
    SelectingTerminal,
    PreparedTerminal,
}

struct SelectedMailboxAwaitCommon {
    generation: core::num::NonZeroU64,
    reply_alias: DreamRef,
    monitor: DreamRef,
    target: Pid,
    timeout_ref: Option<DreamRef>,
    timed_out: bool,
}

impl SelectedMailboxAwaitCommon {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
struct PreparedResidentMailboxAwaitRemoval {
    candidate: ResidentMailboxAwaitCandidate,
    live_token: bool,
}

impl PreparedResidentMailboxAwaitRemoval {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self {
            candidate,
            live_token,
        } = self;
        let _: &ResidentMailboxAwaitCandidate = candidate;
        let _: &bool = live_token;
    }
}

struct SelectedMailboxAwaitMessage {
    removal: Option<PreparedResidentMailboxAwaitRemoval>,
    message: ExecutionWord,
    receive_trace_prepared: bool,
}

impl SelectedMailboxAwaitMessage {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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

enum SelectedMailboxAwaitSource {
    Message(SelectedMailboxAwaitMessage),
    Rootless,
}

impl SelectedMailboxAwaitSource {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
enum SelectedMailboxAwaitState {
    Scanning {
        common: SelectedMailboxAwaitCommon,
        cursor: ResidentMailboxAwaitCursor,
        recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
    },
    Interrupted {
        common: SelectedMailboxAwaitCommon,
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

impl SelectedMailboxAwaitState {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    #[allow(
        clippy::borrowed_box,
        reason = "the exhaustive field contract verifies the exact boxed physical schema"
    )]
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
            Self::Interrupted { common, recipe } => {
                let _: &SelectedMailboxAwaitCommon = common;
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
            | Self::Interrupted { common, .. }
            | Self::Matched { common, .. }
            | Self::SelectingTerminal { common, .. }
            | Self::PreparedTerminal { common, .. } => common,
        }
    }

    fn phase(&self) -> SelectedMailboxAwaitPhase {
        match self {
            Self::Scanning { .. } => SelectedMailboxAwaitPhase::Scanning,
            Self::Interrupted { .. } => SelectedMailboxAwaitPhase::Interrupted,
            Self::Matched { .. } => SelectedMailboxAwaitPhase::Matched,
            Self::SelectingTerminal { .. } => SelectedMailboxAwaitPhase::SelectingTerminal,
            Self::PreparedTerminal { .. } => SelectedMailboxAwaitPhase::PreparedTerminal,
        }
    }

    fn message_root_count(&self) -> usize {
        match self {
            Self::Scanning { .. } | Self::Interrupted { .. } => 0,
            Self::Matched { .. } => 1,
            Self::SelectingTerminal { source, .. } | Self::PreparedTerminal { source, .. } => {
                source.message_root_count()
            }
        }
    }

    fn message_root_mut(&mut self) -> Option<&mut ExecutionWord> {
        match self {
            Self::Scanning { .. } | Self::Interrupted { .. } => None,
            Self::Matched { message, .. } => Some(&mut message.message),
            Self::SelectingTerminal { source, .. } | Self::PreparedTerminal { source, .. } => {
                source.message_root_mut()
            }
        }
    }

    fn into_cleanup(self) -> SelectedMailboxAwaitCleanup {
        let common = match self {
            Self::Scanning { common, .. }
            | Self::Interrupted { common, .. }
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

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedMailboxAwaitCleanupSnapshot {
    pub reply_alias: DreamRef,
    pub monitor: DreamRef,
    pub target: Pid,
    pub timeout_ref: Option<DreamRef>,
}

/// Allocation-complete process-state admission for one selected await.
#[doc(hidden)]
#[must_use = "a selected mailbox-await admission must install or retire"]
pub struct SelectedMailboxAwaitAdmission {
    prepared_rare: Option<crate::resident_ops::PreparedReceiveRareState>,
    state: SelectedMailboxAwaitState,
}

/// Reason one selected mailbox-await process-state admission was refused.

#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedMailboxAwaitAdmissionFailureReason {
    Busy,
    GenerationExhausted,
    Allocation(std::collections::TryReserveError),
}

/// Prepublication failure that retains the exact once-only resume recipe.
#[doc(hidden)]
pub struct SelectedMailboxAwaitAdmissionFailure {
    reason: SelectedMailboxAwaitAdmissionFailureReason,
    recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>,
}

impl core::fmt::Debug for SelectedMailboxAwaitAdmissionFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedMailboxAwaitAdmissionFailure")
            .field("reason", &self.reason)
            .field("recipe", &"<retained mailbox resume recipe>")
            .finish()
    }
}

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
    /// Persistent monitor of this VM's clock service.
    TimeOffset,
}

impl OutgoingMonitorTarget {
    /// Compile-time ownership contract for monitor targets retained by a
    /// process. These fields are identities, never process-heap terms.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::TimeOffset => {}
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
            Self::TimeOffset => None,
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
            Self::Pid(_) | Self::TimeOffset => None,
            Self::Name { name, node, .. } => Some((name, node)),
        }
    }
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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

    /// Lend the pid-shaped key used by process-local monitor bookkeeping.
    ///
    /// Distributed name monitors are keyed by ref; the placeholder's node is
    /// sufficient for local cleanup and matches the canonical monitor BIF path.
    /// Concrete targets remain borrowed; the name placeholder lives only for
    /// the synchronous callback. Clone the key only when retaining an owner.
    pub fn with_monitor_pid<R>(&self, read: impl FnOnce(&Pid) -> R) -> R {
        match self {
            Self::Pid(pid) => read(pid),
            Self::RemoteName { node, .. } => {
                read(&Pid::external(ErlPid::new(node.atom().clone(), 0, 0, 0)))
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
    /// An ordinary remote send awaits actual distribution frame admission.
    /// The exact canonical reference releases this original send once; a busy
    /// port hold still gates its ready continuation until the peer resumes.
    DistSendPending {
        /// Non-reusable reference of this original send operation.
        receipt: DreamRef,
    },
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
    /// `recv_refs`: the watched-ref await. The scheduler's
    /// destination-scoped continuation owns the refs, watermark, deadline,
    /// and timer ref.
    RecvRefs,
    /// The kernel owns a complete alias request or input-ordered fan-out.
    RequestPending,
    /// Request storage was refused before any destination was published.
    RequestUnavailable {
        /// Resume the fan-out adapter rather than the single-request adapter.
        multiple: bool,
    },
    /// Name preparation or same-pid destination resolution parks this fiber.
    ResolverPending,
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
    /// One same-process application settled after original fiber restoration.
    ApplyResult(dreamvm_messaging::ProcessApplyResult),
    /// A crash-isolated eval returned normally.
    EvalReturn(OwnedTerm),
    /// A crash-isolated eval raised with its exception parts preserved.
    EvalRaised {
        /// Exact canonical exception class.
        class: dreamvm_error::Class,
        /// Exact canonical exception reason.
        reason: OwnedTerm,
        /// Exact canonical stacktrace.
        stacktrace: OwnedTerm,
    },
    /// The eval deadline elapsed and its runner was cancelled.
    EvalTimedOut,
    /// The eval transaction could not admit or start its BEAM runner.
    EvalUnavailable,
    /// A `self_pid` query resolved to this pid (`Resume::SelfPid`).
    SelfPid(Pid),
}

impl FiberDeliver {
    /// Compile-time ownership contract for scheduler-resolved fiber results.
    /// Arbitrary values are detached before entering this record.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::EffectDone
            | Self::EffectUnroutable
            | Self::EffectNoProcess
            | Self::EffectRemoteUnsupported
            | Self::EvalTimedOut
            | Self::EvalUnavailable => {}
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
            Self::ApplyResult(result) => {
                let _: &dreamvm_messaging::ProcessApplyResult = result;
            }
            Self::EvalReturn(value) => {
                let _: &OwnedTerm = value;
            }
            Self::EvalRaised {
                class,

                reason,

                stacktrace,
            } => {
                let _: &dreamvm_error::Class = class;

                let _: &OwnedTerm = reason;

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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::StartupWaiting | Self::StartupReleased => {}
            Self::DistSendPending { receipt } => {
                let _: &DreamRef = receipt;
            }
            Self::Sleep { deadline_ms } => {
                let _: &u64 = deadline_ms;
            }
            Self::RecvAny { deadline_ms } => {
                let _: &Option<u64> = deadline_ms;
            }
            Self::RecvRefs | Self::RequestPending => {}
            Self::RequestUnavailable { multiple } => {
                let _: &bool = multiple;
            }
            Self::ResolverPending => {}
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
        }
        let _: fn(&FiberCallTarget) = FiberCallTarget::assert_gc_field_contract;
        let _: fn(&FiberDeliver) = FiberDeliver::assert_gc_field_contract;
    }
}

// ---------------------------------------------------------------------------
// TrapFuture -- the per-process async-BIF completion slot
// ---------------------------------------------------------------------------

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

/// One admitted introspection request at its target serve point.
///
/// The target retains this request until its owning scheduler can observe the
/// exact running, parked, or taskless holder. Under the selected heap, lexical
/// BIF completion publishes one stable resident signal whose prepared reply
/// defaults to `undefined`; admission saves the target's request-position
/// status, while lexical self-inspection instead preserves OTP's `running`
/// observation across the trap transport. Caller ingress alone completes the
/// typed wait. This layer-6 holder keeps the request discoverable
/// until the layer-7 target service either prepares the complete result or
/// owner exit selects the dead-target fallback.
#[derive(Debug)]
pub struct PendingIntrospect {
    /// Which snapshot keys to compute.
    pub items: dreamvm_resources::cross_sched::IntrospectItems,

    /// Allocation-complete selected caller reply retained by the target.
    ///
    /// The fence defaults to OTP's `undefined` dead-target result. Successful
    /// service replaces it with one move-only `DetachedTerm` immediately
    /// before publishing through the requester's transferable arrival route.
    pub reply: crate::PreparedResidentSignalDelivery,
    /// Target lifecycle class selected for the request snapshot.
    ///
    /// Scheduler service may temporarily run a waiting target under system
    /// authority. Retaining this scalar prevents that implementation state
    /// from changing OTP's request-for-other `status` result. A lexical self
    /// request instead installs `Running` before target ingress can observe
    /// the caller's transport-induced trap state.
    pub observed_status: Option<ProcessStatus>,
}

impl PendingIntrospect {
    /// Split an already promoted ordinary result from its original source.
    #[doc(hidden)]
    pub fn into_selected_reply(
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

    /// Select the successful result and split its completion from the retained
    /// request source.
    ///
    /// The caller must restore every resident lease and producer lock before
    /// retiring `source` and attempting `reply`. This ordering makes a hostile
    /// resource destructor a contained postcommit incident, while the common
    /// terminal still attempts the already selected reply exactly once.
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

    /// Refuse an unauthored debugger context through the same one-shot reply.
    #[doc(hidden)]
    pub fn select_debugger_context_unavailable(
        self,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        crate::SelectedIntrospectSourceRetirement,
    ) {
        assert!(matches!(
            &self.items,
            dreamvm_resources::IntrospectItems::Debugger(_)
        ));
        let Self {
            items,
            mut reply,
            observed_status: _,
        } = self;
        reply.select_debugger_context_unavailable();
        crate::inbox::RetiredSelectedIntrospectRequest::new(reply, items).into_reply_and_source()
    }

    /// Select immutable trace state and retain the same reply retirement order.
    #[doc(hidden)]
    pub fn select_trace_info(
        self,
        snapshot: Result<
            dreamvm_resources::ResidentTraceInfoSnapshot,
            dreamvm_resources::ResidentTraceInfoFailure,
        >,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        crate::SelectedIntrospectSourceRetirement,
    ) {
        let Self {
            items,
            mut reply,
            observed_status: _,
        } = self;
        reply.select_trace_info_result(snapshot);
        crate::inbox::RetiredSelectedIntrospectRequest::new(reply, items).into_reply_and_source()
    }

    /// Split an unserved request's prepared default reply from its source.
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self {
            items,
            reply,

            observed_status,
        } = self;

        let _: &dreamvm_resources::cross_sched::IntrospectItems = items;

        let _: &crate::PreparedResidentSignalDelivery = reply;

        let _: &Option<ProcessStatus> = observed_status;
        let _: fn(&dreamvm_resources::cross_sched::IntrospectItems) =
            dreamvm_resources::cross_sched::IntrospectItems::assert_detached_root_contract;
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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

/// Original request identity, detached while an encode fence forbids import.
#[derive(Debug)]
#[doc(hidden)]
pub enum PendingSystemTaskRequestId {
    Resident(ResidentSignalRoot),
    Owned(OwnedTerm),
}

impl From<ResidentSignalRoot> for PendingSystemTaskRequestId {
    fn from(root: ResidentSignalRoot) -> Self {
        Self::Resident(root)
    }
}

impl PendingSystemTaskRequestId {
    #[doc(hidden)]
    pub fn resident_word(&self) -> Option<ExecutionWord> {
        match self {
            Self::Resident(root) => Some(root.word()),
            Self::Owned(_) => None,
        }
    }

    fn resident_word_mut(&mut self) -> Option<&mut ExecutionWord> {
        match self {
            Self::Resident(root) => Some(root.word_mut()),
            Self::Owned(_) => None,
        }
    }

    pub(crate) fn word(&self) -> ExecutionWord {
        self.resident_word()
            .expect("selected replies materialize original owned IDs before completion")
    }
}

/// Prepublication refusal while original pending request owners stay installed.
#[derive(Debug)]
#[doc(hidden)]
pub enum PendingSystemTaskPreparationRejection {
    OwnedRequestId,
    Allocation(std::collections::TryReserveError),
}

impl From<std::collections::TryReserveError> for PendingSystemTaskPreparationRejection {
    fn from(error: std::collections::TryReserveError) -> Self {
        Self::Allocation(error)
    }
}

/// Exact withdrawn pending request. Its vacant vector seat remains reserved
/// until the same request returns on refusal or materialization completion.
#[doc(hidden)]
pub enum PendingSystemTaskIdMaterialization {
    GarbageCollect {
        index: usize,
        request: PendingSystemGc,
    },
    CodeCheck {
        index: usize,
        request: PendingSystemCodeCheck,
    },
}

impl PendingSystemTaskIdMaterialization {
    #[doc(hidden)]
    pub fn owned_id(&self) -> &OwnedTerm {
        let id = match self {
            Self::GarbageCollect { request, .. } => &request.request_id,
            Self::CodeCheck { request, .. } => &request.request_id,
        };
        let PendingSystemTaskRequestId::Owned(id) = id else {
            unreachable!("only detached request IDs withdraw")
        };
        id
    }
}

/// Reply metadata held between a system-GC signal drain and the scheduler's
/// actual collection boundary.
#[derive(Debug)]
pub struct PendingSystemGc {
    /// Process that receives `{garbage_collect, RequestId, Result}`.
    pub requester: Pid,

    /// Resident request identifier retained through collection completion.
    pub request_id: PendingSystemTaskRequestId,

    /// Collection kind required before this reply can complete.
    pub mode: GcRequest,

    /// A prior retained collection must finish before this request is armed.
    pub deferred_collection: bool,
}

impl PendingSystemGc {
    /// Compile-time ownership contract for deferred system-GC reply metadata.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self {
            requester,
            request_id,
            mode,
            deferred_collection,
        } = self;
        let _: &Pid = requester;
        let _: &PendingSystemTaskRequestId = request_id;
        let _: &GcRequest = mode;
        let _: &bool = deferred_collection;
    }
}

/// A system-task code check waiting for the target's live interpreter state.
#[derive(Debug)]
pub struct PendingSystemCodeCheck {
    /// Process that receives `{check_process_code, RequestId, Result}`.
    pub requester: Pid,

    /// Resident request identifier retained through code-state inspection.
    pub request_id: PendingSystemTaskRequestId,
    /// Module whose old generation is being checked.
    pub module: AtomIndex,
}

/// Frozen source-lane progress for one message-queue placement conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct MessageQueueDataConversionScanState {
    /// Message ends captured when the original Inbox marker reaches service.
    pub frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    /// Lane-local entries whose placement copy has already committed.
    pub cursors: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    /// Row-position hints after each lane cursor. Same-owner slots advance by
    /// their stable physical indices; the append-only message lanes validate
    /// their preceding row and reseek when mutation made a hint stale.
    pub lane_positions: [usize; 3],
}

/// Work available from the original message-queue conversion marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MessageQueueDataConversionWork {
    /// The latest request selected on-heap before this ordered transition ran.
    Cancel,
    /// Copy the next unconverted source prefix using this frozen cursor.
    Copy(MessageQueueDataConversionScanState),
}

/// One scheduler-visible action at the retained ordered conversion marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the Copy step carries its bounded scan cursor and exact candidate inline without allocation"
)]
pub enum MessageQueueDataConversionStep {
    /// One already-OffHeap or already-attached source row advanced.
    Advanced,
    /// The current ADJ_MSGQ handler slice reached its raw-unit limit.
    BudgetYield,
    /// The lane frontier is complete or the latest request cancelled it.
    Finished,
    /// The selected installed on-heap row needs an atomic same-owner copy.
    Copy {
        /// Stable lane frontier/cursor retained by the original task.
        scan: MessageQueueDataConversionScanState,
        /// Exact currently selected source row.
        candidate: crate::InboxMessageConversionCandidate,
    },
    /// The original marker is waiting on an earlier task or uninstalled row.
    Retry,
}

/// The existing ordered internal task that converts unread on-heap messages.
#[derive(Debug)]
#[doc(hidden)]
pub struct PendingMessageQueueDataConversion {
    /// `None` means the original Inbox marker has not reached service yet.
    pub(crate) frontier: Option<[Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3]>,
    /// Message-lane cutoff captured with the marker for live OTP `sig->next`
    /// checks. The copy frontier is captured later when earlier signals have
    /// settled; this acceptance cutoff only distinguishes later arrivals.
    pub(crate) acceptance_frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    pub(crate) cursors: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    /// Checked physical row hints after the stable lane cursors.
    pub(crate) lane_positions: [usize; 3],
    /// Number of message entries visited by this ADJ_MSGQ invocation.
    pub(crate) adjustment_slice_messages: usize,
    /// Handler-local raw units committed or retained across a storage retry.
    pub(crate) adjustment_slice_raw_units: u64,
    /// Handler-local ADJ_MSGQ limit selected at the original invocation entry.
    pub(crate) adjustment_slice_raw_limit: Option<u64>,
    /// A physical refusal resumes this same handler and its original limit.
    pub(crate) adjustment_slice_open: bool,
    /// Candidate whose entry/cadence units were already recorded before retry.
    pub(crate) adjustment_active_candidate: Option<(
        dreamvm_term::RegionSetLiteralMessageLane,
        dreamvm_term::RegionSetLiteralMessageOrdinal,
    )>,
}

impl PendingMessageQueueDataConversion {
    fn new() -> Self {
        Self {
            frontier: None,
            acceptance_frontier: [None; 3],
            cursors: [None; 3],
            lane_positions: [0; 3],
            adjustment_slice_messages: 0,
            adjustment_slice_raw_units: 0,
            adjustment_slice_raw_limit: None,
            adjustment_slice_open: false,
            adjustment_active_candidate: None,
        }
    }
}

/// Capacity and marker reserved before publishing the requested queue mode.
#[doc(hidden)]
pub struct PreparedMessageQueueDataConversion {
    marker: crate::inbox::PreparedMessageQueueDataConversionMarker,
    signal: crate::inbox::PreparedResidentSignalBatch,
}

/// One accepted rootless system task in original target arrival order.
#[derive(Debug)]
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the pre-reserved FIFO holder receives its admitted reply or source without allocation after signal withdrawal"
)]
pub enum PendingInternalSystemTask {
    /// Code check owed to the selected purge coordinator.
    CodeCheck(PendingInternalSystemCodeCheck),
    /// Retired persistent literal area awaiting its original target operation.
    LiteralRelease(PendingPersistentLiteralRelease),
    /// Requested off-heap mode waiting at its original Inbox position.
    MessageQueueDataConversion(PendingMessageQueueDataConversion),
}

impl PendingInternalSystemTask {
    /// Number of public code checks accepted before this internal request.
    #[must_use]
    pub fn public_predecessors(&self) -> usize {
        match self {
            Self::CodeCheck(request) => request.public_predecessors,
            Self::LiteralRelease(request) => request.public_predecessors,
            Self::MessageQueueDataConversion(_) => 0,
        }
    }

    fn set_public_predecessors(&mut self, count: usize) {
        match self {
            Self::CodeCheck(request) => request.public_predecessors = count,
            Self::LiteralRelease(request) => request.public_predecessors = count,
            Self::MessageQueueDataConversion(_) => assert_eq!(
                count, 0,
                "queue conversion has no public signal-task predecessors"
            ),
        }
    }

    #[allow(
        dead_code,
        reason = "the exhaustive detached ownership contract is compile-checked"
    )]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::CodeCheck(request) => request.assert_gc_field_contract(),
            Self::LiteralRelease(request) => {
                let PendingPersistentLiteralRelease {
                    source,
                    kind,
                    completion,
                    dependency,
                    native_phase,
                    public_predecessors,
                    ..
                } = request;
                let _: &dreamvm_term::ResidentLiteralArea = source;
                let _: &crate::RuntimeLiteralReleaseKind = kind;
                let _: &crate::LiteralReleaseCompletionReceipt = completion;
                let _: &PersistentLiteralReleaseDependency = dependency;
                let _: &PersistentLiteralReleaseNativePhase = native_phase;
                let _: &usize = public_predecessors;
            }
            Self::MessageQueueDataConversion(request) => {
                let _: &Option<[Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3]> =
                    &request.frontier;
                let _: &[Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3] =
                    &request.cursors;
            }
        }
    }
}

/// The finite original-call dependency before literal collection may mark roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum PersistentLiteralReleaseDependency {
    /// The target execution owner has not yet captured its original request.
    Uncaptured,
    /// Let only this original persistent-term request publish or terminate.
    PersistentTerm(std::num::NonZeroU64),
    /// No original request remains between its source and rooted publication.
    Ready,
}

/// Progress retained by the original native literal-release request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum PersistentLiteralReleaseNativePhase {
    /// No collection has completed for this request.
    Major,
    /// The original Major completed; keep its source quiescent until copying.
    Copy {
        /// The original prospective allocation has already been reported.
        max_heap_reported: bool,
    },
}

/// Source custody retained by the original internal system-task queue.
#[derive(Debug)]
#[doc(hidden)]
pub struct PendingPersistentLiteralRelease {
    /// Exact immutable source retained until target copy or heap death.
    pub source: dreamvm_term::ResidentLiteralArea,
    /// Original source family, preserving persistent request dependencies.
    pub kind: RuntimeLiteralReleaseKind,
    /// Queue acknowledgement completed only after the target operation ends.
    pub completion: LiteralReleaseCompletionReceipt,
    /// Captured once by the original execution owner before any marking.
    pub dependency: PersistentLiteralReleaseDependency,
    pub(crate) native_phase: PersistentLiteralReleaseNativePhase,
    pub(crate) public_predecessors: usize,
    /// Frozen source-lane boundaries captured when this original signal is
    /// admitted into the system-task FIFO.
    pub(crate) unread_frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    /// Next source-lane ordinal whose literal edges remain to be copied.
    pub(crate) unread_cursors: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    /// Per-handle_cla message cadence, retained on physical retry and reset
    /// only after a genuine semantic budget slice.
    pub(crate) unread_slice_messages: usize,
    /// Raw work in the current handle_cla call, including its entry unit.
    pub(crate) unread_slice_raw_units: u64,
    /// Chosen handler-local allowance, separate from the outer signal limit.
    pub(crate) unread_slice_raw_limit: Option<u64>,
    /// A Service retry preserves this handler invocation and its entry unit.
    pub(crate) unread_slice_open: bool,
    /// A scanned message whose literal copy refused before publication.
    pub(crate) unread_partial: Option<dreamvm_term::RegionSetLiteralMessageProgress>,
    /// Result of the one post-unread OTP literal-area GC-need check.
    pub(crate) unread_gc_need: Option<bool>,
    /// A yielded post-unread check uses OTP's stretch-yield-limit resume arm.
    pub(crate) unread_gc_need_deferred_once: bool,
    /// Extra semantic release debit, settled after post-Major relocation.
    pub(crate) release_gc_reductions: Option<u32>,
    /// Whether the frozen unread prefix has captured this Inbox's lane ends.
    pub(crate) unread_started: bool,
}

/// Stable unread-message progress for one original literal-release signal.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct PersistentLiteralReleaseScanState {
    /// Frozen lane boundaries, in SameOwner/Priority/Ordinary order.
    pub frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    /// Lane-local cursors already committed by the source owner.
    pub cursors: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    /// A scan-only message whose copy must resume without rescanning.
    pub partial: Option<dreamvm_term::RegionSetLiteralMessageProgress>,
    /// Handler-local budget left after semantic work already committed in
    /// this same slice. Native homes have no BEAM quota.
    pub budget: Option<dreamvm_term::RegionSetLiteralMessageBudget>,
}

impl PendingPersistentLiteralRelease {
    /// Read the once-only semantic debit from the completed old-area copy.
    #[doc(hidden)]
    #[must_use]
    pub fn release_gc_reductions(&self) -> Option<u32> {
        self.release_gc_reductions
    }

    /// Retain the semantic debit after the original copy commits.
    #[doc(hidden)]
    pub fn set_release_gc_reductions(&mut self, reductions: u32) {
        assert!(
            self.release_gc_reductions.replace(reductions).is_none(),
            "one literal area copy records its semantic debit once"
        );
    }

    /// Record semantic progress from one committed or refused message pass.
    pub(crate) fn record_message_progress(
        &mut self,
        progress: &[dreamvm_term::RegionSetLiteralMessageProgress],
    ) -> u64 {
        let mut added_units = 0u64;
        for item in progress {
            let lane = match item.lane {
                dreamvm_term::RegionSetLiteralMessageLane::SameOwner => 0,
                dreamvm_term::RegionSetLiteralMessageLane::Priority => 1,
                dreamvm_term::RegionSetLiteralMessageLane::Ordinary => 2,
            };
            let completed_before =
                self.unread_cursors[lane].is_some_and(|cursor| item.lane_ordinal <= cursor);
            let partial_before = self.unread_partial.is_some_and(|partial| {
                partial.lane == item.lane && partial.lane_ordinal == item.lane_ordinal
            });
            if item.scan_committed && !completed_before && !partial_before {
                let scanned_units = (item.scanned_fragment_words / 128) as u64;
                added_units = added_units.saturating_add(scanned_units);
                self.unread_slice_messages = self.unread_slice_messages.saturating_add(1);
                if self.unread_slice_messages.is_multiple_of(25) {
                    added_units = added_units.saturating_add(1);
                }
            }
            if item.copy_committed && !completed_before {
                if item.literal_semantic_words != 0 {
                    added_units = added_units
                        .saturating_add((item.scanned_fragment_words / 128) as u64)
                        .saturating_add((item.literal_semantic_words / 16) as u64);
                }
                self.unread_cursors[lane] = Some(
                    self.unread_cursors[lane]
                        .map_or(item.lane_ordinal, |cursor| cursor.max(item.lane_ordinal)),
                );
                self.unread_partial = None;
            } else if item.scan_committed && !completed_before {
                self.unread_partial = Some(*item);
            }
        }
        self.unread_slice_raw_units = self.unread_slice_raw_units.saturating_add(added_units);
        added_units
    }
}

/// Preallocated code-check prefix and its original reply withdrawal storage.
#[doc(hidden)]
pub struct PreparedInternalSystemCodeChecks {
    modules: Vec<(AtomIndex, usize)>,
    requests: Vec<PendingInternalSystemCodeCheck>,
}

impl std::ops::Deref for PreparedInternalSystemCodeChecks {
    type Target = [(AtomIndex, usize)];

    fn deref(&self) -> &Self::Target {
        &self.modules
    }
}

impl<'a> IntoIterator for &'a PreparedInternalSystemCodeChecks {
    type Item = &'a (AtomIndex, usize);
    type IntoIter = std::slice::Iter<'a, (AtomIndex, usize)>;

    fn into_iter(self) -> Self::IntoIter {
        self.modules.iter()
    }
}

impl IntoIterator for PreparedInternalSystemCodeChecks {
    type Item = (AtomIndex, usize);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.modules.into_iter()
    }
}

/// Rootless internal code check used by the selected purge coordinator.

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

impl PendingInternalSystemCodeCheck {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self {
            requester,
            request_id,
            module,
        } = self;
        let _: &Pid = requester;

        let _: &PendingSystemTaskRequestId = request_id;
        let _: &AtomIndex = module;
    }
}

/// Immutable metadata for one accepted selected system task whose reply has
/// not yet been published.
///
/// The request identifier remains rooted in the target process. Scheduler
/// code may use this snapshot only to prepare a destination-owned reply and
/// must commit removal through the matching [`Process`] method afterwards.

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

    /// Shared rootless selected wait handles for the exact candidate cohort.
    ///
    /// Clones observe one stable caller-ingress completion. The target request
    /// retains the sole prepared producer and publishes one Boolean verdict.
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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

        let _: &Vec<(Pid, dreamvm_resources::ProcessLivenessWait)> = replies;
        let _: &Option<PendingPurgeCompletion> = completion;
        let _: fn(&PendingPurgePurpose) = PendingPurgePurpose::assert_gc_field_contract;
        let _: fn(&PendingPurgeCompletion) = PendingPurgeCompletion::assert_gc_field_contract;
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Return(shape) => shape.assert_gc_field_contract(),
            Self::ResumeLoadBinary => {}
        }
    }
}

impl PurgeReturnShape {
    /// Compile-time ownership contract for purge result selection.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
/// logical interpreter stack; the remaining five describe tracked binary virtual
/// heaps and the message-buffer projection. Because one element (`stack_size`)
/// is only reachable from the target's own dispatch context, the whole key is
/// served through one owner-routed introspection snapshot for a consistent
/// point-in-time view. This struct carries the heap-derived values gathered at
/// the serve point, where the `Process` is in hand; the interpreter
/// threads its logical stack words, including continuations, alongside for
/// the `stack_size` element.
///
/// # Heap-word projection
///
/// `heap_size` and `old_heap_size` observe occupied contiguous direct words. In those
/// same units, `recent_size` is the original mature young prefix, corresponding
/// to OTP's `HIGH_WATER - HEAP_START`. Fresh appends leave that prefix unchanged;
/// collection replaces it with surviving young words. It is not a fresh-word
/// count or total young occupancy.
///
/// `mbuf_size` observes direct words in installed message fragments, which
/// remain outside the contiguous heap until collection incorporates them.
/// Fragment placement belongs only to the fresh suffix, so it never overlaps
/// `recent_size`. These fields do not establish complete boxed-cold geometry
/// parity. Semantic max-heap admission uses its separate qualified stopped
/// occupancy.
/// `heap_block_size` and `old_heap_block_size` report the current generation
/// capacities, and the interpreter supplies `stack_size`.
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
    /// Installed message-fragment direct words outside the contiguous heap.
    pub mbuf_size: usize,
    /// Original mature prefix in young direct words (OTP
    /// `HIGH_WATER - HEAP_START`), excluding the fresh suffix.
    pub recent_size: usize,
    /// Old-generation live word count (OTP `OLD_HTOP - OLD_HEAP`):
    /// `heap.old_len()`.
    pub old_heap_size: usize,
    /// Young-generation live word count (OTP `HEAP_TOP - HEAP_START`):
    /// `heap.young_contiguous_len`.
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
    fn from_gc(heap: dreamvm_gc::ProcessHeapObservation) -> Self {
        Self {
            old_heap_block_size: heap.old_limit,
            heap_block_size: heap.young_limit,
            mbuf_size: heap.young_len - heap.young_contiguous_len,
            recent_size: heap.young_survivor_len,
            old_heap_size: heap.old_len,
            heap_size: heap.young_contiguous_len,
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
    /// Exact requested extent of the sole published B5 backing allocation.
    /// Excludes external manifests and unpublished transaction candidates.
    pub allocated_backing_bytes: usize,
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

/// One rootless entry in the process-owned bounded saved-call history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedCallEvent {
    /// An original external function call.
    Mfa(erly_symbols::Atom, erly_symbols::Atom, u32),
    /// An accepted send, including a send whose local destination is gone.
    Send,
    /// Removal of an actually matched mailbox message.
    Receive,
    /// Execution of a receive timeout branch.
    Timeout,
}

/// Scalar and identity-only process-control snapshot for selected process_info.

#[derive(Clone)]
#[doc(hidden)]
pub enum SelectedProcessInfoLink {
    /// An ordinary process relationship.
    Pid(Pid),
    /// A live canonical port owner relationship.
    Port(DreamPort),
}

#[derive(Clone)]
#[doc(hidden)]
pub struct SelectedProcessInfoSnapshot {
    pub pid: Pid,
    pub sensitive: bool,
    pub links: Vec<SelectedProcessInfoLink>,
    pub monitors: Vec<OutgoingMonitorTarget>,
    pub port_monitors: Vec<PortMonitorOut>,
    pub suspending: Vec<(Pid, u32, u32)>,
    pub priority: ProcessPriority,
    /// Captured priority link/monitor owners; the registry joins alias owners.
    pub priority_messages: bool,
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
    pub last_calls: Vec<SavedCallEvent>,
    pub group_leader: Option<Pid>,
    pub trace_flags: u32,
    pub min_bin_vheap_current: usize,
    pub message_queue_data_off_heap: bool,
    pub parent: Option<Pid>,
    pub async_dist: bool,
    pub gc_info: GcInfoSnapshot,
    pub binary: Vec<(usize, usize, usize)>,
}

/// Requested owned collections in a selected process-info snapshot.
///
/// Scalar fields are always captured. An unrequested collection is empty;
/// `monitors` includes both process and Port monitor targets. The caller derives
/// these fields from its already validated request keys before this observation.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct SelectedProcessInfoFields {
    pub links: bool,
    pub monitors: bool,
    pub monitored_by: bool,
    pub suspending: bool,
    pub last_calls: bool,
    pub binary: bool,
}

impl SelectedProcessInfoFields {
    const ALL: Self = Self {
        links: true,
        monitors: true,
        monitored_by: true,
        suspending: true,
        last_calls: true,
        binary: true,
    };
}

/// Target-local selected sequential-trace snapshot with one pinned label.

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SelectedProcessInfoSeqTraceSnapshot {
    pub label_pin: usize,
    pub flags: i64,
    pub serial: i64,
    pub sender: dreamvm_resources::SeqTraceSender,
    pub last_count: i64,
}

/// One-shot publication partition for a taskless introspection source.
#[doc(hidden)]
pub struct SelectedTasklessIntrospectSourcePartition<'slot> {
    slot: &'slot mut ExecutionWord,
}

impl SelectedTasklessIntrospectSourcePartition<'_> {
    /// Publish one opaque imported value into the pre-counted holder.
    pub fn publish(self, mut built: dreamvm_gc::ProcessBuiltTerm) {
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(self.slot);
        drop(literal_area_admissions);
    }
}

/// Stable OTP-visible lifecycle class captured without cloning exit reasons.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedProcessInfoStatus {
    Runnable,
    Running,
    Waiting,
    Suspended,
    Exiting,
}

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
            allocated_backing_bytes: heap.allocated_backing_bytes,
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
                mbuf_size: heap.young_len - heap.young_contiguous_len,
                recent_size: heap.young_survivor_len,
                old_heap_size: heap.old_len,
                heap_size: heap.young_contiguous_len,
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
    /// Suspended on a blocking-I/O BIF trap (K1): a socket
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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

pub struct ProcessFlags {
    /// The original receive has accepted a finite or infinity timeout.
    ///
    /// OTP's F_TIMO keeps classification across unmatched wakes even when no
    /// finite timer exists. Matching removal or Timeout clears this flag.
    pub receive_timeout_started: bool,

    /// Whether this process traps exit signals as messages.
    ///
    /// When `true`, exit signals from linked processes arrive in the mailbox
    /// as `{'EXIT', From, Reason}` tuples instead of killing the process.
    /// Normal exits (`reason = normal`) always deliver a message when
    /// `trap_exit = true`.
    ///
    /// OTP: `F_TRAP_EXIT` (`1 << 22`).
    pub trap_exit: bool,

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

    /// This process is a fiber: its entire execution is one `FiberFuture` in
    /// `pending_trap`, and the scheduler resumes it through the fiber-aware
    /// branch of `resume_completed_traps` (reading [`Process::fiber_park`]),
    /// never through the bytecode dispatch loop. Gates that branch with zero
    /// overhead on the non-fiber trap path.
    pub is_fiber: bool,

    /// Rare flags lazily allocated to keep `ProcessFlags` compact (`<= 32 B`)
    /// and zero-allocation on ordinary spawns.
    pub(crate) rare_flags: Option<Box<ProcessRareFlags>>,
}

/// Rare process flags allocated in an out-of-line box on first non-default write.
#[derive(Debug)]
pub struct ProcessRareFlags {
    /// Minimum heap size in term slots (BEAM `min_heap_size` process flag).
    pub min_heap_size: usize,

    /// `process_flag(max_heap_size, Size)`: configured heap limit in BEAM words.
    pub max_heap_size: Option<usize>,

    /// Whether to kill the process when `max_heap_size` is exceeded.
    pub max_heap_size_kill: bool,

    /// Whether to emit an error-logger message when `max_heap_size` is exceeded.
    pub max_heap_size_error_logger: bool,

    /// Whether shared off-heap binaries participate in the maximum-heap
    /// policy.
    pub max_heap_size_include_shared_binaries: bool,

    /// `process_flag(fullsweep_after, N)`: major GC after N minor GCs.
    pub fullsweep_after: Option<u32>,

    /// Self-GC and system-task explicit GC request.
    pub gc_request: Option<GcRequest>,

    /// Subscription counter for the `monitor_nodes` per-process flag.
    pub monitor_nodes: Vec<MonitorNodesOpts>,

    /// Selected `process_flag/2` refcounts for each normalized node-monitor
    /// option set.
    pub monitor_nodes_refcounts: Vec<(MonitorNodesOpts, usize)>,

    /// Sessions whose low message-queue edge is armed, paired with the exact
    /// configuration version.
    pub system_monitor_msgq_low: Vec<(u64, u64)>,

    /// The tracer PID receiving trace events for this process.
    pub tracer: Option<Pid>,

    /// `process_flag(save_calls, N)` -- enable recent-call ring buffer.
    pub save_calls_depth: Option<usize>,

    /// `process_flag(error_handler, Module)`: the module to call when an
    /// undefined function is invoked on this process.
    pub error_handler: Option<AtomIndex>,

    /// Active resident token. Its arbitrary label is one exact process-heap
    /// word visited only through the process root authority.
    pub(crate) seq_trace_token: Option<ResidentSeqTraceToken>,
}

static DEFAULT_RARE_FLAGS: ProcessRareFlags = ProcessRareFlags {
    min_heap_size: dreamvm_gc::INITIAL_HEAP_SIZE,
    max_heap_size: None,
    max_heap_size_kill: true,
    max_heap_size_error_logger: true,
    max_heap_size_include_shared_binaries: false,
    fullsweep_after: None,
    gc_request: None,
    monitor_nodes: Vec::new(),
    monitor_nodes_refcounts: Vec::new(),
    system_monitor_msgq_low: Vec::new(),
    tracer: None,
    save_calls_depth: None,
    error_handler: None,
    seq_trace_token: None,
};

impl Default for ProcessRareFlags {
    fn default() -> Self {
        Self {
            min_heap_size: dreamvm_gc::INITIAL_HEAP_SIZE,
            max_heap_size: None,
            max_heap_size_kill: true,
            max_heap_size_error_logger: true,
            max_heap_size_include_shared_binaries: false,
            fullsweep_after: None,
            gc_request: None,
            monitor_nodes: Vec::new(),
            monitor_nodes_refcounts: Vec::new(),
            system_monitor_msgq_low: Vec::new(),
            tracer: None,
            save_calls_depth: None,
            error_handler: None,
            seq_trace_token: None,
        }
    }
}

impl ProcessRareFlags {
    fn assert_gc_field_contract(&self) {
        let Self {
            min_heap_size,
            max_heap_size,
            max_heap_size_kill,
            max_heap_size_error_logger,
            max_heap_size_include_shared_binaries,
            fullsweep_after,
            gc_request,
            monitor_nodes,
            monitor_nodes_refcounts,
            system_monitor_msgq_low,
            tracer,
            save_calls_depth,
            error_handler,
            seq_trace_token,
        } = self;
        let _: &usize = min_heap_size;
        let _: &Option<usize> = max_heap_size;
        let _: &bool = max_heap_size_kill;
        let _: &bool = max_heap_size_error_logger;
        let _: &bool = max_heap_size_include_shared_binaries;
        let _: &Option<u32> = fullsweep_after;
        let _: &Option<GcRequest> = gc_request;
        let _: &Vec<MonitorNodesOpts> = monitor_nodes;
        let _: &Vec<(MonitorNodesOpts, usize)> = monitor_nodes_refcounts;
        let _: &Vec<(u64, u64)> = system_monitor_msgq_low;
        let _: &Option<Pid> = tracer;
        let _: &Option<usize> = save_calls_depth;
        let _: &Option<AtomIndex> = error_handler;
        let _: &Option<ResidentSeqTraceToken> = seq_trace_token;
        let _: fn(&MonitorNodesOpts) = MonitorNodesOpts::assert_gc_field_contract;
        let _: fn(&GcRequest) = GcRequest::assert_gc_field_contract;
    }
}

impl std::ops::Deref for ProcessFlags {
    type Target = ProcessRareFlags;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.rare_flags.as_deref().unwrap_or(&DEFAULT_RARE_FLAGS)
    }
}

impl std::ops::DerefMut for ProcessFlags {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.rare_flags
            .get_or_insert_with(|| Box::new(ProcessRareFlags::default()))
    }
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

struct PreparedResidentIoReplyWaiterAdmission {
    observer: Pid,
    reply_as: DreamRef,
    target: Option<OutgoingMonitorTarget>,
    slot: IoReplyCell,
}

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
#[doc(hidden)]
pub struct ResidentIoReply {
    reply: DetachedTerm,
    shape: ProcessDetachedIoReplyShape,
}

impl ResidentIoReply {
    /// Consume the classified body into its closed scalar shape and owner.
    pub fn into_parts(self) -> (bool, DetachedTerm) {
        (
            self.shape == ProcessDetachedIoReplyShape::PositiveInteger,
            self.reply,
        )
    }
}

/// One synchronous I/O reply rendezvous cell.
///
/// The shared cell may outlive the resident call which registered it, but its
/// ready value has one move-only owner. Under migration that owner is a
/// [`DetachedTerm`] awaiting installation in the exact resumed process heap;
/// no `Term`, raw word, or heap authority crosses the async boundary.
#[doc(hidden)]
pub type IoReplyCell = Arc<Mutex<Option<ResidentIoReply>>>;

/// One selected sibling-control reply rendezvous cell.
///
/// Selected process introspection uses its purpose-specific caller-ingress
/// fence. This older registry remains only for sibling suspend, resume, and
/// timer acknowledgements. Its ready value owns one immutable result recipe
/// until the requester installs it in its exact heap.
#[doc(hidden)]
pub type IntrospectReplyCell = Arc<Mutex<Option<OwnedTerm>>>;

impl Default for ProcessFlags {
    fn default() -> Self {
        Self {
            receive_timeout_started: false,
            trap_exit: false,
            priority: ProcessPriority::Normal,
            async_dist: false,
            sensitive: false,
            kernel_mask: KernelMask::EMPTY,
            trace_flags: 0,
            system_process: false,
            is_fiber: false,
            rare_flags: None,
        }
    }
}

impl ProcessFlags {
    /// Compile-time tripwire for root-bearing process flags.
    ///
    /// `seq_trace_token.label` is the only arbitrary term retained here. The
    /// exhaustive owner pattern prevents a future flag from bypassing the
    /// scheduler root inventory.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self {
            receive_timeout_started,
            trap_exit,
            priority,
            async_dist,
            sensitive,
            kernel_mask,
            trace_flags,
            system_process,
            is_fiber,
            rare_flags,
        } = self;
        let _: &bool = receive_timeout_started;
        let _: &bool = trap_exit;
        let _: &ProcessPriority = priority;
        let _: &bool = async_dist;
        let _: &bool = sensitive;
        let _: &KernelMask = kernel_mask;
        let _: &u32 = trace_flags;
        let _: &bool = system_process;
        let _: &bool = is_fiber;
        let _: fn(&ProcessPriority) = ProcessPriority::assert_gc_field_contract;
        if let Some(rare_flags) = rare_flags {
            rare_flags.assert_gc_field_contract();
        }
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    /// Explicit scheduler binding using BEAM's one-based scheduler ID.
    ///
    /// `None` permits ordinary placement. This is a binding request, not the
    /// scheduler home selected for an unbound process.
    /// Direct Rust scheduler admission accepts only its own scheduler ID.
    /// A bound BEAM process waits while that scheduler is offline.
    pub scheduler_binding: Option<core::num::NonZeroUsize>,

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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    snapshot: SpawnDefaults,
}

thread_local! {
    // This is a read cache, not a VM-state access channel. The store id and
    // generation prevent a scheduler thread that drives a different VM later
    // from reusing the prior VM's snapshot. Cache the scalar value rather
    // than its Arc so this thread cannot retain a dead VM's allocation.
    static SPAWN_DEFAULTS_CACHE: std::cell::RefCell<Option<SpawnDefaultsCache>> =
        const { std::cell::RefCell::new(None) };
}

impl SpawnDefaultsStore {
    /// Compile-time ownership contract for the shared spawn-default store.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
                return cached.snapshot.clone();
            }

            let (snapshot, observed_generation) = loop {
                let before = self.generation.load(Ordering::Acquire);
                let snapshot = self.current.load_full();
                let after = self.generation.load(Ordering::Acquire);
                if before == after {
                    break (snapshot, after);
                }
            };
            let defaults = snapshot.as_ref().clone();
            *cache = Some(SpawnDefaultsCache {
                store_id: self.id,
                generation: observed_generation,
                snapshot: defaults.clone(),
            });
            defaults
        })
    }

    /// Prepare a default update and prior result outside the writer lock.
    ///
    /// Preparation may allocate or reenter this store. An intervening writer
    /// retries against its current generation. Installation only publishes the
    /// prepared terminal; refusal leaves the snapshot and generation unchanged.
    ///
    /// # Errors
    ///
    /// Returns the preparation or installation callback's error without
    /// publishing the candidate defaults.
    pub fn commit_system_flag_after<C, R, E>(
        &self,
        mut update: impl FnMut(&mut SpawnDefaults),
        mut prepare: impl FnMut(&SpawnDefaults) -> Result<C, E>,
        install: impl FnOnce(C) -> Result<R, E>,
    ) -> Result<R, E> {
        loop {
            let (prior, generation) = {
                let _writer = self
                    .writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (
                    self.current.load_full(),
                    self.generation.load(Ordering::Relaxed),
                )
            };
            let mut next = prior.as_ref().clone();
            update(&mut next);
            let next = Arc::new(next);
            let prepared = prepare(&prior)?;
            let writer = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.generation.load(Ordering::Relaxed) != generation {
                drop(writer);
                drop(prepared);
                continue;
            }
            let result = install(prepared)?;
            self.current.store(next);
            self.generation.fetch_add(1, Ordering::Release);
            return Ok(result);
        }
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

/// Portable descriptor for a zero-environment local closure passed to an
/// untraced local `spawn` / `spawn_monitor` / `spawn_opt`, avoiding Fragment
/// sealing on the parent and Fragment heap-copy planning on the child.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct PortableZeroEnvFun {
    pub module: dreamvm_term::AtomIndex,
    pub function: dreamvm_term::AtomIndex,
    pub creator: Pid,
    pub new_uniq: Option<[u8; 16]>,
    pub arity: u32,
    pub fun_label: u32,
    pub index: u32,
    pub old_index: i32,
    pub old_uniq: u32,
}

/// Zero-fragment portable spawn argument for untraced local BEAM births.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum FastSpawnArg {
    Nil,
    EmptyTuple,
    Small(i64),
    Atom(erly_symbols::Atom),
    LocalPid(Pid),
    LocalZeroEnvFun(Box<PortableZeroEnvFun>),
}

/// Inline-first argument carrier for [`SpawnIntent::FastMfa`], avoiding even a
/// `Vec` heap allocation for common 0-, 1-, and 2-argument spawns (`[CallerPid]`
/// and `erlang:apply(Fun, [])`).
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum FastSpawnArgs {
    Inline2 { buf: [FastSpawnArg; 2], len: u8 },
    Boxed(Box<[FastSpawnArg]>),
}

impl FastSpawnArgs {
    #[must_use]
    pub const fn empty() -> Self {
        Self::Inline2 {
            buf: [FastSpawnArg::Nil, FastSpawnArg::Nil],
            len: 0,
        }
    }

    #[must_use]
    pub fn as_slice(&self) -> &[FastSpawnArg] {
        match self {
            Self::Inline2 { buf, len } => &buf[..usize::from(*len)],
            Self::Boxed(slice) => slice,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Either canonical owned-term spawn arguments or zero-fragment [`FastSpawnArgs`].
#[doc(hidden)]
#[derive(Debug)]
pub enum SpawnIntentArgs {
    Owned(Vec<OwnedTerm>),
    Fast(FastSpawnArgs),
}

impl SpawnIntentArgs {
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Owned(args) => args.len(),
            Self::Fast(args) => args.len(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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

        /// Canonical cross-owner arguments in call order.
        ///
        /// An exact vector is used here because a valid MFA may have arity
        /// zero, while [`dreamvm_term::OwnedTermCohort`] deliberately rejects an empty
        /// cohort. Producers still validate common backing before converting
        /// a nonempty cohort into this retained purpose holder.
        args: Vec<OwnedTerm>,
    },
    /// Zero-fragment untraced local MFA spawn intent (`arity <= 8`).
    #[doc(hidden)]
    FastMfa {
        /// Target module atom.
        module: dreamvm_term::AtomIndex,
        /// Target function name atom.
        function: dreamvm_term::AtomIndex,
        /// Inline or boxed fast arguments.
        args: FastSpawnArgs,
    },
    /// Spawn-a-fun intent recorded by `spawn_opt(Fun, _)` when `Fun`'s
    /// arity does not match the empty arg list. The scheduler dispatches
    /// the child to exit with `{badarity, {Fun, []}}` on its first slot;
    /// the parent has already observed a real pid synchronously. This
    /// matches OTP's `spawn_opt(F, O) when is_function(F) -> spawn_opt(
    /// erlang, apply, [F, []], O)` lowering without depending on the
    /// `erlang:apply/2` BIF being resolvable at the time of spawn.
    BadArityFun {
        /// Shared immutable fun value awaiting child installation.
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
        /// Shared immutable tuple awaiting child installation.
        tuple: OwnedTerm,
    },
}

impl SpawnIntent {
    /// Compile-time ownership contract for a child entry intent.
    /// Arguments and error payloads are detached at the parent-child boundary.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Mfa {
                module,
                function,
                args,
            } => {
                let _: &AtomIndex = module;
                let _: &AtomIndex = function;

                let _: &Vec<OwnedTerm> = args;
            }
            Self::FastMfa {
                module,
                function,
                args,
            } => {
                let _: &AtomIndex = module;
                let _: &AtomIndex = function;
                let _: &FastSpawnArgs = args;
            }
            Self::BadArityFun { closure } => {
                let _: &OwnedTerm = closure;
            }
            Self::BadFunTuple { tuple } => {
                let _: &OwnedTerm = tuple;
            }
        }
    }

    /// Retain one prepared child argument cohort until exact child admission.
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

    /// Retain either canonical or zero-fragment child arguments until admission.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_mfa_args(
        module: dreamvm_term::AtomIndex,
        function: dreamvm_term::AtomIndex,
        args: SpawnIntentArgs,
    ) -> Self {
        match args {
            SpawnIntentArgs::Owned(args) => Self::Mfa {
                module,
                function,
                args,
            },
            SpawnIntentArgs::Fast(args) => Self::FastMfa {
                module,
                function,
                args,
            },
        }
    }

    /// Retain one prepared bad-arity fun until exact child admission.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_bad_arity_fun(closure: OwnedTerm) -> Self {
        Self::BadArityFun { closure }
    }

    /// Retain one prepared bad-fun tuple until exact child admission.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_bad_fun_tuple(tuple: OwnedTerm) -> Self {
        Self::BadFunTuple { tuple }
    }

    /// The module atom this intent targets (when one applies). Used by
    /// the code server's purge orchestration to find processes pending
    /// dispatch into a soon-to-be-replaced module. `BadArityFun` and
    /// `BadFunTuple` intents have no MFA-level target (the child will exit
    /// before dispatch), so they return `None`.
    pub fn module_atom(&self) -> Option<&dreamvm_term::AtomIndex> {
        match self {
            SpawnIntent::Mfa { module, .. } | SpawnIntent::FastMfa { module, .. } => Some(module),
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Demonitor | Self::ReplyDemonitor => {}
        }
    }
}

/// The origin half of a port monitor placed by a process
/// (`erlang:monitor(port, PortOrName)`).
///
/// Stored in `ProcessRareState`'s `port_monitors_out` map keyed by the monitor
/// ref. The port half -- the observer entry that drives
/// `port_info(monitored_by)` and the port-death DOWN -- lives in
/// `dreamvm_port::PortTable`'s `monitored_by` set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortMonitorOut {
    /// Immutable original table home, retained after the Port closes so
    /// demonitor can remove its pending target-side DOWN through that home.
    pub home: usize,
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
#[doc(hidden)]
#[must_use = "a prepared port-monitor origin must commit before release"]
pub struct PreparedPortMonitorOrigin<'process> {
    process: &'process mut Process,
    monitor_ref: DreamRef,
}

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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self { home, port, name } = self;
        let _: &usize = home;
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
    entries: rustc_hash::FxHashMap<RefRegistryKey, (DreamRef, V)>,
}

impl<V> RefRegistryMap<V> {
    /// Compile-time ownership contract for the registry's own storage.
    /// The caller remains responsible for linking the value type's contract.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_storage_contract(&self) {
        let Self { domain, entries } = self;
        let _: &VmIdentityDomain = domain;
        let _: &rustc_hash::FxHashMap<RefRegistryKey, (DreamRef, V)> = entries;
    }

    pub(crate) fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            entries: rustc_hash::FxHashMap::default(),
        }
    }

    fn domain(&self) -> &VmIdentityDomain {
        &self.domain
    }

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

    /// Look up the retained reference and value by their VM-qualified identity.
    pub fn get_key_value(&self, reference: &DreamRef) -> Option<(&DreamRef, &V)> {
        let key = RefRegistryKey::for_domain(reference, self.domain())?;
        self.entries
            .get(&key)
            .map(|(reference, value)| (reference, value))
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
    entries: rustc_hash::FxHashMap<RefRegistryKey, DreamRef>,
}

impl RefRegistrySet {
    /// Compile-time ownership contract for reference-only set storage.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self { domain, entries } = self;
        let _: &VmIdentityDomain = domain;
        let _: &rustc_hash::FxHashMap<RefRegistryKey, DreamRef> = entries;
    }

    fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            entries: rustc_hash::FxHashMap::default(),
        }
    }

    fn domain(&self) -> &VmIdentityDomain {
        &self.domain
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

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
    entries: rustc_hash::FxHashMap<PidRegistryKey, (Pid, V)>,
}

impl<V> PidRegistryMap<V> {
    /// Compile-time ownership contract for the registry's own storage.
    /// The caller remains responsible for linking the value type's contract.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_storage_contract(&self) {
        let Self { domain, entries } = self;
        let _: &VmIdentityDomain = domain;
        let _: &rustc_hash::FxHashMap<PidRegistryKey, (Pid, V)> = entries;
    }

    pub(crate) fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            entries: rustc_hash::FxHashMap::default(),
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self(inner) = self;
        let _: &PortRegistryMap<()> = inner;
        let _: fn(&PortRegistryMap<()>) = PortRegistryMap::<()>::assert_gc_storage_contract;
    }

    fn new(domain: VmIdentityDomain) -> Self {
        Self(PortRegistryMap::new(domain))
    }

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentSignalFoldRequest {
    generation: core::num::NonZeroU64,
}

/// Admission result for the next arrival-ordered selected signal fold.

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
    TimeOffsetChange {
        ref_id: DreamRef,
        tagged: bool,
    },
    AliasMessage {
        alias: DreamRef,
        from: dreamvm_resources::SelectedMessageFrom,
        priority: bool,
    },
}

impl ResidentSignalFoldSnapshot {
    fn prepare_message_plan(self) -> Result<ResidentSignalFoldMessagePlan, ()> {
        self.prepare_message_plan_with_label(false)
    }

    fn prepare_message_plan_with_label(
        self,
        output_label: bool,
    ) -> Result<ResidentSignalFoldMessagePlan, ()> {
        let snapshot = self;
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
            ResidentSignalFoldSnapshot::TimeOffsetChange { ref_id, tagged } => {
                let root_count = 1 + usize::from(tagged);
                let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
                    let tag = if tagged {
                        builder.existing(
                            roots
                                .get(0)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?
                    } else {
                        builder.atom(erly_symbols::Atom::known("CHANGE"))?
                    };
                    let reference = builder.reference(ref_id)?;
                    let kind = builder.atom(erly_symbols::Atom::known("time_offset"))?;
                    let object = builder.atom(erly_symbols::Atom::known("clock_service"))?;
                    let offset = builder.existing(
                        roots
                            .get(usize::from(tagged))
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let message = builder.tuple(&[tag, reference, kind, object, offset])?;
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
                    let output = if output_label {
                        let label = builder.existing(
                            roots
                                .get(root_count - 1)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        builder.tuple(&[message, label])?
                    } else {
                        builder.tuple(&[message])?
                    };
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
            ResidentSignalFoldSnapshot::AliasMessage { .. } => return Err(()),
        };
        Ok(ResidentSignalFoldMessagePlan { plan, root_count })
    }
}

enum DeferredSignalMessageRoots {
    Resident(Vec<ExecutionWord>),
    Owned {
        roles: Vec<OwnedTerm>,
        has_trace_label: bool,
    },
}

struct DeferredReceiveTracePurpose {
    from: dreamvm_resources::SelectedMessageFrom,
    routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
}

enum DeferredMonitorMessagePurpose {
    Down(DreamRef),
    Change(DreamRef),
}

impl DeferredMonitorMessagePurpose {
    fn from_snapshot(snapshot: &ResidentSignalFoldSnapshot) -> Option<Self> {
        match snapshot {
            ResidentSignalFoldSnapshot::Down { ref_id, .. } => Some(Self::Down(ref_id.clone())),
            ResidentSignalFoldSnapshot::TimeOffsetChange { ref_id, .. } => {
                Some(Self::Change(ref_id.clone()))
            }
            _ => None,
        }
    }
}

/// Allocation-complete cancellation of original deferred monitor messages.
#[doc(hidden)]
#[must_use = "a prepared monitor flush must commit or cancel"]
pub struct PreparedDeferredMonitorFlush {
    inbox: Option<crate::inbox::PreparedDeferredMonitorFlush>,
}

/// Original removed builders and tokens, retained solely for post-lease Drop.
/// Any resident words inside these sources are inert and are never projected.
#[doc(hidden)]
#[must_use = "removed deferred messages retire after restoring heap custody"]
#[derive(Default)]
pub struct DeferredMonitorFlushRetirement {
    retired: Vec<(DeferredMessageEntry, Box<Signal>)>,
}

impl DeferredMonitorFlushRetirement {
    #[doc(hidden)]
    pub fn has_reserved_capacity(&self) -> bool {
        self.retired.capacity() != 0
    }

    /// Retire original owners after the heap loan and process restore.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        for (entry, signal) in self.retired {
            for result in [
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(entry))),
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(signal))),
            ] {
                if let Err(incident) = result {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop(incident)
                        }));
                    }
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// One original deferred builder and its frozen ordered event purpose.
#[doc(hidden)]
pub struct DeferredMessageEntry {
    builder: Box<dyn DeferredMessageBuilder>,
    accepted_placement: Option<crate::inbox::SelectedMessagePlacement>,
    receive_trace: Option<DeferredReceiveTracePurpose>,
    monitor_flush: Option<DeferredMonitorMessagePurpose>,
    /// Offset of the resident payload within this builder's root sequence.
    /// Present only for a deferred resident alias message, whose first
    /// original root is the message payload and whose live trace label remains
    /// in the placeholder token.
    resident_payload_root_offset: Option<usize>,
}

impl DeferredMessageEntry {
    fn new(builder: Box<dyn DeferredMessageBuilder>) -> Self {
        Self {
            builder,
            accepted_placement: None,
            receive_trace: None,
            monitor_flush: None,
            resident_payload_root_offset: None,
        }
    }

    #[doc(hidden)]
    pub fn owned_inputs(&self) -> Option<&[OwnedTerm]> {
        self.builder.owned_inputs()
    }

    /// The fixed Fragment mode, if this selected send forbids receiver auto-fit.
    #[doc(hidden)]
    pub fn accepted_fragment_mode(&self) -> Option<crate::InboxMessageDataMode> {
        self.accepted_placement
            .filter(|placement| placement.forces_fragment())
            .map(crate::inbox::SelectedMessagePlacement::mode)
    }

    /// Whether the selected builder returns a payload/label cohort.
    /// Cohort layout also applies when ordinary on-heap fitting is allowed.
    #[doc(hidden)]
    pub fn has_selected_cohort(&self) -> bool {
        self.accepted_placement.is_some()
    }

    fn prepare_selected(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        self.builder.prepare_selected()
    }

    fn selected_partial_root_mut(&mut self) -> Option<&mut ExecutionWord> {
        self.builder.selected_partial_root_mut()
    }

    fn commit_selected_yield(&mut self) {
        self.builder.commit_selected_yield();
    }

    fn visit_execution_word_roots_mut<'roots>(
        &'roots mut self,
        visit: &mut dyn FnMut(&'roots mut ExecutionWord),
    ) {
        self.builder.visit_execution_word_roots_mut(visit);
    }

    #[doc(hidden)]
    pub fn term_root_count(&self) -> usize {
        self.builder.term_root_count()
    }

    fn resident_payload_root_offset(&self) -> Option<usize> {
        self.resident_payload_root_offset
    }
}

enum DeferredMessageRecipe {
    Signal(ResidentSignalFoldSnapshot),
    Message,
    NativeRecipe(crate::inbox::ResidentMessageBuildRecipe),
    PortableSmall(dreamvm_term::PortableSmallMessage),
}

struct DeferredSignalMessageBuilder {
    recipe: DeferredMessageRecipe,
    roots: DeferredSignalMessageRoots,
    selected_send: bool,
}

impl dreamvm_error::DeferredMessageBuilder for DeferredSignalMessageBuilder {
    fn prepare_selected(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let output_label = matches!(
            &self.roots,
            DeferredSignalMessageRoots::Owned {
                has_trace_label: true,
                ..
            }
        );
        let prepared = match &self.recipe {
            DeferredMessageRecipe::Message
            | DeferredMessageRecipe::Signal(ResidentSignalFoldSnapshot::AliasMessage { .. }) => {
                let root_count = 1 + usize::from(output_label);
                if self.selected_send {
                    dreamvm_term::PreparedTermBuildCohortPlan::build(
                        root_count,
                        |builder, roots| {
                            let payload = builder.existing(
                                roots
                                    .get(0)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            if output_label {
                                let label = builder.existing(
                                    roots
                                        .get(1)
                                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                                )?;
                                builder.select_cohort_results(&[payload, label])
                            } else {
                                builder.select_cohort_results(&[payload])
                            }
                        },
                    )
                    .map(|plan| plan.into_transaction_plan())
                } else {
                    PreparedTermBuildPlan::build(root_count, |builder, roots| {
                        let payload = builder.existing(
                            roots
                                .get(0)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let output = if output_label {
                            let label = builder.existing(
                                roots
                                    .get(1)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            builder.tuple(&[payload, label])?
                        } else {
                            builder.tuple(&[payload])?
                        };
                        builder.select_result(output)
                    })
                }
                .map(|plan| ResidentSignalFoldMessagePlan { plan, root_count })
                .map_err(|_| ())
            }
            DeferredMessageRecipe::PortableSmall(small) => {
                // Selected sends publish a payload cohort, while unselected
                // folds retain the deferred receiver's one-message tuple.
                if self.selected_send {
                    dreamvm_term::PreparedTermBuildCohortPlan::build(0, |builder, _| {
                        let payload = small.build_into(builder)?;
                        builder.select_cohort_results(&[payload])
                    })
                    .map(|plan| plan.into_transaction_plan())
                } else {
                    PreparedTermBuildPlan::build(0, |builder, _| {
                        let payload = small.build_into(builder)?;
                        let output = builder.tuple(&[payload])?;
                        builder.select_result(output)
                    })
                }
                .map(|plan| ResidentSignalFoldMessagePlan {
                    plan,
                    root_count: 0,
                })
                .map_err(|_| ())
            }
            DeferredMessageRecipe::NativeRecipe(recipe) => recipe
                .clone()
                .prepare_deferred_message_plan()
                .map(|plan| ResidentSignalFoldMessagePlan {
                    plan,
                    root_count: 0,
                })
                .map_err(|_| ()),
            DeferredMessageRecipe::Signal(snapshot) => snapshot
                .clone()
                .prepare_message_plan_with_label(output_label),
        }
        .map_err(|()| RegionSetTermBuildRejection::Allocation)?;
        let (plan, count) = prepared.into_parts();
        let mut local = Vec::new();
        local
            .try_reserve_exact(count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        local.extend(0..count);
        Ok(PreparedDeferredMessageBuild::new(
            plan,
            local.into_boxed_slice(),
            0,
            match &self.roots {
                DeferredSignalMessageRoots::Resident(_) => {
                    dreamvm_error::DeferredMessageBuildDisposition::Complete { message_count: 1 }
                }
                DeferredSignalMessageRoots::Owned {
                    has_trace_label, ..
                } => dreamvm_error::DeferredMessageBuildDisposition::CompleteSignal {
                    has_trace_label: *has_trace_label,
                },
            },
        ))
    }

    fn owned_inputs(&self) -> Option<&[OwnedTerm]> {
        match &self.roots {
            DeferredSignalMessageRoots::Resident(_) => None,
            DeferredSignalMessageRoots::Owned { roles, .. } => Some(roles),
        }
    }

    fn visit_execution_word_roots_mut<'roots>(
        &'roots mut self,
        visit: &mut dyn FnMut(&'roots mut ExecutionWord),
    ) {
        if let DeferredSignalMessageRoots::Resident(roots) = &mut self.roots {
            for root in roots {
                visit(root);
            }
        }
    }

    fn term_root_count(&self) -> usize {
        match &self.roots {
            DeferredSignalMessageRoots::Resident(roots) => roots.len(),
            DeferredSignalMessageRoots::Owned { .. } => 0,
        }
    }
}

/// One timer in the original recipient's BIF timer cohort.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentBifTimer {
    /// The sole payload remains in the reference's original home wheel.
    Active {
        wheel: dreamvm_timer::TimerWheelRetirementReceipt,
    },
    /// First suspension moved the sole payload out of its original wheel.
    Paused(dreamvm_timer::PausedTimer),
}

impl ResidentBifTimer {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Active { wheel } => {
                let _: &dreamvm_timer::TimerWheelRetirementReceipt = wheel;
            }
            Self::Paused(timer) => timer.assert_detached_root_contract(),
        }
    }
}

/// One original recipient-owned timer cohort, shared only for exact retirement.
#[doc(hidden)]
pub struct RecipientBifTimerCohort {
    entries: Mutex<RecipientBifTimerEntries>,
}

struct RecipientBifTimerEntries {
    timers: RefRegistryMap<ResidentBifTimer>,
    paused: usize,
}

impl std::fmt::Debug for RecipientBifTimerCohort {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RecipientBifTimerCohort")
            .finish_non_exhaustive()
    }
}

impl RecipientBifTimerCohort {
    fn new(domain: VmIdentityDomain) -> Self {
        Self {
            entries: Mutex::new(RecipientBifTimerEntries {
                timers: RefRegistryMap::new(domain),
                paused: 0,
            }),
        }
    }

    fn assert_detached_root_contract(&self) {
        let Self { entries } = self;
        let _: &Mutex<RecipientBifTimerEntries> = entries;
        let _: fn(&RecipientBifTimerEntries) = |state| {
            let RecipientBifTimerEntries { timers, paused } = state;
            let _: &RefRegistryMap<ResidentBifTimer> = timers;
            let _: &usize = paused;
        };
        let _: fn(&ResidentBifTimer) = ResidentBifTimer::assert_detached_root_contract;
    }
}

impl dreamvm_timer::RecipientTimerRetirement for RecipientBifTimerCohort {
    fn retire_active_timer(&self, reference: &DreamRef) {
        let mut entries = self.entries.lock().expect("recipient timer cohort lock");
        // Only scalar active membership may retire here. Paused payloads stay
        // with the recipient and never drop under this lock.
        if matches!(
            entries.timers.get(reference),
            Some(ResidentBifTimer::Active { .. })
        ) {
            let _ = entries.timers.remove(reference);
        }
    }
}

#[cfg(test)]
mod recipient_timer_tests {
    use super::*;
    use dreamvm_timer::{DeliveryKind, SelectedTimerDestination, TimerWheel};

    #[test]
    fn original_wheel_retirement_serializes_with_recipient_pause() {
        let domain = VmIdentityDomain::new();
        let pid = domain.mint_pid(17, 0).unwrap();
        let cohort = Arc::new(RecipientBifTimerCohort::new(domain.clone()));
        let mut wheel = TimerWheel::new_in_domain(domain);
        let mut arm = |value| {
            let reference = wheel.reserve_selected_ref();
            wheel.reserve_selected_insertion().unwrap();
            wheel
                .commit_selected(
                    reference.clone(),
                    100,
                    SelectedTimerDestination::Pid(pid.clone()),
                    OwnedTerm::portable_small(value).unwrap(),
                    DeliveryKind::Bare,
                )
                .unwrap();
            cohort.entries.lock().unwrap().timers.insert(
                reference.clone(),
                ResidentBifTimer::Active {
                    wheel: wheel.retirement_receipt(),
                },
            );
            let owner: Arc<dyn dreamvm_timer::RecipientTimerRetirement> = cohort.clone();
            wheel.attach_recipient_retirement(&reference, Arc::downgrade(&owner));
            reference
        };
        let cancelled = arm(41);
        let paused = arm(43);
        let fired = arm(47);
        // Cancellation wins after a recipient has selected the original ref.
        assert_eq!(wheel.cancel(&cancelled, 30), Some(70));
        assert!(
            wheel
                .take_selected_for_pause(&cancelled, &pid, 30)
                .is_none()
        );
        assert!(
            !cohort
                .entries
                .lock()
                .unwrap()
                .timers
                .contains_key(&cancelled)
        );

        // Pause wins the same exact wheel removal. A later cancel cannot retire
        // or drop the recipient's moved payload under the cohort lock.
        let timer = wheel.take_selected_for_pause(&paused, &pid, 30).unwrap();
        assert_eq!(wheel.cancel(&paused, 30), None);
        assert!(matches!(
            cohort.entries.lock().unwrap().timers.get(&paused),
            Some(ResidentBifTimer::Active { .. })
        ));
        {
            let mut state = cohort.entries.lock().unwrap();
            state
                .timers
                .insert(paused.clone(), ResidentBifTimer::Paused(timer));
            state.paused += 1;
        }
        dreamvm_timer::RecipientTimerRetirement::retire_active_timer(&*cohort, &paused);
        assert!(matches!(
            cohort.entries.lock().unwrap().timers.get(&paused),
            Some(ResidentBifTimer::Paused(_))
        ));

        let (_, _, reference, _) = wheel.take_next_expired(100).unwrap().into_parts();
        assert_eq!(reference, fired);
        assert!(!cohort.entries.lock().unwrap().timers.contains_key(&fired));
        assert!(wheel.take_next_expired(100).is_none());
        assert_eq!(cohort.entries.lock().unwrap().timers.len(), 1);
    }
}

/// Closed refusal from selected suspension relationship admission.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedSuspendRejection {
    /// The count bound or allocation admission rejects another hold.
    SystemLimit,
}

/// Unique admitted increment of one target-owned suspension count.
#[doc(hidden)]
pub struct PreparedSelectedSuspendHold {
    suspender: Pid,
    previous: u32,
    count: u32,
    total: u32,
}

/// Admitted caller-owned count change for one selected suspend request.
#[doc(hidden)]
pub struct PreparedSelectedSuspendOrigin {
    target: Pid,
    previous: u32,
    next: u32,
    remote: bool,
}

/// Rootless exit-reason class retained by a signal-fold snapshot.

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
#[doc(hidden)]
pub struct ResidentSignalFoldMessagePlan {
    plan: PreparedTermBuildPlan,
    root_count: usize,
}

impl ResidentSignalFoldMessagePlan {
    #[doc(hidden)]
    pub fn into_parts(self) -> (PreparedTermBuildPlan, usize) {
        (self.plan, self.root_count)
    }
}

/// Original signal retained while its exact inbox slot contains a rootless
/// generation marker.
/// Original selected signal owner returned only after its inbox marker retires.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "retain the original preadmitted fold without another allocation or transfer"
)]
pub enum ResidentSignalFoldSource {
    Resident(Signal),
    Staged(ResidentSignalPublicationRecipe),
}

struct ResidentSignalFoldHolder {
    request: ResidentSignalFoldRequest,
    signal: ResidentSignalFoldSource,
    timer_pauses: Option<Vec<crate::table::PreparedResidentTimerPause>>,
}

impl ResidentSignalFoldHolder {
    fn root_count(&self) -> usize {
        let Self {
            request,
            signal: _,
            timer_pauses,
        } = self;
        let _: &ResidentSignalFoldRequest = request;
        let _: &Option<Vec<crate::table::PreparedResidentTimerPause>> = timer_pauses;
        let _: fn(&crate::table::PreparedResidentTimerPause) =
            crate::table::PreparedResidentTimerPause::assert_detached_root_contract;
        let mut count = 0usize;
        let ResidentSignalFoldSource::Resident(signal) = &self.signal else {
            return 0;
        };
        signal.execution_root_count(|_| {
            count = count
                .checked_add(1)
                .expect("signal-fold root count overflowed");
        });
        count
    }

    fn literal_area_fragment_span_count(&self) -> usize {
        usize::from(self.literal_area_fragment_accounting().is_some())
    }

    fn literal_area_fragment_accounting(&self) -> Option<(u32, crate::InboxMessageDataMode)> {
        let ResidentSignalFoldSource::Resident(Signal::AliasMsg { message_data, .. }) =
            &self.signal
        else {
            return None;
        };
        assert!(
            message_data.fragment_words == 0 || message_data.fragment_span.is_some(),
            "fragment words retain their exact Fragment source"
        );
        message_data
            .fragment_span
            .is_some()
            .then_some((message_data.fragment_words, message_data.data_mode))
    }
}

type NativeDictionaryStorage = Box<[dreamvm_term::ResidentProcessDictionary; 1]>;

const OTP_SIGNAL_CONTEXT_REDS: u64 = 4_000;

/// The logical Task allowance at the start of one selected signal pass.
/// Native homes supply no limit because they have no BEAM reduction turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SignalInvocationLimit {
    pub preferred_reductions: u32,
    pub absolute_reductions: u32,
    pub receive_fetch: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SignalInvocationBudget {
    current_raw_limit: u64,
    absolute_raw_limit: u64,
    receive_fetch: bool,
    slice_yield: bool,
}

impl SignalInvocationBudget {
    fn new(limit: SignalInvocationLimit) -> Self {
        let absolute_raw_limit = u64::from(limit.absolute_reductions).saturating_mul(4);
        Self {
            current_raw_limit: u64::from(limit.preferred_reductions)
                .saturating_mul(4)
                .min(absolute_raw_limit),
            absolute_raw_limit,
            receive_fetch: limit.receive_fetch,
            slice_yield: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SignalInvocationCharge {
    pub visible_reductions: u32,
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
pub struct ProcessUltraColdRareState {
    /// Original preadmitted cancellation controls for armed moved-owner refs.
    timer_cancellations: Option<Box<[Option<crate::table::PreparedResidentTimerCancellation>; 3]>>,
    /// Exact active refs or sole paused payloads owned by this recipient.
    pub recipient_bif_timers: Option<Arc<RecipientBifTimerCohort>>,
    paused_receive_timer: Option<dreamvm_timer::PausedTimer>,
    parked_process_dictionary: Option<NativeDictionaryStorage>,
    /// The process's explicit pending-work constraints.
    pub(crate) pending_work_limits: Option<PendingWorkLimits>,
    /// Monotonic generation for process-owned bounded send detach slots.
    resident_send_detach_generation: u64,
    /// Exact bounded send detach retained while its upper holder is rootless.
    resident_send_detach: Option<(
        crate::ResidentSendSourceDetachRequest,
        crate::ResidentSendSourceDetachSession,
    )>,
    /// Monotonic generation for the distinct native-mailbox detach slot.
    resident_native_mailbox_detach_generation: u64,
    /// Bounded current-message detach whose inbox candidate remains installed.
    resident_native_mailbox_detach: Option<(
        crate::ResidentNativeMailboxDetachRequest,
        crate::ResidentNativeMailboxDetachSession,
    )>,
    /// Independent rootless scan position for one native fiber `recv_refs`.
    selected_native_ref_cursor: Option<ResidentMailboxAwaitCursor>,
    /// Monotonic generation for the arrival-ordered selected signal fold.
    resident_signal_fold_generation: u64,
    /// Exact signal removed from its inbox box while a rootless marker keeps
    /// the original arrival position occupied.
    resident_signal_fold: Option<ResidentSignalFoldHolder>,
    /// Committed raw units shared by one selected OTP signal-fold invocation.
    signal_count_units: u64,
    /// Limit extension earned by committed adjustment work in this receipt.
    signal_adjustment_raw_units: u64,
    /// The original Task allowance for this open signal invocation.
    signal_invocation: Option<SignalInvocationBudget>,
    /// Monotonic identity for one selected native mailbox await.
    selected_mailbox_await_generation: u64,
    /// Exact selected mailbox-await lifecycle.
    selected_mailbox_await: Option<SelectedMailboxAwaitState>,
    /// One already visible message awaiting its ordinary receive trace.
    selected_receive_trace: Option<SelectedPendingReceiveTrace>,
    selected_message_trace_roots:
        Option<crate::selected_message_trace_roots::SelectedMessageTraceRootBanksOwner>,
    /// Messages already forwarded out of the VM inbox but not yet received.
    pub native_pending_messages: Option<PendingMessageTracker>,
    /// Owner-heap mailbox builders keyed by id.
    pub deferred_message_builders: HashMap<u64, DeferredMessageEntry>,
    /// Next process-local deferred-message id.
    pub next_deferred_message_id: u64,
    /// The nodes this process watches with `erlang:monitor_node/{2,3}`.
    pub node_monitors: Vec<erly_symbols::Atom>,
    /// Peers linked with the EEP-76 `[priority]` option.
    pub priority_links: PidRegistrySet,
    /// Caller-owned priority reception options for canonical Port identities.
    pub priority_port_links: PortRegistrySet,
    /// Selected custom DOWN tags owned by this monitor origin.
    pub selected_monitor_tags: RefRegistryMap<OwnedTerm>,
    /// Port monitors this process placed.
    pub port_monitors_out: RefRegistryMap<PortMonitorOut>,
    /// Outstanding distributed-spawn requests initiated by this process.
    pub dist_spawn_reply_state: RefRegistryMap<crate::table::DistSpawnReplyState>,
    /// Registered-name override for the DOWN `Object` of a name-target monitor.
    pub name_monitors_in: RefRegistryMap<AtomIndex>,
    /// Pending unlink operations initiated by this process.
    pub links_unlinking: PidRegistryMap<u64>,
    /// Per-suspender nested suspend counts.
    pub suspenders: PidRegistryMap<u32>,
    /// Origin-side mirror of `suspenders`.
    pub suspending: PidRegistryMap<u32>,
    /// Caller-owned activation bit for each counted suspension relationship.
    pub active_suspends: PidRegistrySet,
    /// Cross-scheduler origin half of `suspending`.
    pub suspending_remote: PidRegistrySet,
    /// Distribution controller ports this process is parked on.
    pub dist_busy_ports: PortRegistrySet,
    /// Resident I/O option values.
    pub(crate) io_opts: HashMap<AtomIndex, ExecutionWord>,
    /// Move-only detached replies waiting for destination-heap installation.
    pub(crate) io_reply_waiters: RefRegistryMap<IoReplyCell>,
    /// Pending cross-scheduler `process_info` reply waiters.
    pub introspect_reply_waiters: RefRegistryMap<IntrospectReplyCell>,
    /// In-flight `soft_purge` / `purge` fan-out state.
    pub pending_purge_scan: Option<PendingPurgeScan>,
    /// Ring buffer of the most recent external calls.
    pub last_calls: VecDeque<SavedCallEvent>,
    /// Parked cross-process introspection requests.
    pub pending_introspect: Vec<PendingIntrospect>,
    /// Exact lifecycle holder recorded before selected introspection admission.
    selected_introspect_admission_status: Option<ProcessStatus>,
    /// Taskless selected process-info request role imported into this process.
    pub(crate) resident_introspect_source: Option<ExecutionWord>,
    /// System-GC replies waiting for the scheduler to finish the collection.
    pub pending_system_gc: Vec<PendingSystemGc>,
    /// System-task code checks waiting for this process's interpreter slot.
    pub pending_system_code_checks: Vec<PendingSystemCodeCheck>,
    /// Rootless selected purge checks waiting for this process's owner slot.
    pub pending_internal_system_tasks: Vec<PendingInternalSystemTask>,
    /// The park state a suspended FIBER is waiting on.
    pub fiber_park: Option<FiberPark>,
    /// Timer-wheel ref that wakes an event-driven fiber park.
    pub fiber_wake_timer: Option<DreamRef>,
}

/// Preadmitted and cold process lifecycle state, allocated on first use.
///
/// Holds the relatively common links, monitors, and sequence trace counters
/// inline (`<= 384 B`), while delegating ultra-cold state into `ProcessUltraColdRareState`.
pub struct ProcessRareState {
    /// Process-local sequential-trace Lamport counter.
    pub(crate) seq_trace_clock: u64,
    /// Serial observed at the most recent token-carrying receive.
    pub(crate) seq_trace_lastcnt: u64,
    /// Exact VM generation that produced the retained sequential counters.
    pub(crate) seq_trace_counter_generation: Option<crate::SeqTraceGenerationStamp>,
    /// The local process MONITOR parked by the current logical BEAM turn.
    pub pending_local_monitor: Option<DreamRef>,
    /// The bidirectional link set: pids this process is linked to.
    pub links: PidRegistrySet,
    /// Monitors this process placed on other processes.
    pub monitors_out: RefRegistryMap<OutgoingMonitorTarget>,
    /// Monitor refs placed with the `[priority]` option (OTP 28+).
    pub priority_monitors_out: RefRegistrySet,
    /// Monitor refs placed with a demonitor-class `{alias, Mode}` option (OTP 24+).
    pub alias_monitors_out: RefRegistryMap<AliasMonitorMode>,
    /// Monitors other processes placed on this process.
    pub monitors_in: RefRegistryMap<Pid>,
    pub(crate) cold: Box<ProcessUltraColdRareState>,
}

const _: () = assert!(core::mem::size_of::<ProcessRareState>() <= 384);

impl std::ops::Deref for ProcessRareState {
    type Target = ProcessUltraColdRareState;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.cold
    }
}

impl std::ops::DerefMut for ProcessRareState {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.cold
    }
}

/// Frozen receiver event for one exact visible mailbox entry.

#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedPendingReceiveTrace {
    pub bookmark: SelectedInboxMessageBookmark,
    pub from: dreamvm_resources::SelectedMessageFrom,
    pub routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
    /// Read-only copy of the still-visible mailbox message, retained after a
    /// successful detach so destination retries never copy the source twice.
    pub message_source: Option<OwnedTerm>,
    /// The scheduler owns the complete prepared destination cohort. The
    /// resident holder remains as the arrival gate until that cohort commits.
    pub batch_prepared: bool,
}

impl ProcessUltraColdRareState {
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self {
            timer_cancellations,
            recipient_bif_timers,
            paused_receive_timer,
            parked_process_dictionary,
            pending_work_limits,
            resident_send_detach_generation,
            resident_send_detach,
            resident_native_mailbox_detach_generation,
            resident_native_mailbox_detach,
            selected_native_ref_cursor,
            resident_signal_fold_generation,
            resident_signal_fold,
            signal_count_units,
            signal_adjustment_raw_units,
            signal_invocation,
            selected_mailbox_await_generation,
            selected_mailbox_await,
            selected_receive_trace,
            selected_message_trace_roots,
            native_pending_messages,
            deferred_message_builders,
            next_deferred_message_id,
            node_monitors,
            priority_links,
            priority_port_links,
            selected_monitor_tags,
            port_monitors_out,
            dist_spawn_reply_state,
            name_monitors_in,
            links_unlinking,
            suspenders,
            suspending,
            active_suspends,
            suspending_remote,
            dist_busy_ports,
            io_opts,
            io_reply_waiters,
            introspect_reply_waiters,
            pending_purge_scan,
            last_calls,
            pending_introspect,
            selected_introspect_admission_status,
            resident_introspect_source,
            pending_system_gc,
            pending_system_code_checks,
            pending_internal_system_tasks,
            fiber_park,
            fiber_wake_timer,
        } = self;

        let _: &Option<Box<[Option<crate::table::PreparedResidentTimerCancellation>; 3]>> =
            timer_cancellations;
        let _: &Option<Arc<RecipientBifTimerCohort>> = recipient_bif_timers;
        let _: &Option<dreamvm_timer::PausedTimer> = paused_receive_timer;
        let _: fn(&dreamvm_timer::PausedTimer) =
            dreamvm_timer::PausedTimer::assert_detached_root_contract;
        let _: fn(&RecipientBifTimerCohort) =
            RecipientBifTimerCohort::assert_detached_root_contract;
        let _: fn(&ResidentBifTimer) = ResidentBifTimer::assert_detached_root_contract;
        let _: &Option<NativeDictionaryStorage> = parked_process_dictionary;
        let _: fn(&crate::table::PreparedResidentTimerCancellation) =
            crate::table::PreparedResidentTimerCancellation::assert_detached_root_contract;
        let _: &Option<PendingWorkLimits> = pending_work_limits;

        let _: &u64 = resident_send_detach_generation;

        let _: &Option<(
            crate::ResidentSendSourceDetachRequest,
            crate::ResidentSendSourceDetachSession,
        )> = resident_send_detach;

        let _: &u64 = resident_native_mailbox_detach_generation;

        let _: &Option<(
            crate::ResidentNativeMailboxDetachRequest,
            crate::ResidentNativeMailboxDetachSession,
        )> = resident_native_mailbox_detach;

        let _: &Option<ResidentMailboxAwaitCursor> = selected_native_ref_cursor;

        let _: &u64 = resident_signal_fold_generation;

        let _: &Option<ResidentSignalFoldHolder> = resident_signal_fold;
        let _: &u64 = signal_count_units;
        let _: &u64 = signal_adjustment_raw_units;
        let _: &Option<SignalInvocationBudget> = signal_invocation;

        let _: &u64 = selected_mailbox_await_generation;

        let _: &Option<SelectedMailboxAwaitState> = selected_mailbox_await;

        let _: &Option<SelectedPendingReceiveTrace> = selected_receive_trace;
        let _: &Option<crate::selected_message_trace_roots::SelectedMessageTraceRootBanksOwner> =
            selected_message_trace_roots;

        let _: fn(&SelectedMailboxAwaitState) = SelectedMailboxAwaitState::assert_gc_field_contract;
        let _: &Option<PendingMessageTracker> = native_pending_messages;
        let _: &HashMap<u64, DeferredMessageEntry> = deferred_message_builders;
        let _: &u64 = next_deferred_message_id;
        // Interned node names only; no term roots.
        let _: &Vec<erly_symbols::Atom> = node_monitors;
        let _: &PidRegistrySet = priority_links;
        let _: &PortRegistrySet = priority_port_links;

        let _: &RefRegistryMap<OwnedTerm> = selected_monitor_tags;
        let _: &RefRegistryMap<PortMonitorOut> = port_monitors_out;
        let _: &RefRegistryMap<crate::table::DistSpawnReplyState> = dist_spawn_reply_state;
        let _: &RefRegistryMap<AtomIndex> = name_monitors_in;
        let _: &PidRegistryMap<u64> = links_unlinking;
        let _: &PidRegistryMap<u32> = suspenders;
        let _: &PidRegistryMap<u32> = suspending;
        let _: &PidRegistrySet = active_suspends;
        let _: &PidRegistrySet = suspending_remote;
        let _: &PortRegistrySet = dist_busy_ports;

        let _: &HashMap<AtomIndex, ExecutionWord> = io_opts;

        let _: &RefRegistryMap<IoReplyCell> = io_reply_waiters;
        let _: &RefRegistryMap<IntrospectReplyCell> = introspect_reply_waiters;
        let _: &Option<PendingPurgeScan> = pending_purge_scan;
        let _: &VecDeque<SavedCallEvent> = last_calls;
        let _: &Vec<PendingIntrospect> = pending_introspect;

        let _: &Option<ProcessStatus> = selected_introspect_admission_status;

        let _: &Option<ExecutionWord> = resident_introspect_source;
        let _: &Vec<PendingSystemGc> = pending_system_gc;
        let _: &Vec<PendingSystemCodeCheck> = pending_system_code_checks;

        let _: &Vec<PendingInternalSystemTask> = pending_internal_system_tasks;
        let _: &Option<FiberPark> = fiber_park;
        let _: &Option<DreamRef> = fiber_wake_timer;

        let _: fn(&PendingWorkLimits) = PendingWorkLimits::assert_gc_field_contract;
        let _: fn(&PendingMessageTracker) = PendingMessageTracker::assert_gc_field_contract;
        let _: fn(&PidRegistrySet) = PidRegistrySet::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<OwnedTerm>) =
            RefRegistryMap::<OwnedTerm>::assert_gc_storage_contract;
        let _: fn(&RefRegistryMap<PortMonitorOut>) =
            RefRegistryMap::<PortMonitorOut>::assert_gc_storage_contract;
        let _: fn(&PortMonitorOut) = PortMonitorOut::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<crate::table::DistSpawnReplyState>) =
            RefRegistryMap::<crate::table::DistSpawnReplyState>::assert_gc_storage_contract;
        let _: fn(&crate::table::DistSpawnReplyState) =
            crate::table::DistSpawnReplyState::assert_detached_root_contract;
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

        let _: fn(&PendingInternalSystemTask) = PendingInternalSystemTask::assert_gc_field_contract;
        let _: fn(&FiberPark) = FiberPark::assert_gc_field_contract;
    }

    pub(crate) fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            timer_cancellations: None,
            recipient_bif_timers: None,
            paused_receive_timer: None,
            parked_process_dictionary: None,
            pending_work_limits: None,
            resident_send_detach_generation: 0,
            resident_send_detach: None,
            resident_native_mailbox_detach_generation: 0,
            resident_native_mailbox_detach: None,
            selected_native_ref_cursor: None,
            resident_signal_fold_generation: 0,
            resident_signal_fold: None,
            signal_count_units: 0,
            signal_adjustment_raw_units: 0,
            signal_invocation: None,
            selected_mailbox_await_generation: 0,
            selected_mailbox_await: None,
            selected_receive_trace: None,
            selected_message_trace_roots: None,
            native_pending_messages: None,
            deferred_message_builders: HashMap::new(),
            next_deferred_message_id: 0,
            node_monitors: Vec::new(),
            priority_links: PidRegistrySet::new(identity_domain.clone()),
            priority_port_links: PortRegistrySet::new(identity_domain.clone()),
            selected_monitor_tags: RefRegistryMap::new(identity_domain.clone()),
            port_monitors_out: RefRegistryMap::new(identity_domain.clone()),
            dist_spawn_reply_state: RefRegistryMap::new(identity_domain.clone()),
            name_monitors_in: RefRegistryMap::new(identity_domain.clone()),
            links_unlinking: PidRegistryMap::new(identity_domain.clone()),
            suspenders: PidRegistryMap::new(identity_domain.clone()),
            suspending: PidRegistryMap::new(identity_domain.clone()),
            active_suspends: PidRegistrySet::new(identity_domain.clone()),
            suspending_remote: PidRegistrySet::new(identity_domain.clone()),
            dist_busy_ports: PortRegistrySet::new(identity_domain.clone()),
            io_opts: HashMap::new(),
            io_reply_waiters: RefRegistryMap::new(identity_domain.clone()),
            introspect_reply_waiters: RefRegistryMap::new(identity_domain),
            pending_purge_scan: None,
            last_calls: VecDeque::new(),
            pending_introspect: Vec::new(),
            selected_introspect_admission_status: None,
            resident_introspect_source: None,
            pending_system_gc: Vec::new(),
            pending_system_code_checks: Vec::new(),
            pending_internal_system_tasks: Vec::new(),
            fiber_park: None,
            fiber_wake_timer: None,
        }
    }
}

impl ProcessRareState {
    /// Compile-time tripwire for the cold process state's root classification.
    ///
    /// Root-bearing collections are named explicitly for the scheduler's
    /// inventory. Every remaining field is identity-only or owns detached
    /// storage. The exhaustive pattern makes a newly added field fail to
    /// compile until its ownership is classified here.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self {
            seq_trace_clock,
            seq_trace_lastcnt,
            seq_trace_counter_generation,
            pending_local_monitor,
            links,
            monitors_out,
            priority_monitors_out,
            alias_monitors_out,
            monitors_in,
            cold,
        } = self;

        let _: &u64 = seq_trace_clock;
        let _: &u64 = seq_trace_lastcnt;
        let _: &Option<crate::SeqTraceGenerationStamp> = seq_trace_counter_generation;
        let _: &Option<DreamRef> = pending_local_monitor;
        let _: &PidRegistrySet = links;
        let _: &RefRegistryMap<OutgoingMonitorTarget> = monitors_out;
        let _: &RefRegistrySet = priority_monitors_out;
        let _: &RefRegistryMap<AliasMonitorMode> = alias_monitors_out;
        let _: &RefRegistryMap<Pid> = monitors_in;
        let _: fn(&PidRegistrySet) = PidRegistrySet::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<OutgoingMonitorTarget>) =
            RefRegistryMap::<OutgoingMonitorTarget>::assert_gc_storage_contract;
        let _: fn(&OutgoingMonitorTarget) = OutgoingMonitorTarget::assert_gc_field_contract;
        let _: fn(&RefRegistrySet) = RefRegistrySet::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<AliasMonitorMode>) =
            RefRegistryMap::<AliasMonitorMode>::assert_gc_storage_contract;
        let _: fn(&AliasMonitorMode) = AliasMonitorMode::assert_gc_field_contract;
        let _: fn(&RefRegistryMap<Pid>) = RefRegistryMap::<Pid>::assert_gc_storage_contract;
        cold.assert_gc_field_contract();
    }

    pub(crate) fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            seq_trace_clock: 0,
            seq_trace_lastcnt: 0,
            seq_trace_counter_generation: None,
            links: PidRegistrySet::new(identity_domain.clone()),
            monitors_out: RefRegistryMap::new(identity_domain.clone()),
            pending_local_monitor: None,
            priority_monitors_out: RefRegistrySet::new(identity_domain.clone()),
            alias_monitors_out: RefRegistryMap::new(identity_domain.clone()),
            monitors_in: RefRegistryMap::new(identity_domain.clone()),
            cold: Box::new(ProcessUltraColdRareState::new(identity_domain)),
        }
    }
}

/// One fallibly materialized selected cold-state allocation.
///
/// A one-element boxed array has the same one-pointer resident footprint as
/// `Box<ProcessRareState>`, while its exact-capacity `Vec` precursor makes
/// allocation rejection observable before a source transaction commits.
pub(crate) struct ProcessRareStateBox(Box<[ProcessRareState; 1]>);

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

impl std::ops::Deref for ProcessRareStateBox {
    type Target = ProcessRareState;

    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl std::ops::DerefMut for ProcessRareStateBox {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

#[cfg(test)]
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

    /// Explicit one-based scheduler binding retained through owner changes.
    scheduler_binding: Option<core::num::NonZeroUsize>,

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
    arrival_owner: Option<crate::ArrivalOwnerClaim>,

    /// Move-only authority for this process's published directory generation.
    /// A private admission has none until its physical seat is committed.
    generation_claim: Option<crate::ResidentGenerationClaim>,

    mailbox_mode: ProcessMailboxMode,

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
    pub spawn_intent: Option<Box<SpawnIntent>>,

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
    pub pinned_code_gen: Option<Box<CodePin>>,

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
    /// The trap result can carry an exception to the resumed process.
    pub pending_trap: Option<TrapFuture>,

    /// Exact reason parked while the scheduler retries selected owner-exit
    /// carrier preparation.
    ///
    /// The scheduler owns the attachment half in its resident record. Keeping
    /// the reason here makes an arbitrary resident word part of the ordinary
    /// process root census while the Exiting process remains undispatchable.
    pub(crate) pending_owner_exit_reason: Option<Box<ExitReason>>,

    /// Whether this trap depends on mailbox or signal arrivals.
    ///
    /// Set for `NativeOutcome::AwaitMailbox` and for fiber parks whose next
    /// result may come from the mailbox. It lets [`Process::wake_eligible`]
    /// distinguish those waits from a plain I/O trap, which must ignore
    /// ordinary message and monitor arrivals until its future completes.
    /// Cleared whenever the await or fiber park resolves.
    pub trap_wants_mailbox: bool,

    /// The original I/O trap parks an unsent busy-port send, not a receive.
    /// This affects OTP observation only; explicit suspension holds stay separate.
    pub busy_port_wait: Option<dreamvm_error::BusyPortWait>,

    /// A synchronous port command or control call is in flight.
    /// This affects OTP observation: `process_info(P, status)` must report
    /// `running` rather than `waiting` while inside synchronous port operations.
    pub synchronous_port_call: bool,

    // `pending_introspect` and `pending_purge_scan`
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
    pub(crate) rare: Option<ProcessRareStateBox>,
}

const _: () = assert!(core::mem::size_of::<ProcessFlags>() <= 32);
// The independent deferred-message scan floor adds one hot mailbox word.
const _: () = assert!(core::mem::size_of::<Process>() <= 592);

enum ProcessMailboxMode {
    Private(u8),
    Published(crate::live_set::MailboxModeCell),
}

/// One private process admission before its physical owner seat publishes.
///
/// Admission keeps the heap beside the nonheap lifecycle record so active
/// execution can lend disjoint term and lifecycle capabilities. This
/// move-only value exists only between construction and a standalone table or
/// scheduler resident transaction.
#[doc(hidden)]
pub struct ProcessAdmission {
    pub(crate) process: Process,
    pub(crate) heap: ProcessHeap,
}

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
    #[doc(hidden)]
    pub fn into_parts(self) -> (Process, ProcessHeap) {
        (self.process, self.heap)
    }

    /// Extract the still-private nonheap process record.
    #[doc(hidden)]
    pub fn into_process(self) -> Process {
        self.process
    }

    pub(crate) fn heap_observation(&self) -> ProcessHeapObservation {
        let mut obs = ProcessHeapObservation::from_heap(&self.heap);
        let inbox_mbuf_words = self.process.inbox.effective_mbuf_words();
        obs.gc_info.mbuf_size = obs.gc_info.mbuf_size.max(inbox_mbuf_words);
        obs.total_heap_size = obs
            .heap_size
            .saturating_add(obs.gc_info.old_heap_block_size)
            .saturating_add(obs.gc_info.mbuf_size);
        obs.heap_bytes = obs.total_heap_size.saturating_mul(8);
        obs
    }
}

/// Owner-minted proof for process fields whose payloads are detached or
/// identity-only at a collection boundary.
///
/// The token has no public constructor. [`Process::split_gc_roots`] mints it
/// only after exhaustively classifying the process record and the cold-state
/// record, so the scheduler cannot fabricate an empty process segment.
#[doc(hidden)]
/// Process-owned execution-word root roles outside interpreter registers.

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
    /// Actual bucket roots owned by the native process dictionary.
    ProcessDictionaryBucket,
    /// Resident primitive seats and descendants for an accepted send trace.
    SelectedSendTrace,
    /// Resident primitive seats and descendants for a visible receive trace.
    SelectedReceiveTrace,
}

impl ProcessExecutionRootKind {
    const COUNT: usize = 23;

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
            Self::IoOption => 13,
            Self::PendingOwnerExitReason => 14,
            Self::ResidentIntrospectSource => 15,
            Self::ResidentProcessSendDetach => 16,
            Self::ResidentNativeMailboxDetach => 17,
            Self::ResidentSignalFold => 18,
            Self::ResidentMailboxAwaitMessage => 19,
            Self::ProcessDictionaryBucket => 20,
            Self::SelectedSendTrace => 21,
            Self::SelectedReceiveTrace => 22,
        }
    }
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ProcessExecutionRootCounts {
    counts: [usize; ProcessExecutionRootKind::COUNT],
}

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
#[doc(hidden)]
pub struct ProcessSelectedExecutionRootCensus<'roots> {
    inbox: Option<crate::InboxFragmentRootAuthority<'roots>>,
    inbox_visited: bool,
}

fn deferred_message_payload_root_index(rare: &ProcessRareState, deferred_id: u64) -> Option<usize> {
    let mut root_ordinal = 0usize;
    for (&candidate_id, entry) in &rare.deferred_message_builders {
        if candidate_id == deferred_id {
            let payload_offset = entry.resident_payload_root_offset()?;
            if payload_offset >= entry.term_root_count() {
                return None;
            }
            return root_ordinal.checked_add(payload_offset);
        }
        root_ordinal = root_ordinal.checked_add(entry.term_root_count())?;
    }
    None
}

impl<'roots> ProcessSelectedExecutionRootCensus<'roots> {
    /// Retain the selected process-holder proof while testing this slice.
    #[doc(hidden)]
    pub fn retain_selected(&self) {
        assert!(self.inbox_visited, "the inbox root walk completed");
        if let Some(inbox) = &self.inbox {
            inbox.retain();
        }
    }

    /// Reserve the matched-fragment slot for one prepared incoming Fragment.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the wrapper preserves the census's allocation-free retry result"
    )]
    pub fn try_reserve_matched_fragment_slot(&mut self) -> Result<(), ()> {
        self.inbox
            .as_mut()
            .expect("matched-fragment reservation remains available")
            .try_reserve_matched_fragment_slot()
    }

    /// Reserve another matched-message slot for a successful literal-release
    /// graft. This advances only this census's temporary capacity frontier.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the wrapper preserves the release census's allocation-free retry result"
    )]
    pub fn try_reserve_literal_release_matched_fragment_slot(&mut self) -> Result<(), ()> {
        self.inbox
            .as_mut()
            .expect("literal release retains the original Inbox census")
            .try_reserve_literal_release_matched_fragment_slot()
    }

    /// Borrow one matched fragment in OTP scan order.
    #[doc(hidden)]
    pub fn matched_fragment_span(
        &self,
        ordinal: usize,
    ) -> Option<(&dreamvm_term::RegionSetLiteralAreaFragmentSpan, usize)> {
        self.inbox.as_ref()?.matched_fragment_span(ordinal)
    }

    /// Number of attached fragments retained by matched messages.
    #[doc(hidden)]
    pub fn matched_fragment_count(&self) -> usize {
        match self.inbox.as_ref() {
            Some(inbox) => inbox.matched_fragment_count(),
            None => 0,
        }
    }

    /// Borrow the queued-fragment totals for the selected literal-copy batch.
    #[doc(hidden)]
    pub fn take_literal_message_fragment_accounting(
        &mut self,
    ) -> dreamvm_gc::ProcessRegionLiteralMessageFragmentAccounting<'roots> {
        self.inbox
            .as_mut()
            .expect("the selected Inbox root walk retains its accounting owner")
            .take_literal_message_fragment_accounting()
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
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    fn assert_gc_field_contract(&self) {
        let Self { module } = self;
        let _: &AtomIndex = module;
    }
}

/// One selected sequence-trace exit hop prepared without source mutation.
pub(crate) struct PreparedResidentSeqTraceExit {
    token: ResidentSeqTraceToken,
    clock: u64,
}

/// One selected send token prepared without advancing process state.
#[doc(hidden)]
#[must_use = "a prepared token must commit or retire before its caller resumes"]
pub struct PreparedResidentSeqTraceSend {
    token: ResidentSeqTraceToken,
    clock: u64,
}

impl PreparedResidentSeqTraceSend {
    pub(crate) fn visit_label_mut<'a>(&'a mut self, visit: &mut impl FnMut(&'a mut ExecutionWord)) {
        visit(&mut self.token.label);
    }

    /// Whether this exact captured token belongs to the current reset generation.
    #[doc(hidden)]
    pub fn is_current(&self) -> bool {
        self.token.is_current()
    }

    pub(crate) fn fanout_parts(&self) -> (ExecutionWord, crate::inbox::ResidentSeqTraceMetadata) {
        self.token.fanout_parts()
    }
    /// Copy the prepared token's scalar metadata without exposing its label word.
    #[doc(hidden)]
    pub fn selected_metadata(&self) -> crate::inbox::ResidentSeqTraceMetadata {
        self.token.fanout_parts().1
    }

    /// Retain the exact reset stamp through final trace-event publication.
    #[doc(hidden)]
    pub fn event_generation(&self) -> Option<crate::SeqTraceGenerationStamp> {
        self.token.metadata.generation_stamp()
    }
}

impl PreparedResidentSeqTraceExit {
    pub(crate) fn fanout_parts(&self) -> (ExecutionWord, crate::inbox::ResidentSeqTraceMetadata) {
        self.token.fanout_parts()
    }
}

impl Process {
    pub(crate) fn bind_private_mailbox_mode(&mut self, reservation: &crate::FreshPidReservation) {
        let ProcessMailboxMode::Private(mode) = self.mailbox_mode else {
            panic!("a fresh process retains its private mailbox mode");
        };
        self.mailbox_mode = ProcessMailboxMode::Published(reservation.mailbox_mode_cell(mode));
    }

    /// The mode requested by the process, including during conversion.
    #[must_use]
    pub fn message_queue_data_off_heap(&self) -> bool {
        match &self.mailbox_mode {
            ProcessMailboxMode::Private(mode) => matches!(*mode, 1 | 3),
            ProcessMailboxMode::Published(cell) => cell.requested_off_heap(),
        }
    }

    /// Set the requested mode while retaining any active conversion.
    #[doc(hidden)]
    pub fn set_message_queue_data_requested(&mut self, off_heap: bool) {
        match &mut self.mailbox_mode {
            ProcessMailboxMode::Private(mode) => {
                *mode = u8::from(off_heap) + if *mode >= 2 { 2 } else { 0 }
            }
            ProcessMailboxMode::Published(cell) => cell.set_requested(off_heap),
        }
    }

    /// Set a requested mode at the caller's terminal publication boundary.
    #[doc(hidden)]
    pub fn commit_message_queue_data_requested_with(
        &mut self,
        off_heap: bool,
        terminal: impl FnOnce() -> bool,
    ) -> bool {
        match &mut self.mailbox_mode {
            ProcessMailboxMode::Private(mode) => {
                if !terminal() {
                    return false;
                }
                *mode = u8::from(off_heap) + if *mode >= 2 { 2 } else { 0 };
                true
            }
            ProcessMailboxMode::Published(cell) => cell.with_publication(|ingress, mode| {
                let update = || {
                    if !terminal() {
                        return false;
                    }
                    let current = mode.load(std::sync::atomic::Ordering::Relaxed);
                    mode.store(
                        u8::from(off_heap) + if current >= 2 { 2 } else { 0 },
                        std::sync::atomic::Ordering::Release,
                    );
                    true
                };
                match ingress {
                    Some(ingress) => ingress.with_admission_lock(update),
                    None => update(),
                }
            }),
        }
    }
    /// Return the explicit one-based scheduler binding, if any.
    ///
    /// Ordinary placement never creates a binding. A bound process may
    /// resume BEAM execution only while its requested scheduler is online.
    #[must_use]
    pub fn scheduler_binding(&self) -> Option<usize> {
        self.scheduler_binding.map(core::num::NonZeroUsize::get)
    }

    /// Commit an explicitly requested one-based scheduler binding.
    ///
    /// The scheduler must suspend execution until the complete resident is on
    /// this home. Zero clears the binding without changing its placement.
    #[doc(hidden)]
    pub fn set_scheduler_binding(&mut self, binding: usize) {
        self.scheduler_binding = core::num::NonZeroUsize::new(binding);
    }

    /// Install the sole selected owner claim for this resident generation.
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
    /// exact resident. A new holder admits its cold state fallibly before
    /// accepting the batch; refusal returns the unchanged source. An existing
    /// local claim appends without allocation and coalesces the Action.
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
        )?);
        Ok(true)
    }

    /// Commit an owner-local arrival using already admitted claim storage.
    /// An existing owner retains unused storage for retirement after publication.
    #[doc(hidden)]
    pub fn commit_owner_local_arrival_prepared(
        &mut self,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        prepared: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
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
        self.arrival_owner = Some(crate::ArrivalOwnerClaim::new_owner_local_prepared(
            self.pid.clone(),
            batch,
            prepared
                .take()
                .expect("a new local arrival claim has preadmitted storage"),
        ));
        Ok(true)
    }

    /// Couple an infallible prepared source publication to original local arrival acceptance.
    /// The callback runs only after exact claim and frontier qualification, before visibility.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original unpublished arrival"
    )]
    pub fn commit_owner_local_arrival_prepared_with(
        &mut self,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        prepared: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
        publish: impl FnOnce() -> bool,
    ) -> Result<bool, crate::PreparedOwnerLocalArrivalBatch> {
        self.commit_owner_local_arrival_prepared_with_inbox(batch, prepared, |_| publish())
    }

    /// Commit one selected local message with its accepted mode and placement.
    /// An installed ingress refuses this local route before source publication.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn commit_selected_owner_local_message_with<G>(
        &mut self,
        mut batch: crate::PreparedOwnerLocalArrivalBatch,
        prepared: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
        force_fragment: bool,
        publish: impl FnOnce() -> Option<G>,
        accepted: &mut Option<crate::InboxMessageDataMode>,
    ) -> Result<bool, crate::PreparedOwnerLocalArrivalBatch> {
        assert!(accepted.is_none());
        let cell = match &self.mailbox_mode {
            ProcessMailboxMode::Private(_) => None,
            ProcessMailboxMode::Published(cell) => Some(cell.clone()),
        };
        let mode = self.effective_message_queue_data_off_heap();
        let commit = |ingress_present: bool, off_heap: bool| {
            if ingress_present
                || matches!(
                    self.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                )
            {
                return Err(batch);
            }
            if let Some(owner) = self.arrival_owner.as_ref() {
                if !owner.can_append_owner_local(&self.pid, &batch) {
                    return Err(batch);
                }
            } else if prepared.is_none() {
                return Err(batch);
            }
            let Some(_publication_guard) = publish() else {
                return Err(batch);
            };
            let mode = crate::InboxMessageDataMode::from_off_heap(off_heap);
            batch.set_selected_message_placement(mode, force_fragment);
            let new_owner = self.arrival_owner.is_none();
            if new_owner {
                self.arrival_owner = Some(crate::ArrivalOwnerClaim::new_owner_local_empty(
                    self.pid.clone(),
                    prepared.take().expect("the local owner was preadmitted"),
                ));
            }
            self.arrival_owner
                .as_mut()
                .expect("the local owner remains installed")
                .append_owner_local_with_receipt(&self.pid, batch, Some((accepted, mode)))
                .unwrap_or_else(|_| panic!("a qualified local arrival accepts its original batch"));
            Ok(new_owner)
        };
        match cell {
            Some(cell) => cell.with_publication(|ingress, mode| {
                commit(
                    ingress.is_some(),
                    mode.load(std::sync::atomic::Ordering::Acquire) != 0,
                )
            }),
            None => commit(false, mode),
        }
    }

    /// Couple receiver-root publication to the original owner-local arrival.
    /// The callback borrows the original Inbox after claim and frontier checks.
    /// It must not allocate or unwind after publishing effects.
    ///
    /// # Errors
    /// Returns the original batch when status, claim or frontier qualification
    /// refuses, or when the callback declines before publication.
    ///
    /// # Panics
    /// Panics if a fresh claim has no preadmitted storage, or the callback
    /// invalidates the already qualified arrival contract.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original unpublished arrival"
    )]
    pub fn commit_owner_local_arrival_prepared_with_inbox(
        &mut self,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        prepared: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
        publish: impl FnOnce(&mut crate::Inbox) -> bool,
    ) -> Result<bool, crate::PreparedOwnerLocalArrivalBatch> {
        if matches!(
            self.status,
            ProcessStatus::Exiting(_) | ProcessStatus::Exited
        ) {
            return Err(batch);
        }
        if let Some(owner) = self.arrival_owner.as_ref() {
            if !owner.can_append_owner_local(&self.pid, &batch) {
                return Err(batch);
            }
        } else {
            assert!(
                prepared.is_some(),
                "a fresh local arrival retains prepared storage"
            );
        }
        if !publish(&mut self.inbox) {
            return Err(batch);
        }
        Ok(self
            .commit_owner_local_arrival_prepared(batch, prepared)
            .unwrap_or_else(|_| panic!("a qualified local claim accepts without further refusal")))
    }

    /// Take the exact arrival claim into the current `RunLease` transaction.
    #[doc(hidden)]
    pub fn take_arrival_owner_claim(&mut self) -> Option<crate::ArrivalOwnerClaim> {
        self.arrival_owner.take()
    }

    /// Restore an unchanged claim after a retryable destination step.
    #[doc(hidden)]
    pub fn restore_arrival_owner_claim(&mut self, claim: crate::ArrivalOwnerClaim) {
        assert!(self.arrival_owner.replace(claim).is_none());
    }

    /// Borrow the exact published generation while this physical process is seated.
    #[doc(hidden)]
    pub fn generation_claim(&self) -> Option<&crate::ResidentGenerationClaim> {
        self.generation_claim.as_ref()
    }

    /// Borrow the claim for an owner-held route update.
    #[doc(hidden)]
    pub fn generation_claim_mut(&mut self) -> Option<&mut crate::ResidentGenerationClaim> {
        self.generation_claim.as_mut()
    }

    /// Install the unique generation claim at the publication edge.
    #[doc(hidden)]
    pub fn install_generation_claim(&mut self, claim: crate::ResidentGenerationClaim) {
        assert!(self.generation_claim.replace(claim).is_none());
    }

    /// Withdraw the exact generation for a terminal or migration transaction.
    #[doc(hidden)]
    pub fn take_generation_claim(&mut self) -> Option<crate::ResidentGenerationClaim> {
        self.generation_claim.take()
    }

    /// Restore a claim after a retryable owner transaction.
    #[doc(hidden)]
    pub fn restore_generation_claim(&mut self, claim: crate::ResidentGenerationClaim) {
        self.install_generation_claim(claim);
    }

    /// Observe whether the exact claimed arrival ingress retains staged work.
    #[doc(hidden)]
    #[must_use]
    pub fn has_staged_arrival(&self) -> bool {
        self.arrival_owner
            .as_ref()
            .is_some_and(crate::ArrivalOwnerClaim::has_staged)
    }

    /// Observe whether an accepted message has not yet reached the Inbox.
    #[doc(hidden)]
    #[must_use]
    pub fn has_staged_message_arrival(&self) -> bool {
        self.arrival_owner
            .as_ref()
            .is_some_and(|claim| claim.pending_message_len() != 0)
    }

    /// Hold the exact empty arrival-owner frontier through one owner-local
    /// publication attempt.
    ///
    /// A direct Inbox send may use this only when no original ArrivalIngress
    /// claim has been accepted by the process. The caller keeps the exclusive
    /// Process borrow through publication, so no local producer can claim an
    /// older position between this check and the final Inbox insert.
    #[doc(hidden)]
    pub fn with_empty_owner_local_arrival_frontier<R>(
        &mut self,
        publish: impl FnOnce(&mut Process) -> Option<R>,
    ) -> Option<R> {
        if self.arrival_owner.is_some() {
            return None;
        }
        let result = publish(self);
        assert!(
            self.arrival_owner.is_none(),
            "a direct owner-local Inbox publication retains the empty arrival frontier"
        );
        result
    }

    /// Observe whether a claimed arrival must run a high-priority signal first.
    #[doc(hidden)]
    #[must_use]
    pub fn has_staged_arrival_high_priority_signal(&self) -> bool {
        self.arrival_owner
            .as_ref()
            .is_some_and(crate::ArrivalOwnerClaim::has_staged_high_priority_signal)
    }

    /// Observe whether a claimed arrival contains selected system-task work.
    #[doc(hidden)]
    #[must_use]
    pub fn has_staged_arrival_system_task_work(&self) -> bool {
        self.arrival_owner
            .as_ref()
            .is_some_and(crate::ArrivalOwnerClaim::has_staged_system_task_work)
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
        self.inbox.resident_on_heap_payload_root_count()
    }

    fn selected_process_info_status(&self, observed: &ProcessStatus) -> SelectedProcessInfoStatus {
        if self.busy_port_wait.is_some() && matches!(observed, ProcessStatus::TrapWaiting) {
            SelectedProcessInfoStatus::Suspended
        } else if self.synchronous_port_call
            && matches!(
                observed,
                ProcessStatus::Waiting | ProcessStatus::TrapWaiting
            )
        {
            SelectedProcessInfoStatus::Running
        } else {
            SelectedProcessInfoStatus::from_process_status(observed)
        }
    }

    /// Capture the process-control half of one selected process-info answer.
    #[doc(hidden)]
    pub fn selected_process_info_snapshot(
        &self,
        heap: dreamvm_gc::ProcessHeapObservation,
    ) -> SelectedProcessInfoSnapshot {
        self.selected_process_info_snapshot_at(heap, &self.status)
    }

    /// Capture process-control state using the request-position lifecycle.
    #[doc(hidden)]
    pub fn selected_process_info_snapshot_at(
        &self,
        heap: dreamvm_gc::ProcessHeapObservation,
        observed_status: &ProcessStatus,
    ) -> SelectedProcessInfoSnapshot {
        self.selected_process_info_snapshot_fields_at(
            heap,
            observed_status,
            SelectedProcessInfoFields::ALL,
        )
    }

    /// Whether garbage collection is desired (OTP `ERTS_IS_GC_DESIRED_INTERNAL`).
    ///
    /// Evaluates `received_fragment_words > free_young || binary_vheap_full || gc_request.is_some()`.
    #[doc(hidden)]
    #[must_use]
    pub fn is_gc_desired(
        &self,
        observation: &dreamvm_gc::ProcessHeapObservation,
        stack_words: usize,
    ) -> bool {
        self.is_gc_desired_words(
            observation.young_contiguous_len,
            observation.young_limit,
            observation.bin_vheap,
            observation.bin_vheap_size,
            stack_words,
        )
    }

    /// Whether garbage collection is desired from a `GcInfoSnapshot` (OTP `ERTS_IS_GC_DESIRED_INTERNAL`).
    #[doc(hidden)]
    #[must_use]
    pub fn is_gc_desired_from_gc_info(&self, gc_info: &GcInfoSnapshot, stack_words: usize) -> bool {
        self.is_gc_desired_words(
            gc_info.heap_size,
            gc_info.heap_block_size,
            gc_info.bin_vheap_size,
            gc_info.bin_vheap_block_size,
            stack_words,
        )
    }

    fn is_gc_desired_words(
        &self,
        young_contiguous_len: usize,
        young_limit: usize,
        bin_vheap: usize,
        bin_vheap_size: usize,
        stack_words: usize,
    ) -> bool {
        let young_occupancy = young_contiguous_len.saturating_add(stack_words);
        let free_young = young_limit.saturating_sub(young_occupancy);
        let received_fragment_words = self.inbox.received_fragment_words();
        let binary_vheap_full = bin_vheap > bin_vheap_size;
        let force_gc = self.flags.gc_request.is_some();
        received_fragment_words > free_young || binary_vheap_full || force_gc
    }

    /// Capture scalar state and only the requested owned collections.
    ///
    /// This immutable observation uses the same request-position lifecycle and
    /// heap observation as the full snapshot. Omitted collections are empty;
    /// no relationship, root, status, or reduction state is changed.
    #[doc(hidden)]
    pub fn selected_process_info_snapshot_fields_at(
        &self,
        heap: dreamvm_gc::ProcessHeapObservation,
        observed_status: &ProcessStatus,
        fields: SelectedProcessInfoFields,
    ) -> SelectedProcessInfoSnapshot {
        let rare = self.rare_opt();
        let status = self.selected_process_info_status(observed_status);
        let inbox_mbuf_words = self.inbox.effective_mbuf_words();
        let observed_mbuf_words = heap.young_len.saturating_sub(heap.young_contiguous_len);
        let mbuf_words = observed_mbuf_words.max(inbox_mbuf_words);
        let memory_fragment_words = observed_mbuf_words
            .max(heap.fragment_words)
            .max(self.inbox.mbuf_words());
        let total_heap_size = heap
            .max_heap_young_limit
            .saturating_add(heap.max_heap_old_limit)
            .saturating_add(inbox_mbuf_words);
        SelectedProcessInfoSnapshot {
            pid: self.pid.clone(),
            sensitive: self.flags.sensitive,
            priority_messages: rare.is_some_and(|rare| {
                !rare.priority_links.is_empty()
                    || !rare.priority_port_links.is_empty()
                    || !rare.priority_monitors_out.is_empty()
            }),
            links: rare
                .filter(|_| fields.links)
                .map(|rare| {
                    rare.links
                        .sorted_values()
                        .into_iter()
                        .filter(|pid| !rare.links_unlinking.contains_key(pid))
                        .map(SelectedProcessInfoLink::Pid)
                        .collect()
                })
                .unwrap_or_default(),
            monitors: rare
                .filter(|_| fields.monitors)
                .map(|rare| rare.monitors_out.values().cloned().collect())
                .unwrap_or_default(),
            port_monitors: rare
                .filter(|_| fields.monitors)
                .map(|rare| rare.port_monitors_out.values().cloned().collect())
                .unwrap_or_default(),
            suspending: rare
                .filter(|_| fields.suspending)
                .map(|rare| {
                    rare.suspending
                        .iter()
                        .map(|(pid, count)| {
                            if rare.active_suspends.contains(pid) {
                                (pid.clone(), *count, 0)
                            } else {
                                (pid.clone(), 0, *count)
                            }
                        })
                        .collect()
                })
                .unwrap_or_default(),
            priority: self.flags.priority,
            trap_exit: self.flags.trap_exit,
            status,
            message_queue_len: self.inbox.message_len(),
            heap_size: heap.max_heap_young_limit,
            total_heap_size,
            reductions: self.reductions,
            memory_bytes: heap
                .young_limit
                .saturating_add(heap.old_limit)
                .saturating_add(memory_fragment_words)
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
                .filter(|_| fields.monitored_by)
                .map(|rare| rare.monitors_in.values().cloned().collect())
                .unwrap_or_default(),
            save_calls_enabled: self.flags.save_calls_depth.is_some(),
            last_calls: rare
                .filter(|_| fields.last_calls)
                .map(|rare| rare.last_calls.iter().cloned().collect())
                .unwrap_or_default(),
            group_leader: self.group_leader.clone(),
            trace_flags: self.flags.trace_flags,
            min_bin_vheap_current: heap.bin_vheap_size,
            message_queue_data_off_heap: self.message_queue_data_off_heap(),
            parent: self.parent.clone(),
            async_dist: self.flags.async_dist,
            gc_info: {
                let mut info = GcInfoSnapshot::from_gc(heap);
                info.mbuf_size = info.mbuf_size.max(mbuf_words);
                info
            },
            binary: Vec::new(),
        }
    }

    /// Pin the exact mailbox payloads and active sequential-trace label needed
    /// by one selected process-info result plan.
    ///
    /// The caller supplies the ordinal base already occupied by request and
    /// interpreter pins. Traversal follows the process's authoritative holder
    /// visitor, so signal payloads and per-message trace labels cannot leak
    /// into the OTP `messages` result.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    #[allow(
        clippy::type_complexity,
        reason = "the snapshot keeps pinned roots, message ordinals, and the sequence-token ordinal distinct"
    )]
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
        self.selected_process_info_pins_view(
            scope,
            ordinal_base,
            include_messages,
            include_seq_trace,
            false,
        )
    }

    /// Pin only the visible inner messages for a direct self snapshot. The
    /// complete root inventory and physical mailbox accounting remain intact.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err, clippy::type_complexity)]
    pub fn selected_inner_process_info_pins(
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
        self.selected_process_info_pins_view(
            scope,
            ordinal_base,
            include_messages,
            include_seq_trace,
            true,
        )
    }

    #[allow(clippy::type_complexity)]
    fn selected_process_info_pins_view(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        ordinal_base: usize,
        include_messages: bool,
        include_seq_trace: bool,
        inner: bool,
    ) -> Result<
        (
            Vec<dreamvm_term::RegionSetPinnedTerm>,
            Vec<usize>,
            Option<SelectedProcessInfoSeqTraceSnapshot>,
        ),
        (),
    > {
        let message_count = if include_messages {
            if inner {
                self.inbox.inner_message_count()
            } else {
                self.inbox.resident_root_counts().0
            }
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
            let mut pin_message = |word| {
                let ordinal = ordinal_base + pins.len();
                let pin = scope
                    .with_term_ref(word, |value| {
                        dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                    })
                    .expect("a complete process holder visitor yields an owner-valid word")
                    .expect("a validated process holder remains pinnable");
                pins.push(pin);
                message_pins.push(ordinal);
            };
            if inner {
                self.inbox.visit_inner_message_words(&mut pin_message);
            } else {
                self.inbox.visit_roots_mut(|kind, slot| {
                    if kind == crate::InboxRootKind::Message {
                        pin_message(*slot);
                    }
                });
            }
        }
        let seq_trace = if include_seq_trace {
            self.flags
                .seq_trace_token
                .as_ref()
                .filter(|token| token.is_current())
                .map(|token| {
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
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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
    #[must_use]
    #[doc(hidden)]
    pub fn has_selected_taskless_introspect_source(&self) -> bool {
        self.rare_opt()
            .is_some_and(|rare| rare.resident_introspect_source.is_some())
    }

    /// Mint the sole postcommit partition for the taskless source holder.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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
    #[doc(hidden)]
    pub fn clear_selected_taskless_introspect_source(&mut self) {
        if let Some(rare) = self.rare_opt_mut() {
            rare.resident_introspect_source = None;
        }
    }

    /// Reserve and validate one rootless identity arrival front.
    #[doc(hidden)]
    pub fn prepare_running_rootless_resident_inbox<'drain>(
        &mut self,
        front: crate::GuardedResidentStagedFront<'drain>,
    ) -> ResidentRootlessStagedFrontPreparation<'drain> {
        self.cancel_conversion_before_resident_arrival(&front);
        if front.is_message_queue_data_conversion()
            && !self.has_pending_message_queue_data_conversion()
        {
            return ResidentRootlessStagedFrontPreparation::Discard(front);
        }
        self.inbox
            .prepare_selected_rootless_staged_publication(front)
    }

    /// Publish one prevalidated rootless identity arrival front.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns exact move-only publication owners without another allocation"
    )]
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
    #[doc(hidden)]
    pub fn seal_running_resident_inbox_admission(&mut self) {
        if let Some(claim) = self.arrival_owner.as_mut() {
            claim.seal_admission();
        }
    }

    /// Preflight rootless queued relationship cleanup before exit census.
    #[doc(hidden)]
    pub(crate) fn prepare_selected_exit_relationships(
        &self,
    ) -> Result<Vec<crate::inbox::SelectedQueuedExitRelationship>, std::collections::TryReserveError>
    {
        self.inbox.prepare_selected_exit_relationships()
    }

    /// Preflight queued selected system tasks before exit detaches their IDs.
    pub(crate) fn prepare_selected_exit_system_tasks(
        &self,
    ) -> Result<Vec<crate::inbox::SelectedQueuedExitSystemTask>, std::collections::TryReserveError>
    {
        self.inbox.prepare_selected_exit_system_tasks()
    }

    /// Preflight mixed queued request publication in target arrival order.
    pub(crate) fn prepare_selected_exit_reply_order(
        &self,
    ) -> Result<Vec<crate::inbox::SelectedQueuedExitReplyOrder>, std::collections::TryReserveError>
    {
        self.inbox.prepare_selected_exit_reply_order()
    }

    /// Preflight the exact queued ordered-liveness request count.
    pub(crate) fn prepare_selected_exit_process_liveness_count(&self) -> usize {
        self.inbox.prepare_selected_exit_process_liveness_count()
    }

    /// Preflight queued and already-folded selected introspection requests.
    pub(crate) fn prepare_selected_exit_introspect_counts(&self) -> (usize, usize) {
        let queued = self.inbox.prepare_selected_exit_introspect_count();
        let pending = self
            .rare_opt()
            .map_or(0, |rare| rare.pending_introspect.len());
        (queued, pending)
    }

    /// Commit the exact preflighted queued relationship suffix.
    #[doc(hidden)]
    pub(crate) fn commit_selected_exit_relationships(
        &mut self,
        prepared: &[crate::inbox::SelectedQueuedExitRelationship],
    ) {
        self.inbox.commit_selected_exit_relationships(prepared);
    }

    /// Commit the exact queued system-task suffix selected by exit preflight.
    pub(crate) fn commit_selected_exit_system_tasks(
        &mut self,
        prepared: &[crate::inbox::SelectedQueuedExitSystemTask],
    ) {
        self.inbox.commit_selected_exit_system_tasks(prepared);
    }

    /// Move the exact queued liveness requests into default-false replies.
    pub(crate) fn commit_selected_exit_process_liveness(
        &mut self,
        queued: usize,
        pending_internal: usize,
        replies: &mut Vec<crate::PreparedResidentSignalDelivery>,
        internal_system_tasks: &mut Vec<PendingInternalSystemTask>,
    ) {
        let initial_internal = internal_system_tasks.len();
        let observed = self
            .rare_opt()
            .map_or(0, |rare| rare.pending_internal_system_tasks.len());
        assert_eq!(
            observed, pending_internal,
            "selected exit commits the exact pending internal task census"
        );
        if pending_internal != 0 {
            let rare = self.rare_mut();
            internal_system_tasks.extend(std::mem::take(&mut rare.pending_internal_system_tasks));
        }
        assert_eq!(
            internal_system_tasks.len() - initial_internal,
            pending_internal,
            "selected exit removes every pending internal task exactly once"
        );
        self.inbox
            .commit_selected_exit_process_liveness(queued, replies);
    }

    /// Move queued and already-folded selected introspection requests into
    /// their default-`undefined` stable caller replies.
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

    fn cancel_conversion_before_resident_arrival(
        &mut self,
        front: &crate::GuardedResidentStagedFront<'_>,
    ) {
        let direct_kill = front.has_staged_direct_kill() || self.inbox.has_pending_direct_kill();
        self.cancel_message_queue_data_conversion_for_direct_kill(direct_kill);
    }

    /// Reserve and validate one selected arrival front.
    #[doc(hidden)]
    pub fn prepare_running_resident_inbox<'drain>(
        &mut self,
        placeholder: ExecutionWord,
        mut front: crate::GuardedResidentStagedFront<'drain>,
    ) -> crate::ResidentStagedFrontPreparation<'drain> {
        self.cancel_conversion_before_resident_arrival(&front);
        if front.is_message_queue_data_conversion()
            && !self.has_pending_message_queue_data_conversion()
        {
            return crate::ResidentStagedFrontPreparation::Discard(front);
        }
        if self.staged_same_owner_front_needs_message_queue_data_conversion(&front) {
            return crate::ResidentStagedFrontPreparation::MessageQueueDataConversionRequired(
                front,
            );
        }
        if front
            .time_offset_reference()
            .is_some_and(|reference| !self.has_time_offset_monitor(reference))
        {
            return crate::ResidentStagedFrontPreparation::Discard(front);
        }
        if self.try_attach_staged_down_tag(&mut front).is_err() {
            return crate::ResidentStagedFrontPreparation::Retry(front);
        }
        let data_mode = crate::InboxMessageDataMode::from_off_heap(
            self.effective_message_queue_data_off_heap(),
        );
        self.inbox
            .prepare_selected_guarded_staged_publication(placeholder, front, data_mode)
    }

    fn try_attach_staged_down_tag(
        &self,
        front: &mut crate::GuardedResidentStagedFront<'_>,
    ) -> Result<(), ()> {
        if let Some(reference) = front.untagged_down_ref()
            && let Some(tag) = self
                .rare_opt()
                .and_then(|rare| rare.selected_monitor_tags.get(reference))
                .cloned()
        {
            front.try_attach_down_tag(tag)?;
        }
        Ok(())
    }

    /// Reserve the exact inner-mailbox slot and counters for one unpublished
    /// resident message.
    ///
    /// The returned credit borrows no process field, so the scheduler may next
    /// construct the complete root inventory and install the candidate's
    /// payload and optional live label in the exact process heap.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns exact move-only publication owners without another allocation"
    )]
    pub fn prepare_resident_message_publication(
        &mut self,
        placeholder: ExecutionWord,
        message: ResidentStagedMessage,
    ) -> Result<PreparedResidentInboxPublication, ResidentInboxPublicationPreparationError> {
        let data_mode = crate::InboxMessageDataMode::from_off_heap(
            self.effective_message_queue_data_off_heap(),
        );
        self.inbox
            .prepare_resident_message_publication(placeholder, message, data_mode)
    }

    /// Reserve one exact resident signal publication and its inert role slots.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns exact move-only publication owners without another allocation"
    )]
    pub fn prepare_resident_signal_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<PreparedResidentSignalPublication, ResidentSignalPublicationPreparationError> {
        self.inbox
            .prepare_resident_signal_publication(placeholder, recipe)
    }

    /// Bind the sole scheduler-owned postcommit token to this exact inbox.
    #[doc(hidden)]
    pub fn prepare_scheduler_resident_inbox_postcommit(
        &mut self,
        publication: SchedulerResidentInboxPostcommitPublication,
    ) -> PreparedSchedulerResidentInboxPostcommitPublication<'_> {
        self.inbox
            .prepare_scheduler_resident_inbox_postcommit(publication)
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

    /// Count the process-owned execution-word holders selected in this slice.
    ///
    /// This is not yet the scheduler's complete RootInventory plan. See
    /// [`ProcessSelectedExecutionRootCensus`] for the explicit deferred holder
    /// families.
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
            if let Some(owner) = &rare.selected_message_trace_roots {
                let banks = owner.banks();
                counts.set(
                    ProcessExecutionRootKind::SelectedSendTrace,
                    banks.send.as_ref().map_or(
                        0,
                        crate::selected_message_trace_roots::SelectedMessageTraceRoots::root_count,
                    ),
                );
                counts.set(
                    ProcessExecutionRootKind::SelectedReceiveTrace,
                    banks.receive.as_ref().map_or(
                        0,
                        crate::selected_message_trace_roots::SelectedMessageTraceRoots::root_count,
                    ),
                );
            }
            let dictionary_buckets = rare
                .parked_process_dictionary
                .as_ref()
                .map_or(0, |slot| slot[0].used_slots());
            counts.set(
                ProcessExecutionRootKind::ProcessDictionaryBucket,
                dictionary_buckets,
            );
            let deferred = rare
                .deferred_message_builders
                .values()
                .map(|builder| builder.term_root_count())
                .try_fold(0usize, usize::checked_add)
                .expect("deferred-message root count overflowed");
            counts.set(ProcessExecutionRootKind::DeferredMessage, deferred);
            counts.set(ProcessExecutionRootKind::IoOption, rare.io_opts.len());
            counts.set(
                ProcessExecutionRootKind::PendingSystemGcRequestId,
                rare.pending_system_gc
                    .iter()
                    .filter(|request| request.request_id.resident_word().is_some())
                    .count(),
            );
            counts.set(
                ProcessExecutionRootKind::PendingSystemCodeCheckRequestId,
                rare.pending_system_code_checks
                    .iter()
                    .filter(|request| request.request_id.resident_word().is_some())
                    .count(),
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
                    .as_deref()
                    .is_some_and(|reason| matches!(reason, ExitReason::Abnormal(_))),
            ),
        );
        counts
    }

    /// Count retained message-fragment span receipts before the complete root
    /// walk reserves its borrowed projection.
    #[doc(hidden)]
    #[must_use]
    pub fn literal_area_fragment_span_counts(&self) -> (usize, usize) {
        let (queued, matched) = self.inbox.literal_area_fragment_span_counts();
        let folded = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .map_or(
                0,
                ResidentSignalFoldHolder::literal_area_fragment_span_count,
            );
        (
            queued
                .checked_add(folded)
                .expect("resident literal fragment span count overflowed"),
            matched,
        )
    }

    /// Preadmit the original dictionary's native-home slot before execution.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "native-home seating uses an allocation-free refusal"
    )]
    pub fn prepare_native_process_dictionary(&mut self) -> Result<(), ()> {
        if self.rare.is_none() {
            self.rare =
                Some(ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?);
        }
        let rare = self.rare_opt_mut().expect("the cold holder is admitted");
        if rare.parked_process_dictionary.is_none() {
            let mut slot = Vec::new();
            slot.try_reserve_exact(1).map_err(|_| ())?;
            if slot.capacity() != 1 {
                return Err(());
            }
            slot.push(dreamvm_term::ResidentProcessDictionary::default());
            rare.parked_process_dictionary = Some(
                slot.into_boxed_slice()
                    .try_into()
                    .expect("one original dictionary slot"),
            );
        }
        Ok(())
    }

    /// Borrow the dictionary parked under this process's original heap roots.
    #[doc(hidden)]
    pub fn native_process_dictionary(&self) -> Option<&dreamvm_term::ResidentProcessDictionary> {
        self.rare_opt()
            .and_then(|rare| rare.parked_process_dictionary.as_ref())
            .map(|slot| &slot[0])
    }

    /// Mutably lend the original native dictionary owner for one prepared
    /// bucket-array publication.
    #[doc(hidden)]
    pub fn native_process_dictionary_mut(
        &mut self,
    ) -> Option<&mut dreamvm_term::ResidentProcessDictionary> {
        self.rare_opt_mut()
            .and_then(|rare| rare.parked_process_dictionary.as_mut())
            .map(|slot| &mut slot[0])
    }

    /// Move the rooted dictionary into the same heap's interpreter.
    #[doc(hidden)]
    pub fn take_native_process_dictionary(&mut self) -> dreamvm_term::ResidentProcessDictionary {
        let slot = self
            .rare_opt_mut()
            .and_then(|rare| rare.parked_process_dictionary.as_mut())
            .expect("native dictionary storage is preadmitted");
        std::mem::take(&mut slot[0])
    }

    /// Restore the dictionary before releasing the same heap's child lease.
    #[doc(hidden)]
    pub fn restore_native_process_dictionary(
        &mut self,
        dictionary: dreamvm_term::ResidentProcessDictionary,
    ) {
        let slot = self
            .rare_opt_mut()
            .and_then(|rare| rare.parked_process_dictionary.as_mut())
            .expect("native dictionary storage is preadmitted");
        assert!(
            slot[0].used_slots() == 0,
            "only the original interpreter owns the active dictionary"
        );
        slot[0] = dictionary;
    }

    /// Aggregate capacity derived from [`Self::execution_root_counts`].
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
    #[doc(hidden)]
    pub fn has_selected_seq_trace_token(&self) -> bool {
        self.flags
            .seq_trace_token
            .as_ref()
            .is_some_and(|token| token.is_current())
    }

    pub(crate) fn with_prepared_resident_seq_trace_for_send<R, E>(
        &mut self,
        use_token: impl for<'token> FnOnce(Option<&'token ResidentSeqTraceToken>) -> Result<R, E>,
    ) -> Result<R, E> {
        let Some(token) = self
            .flags
            .seq_trace_token
            .as_ref()
            .filter(|token| token.is_current())
        else {
            return use_token(None);
        };
        let sender = self.pid.clone();
        let (prior_clock, lastcnt) = self.rare_opt().map_or((0, 0), |rare| {
            (rare.seq_trace_clock, rare.seq_trace_lastcnt)
        });
        let clock = prior_clock.wrapping_add(1);
        let prepared = token.prepared_for_send(sender, clock, lastcnt);
        let output = use_token(Some(&prepared))?;
        self.rare_mut().seq_trace_counter_generation = prepared.metadata.generation_stamp();
        self.rare_mut().seq_trace_clock = clock;
        self.flags.seq_trace_token = Some(prepared);
        Ok(output)
    }

    /// Pin the current token label and copy its scalar metadata under this heap.
    /// Source qualification and pin projection retain distinct typed rejections.
    #[doc(hidden)]
    pub fn selected_seq_trace_snapshot(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<
        Result<
            Option<(
                dreamvm_term::RegionSetPinnedTerm,
                crate::inbox::ResidentSeqTraceMetadata,
            )>,
            dreamvm_term::RegionSetTermProjectionRejection,
        >,
        dreamvm_term::RegionSetTermRefRejection,
    > {
        let Some(token) = self
            .flags
            .seq_trace_token
            .as_ref()
            .filter(|token| token.is_current())
        else {
            return Ok(Ok(None));
        };
        let (label, metadata) = token.fanout_parts();
        scope.with_term_ref(label, |value| {
            dreamvm_gc::ProcessTermScope::pin_term_ref(&value).map(|label| Some((label, metadata)))
        })
    }

    /// Admit the cold counter holder and prepare a fresh exact-VM token snapshot.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn prepare_selected_seq_trace_default(
        &mut self,
    ) -> Result<crate::inbox::ResidentSeqTraceMetadata, ()> {
        let generation = self.inbox.seq_trace_generation_stamp().ok_or(())?;
        if self.rare.is_none() {
            self.rare =
                Some(ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?);
        }
        let last_count = self
            .rare_opt()
            .filter(|rare| {
                rare.seq_trace_counter_generation
                    .as_ref()
                    .is_some_and(|stamp| stamp.same_generation(&generation))
            })
            .map_or(0, |rare| rare.seq_trace_lastcnt);
        Ok(crate::inbox::ResidentSeqTraceMetadata::selected_default(
            generation,
            self.pid.clone(),
            last_count,
        ))
    }

    /// Publish a built label after its exact prior-value terminal is installed.
    #[doc(hidden)]
    pub fn commit_selected_seq_trace_token(
        &mut self,
        label: dreamvm_gc::ProcessBuiltTerm,
        metadata: crate::inbox::ResidentSeqTraceMetadata,
        owner_nil: ExecutionWord,
        replace_counters: bool,
    ) {
        if !metadata.is_current() {
            self.retire_stale_seq_trace_state();
            return;
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("the selected token setter admitted cold state");
        if replace_counters {
            let (previous, current) = metadata.selected_serial_pair();
            rare.seq_trace_lastcnt = crate::inbox::seq_trace_counter_from_serial(previous);
            rare.seq_trace_clock = crate::inbox::seq_trace_counter_from_serial(current);
        } else if rare
            .seq_trace_counter_generation
            .as_ref()
            .is_none_or(|stamp| !stamp.is_current())
        {
            rare.seq_trace_clock = 0;
            rare.seq_trace_lastcnt = 0;
        }
        rare.seq_trace_counter_generation = metadata.generation_stamp();
        let mut label = label;
        let literal_area_admissions = label.take_literal_area_admission_custody();
        self.flags.seq_trace_token = Some(ResidentSeqTraceToken::selected_from_built(
            label, metadata, owner_nil,
        ));
        drop(literal_area_admissions);
    }

    /// Clear only the active token, preserving the stamped process counters.
    #[doc(hidden)]
    pub fn clear_selected_seq_trace_token(&mut self) {
        if let Some(rare) = self.flags.rare_flags.as_deref_mut() {
            rare.seq_trace_token = None;
        }
    }

    /// Snapshot one selected send token without committing its clock.
    pub(crate) fn prepare_resident_seq_trace_for_bounded_send(
        &self,
    ) -> Option<PreparedResidentSeqTraceSend> {
        self.prepare_resident_seq_trace_send_hops(1)
    }

    /// Prepare the distributed request header and argument-list send hops.
    #[doc(hidden)]
    pub fn prepare_selected_dist_spawn_seq_trace(&self) -> Option<PreparedResidentSeqTraceSend> {
        self.prepare_resident_seq_trace_send_hops(2)
    }

    fn prepare_resident_seq_trace_send_hops(
        &self,
        hops: u64,
    ) -> Option<PreparedResidentSeqTraceSend> {
        let token = self
            .flags
            .seq_trace_token
            .as_ref()
            .filter(|token| token.is_current())?;
        let sender = self.pid.clone();
        let (prior_clock, lastcnt) = self.rare_opt().map_or((0, 0), |rare| {
            (rare.seq_trace_clock, rare.seq_trace_lastcnt)
        });
        let clock = prior_clock.wrapping_add(hops);
        Some(PreparedResidentSeqTraceSend {
            token: token.prepared_for_send(sender, clock, lastcnt),
            clock,
        })
    }

    /// Commit a bounded send token after every immutable source role exists.
    #[doc(hidden)]
    pub fn commit_resident_seq_trace_for_bounded_send(
        &mut self,
        prepared: PreparedResidentSeqTraceSend,
    ) -> bool {
        if !prepared.token.is_current() {
            self.retire_stale_seq_trace_state();
            return false;
        }

        self.rare_mut().seq_trace_counter_generation = prepared.token.metadata.generation_stamp();
        self.rare_mut().seq_trace_clock = prepared.clock;
        self.flags.seq_trace_token = Some(prepared.token);
        true
    }

    /// Prepare the local spawn's canonical send hop without advancing the parent.
    #[doc(hidden)]
    pub fn prepare_selected_seq_trace_spawn(&self) -> Option<PreparedResidentSeqTraceSend> {
        self.prepare_resident_seq_trace_for_bounded_send()
    }

    /// Detach only the prepared label under the parent's exact current heap.
    #[doc(hidden)]
    pub fn detach_selected_seq_trace_spawn_label(
        &self,
        prepared: &PreparedResidentSeqTraceSend,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<dreamvm_term::OwnedTerm, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        let cohort = scope
            .detach_owned_term_cohort(lease, &[prepared.token.fanout_parts().0], retirement)
            .result?;
        Ok(cohort
            .into_terms()
            .next()
            .expect("one spawn token retains its detached label"))
    }

    /// Commit the parent hop only after the private child publishes successfully.
    #[doc(hidden)]
    pub fn commit_selected_seq_trace_spawn(&mut self, prepared: PreparedResidentSeqTraceSend) {
        self.commit_resident_seq_trace_for_bounded_send(prepared);
    }

    /// Apply the synthetic spawn reply's receive counters after child publication.
    #[doc(hidden)]
    pub fn commit_selected_spawn_reply_counters(
        &mut self,
        metadata: &crate::inbox::ResidentSeqTraceMetadata,
    ) {
        if !metadata.is_current() {
            self.retire_stale_seq_trace_state();
            return;
        }
        let current =
            crate::inbox::seq_trace_counter_from_serial(metadata.selected_serial_pair().1);
        let rare = self.rare_mut();
        rare.seq_trace_counter_generation = metadata.generation_stamp();
        rare.seq_trace_clock = current;
        rare.seq_trace_lastcnt = current;
    }

    /// Install the child's imported label without borrowing the parent's word.
    #[doc(hidden)]
    pub fn commit_selected_spawn_seq_trace(
        &mut self,
        label: dreamvm_gc::ProcessBuiltTerm,
        metadata: crate::inbox::ResidentSeqTraceMetadata,
        owner_nil: ExecutionWord,
    ) {
        // Import the authored child token with its visible inherited serials.
        // Local spawn already includes its synthetic reply hop. Distributed
        // activation separately commits the consumed argument receive counters.
        self.commit_selected_seq_trace_token(label, metadata, owner_nil, true);
    }

    /// Prepare print serial state without advancing the caller's counters.
    #[doc(hidden)]
    pub fn prepare_selected_seq_trace_print(&self) -> Option<PreparedResidentSeqTraceSend> {
        self.prepare_resident_seq_trace_for_bounded_send()
    }

    /// Detach authored message and prepared label through one validated source cohort.
    #[doc(hidden)]
    pub fn detach_selected_seq_trace_print_roles(
        &self,
        prepared: &PreparedResidentSeqTraceSend,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        message: ExecutionWord,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<dreamvm_term::OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure>
    {
        scope
            .detach_owned_term_cohort(
                lease,
                &[message, prepared.token.fanout_parts().0],
                retirement,
            )
            .result
    }

    /// Commit the admitted print serial through the canonical send-token state.
    #[doc(hidden)]
    pub fn commit_selected_seq_trace_print(&mut self, prepared: PreparedResidentSeqTraceSend) {
        self.commit_resident_seq_trace_for_bounded_send(prepared);
    }

    /// Reserve one fresh process-owned bounded send-detach generation.
    ///
    /// The cold box is installed before any move-only source enters the
    /// process. A later source-preparation refusal therefore returns that
    /// source to its upper holder without needing to roll back allocation.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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

    /// Accept one native selected local copy in its original Process session.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn accept_native_send_copy(
        &mut self,
        request: crate::ResidentSendSourceDetachRequest,
        receipt: crate::PreparedResidentSendCopyAcceptance,
    ) -> Result<bool, ()> {
        let token = self.with_resident_send_source_detach_mut(request, |session| {
            assert!(session.native_send_acceptance().is_none());
            session.take_deferred_send_token()
        })?;
        let token_accepted =
            token.is_some_and(|token| self.commit_resident_seq_trace_for_bounded_send(token));
        self.with_resident_send_source_detach_mut(request, |session| {
            session.install_native_send_acceptance(receipt, token_accepted);
        })?;
        Ok(token_accepted)
    }

    /// Charge the exact native copy receipt once to the original process.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn settle_native_send_copy(
        &mut self,
        request: crate::ResidentSendSourceDetachRequest,
        debit: u32,
    ) -> Result<(), ()> {
        self.with_resident_send_source_detach_mut(request, |session| {
            session.settle_native_copy_once()
        })?;
        self.reductions = self.reductions.saturating_add(u64::from(debit));
        Ok(())
    }

    /// Take the exact process-owned bounded send detach for one terminal.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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
    #[doc(hidden)]
    pub fn cancel_resident_send_source_detach(
        &mut self,
        request: crate::ResidentSendSourceDetachRequest,
    ) -> bool {
        self.take_resident_send_source_detach(request).is_ok()
    }

    pub(crate) fn prepare_resident_native_mailbox_cold_state(
        &mut self,
    ) -> Result<(), crate::ResidentNativeMailboxTakeFailure> {
        if self.rare.is_none() {
            self.rare = Some(
                ProcessRareStateBox::try_new(self.identity_domain.clone())
                    .map_err(crate::ResidentNativeMailboxTakeFailure::ColdState)?,
            );
        }
        Ok(())
    }

    /// Reserve one distinct bounded native-mailbox detach generation.
    #[doc(hidden)]
    pub fn prepare_resident_native_mailbox_detach_slot(
        &mut self,
    ) -> Result<crate::ResidentNativeMailboxDetachRequest, crate::ResidentNativeMailboxTakeFailure>
    {
        self.prepare_resident_native_mailbox_cold_state()?;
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
    #[doc(hidden)]
    #[must_use = "retire returned detach owners after the process loan ends"]
    pub fn cancel_resident_native_mailbox_detach(
        &mut self,
        request: crate::ResidentNativeMailboxDetachRequest,
    ) -> Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation> {
        self.take_resident_native_mailbox_detach(request)
            .ok()
            .map(|session| {
                if session.is_ref_scan_candidate() {
                    self.clear_selected_native_ref_scan();
                }
                session.into_cancellation()
            })
    }

    /// Select one independent native-fiber ref-scan candidate without moving
    /// any mailbox entry or changing the BEAM receive save pointers.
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

    /// Start finite cleanup for one abandoned or completed alias-backed request.
    /// Call once when entering the cleanup phase; bounded retries retain this cursor.
    #[doc(hidden)]
    pub fn begin_native_request_cleanup(&mut self) -> bool {
        let begun = self.inbox.begin_native_request_cleanup();
        if begun {
            self.clear_selected_native_ref_scan();
        }
        begun
    }

    /// Select one ordinary candidate from the frozen request cleanup prefix.
    pub(crate) fn next_native_request_cleanup_candidate(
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
            .expect("one request cleanup owns its cold process state");
        if rare.selected_native_ref_cursor.is_none() {
            rare.selected_native_ref_cursor = Some(
                self.inbox
                    .resident_mailbox_await_cursor()
                    .map_err(|_| crate::ResidentNativeMailboxTakeFailure::StaleCandidate)?,
            );
        }
        self.inbox
            .next_native_request_cleanup_candidate(
                rare.selected_native_ref_cursor
                    .as_mut()
                    .expect("one request cleanup retains its scan cursor"),
            )
            .map_err(|_| crate::ResidentNativeMailboxTakeFailure::StaleCandidate)
    }

    /// Whether an accepted deferred publication remains in the frozen prefix.
    #[doc(hidden)]
    pub fn native_request_cleanup_has_deferred(&self) -> bool {
        self.inbox.native_request_cleanup_has_deferred()
    }

    /// Finish request cleanup and retire its independent scan cursor.
    #[doc(hidden)]
    pub fn finish_native_request_cleanup(&mut self) {
        self.inbox.finish_native_request_cleanup();
        self.clear_selected_native_ref_scan();
    }

    /// Advance only the native-fiber ref cursor after an unrelated message.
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

    /// Report whether the process retains a rootless native ref scan.
    #[cfg(test)]
    pub(crate) fn has_selected_native_ref_scan(&self) -> bool {
        self.rare
            .as_deref()
            .is_some_and(|rare| rare.selected_native_ref_cursor.is_some())
    }

    /// Retire the rootless native-fiber scan position at match or timeout.
    #[doc(hidden)]
    pub fn clear_selected_native_ref_scan(&mut self) {
        if let Some(rare) = self.rare.as_deref_mut() {
            rare.selected_native_ref_cursor = None;
        }
    }

    /// Move the next term-bearing ordinary signal into the process-owned fold
    /// holder while leaving a rootless marker at its exact arrival position.
    #[doc(hidden)]
    pub fn admit_next_resident_signal_fold(
        &mut self,
        encode_fenced: bool,
    ) -> ResidentSignalFoldAdmission {
        if let Some(request) = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .map(|holder| holder.request)
        {
            return if self
                .inbox
                .next_resident_signal_fold_placeholder(encode_fenced)
                == Some(request.generation)
            {
                ResidentSignalFoldAdmission::Accepted(request)
            } else {
                ResidentSignalFoldAdmission::Retry
            };
        }
        if !self
            .inbox
            .next_signal_is_resident_fold_candidate(encode_fenced)
        {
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
            .install_resident_signal_fold_placeholder(encode_fenced, generation)
        else {
            return ResidentSignalFoldAdmission::NotFront;
        };
        let request = ResidentSignalFoldRequest { generation };
        rare.resident_signal_fold_generation = next_generation;
        rare.resident_signal_fold = Some(ResidentSignalFoldHolder {
            request,
            signal: ResidentSignalFoldSource::Resident(signal),
            timer_pauses: None,
        });
        ResidentSignalFoldAdmission::Accepted(request)
    }

    /// Save an accepted GC/CPC request without importing its original ID.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal keeps the original guarded request and reply"
    )]
    pub fn admit_fenced_staged_system_task<'drain>(
        &mut self,
        mut front: crate::GuardedResidentStagedFront<'drain>,
    ) -> Result<
        Option<crate::PreparedResidentSignalDelivery>,
        crate::GuardedResidentStagedFront<'drain>,
    > {
        let Some(is_gc) = front.owned_system_task_kind() else {
            return Err(front);
        };
        if self.rare.is_none() {
            let Ok(rare) = ProcessRareStateBox::try_new(self.identity_domain.clone()) else {
                return Err(front);
            };
            self.rare = Some(rare);
        }
        let rare = self.rare_mut();
        let reserved = if is_gc {
            rare.pending_system_gc.try_reserve(1)
        } else {
            rare.pending_system_code_checks.try_reserve(1)
        };
        if reserved.is_err() {
            return Err(front);
        }
        let (recipe, failure) = front.take_owned_system_task();
        let (requester, id, kind) = recipe.into_system_task_parts();
        self.accept_selected_system_task_id(
            requester,
            PendingSystemTaskRequestId::Owned(id),
            kind,
            false,
        );
        self.restore_arrival_owner_claim(front.commit_and_take_owner_claim());
        Ok(failure)
    }

    /// Accept one detached message without installing into the fenced heap.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact guarded source"
    )]
    pub fn admit_fenced_staged_message<'drain>(
        &mut self,
        mut front: crate::GuardedResidentStagedFront<'drain>,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
    ) -> Result<(), crate::GuardedResidentStagedFront<'drain>> {
        let Some((priority, has_trace_label, accepted_placement)) = front.owned_message_purpose()
        else {
            return Err(front);
        };
        if self.rare.is_none() {
            let Ok(rare) = ProcessRareStateBox::try_new(self.identity_domain.clone()) else {
                return Err(front);
            };
            self.rare = Some(rare);
        }
        let rare = self.rare_mut();
        if rare.deferred_message_builders.try_reserve(1).is_err() {
            return Err(front);
        }
        let id = rare.next_deferred_message_id;
        let Some(next) = id.checked_add(1) else {
            return Err(front);
        };
        let mut builder = Box::new(DeferredSignalMessageBuilder {
            recipe: DeferredMessageRecipe::Message,
            selected_send: accepted_placement.is_some(),
            roots: DeferredSignalMessageRoots::Owned {
                roles: Vec::new(),
                has_trace_label,
            },
        });
        let data_mode = accepted_placement
            .map(crate::inbox::SelectedMessagePlacement::mode)
            .unwrap_or_else(|| {
                crate::InboxMessageDataMode::from_off_heap(
                    self.effective_message_queue_data_off_heap(),
                )
            });
        let Ok(publication) = self
            .inbox
            .prepare_deferred_owned_arrival(id, priority, data_mode)
        else {
            return Err(front);
        };
        let (roles, purpose, from, registry) =
            front.take_owned_message().into_deferred_message_parts();
        if let Some(recipe) = registry {
            builder.recipe = DeferredMessageRecipe::NativeRecipe(recipe);
        }
        let DeferredSignalMessageRoots::Owned {
            roles: destination, ..
        } = &mut builder.roots
        else {
            unreachable!()
        };
        *destination = roles;
        let trace = (!routes.is_empty()).then_some(DeferredReceiveTracePurpose { from, routes });
        let rare = self.rare_mut();
        rare.next_deferred_message_id = next;
        assert!(
            rare.deferred_message_builders
                .insert(
                    id,
                    DeferredMessageEntry {
                        builder,
                        accepted_placement,
                        receive_trace: trace,
                        monitor_flush: None,
                        resident_payload_root_offset: None,
                    }
                )
                .is_none()
        );
        self.inbox
            .publish_deferred_owned_arrival(publication, purpose);
        front.commit();
        Ok(())
    }

    /// Accept one owned signal at its original arrival position without
    /// lending the fenced heap. Every fallible seat precedes source transit.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal restores the original guarded arrival"
    )]
    pub fn admit_fenced_staged_signal_fold<'drain>(
        &mut self,
        mut front: crate::GuardedResidentStagedFront<'drain>,
    ) -> Result<(), crate::GuardedResidentStagedFront<'drain>> {
        if !front.is_signal_fold_recipe()
            || self
                .rare_opt()
                .is_some_and(|rare| rare.resident_signal_fold.is_some())
        {
            return Err(front);
        }
        if self.try_attach_staged_down_tag(&mut front).is_err() {
            return Err(front);
        }
        if self.rare.is_none() {
            let Ok(rare) = ProcessRareStateBox::try_new(self.identity_domain.clone()) else {
                return Err(front);
            };
            self.rare = Some(rare);
        }
        let Some(generation) = self
            .rare_opt()
            .expect("the fold owns cold state")
            .resident_signal_fold_generation
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)
        else {
            return Err(front);
        };
        let Ok(marker) = self.inbox.prepare_arrival_signal_fold_marker(generation) else {
            return Err(front);
        };
        let mut recipe = front.take_signal_fold_recipe();
        self.inbox.admit_deferred_signal_trace(&mut recipe);
        let rare = self.rare_mut();
        rare.resident_signal_fold_generation = generation.get();
        rare.resident_signal_fold = Some(ResidentSignalFoldHolder {
            request: ResidentSignalFoldRequest { generation },
            signal: ResidentSignalFoldSource::Staged(recipe),
            timer_pauses: None,
        });
        self.inbox.publish_arrival_signal_fold_marker(marker);
        self.restore_arrival_owner_claim(front.commit_and_take_owner_claim());
        Ok(())
    }

    #[doc(hidden)]
    pub fn resident_signal_fold_has_owned_source(
        &self,
        request: ResidentSignalFoldRequest,
    ) -> bool {
        self.rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .is_some_and(|holder| {
                holder.request == request
                    && matches!(holder.signal, ResidentSignalFoldSource::Staged(_))
            })
    }

    /// Whether the captured inbox prefix retains an alias sent by this process.
    /// A selected fold keeps the same obligation at its exact marker generation.
    #[doc(hidden)]
    pub fn has_private_self_alias_signal(&self) -> bool {
        let retained = self.resident_signal_fold_request().filter(|request| {
            matches!(
                self.resident_signal_fold_snapshot(*request),
                Ok(ResidentSignalFoldSnapshot::AliasMessage {
                    from: dreamvm_resources::SelectedMessageFrom::Process(ref from),
                    ..
                }) if from == &self.pid
            )
        });
        self.inbox.private_signal_iter().any(|signal| match signal {
            Signal::AliasMsg {
                from: dreamvm_resources::SelectedMessageFrom::Process(from),
                ..
            } => from == &self.pid,
            Signal::ResidentSignalFold { generation } => {
                retained.is_some_and(|request| request.generation == *generation)
            }
            _ => false,
        })
    }

    /// Return the exact installed selected signal-fold generation.
    #[must_use]
    #[doc(hidden)]
    pub fn resident_signal_fold_request(&self) -> Option<ResidentSignalFoldRequest> {
        self.rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .map(|holder| holder.request)
    }

    /// Borrow the original signal retained by one exact fold generation.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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
        let ResidentSignalFoldSource::Resident(signal) = &holder.signal else {
            return Err(());
        };
        Ok(use_signal(signal))
    }

    /// Read the payload word of one exact retained alias-message fold.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn resident_signal_fold_alias_message_word(
        &self,
        request: ResidentSignalFoldRequest,
    ) -> Result<ExecutionWord, ()> {
        self.with_resident_signal_fold(request, |signal| match signal {
            Signal::AliasMsg { msg, .. } => Ok(msg.word()),
            _ => Err(()),
        })?
    }

    /// Project the identity-only decision data of one retained signal.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn resident_signal_fold_snapshot(
        &self,
        request: ResidentSignalFoldRequest,
    ) -> Result<ResidentSignalFoldSnapshot, ()> {
        if let Some(ResidentSignalFoldHolder {
            signal: ResidentSignalFoldSource::Staged(recipe),
            ..
        }) = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .filter(|holder| holder.request == request)
        {
            return recipe.fold_snapshot().ok_or(());
        }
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
                origin: origin.clone(),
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
            Signal::TimeOffsetChange { ref_id, tag, .. } => {
                ResidentSignalFoldSnapshot::TimeOffsetChange {
                    ref_id: ref_id.clone(),
                    tagged: tag.is_some(),
                }
            }
            Signal::AliasMsg {
                alias,
                from,
                priority,
                ..
            } => ResidentSignalFoldSnapshot::AliasMessage {
                alias: alias.clone(),
                from: from.clone(),
                priority: *priority,
            },
            _ => unreachable!("one signal-fold holder retains a classified signal"),
        })
    }

    /// Prepare the canonical mailbox tuple for one converting signal.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn prepare_resident_signal_fold_message(
        &self,
        request: ResidentSignalFoldRequest,
    ) -> Result<ResidentSignalFoldMessagePlan, ()> {
        self.resident_signal_fold_snapshot(request)?
            .prepare_message_plan()
    }

    /// Cancel one exact signal fold and restore the original signal in place.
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
        if matches!(
            rare.resident_signal_fold
                .as_ref()
                .map(|holder| &holder.signal),
            Some(ResidentSignalFoldSource::Staged(_))
        ) {
            // Its arrival owner has committed. Retain the exact original
            // recipe and marker for retry, rather than fabricate a Signal.
            return true;
        }
        let holder = rare
            .resident_signal_fold
            .take()
            .expect("one validated signal-fold holder remains installed");
        let ResidentSignalFoldSource::Resident(signal) = holder.signal else {
            unreachable!()
        };
        self.inbox
            .restore_resident_signal_fold_placeholder(request.generation, signal)
            .unwrap_or_else(|_| panic!("one signal-fold cancellation retains its placeholder"));
        true
    }

    /// Reserve one exact message terminal for the retained signal fold.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn reserve_resident_signal_fold_publication(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
    ) -> Result<ResidentSignalFoldPublicationReservation, ()> {
        self.reserve_resident_signal_fold_publication_with_intent(
            request,
            priority,
            monitor_ref,
            false,
        )
    }

    /// Reserve a signal-fold terminal that will publish an actual Message.
    /// Its attached words enter OTP mbuf accounting at this boundary, so the
    /// on-heap subtotal must be admitted before any term build commits.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn reserve_resident_signal_fold_message_publication(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
    ) -> Result<ResidentSignalFoldPublicationReservation, ()> {
        self.reserve_resident_signal_fold_publication_with_intent(
            request,
            priority,
            monitor_ref,
            true,
        )
    }

    fn reserve_resident_signal_fold_publication_with_intent(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
        materializes_message: bool,
    ) -> Result<ResidentSignalFoldPublicationReservation, ()> {
        let root_count = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .filter(|holder| holder.request == request)
            .map(|holder| match &holder.signal {
                ResidentSignalFoldSource::Staged(recipe) => recipe.deferred_message_root_count(),
                ResidentSignalFoldSource::Resident(signal) => match signal {
                    Signal::Exit { trace_token, .. } => 1 + usize::from(trace_token.is_some()),
                    Signal::AliasMsg { token, .. } => match token {
                        ResidentInboxMsgToken::Token(_) => 2,
                        ResidentInboxMsgToken::Undefined
                        | ResidentInboxMsgToken::Nil
                        | ResidentInboxMsgToken::MonitorDown(_) => 1,
                    },
                    Signal::Down { .. }
                    | Signal::TimeOffsetChange { .. }
                    | Signal::PortExit { .. } => 1,
                    _ => 0,
                },
            })
            .ok_or(())?;
        let fragment_return = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .filter(|holder| holder.request == request)
            .and_then(ResidentSignalFoldHolder::literal_area_fragment_accounting);
        if let Some((fragment_words, data_mode)) = fragment_return {
            let pending_fragment_spans = self.pending_signal_fold_fragment_span_count();
            self.inbox.try_reserve_signal_fold_fragment_return(
                fragment_words,
                data_mode,
                pending_fragment_spans,
                materializes_message,
            )?;
        }
        let data_mode = self
            .rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .filter(|holder| holder.request == request)
            .and_then(|holder| match &holder.signal {
                ResidentSignalFoldSource::Staged(recipe) => recipe
                    .accepted_placement
                    .map(crate::inbox::SelectedMessagePlacement::mode),
                ResidentSignalFoldSource::Resident(_) => None,
            })
            .unwrap_or_else(|| {
                crate::InboxMessageDataMode::from_off_heap(
                    self.effective_message_queue_data_off_heap(),
                )
            });
        self.inbox
            .reserve_resident_signal_fold_publication_with_data_mode(
                request.generation,
                priority,
                root_count,
                data_mode,
                monitor_ref,
            )
    }

    /// Convert an already resident alias payload after receiver validation.
    ///
    /// The caller checks alias liveness and reply policy in signal order. This
    /// operation retains the exact fold placeholder and publication credit,
    /// and moves its existing payload and token roots without building a term.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn publish_resident_alias_signal_fold(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
    ) -> Result<(crate::inbox::SelectedInboxMessageBookmark, u64), ()> {
        let (message, source_signal_epoch) =
            self.with_resident_signal_fold(request, |signal| match signal {
                Signal::AliasMsg {
                    msg,
                    publication_epoch,
                    ..
                } => Ok((msg.word(), *publication_epoch)),
                _ => Err(()),
            })??;
        let mut publication =
            self.reserve_resident_signal_fold_message_publication(request, priority, None)?;
        publication.set_source_signal_epoch(source_signal_epoch);
        let bookmark = publication.selected_message_bookmark();
        let priority_insert_count_units =
            self.publish_resident_signal_fold(request, publication, message);
        Ok((bookmark, priority_insert_count_units))
    }

    /// Materialize an untagged resident `Signal::Down` for an internal `Pid`
    /// directly into the receiver's nonmoving Young tail without allocating a
    /// `PreparedTermBuildPlan` or scanning the process root inventory.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn try_fold_nonmoving_resident_down_signal(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        down_atom: ExecutionWord,
        process_atom: ExecutionWord,
    ) -> Result<Option<u64>, ()> {
        if priority
            || heap_scope.is_encode_fenced()
            || self.effective_message_queue_data_off_heap()
            || self.resident_signal_fold_has_owned_source(request)
        {
            return Ok(None);
        }
        let Some((ref_id, dead_pid, reason_word)) = self
            .with_resident_signal_fold(request, |signal| match signal {
                Signal::Down {
                    ref_id,
                    object: crate::MonitorObject::Pid(pid),
                    reason,
                    tag: None,
                } if pid.is_internal() && ref_id.is_internal() => {
                    Some((ref_id.clone(), pid.clone(), reason.word()))
                }
                _ => None,
            })
            .ok()
            .flatten()
        else {
            return Ok(None);
        };
        let publication =
            self.reserve_resident_signal_fold_message_publication(request, false, monitor_ref)?;
        match heap_scope.with_stopped_young_cursor(term_lease, |cursor| {
            let ref_word = cursor.alloc_reference(&ref_id)?;
            let pid_word = cursor.alloc_pid(&dead_pid)?;
            cursor.alloc_tuple_from_slice(&[
                down_atom,
                ref_word,
                process_atom,
                pid_word,
                reason_word,
            ])
        }) {
            Ok(Some(message)) => {
                let units = self.publish_resident_signal_fold(request, publication, message);
                Ok(Some(units))
            }
            Ok(None) => {
                let _ = self.cancel_resident_signal_fold_publication(publication);
                Ok(None)
            }
            Err(_) => {
                let _ = self.cancel_resident_signal_fold_publication(publication);
                Err(())
            }
        }
    }

    /// Cancel one unchanged message terminal reservation.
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
    #[doc(hidden)]
    pub fn publish_resident_signal_fold(
        &mut self,
        request: ResidentSignalFoldRequest,
        reservation: ResidentSignalFoldPublicationReservation,
        message: ExecutionWord,
    ) -> u64 {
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
        let ResidentSignalFoldSource::Resident(signal) = holder.signal else {
            unreachable!("owned signal publication uses its deferred builder")
        };
        let (token, message_data) = self.take_converted_signal_token(signal);
        self.inbox
            .publish_resident_signal_fold(reservation, message, token, message_data)
    }

    fn take_converted_signal_token(
        &mut self,
        signal: Signal,
    ) -> (
        ResidentInboxMsgToken,
        Option<crate::signal_queue::ResidentSignalMessageData>,
    ) {
        match signal {
            Signal::Exit { trace_token, .. } => (
                trace_token.map_or(ResidentInboxMsgToken::Nil, ResidentInboxMsgToken::Token),
                None,
            ),
            Signal::PortExit { .. } => (ResidentInboxMsgToken::Nil, None),
            Signal::Down { ref_id, .. } => {
                self.rare_mut().selected_monitor_tags.remove(&ref_id);
                (ResidentInboxMsgToken::Undefined, None)
            }
            Signal::TimeOffsetChange { .. } => (ResidentInboxMsgToken::Undefined, None),
            Signal::AliasMsg {
                token,
                message_data,
                ..
            } => (token, Some(message_data)),
            _ => unreachable!("only a converting signal reserves message publication"),
        }
    }

    /// Convert one message-producing signal without changing its heap. Every
    /// allocation precedes taking the original signal and its publication credit.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "capacity refusal retains the original fold"
    )]
    pub fn defer_resident_signal_fold_message(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
    ) -> Result<(), ()> {
        self.defer_signal_fold_message_with_trace(request, priority, monitor_ref, None)
    }

    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "capacity refusal retains the original fold"
    )]
    pub fn defer_alias_signal_fold_message(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
        routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
    ) -> Result<(), ()> {
        let trace = (!routes.is_empty()).then_some(DeferredReceiveTracePurpose { from, routes });
        self.defer_signal_fold_message_with_trace(request, priority, None, trace)
    }

    fn defer_signal_fold_message_with_trace(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
        trace: Option<DeferredReceiveTracePurpose>,
    ) -> Result<(), ()> {
        if self.resident_signal_fold_has_owned_source(request) {
            return self.defer_owned_signal_fold_message(request, priority, monitor_ref, trace);
        }
        let mut snapshot = self.resident_signal_fold_snapshot(request)?;
        if let ResidentSignalFoldSnapshot::Exit {
            has_trace_token, ..
        } = &mut snapshot
        {
            *has_trace_token = false;
        }
        let mut roots = Vec::new();
        let count = self.with_resident_signal_fold(request, |signal| {
            let mut count = 0usize;
            signal.execution_root_count(|kind| {
                if kind != crate::signal_queue::SignalExecutionRootKind::SeqTraceLabel {
                    count += 1;
                }
            });
            count
        })?;
        roots.try_reserve_exact(count).map_err(|_| ())?;
        self.with_resident_signal_fold(request, |signal| {
            signal.visit_execution_roots(|kind, word| {
                if kind != crate::signal_queue::SignalExecutionRootKind::SeqTraceLabel {
                    roots.push(word);
                }
            });
        })?;
        let monitor_flush = DeferredMonitorMessagePurpose::from_snapshot(&snapshot);
        let resident_payload_root_offset =
            matches!(&snapshot, ResidentSignalFoldSnapshot::AliasMessage { .. }).then_some(0);
        let builder: Box<dyn dreamvm_error::DeferredMessageBuilder> =
            Box::new(DeferredSignalMessageBuilder {
                selected_send: false,
                recipe: DeferredMessageRecipe::Signal(snapshot),
                roots: DeferredSignalMessageRoots::Resident(roots),
            });
        let rare = self.rare_mut();
        rare.deferred_message_builders
            .try_reserve(1)
            .map_err(|_| ())?;
        let id = rare.next_deferred_message_id;
        let next = id.checked_add(1).ok_or(())?;
        let publication =
            self.reserve_resident_signal_fold_publication(request, priority, monitor_ref)?;
        let holder = self
            .rare_mut()
            .resident_signal_fold
            .take()
            .expect("the reserved fold retains its source");
        let ResidentSignalFoldSource::Resident(signal) = holder.signal else {
            unreachable!("owned signal publication uses its deferred builder")
        };
        let (token, message_data) = self.take_converted_signal_token(signal);
        let rare = self.rare_mut();
        rare.next_deferred_message_id = next;
        assert!(
            rare.deferred_message_builders
                .insert(
                    id,
                    DeferredMessageEntry {
                        builder,
                        accepted_placement: None,
                        receive_trace: trace,
                        monitor_flush,
                        resident_payload_root_offset,
                    }
                )
                .is_none()
        );
        self.inbox.defer_resident_signal_fold(
            publication,
            id,
            crate::inbox::DeferredSignalToken::Resident(token),
            message_data,
        );
        Ok(())
    }

    fn defer_owned_signal_fold_message(
        &mut self,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
        trace: Option<DeferredReceiveTracePurpose>,
    ) -> Result<(), ()> {
        let snapshot = self.resident_signal_fold_snapshot(request)?;
        let rare = self.rare_mut();
        let holder = rare
            .resident_signal_fold
            .as_mut()
            .filter(|holder| holder.request == request)
            .ok_or(())?;
        let ResidentSignalFoldSource::Staged(recipe) = &mut holder.signal else {
            return Err(());
        };
        recipe.normalize_fold_roles()?;
        let accepted_placement = recipe.accepted_placement;
        let has_trace_label = recipe.deferred_message_root_count() == 2;
        let monitor_flush = DeferredMonitorMessagePurpose::from_snapshot(&snapshot);
        // Allocate the sole builder before withdrawing any source or relationship.
        let mut builder = Box::new(DeferredSignalMessageBuilder {
            selected_send: accepted_placement.is_some(),
            recipe: DeferredMessageRecipe::Signal(snapshot),
            roots: DeferredSignalMessageRoots::Owned {
                roles: Vec::new(),
                has_trace_label,
            },
        });
        rare.deferred_message_builders
            .try_reserve(1)
            .map_err(|_| ())?;
        let id = rare.next_deferred_message_id;
        let next = id.checked_add(1).ok_or(())?;
        let publication =
            self.reserve_resident_signal_fold_publication(request, priority, monitor_ref)?;
        let holder = self
            .rare_mut()
            .resident_signal_fold
            .take()
            .expect("the owned fold retains its original source");
        let ResidentSignalFoldSource::Staged(recipe) = holder.signal else {
            unreachable!()
        };
        let (roles, purpose, small) = recipe.into_deferred_message_parts();
        // Alias liveness and priority are already settled by the fold. Only
        // payload construction changes; the original slot, placement and
        // receive trace remain in the same deferred entry.
        if let Some(small) = small {
            builder.recipe = DeferredMessageRecipe::PortableSmall(small);
        }
        let DeferredSignalMessageRoots::Owned {
            roles: builder_roles,
            ..
        } = &mut builder.roots
        else {
            unreachable!()
        };
        *builder_roles = roles;
        if let DeferredMessageRecipe::Signal(ResidentSignalFoldSnapshot::Down { ref_id, .. }) =
            &builder.recipe
        {
            self.rare_mut().selected_monitor_tags.remove(ref_id);
        }
        let rare = self.rare_mut();
        rare.next_deferred_message_id = next;
        assert!(
            rare.deferred_message_builders
                .insert(
                    id,
                    DeferredMessageEntry {
                        builder,
                        accepted_placement,
                        receive_trace: trace,
                        monitor_flush,
                        resident_payload_root_offset: None,
                    }
                )
                .is_none()
        );
        self.inbox.defer_resident_signal_fold(
            publication,
            id,
            crate::inbox::DeferredSignalToken::Owned {
                purpose,
                monitor_down: None,
            },
            None,
        );
        Ok(())
    }

    /// Remove one non-converting signal-fold marker and return its source.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn take_discarded_resident_signal_fold(
        &mut self,
        request: ResidentSignalFoldRequest,
    ) -> Result<ResidentSignalFoldSource, ()> {
        let count_outer_signal_unit = self
            .with_resident_signal_fold(request, Signal::otp_selected_outer_count_units)
            .map(|units| units != 0)
            .unwrap_or_else(|_| {
                self.resident_signal_fold_snapshot(request)
                    .is_ok_and(|snapshot| {
                        matches!(
                            snapshot,
                            ResidentSignalFoldSnapshot::TimeOffsetChange { .. }
                                | ResidentSignalFoldSnapshot::Down { .. }
                                | ResidentSignalFoldSnapshot::Exit { .. }
                                | ResidentSignalFoldSnapshot::PortExit { .. }
                                | ResidentSignalFoldSnapshot::AliasMessage { .. }
                        )
                    })
            });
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
        let signal = rare
            .resident_signal_fold
            .take()
            .expect("one discarded signal fold retains its original source")
            .signal;
        if count_outer_signal_unit {
            self.add_signal_count_units(1);
        }
        Ok(signal)
    }

    /// Remove one discarded signal and commit its selected-handler units.
    ///
    /// The outer signal unit is recorded by
    /// [`Self::take_discarded_resident_signal_fold`]. Callers supply only the
    /// additional units earned by the concrete OTP handler branch.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "a stale fold selection takes the existing no-source retry path"
    )]
    pub fn take_discarded_resident_signal_fold_with_additional_units(
        &mut self,
        request: ResidentSignalFoldRequest,
        additional_units: u64,
    ) -> Result<ResidentSignalFoldSource, ()> {
        let source = self.take_discarded_resident_signal_fold(request)?;
        self.add_signal_count_units(additional_units);
        Ok(source)
    }

    /// Prepare one selected exit trace token without advancing process state.
    pub(crate) fn prepare_resident_seq_trace_for_exit(
        &self,
    ) -> Option<PreparedResidentSeqTraceExit> {
        let token = self
            .flags
            .seq_trace_token
            .as_ref()
            .filter(|token| token.is_current())?;
        let (prior_clock, lastcnt) = self.rare_opt().map_or((0, 0), |rare| {
            (rare.seq_trace_clock, rare.seq_trace_lastcnt)
        });
        let clock = prior_clock.wrapping_add(1);
        Some(PreparedResidentSeqTraceExit {
            token: token.prepared_for_send(self.pid.clone(), clock, lastcnt),
            clock,
        })
    }

    /// Commit the prepared selected exit token after reason fanout succeeds.
    pub(crate) fn commit_resident_seq_trace_for_exit(
        &mut self,
        prepared: PreparedResidentSeqTraceExit,
    ) {
        if !prepared.token.is_current() {
            self.retire_stale_seq_trace_state();
            return;
        }

        self.rare_mut().seq_trace_counter_generation = prepared.token.metadata.generation_stamp();
        self.rare_mut().seq_trace_clock = prepared.clock;
        self.flags.seq_trace_token = Some(prepared.token);
    }

    /// Reserve one future matched-fragment slot after the exact term import
    /// has selected Fragment placement and before its roots are published.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "capacity refusal leaves the ordered fold and Inbox source retryable"
    )]
    pub fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        let pending_fragment_spans = self.pending_signal_fold_fragment_span_count();
        self.inbox
            .try_reserve_next_matched_fragment_slot_with_pending(pending_fragment_spans)
    }

    /// Number of attached message carriers temporarily held by the ordered
    /// signal fold instead of the Inbox.
    #[doc(hidden)]
    #[must_use]
    pub fn pending_signal_fold_fragment_span_count(&self) -> usize {
        self.rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .map_or(
                0,
                ResidentSignalFoldHolder::literal_area_fragment_span_count,
            )
    }

    /// Qualify the original same-owner root while reserving matched custody
    /// for both queued rows and a signal payload temporarily held by this
    /// process. The held payload transfers into the Inbox only at fold commit.
    #[doc(hidden)]
    pub fn prepare_same_owner_arrival_install(
        &mut self,
        arrival: &crate::inbox::SameOwnerInboxArrival,
    ) -> Option<crate::inbox::PreparedSameOwnerInboxArrival<'_>> {
        let pending_fragment_spans = self.pending_signal_fold_fragment_span_count();
        self.inbox
            .prepare_same_owner_arrival_install_with_pending_spans(arrival, pending_fragment_spans)
    }

    /// Visit every process-owned execution-word holder selected in this slice.
    ///
    /// The visitor covers the active sequential-trace label, resident inbox,
    /// deferred-message builders, pending process-dictionary writes, message
    /// trace primitive banks, and I/O option values. No collection, word slice, or raw field is returned.
    ///
    /// # Panics
    ///
    /// Panics if the immutable count and mutable traversal disagree, which is
    /// an internal holder-classification invariant violation.
    #[doc(hidden)]
    pub fn visit_execution_roots_mut<'roots>(
        &'roots mut self,
        visit: impl FnMut(ProcessExecutionRootKind, &'roots mut ExecutionWord),
    ) -> ProcessSelectedExecutionRootCensus<'roots> {
        self.visit_execution_roots_with_message_trace_pairs_mut(visit, |_, _, _, _, _, _, _| {})
    }

    #[doc(hidden)]
    pub fn visit_execution_roots_with_message_trace_pairs_mut<'roots>(
        &'roots mut self,
        visit: impl FnMut(ProcessExecutionRootKind, &'roots mut ExecutionWord),
        retain_pair: impl FnMut(
            ProcessExecutionRootKind,
            u64,
            usize,
            usize,
            usize,
            usize,
            &'roots mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        ),
    ) -> ProcessSelectedExecutionRootCensus<'roots> {
        self.visit_execution_roots_with_message_trace_pairs_and_literal_message_carriers_mut(
            visit,
            retain_pair,
            |_| {},
        )
    }

    /// Visit process execution roots and every Inbox message carrier in one
    /// pass. The message callback receives the exact full span slot, semantic
    /// size seat and committed storage mode even for an empty carrier.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn visit_execution_roots_with_message_trace_pairs_and_literal_message_carriers_mut<
        'roots,
    >(
        &'roots mut self,
        mut visit: impl FnMut(ProcessExecutionRootKind, &'roots mut ExecutionWord),
        mut retain_pair: impl FnMut(
            ProcessExecutionRootKind,
            u64,
            usize,
            usize,
            usize,
            usize,
            &'roots mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        ),
        mut visit_carrier: impl FnMut(crate::inbox::InboxLiteralMessageCarrier<'roots>),
    ) -> ProcessSelectedExecutionRootCensus<'roots> {
        let expected = self.execution_root_counts();
        let pending_fragment_spans = self.pending_signal_fold_fragment_span_count();
        let inbox = &mut self.inbox;
        let active_seq_trace_token = self
            .flags
            .rare_flags
            .as_deref_mut()
            .and_then(|rare| rare.seq_trace_token.as_mut());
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
        let inbox_authority = inbox.visit_roots_and_literal_message_carriers_mut(
            |kind, slot| {
                let kind = process_inbox_root_kind(kind);
                visit(kind, slot);
                visited.increment(kind);
            },
            |carrier| match carrier {
                crate::InboxLiteralMessageCarrier::DeferredSignal {
                    signal_ordinal,
                    deferred_id,
                    fragment_span,
                    fragment_words,
                    data_mode,
                    label_root_index,
                    ..
                } => {
                    let has_fragment_source =
                        *fragment_words != 0 || fragment_span.is_some();
                    let payload_root_index = has_fragment_source.then(|| {
                        rare.as_deref()
                            .and_then(|rare| {
                                deferred_message_payload_root_index(rare, deferred_id)
                            })
                            .expect(
                                "an attached deferred alias source retains its exact resident payload root",
                            )
                    });
                    visit_carrier(crate::InboxLiteralMessageCarrier::DeferredSignal {
                        signal_ordinal,
                        deferred_id,
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                    });
                }
                carrier => visit_carrier(carrier),
            },
        );
        let inbox_authority = inbox_authority.with_pending_fragment_spans(pending_fragment_spans);
        if let Some(rare) = rare.as_deref_mut() {
            let cold = &mut *rare.cold;
            if let Some(owner) = &mut cold.selected_message_trace_roots {
                let banks = owner.banks_mut();
                for (kind, bank) in [
                    (ProcessExecutionRootKind::SelectedSendTrace, &mut banks.send),
                    (
                        ProcessExecutionRootKind::SelectedReceiveTrace,
                        &mut banks.receive,
                    ),
                ] {
                    if let Some(bank) = bank {
                        bank.visit_roots_mut(
                            |slot| {
                                visit(kind, slot);
                                visited.increment(kind);
                            },
                            |generation, left, right, start, len, workspace| {
                                retain_pair(kind, generation, left, right, start, len, workspace);
                            },
                        );
                    }
                }
            }
            if let Some(dictionary) = cold.parked_process_dictionary.as_mut() {
                dictionary[0].visit_roots_mut(|bucket: &'roots mut ExecutionWord| {
                    visit(ProcessExecutionRootKind::ProcessDictionaryBucket, bucket);
                    visited.increment(ProcessExecutionRootKind::ProcessDictionaryBucket);
                });
            }
            for builder in cold.deferred_message_builders.values_mut() {
                builder.visit_execution_word_roots_mut(&mut |slot| {
                    visit(ProcessExecutionRootKind::DeferredMessage, slot);
                    visited.increment(ProcessExecutionRootKind::DeferredMessage);
                });
            }
            for value in cold.io_opts.values_mut() {
                visit(ProcessExecutionRootKind::IoOption, value);
                visited.increment(ProcessExecutionRootKind::IoOption);
            }
            if let Some(source) = cold.resident_introspect_source.as_mut() {
                visit(ProcessExecutionRootKind::ResidentIntrospectSource, source);
                visited.increment(ProcessExecutionRootKind::ResidentIntrospectSource);
            }
            if let Some((_, detach)) = cold.resident_send_detach.as_mut() {
                detach.visit_roots_mut(|slot| {
                    visit(ProcessExecutionRootKind::ResidentProcessSendDetach, slot);
                    visited.increment(ProcessExecutionRootKind::ResidentProcessSendDetach);
                });
            }
            if let Some((_, detach)) = cold.resident_native_mailbox_detach.as_mut() {
                detach.visit_roots_mut(|slot| {
                    visit(ProcessExecutionRootKind::ResidentNativeMailboxDetach, slot);
                    visited.increment(ProcessExecutionRootKind::ResidentNativeMailboxDetach);
                });
            }
            if let Some(holder) = cold.resident_signal_fold.as_mut() {
                let request = holder.request;
                match &mut holder.signal {
                    ResidentSignalFoldSource::Resident(Signal::AliasMsg {
                        msg,
                        token,
                        message_data,
                        ..
                    }) => {
                        visit(ProcessExecutionRootKind::ResidentSignalFold, msg.word_mut());
                        visited.increment(ProcessExecutionRootKind::ResidentSignalFold);
                        let label_root_index = match token {
                            ResidentInboxMsgToken::Token(token) => {
                                token.metadata.retain_scalar_contract();
                                visit(
                                    ProcessExecutionRootKind::ResidentSignalFold,
                                    &mut token.label,
                                );
                                visited.increment(ProcessExecutionRootKind::ResidentSignalFold);
                                Some(1)
                            }
                            ResidentInboxMsgToken::Undefined
                            | ResidentInboxMsgToken::Nil
                            | ResidentInboxMsgToken::MonitorDown(_) => None,
                        };
                        visit_carrier(crate::InboxLiteralMessageCarrier::FoldedAliasSignal {
                            request,
                            payload_root_index: 0,
                            label_root_index,
                            fragment_span: &mut message_data.fragment_span,
                            fragment_words: &mut message_data.fragment_words,
                            data_mode: message_data.data_mode,
                        });
                    }
                    ResidentSignalFoldSource::Resident(signal) => {
                        signal.visit_execution_roots_mut(|_, slot| {
                            visit(ProcessExecutionRootKind::ResidentSignalFold, slot);
                            visited.increment(ProcessExecutionRootKind::ResidentSignalFold);
                        });
                    }
                    ResidentSignalFoldSource::Staged(_) => {}
                }
            }
            if let Some(slot) = cold
                .selected_mailbox_await
                .as_mut()
                .and_then(SelectedMailboxAwaitState::message_root_mut)
            {
                visit(ProcessExecutionRootKind::ResidentMailboxAwaitMessage, slot);
                visited.increment(ProcessExecutionRootKind::ResidentMailboxAwaitMessage);
            }
            for request in &mut cold.pending_system_gc {
                if let Some(slot) = request.request_id.resident_word_mut() {
                    visit(ProcessExecutionRootKind::PendingSystemGcRequestId, slot);
                    visited.increment(ProcessExecutionRootKind::PendingSystemGcRequestId);
                }
            }
            for request in &mut cold.pending_system_code_checks {
                if let Some(slot) = request.request_id.resident_word_mut() {
                    visit(
                        ProcessExecutionRootKind::PendingSystemCodeCheckRequestId,
                        slot,
                    );
                    visited.increment(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId);
                }
            }
        }
        if let Some(slot) = pending_owner_exit_reason
            .as_deref_mut()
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
            inbox: Some(inbox_authority),
            inbox_visited: true,
        }
    }

    /// Restore a reason withdrawn by the armed scheduler retry claim.
    ///
    /// The claim validates the empty slot before it withdraws either half and
    /// remains the sole owner until this infallible rollback tail runs.
    #[doc(hidden)]
    pub fn restore_claimed_owner_exit_reason(&mut self, reason: ExitReason) {
        self.pending_owner_exit_reason = Some(Box::new(reason));
    }

    /// Whether the purpose-bound pending owner-exit root slot is occupied.
    #[doc(hidden)]
    pub fn has_pending_owner_exit_reason(&self) -> bool {
        self.pending_owner_exit_reason.is_some()
    }

    /// Recover the exact selected owner-exit reason for one bounded retry.
    #[doc(hidden)]
    pub fn take_pending_owner_exit_reason(&mut self) -> ExitReason {
        *self
            .pending_owner_exit_reason
            .take()
            .expect("a pending owner-exit attachment retains its exact reason")
    }

    /// Retire invalidated local token state without erasing a fresh token.
    #[doc(hidden)]
    pub fn retire_stale_seq_trace_state(&mut self) {
        if self
            .flags
            .seq_trace_token
            .as_ref()
            .is_some_and(|token| !token.is_current())
            && let Some(rare) = self.flags.rare_flags.as_deref_mut()
        {
            rare.seq_trace_token = None;
        }
        if let Some(rare) = self.rare.as_deref_mut()
            && rare
                .seq_trace_counter_generation
                .as_ref()
                .is_some_and(|stamp| !stamp.is_current())
        {
            rare.seq_trace_clock = 0;
            rare.seq_trace_lastcnt = 0;
            rare.seq_trace_counter_generation = None;
        }
        self.inbox.clear_stale_seq_trace_tokens();
    }

    /// Clear the active token and both process counters.
    ///
    /// This is the process-local part of VM-wide reset; the table owner
    /// separately scrubs tokens already queued on mailbox entries.
    pub fn reset_seq_trace_state(&mut self) {
        if let Some(rare) = self.flags.rare_flags.as_deref_mut() {
            rare.seq_trace_token = None;
        }
        if let Some(rare) = self.rare.as_deref_mut() {
            rare.seq_trace_clock = 0;
            rare.seq_trace_lastcnt = 0;

            {
                rare.seq_trace_counter_generation = None;
            }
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
        if let Some(claim) = self.arrival_owner.as_mut() {
            claim.seal_admission();
        }
        self.status = ProcessStatus::Exiting(reason);
    }

    /// Complete process exit, preserving the admission-closed invariant.
    pub fn transition_to_exited(&mut self) {
        if let Some(claim) = self.arrival_owner.as_mut() {
            claim.seal_admission();
        }
        self.status = ProcessStatus::Exited;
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

    /// Take the exact unresolved I/O reply cell when its device monitor goes
    /// down.
    ///
    /// The scheduler must build `{error, terminated}` through the current
    /// process heap and place the resulting [`DetachedTerm`] in this cell. The
    /// process layer cannot manufacture that resident result without the
    /// scheduler's exact heap scope.
    #[doc(hidden)]
    pub(crate) fn take_io_reply_waiter_for_resident_down(
        &mut self,
        monitor_ref: &DreamRef,
    ) -> Option<IoReplyCell> {
        self.rare_opt_mut()
            .and_then(|rare| rare.io_reply_waiters.remove(monitor_ref))
    }

    /// Allocate a new process under the owning scheduler's term domain.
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

    /// Allocate a process using VM defaults and the owning scheduler's term
    /// domain.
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
        term_domain_lease: Option<&SchedulerTermLease>,
    ) -> Result<ProcessAdmission, RegionSetOwnerBuildRejection> {
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Processes, || {
            pid.local_parts(&identity_domain)
                .expect("a resident process pid belongs to its supplied VM domain");

            if !term_domain_lease
                .expect("migration process construction carries its scheduler lease")
                .belongs_to_vm(&identity_domain)
            {
                return Err(RegionSetOwnerBuildRejection::VmDomainMismatch);
            }
            let pending_work_limits =
                (!opts.pending_work_limits.is_empty()).then_some(opts.pending_work_limits);
            let message_queue_data_off_heap = opts.message_queue_data_off_heap.unwrap_or(false);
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

            let mut heap = ProcessHeap::with_capacity_and_min_bin_vheap_size_in_term_domain(
                term_domain_lease
                    .expect("migration process construction carries its scheduler lease"),
                initial_heap,
                requested_min_bin_vheap_size,
                defaults.min_bin_vheap_size,
            )?;
            if let Some(fsa) = effective_fsa {
                heap.set_max_minor_gcs(fsa.min(u16::MAX as u32) as u16);
            }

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
                identity_domain,
                parent: None,
                scheduler_binding: opts.scheduler_binding,

                inbox: Inbox::new(),

                arrival_owner: None,
                generation_claim: None,
                mailbox_mode: ProcessMailboxMode::Private(u8::from(message_queue_data_off_heap)),
                unlink_id_counter: AtomicU64::new(1),
                flags: {
                    let mut flags = ProcessFlags {
                        priority: opts.priority.unwrap_or(ProcessPriority::Normal),
                        // Per-spawn async_dist: OTP's `SPO_ASYNC_DIST` spawn flag. The
                        // VM-wide default is `false` (`+pad false`), so an absent opt
                        // leaves the child unflagged.
                        async_dist: opts.async_dist.unwrap_or(false),
                        ..Default::default()
                    };
                    // Per-spawn max_heap_size takes precedence; otherwise fall back
                    // to the VM-wide default written by
                    // `erlang:system_flag(max_heap_size, V)`. A `0` VM-wide default
                    // means "no limit" -> `None`, matching OTP's `H_MAX_SIZE`
                    // applied to newly spawned processes (`erl_process.c` spawn init).
                    let max_heap_size = opts.max_heap_size.or_else(|| {
                        (defaults.max_heap_size != 0).then_some(defaults.max_heap_size)
                    });
                    // kill/error_logger flags: per-spawn opt wins, else the VM-wide
                    // default (which itself defaults to true, so behaviour is
                    // unchanged unless system_flag(max_heap_size, #{...}) altered it).
                    let max_heap_size_kill = opts
                        .max_heap_size_kill
                        .unwrap_or(defaults.max_heap_size_kill);
                    let max_heap_size_error_logger = opts
                        .max_heap_size_error_logger
                        .unwrap_or(defaults.max_heap_size_error_logger);
                    let max_heap_size_include_shared_binaries = opts
                        .max_heap_size_include_shared_binaries
                        .unwrap_or(defaults.max_heap_size_include_shared_binaries);
                    if initial_heap != dreamvm_gc::INITIAL_HEAP_SIZE
                        || effective_fsa.is_some()
                        || max_heap_size.is_some()
                        || !max_heap_size_kill
                        || !max_heap_size_error_logger
                        || max_heap_size_include_shared_binaries
                    {
                        flags.min_heap_size = initial_heap;
                        flags.fullsweep_after = effective_fsa;
                        flags.max_heap_size = max_heap_size;
                        flags.max_heap_size_kill = max_heap_size_kill;
                        flags.max_heap_size_error_logger = max_heap_size_error_logger;
                        flags.max_heap_size_include_shared_binaries =
                            max_heap_size_include_shared_binaries;
                    }
                    flags
                },
                status: ProcessStatus::Created,
                spawn_intent: None,
                receive_timer: None,
                receive_timeout_ip: None,
                receive_timed_out: None,
                pinned_code_gen: None,
                group_leader: None,
                pending_trap: None,

                pending_owner_exit_reason: None,
                trap_wants_mailbox: false,
                busy_port_wait: None,
                synchronous_port_call: false,

                initial_call: None,
                reductions: 0,
                // An unconstrained process policy is the common case and keeps the
                // cold cluster unmaterialised. Only an explicit finite constraint
                // pays for the box.
                rare,
            };

            Ok(ProcessAdmission { process, heap })
        })
    }

    pub(crate) fn belongs_to_timer_cancellation_domain(&self, domain: &VmIdentityDomain) -> bool {
        self.identity_domain.same_vm(domain)
    }

    pub(crate) fn armed_owner_transfer_timer_refs(&self) -> [Option<DreamRef>; 3] {
        [
            self.receive_timer.clone(),
            self.fiber_wake_timer().cloned(),
            self.rare_opt()
                .and_then(|rare| rare.selected_mailbox_await.as_ref())
                .and_then(|state| state.common().timeout_ref.clone()),
        ]
    }

    pub(crate) fn take_prepared_timer_cancellations_for_close(
        &mut self,
    ) -> Option<Box<[Option<crate::table::PreparedResidentTimerCancellation>; 3]>> {
        self.rare_opt_mut()?.timer_cancellations.take()
    }

    pub(crate) fn has_prepared_timer_cancellation(&self, timer_ref: &DreamRef) -> bool {
        self.rare_opt()
            .and_then(|rare| rare.timer_cancellations.as_ref())
            .is_some_and(|entries| {
                entries
                    .iter()
                    .flatten()
                    .any(|entry| entry.timer_ref == *timer_ref)
            })
    }

    pub(crate) fn install_prepared_timer_cancellations(
        &mut self,
        refs: [Option<DreamRef>; 3],
        additions: [Option<crate::table::PreparedResidentTimerCancellation>; 3],
    ) -> Result<(), ()> {
        if self.armed_owner_transfer_timer_refs() != refs {
            return Err(());
        }
        let prepared_rare = if self.rare.is_none() {
            Some(ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?)
        } else {
            None
        };
        let prepared_cohort =
            if self
                .rare_opt()
                .is_none_or(|rare| rare.timer_cancellations.is_none())
            {
                let mut storage = Vec::new();
                storage.try_reserve_exact(3).map_err(|_| ())?;
                storage.resize_with(3, || None);
                Some(storage.into_boxed_slice().try_into().unwrap_or_else(|_| {
                    unreachable!("one bounded cancellation cohort fills its box")
                }))
            } else {
                None
            };
        if let Some(rare) = prepared_rare {
            self.rare = Some(rare);
        }
        let rare = self
            .rare_opt_mut()
            .expect("complete cancellation preadmission retained cold state");
        if let Some(cohort) = prepared_cohort {
            rare.timer_cancellations = Some(cohort);
        }
        let entries = rare
            .timer_cancellations
            .as_mut()
            .expect("complete cancellation preadmission retained its cohort");
        for entry in entries.iter_mut() {
            if entry.as_ref().is_some_and(|entry| {
                !refs
                    .iter()
                    .flatten()
                    .any(|reference| *reference == entry.timer_ref)
            }) {
                drop(entry.take());
            }
        }
        for addition in additions.into_iter().flatten() {
            let seat = entries
                .iter_mut()
                .find(|entry| entry.is_none())
                .expect("three distinct armed refs fit their original bounded cohort");
            *seat = Some(addition);
        }
        Ok(())
    }

    /// Consume one original preadmitted cancellation, retaining alive-wheel refusal.
    ///
    /// `None` means no moved-owner custody. A successful inner `Some(home)`
    /// requires a wake of that original wheel; inner `None` proves wheel teardown.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn commit_prepared_timer_cancellation(
        &mut self,
        timer_ref: &DreamRef,
    ) -> Option<Result<Option<usize>, ()>> {
        let entries = self.rare_opt_mut()?.timer_cancellations.as_mut()?;
        let index = entries.iter().position(|entry| {
            entry
                .as_ref()
                .is_some_and(|entry| entry.timer_ref == *timer_ref)
        })?;
        let mut entry = entries[index]
            .take()
            .expect("the exact original cancellation retains its entry");
        match entry.commit() {
            Ok(posted) => Some(Ok(posted.then_some(entry.home))),
            Err(()) => {
                entries[index] = Some(entry);
                Some(Err(()))
            }
        }
    }

    /// Materialise the cold-state cluster on first access and return a mutable
    /// reference to it.
    ///
    /// This is the one accessor writers reach the rare fields through
    /// (`suspenders` / `suspending` / `suspending_remote` / `dist_busy_ports` /
    /// `links_unlinking` / `io_opts` / `io_reply_waiters`
    /// / `introspect_reply_waiters` / `pending_purge_scan` / `last_calls` /
    /// `last_calls`). The box is allocated once per process lifetime, paid only
    /// by a process that actually uses a rare feature; readers on a hot path
    /// that only need to check emptiness use [`Process::rare_opt`] instead so a
    /// never-touched process pays nothing.
    #[inline]
    ///
    /// # Panics
    ///
    /// Panics if allocating the cold process state fails.
    pub fn rare_mut(&mut self) -> &mut ProcessRareState {
        let identity_domain = &self.identity_domain;

        {
            self.rare.get_or_insert_with(|| {
                ProcessRareStateBox::try_new(identity_domain.clone())
                    .unwrap_or_else(|_| panic!("selected cold process state allocation failed"))
            })
        }
    }

    /// Add raw units committed by one OTP-backed selected signal invocation.
    ///
    /// A zero-cost DREAM control never materializes cold state. Retries retain
    /// this aggregate until the scheduler reaches the original invocation's
    /// drained, yielded, or terminal boundary.
    #[doc(hidden)]
    pub fn add_signal_count_units(&mut self, units: u64) {
        if units != 0 {
            let rare = self
                .rare_opt_mut()
                .expect("OTP signal-count storage was admitted before its effect");
            rare.signal_count_units = rare.signal_count_units.saturating_add(units);
        }
    }

    /// Bind an open BEAM Task's original allowance to the existing cold
    /// receipt. Reentry after physical Service refusal retains its first
    /// limit and committed raw count. A process without counted signal work
    /// never allocates cold state to begin an invocation.
    #[doc(hidden)]
    pub fn begin_signal_invocation(&mut self, limit: Option<SignalInvocationLimit>) {
        let (Some(limit), Some(rare)) = (limit, self.rare_opt_mut()) else {
            return;
        };
        let extension = rare.signal_adjustment_raw_units;
        rare.signal_invocation.get_or_insert_with(|| {
            let mut budget = SignalInvocationBudget::new(limit);
            budget.current_raw_limit = budget.current_raw_limit.saturating_add(extension);
            budget.absolute_raw_limit = budget.absolute_raw_limit.max(budget.current_raw_limit);
            budget
        });
    }

    /// The adjustment handler's committed raw work stretches the same outer
    /// invocation limit. It does not create a second count receipt.
    fn extend_signal_adjustment_limit(&mut self, units: u64) {
        let Some(rare) = self.rare_opt_mut() else {
            return;
        };
        rare.signal_adjustment_raw_units = rare.signal_adjustment_raw_units.saturating_add(units);
        if let Some(budget) = rare.signal_invocation.as_mut() {
            budget.current_raw_limit = budget.current_raw_limit.saturating_add(units);
            budget.absolute_raw_limit = budget.absolute_raw_limit.max(budget.current_raw_limit);
        }
    }

    /// Check the OTP post-signal `cnt > limit` boundary. A receive helper may
    /// stretch by one hundred reductions only while its save position has no
    /// inspectable message and another signal can make one available.
    #[doc(hidden)]
    pub fn signal_invocation_yield(
        &mut self,
        more_signals: bool,
        receive_save_has_message: bool,
    ) -> bool {
        let Some(rare) = self.rare_opt_mut() else {
            return false;
        };
        let cold = &mut *rare.cold;
        let Some(budget) = cold.signal_invocation.as_mut() else {
            return false;
        };
        if cold.signal_count_units == 0 {
            return false;
        }
        if budget.slice_yield {
            return true;
        }
        if matches!(
            cold.pending_internal_system_tasks.first(),
            Some(PendingInternalSystemTask::LiteralRelease(request))
                if request.unread_gc_need.is_none()
        ) {
            // The original CLA signal still occupies its inbox seat. A
            // physical refusal inside that handler is not an outer budget
            // boundary; only its own committed slice can yield.
            return false;
        }
        if !more_signals {
            return false;
        }
        if cold.signal_count_units <= budget.current_raw_limit {
            return false;
        }
        if budget.receive_fetch
            && !receive_save_has_message
            && budget.current_raw_limit < budget.absolute_raw_limit
        {
            budget.current_raw_limit = budget
                .current_raw_limit
                .saturating_add(400)
                .min(budget.absolute_raw_limit);
            return false;
        }
        true
    }

    /// Admit cold signal-count storage before the selected signal is removed
    /// or its target effect commits.
    #[doc(hidden)]
    pub fn try_prepare_signal_count_units(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        if self.rare.is_none() {
            self.rare = Some(ProcessRareStateBox::try_new(self.identity_domain.clone())?);
        }
        Ok(())
    }

    /// Reserve the existing pending-task destination before removing its
    /// queued OTP system-task signal.
    #[doc(hidden)]
    pub fn try_reserve_selected_taskless_system_task(
        &mut self,
        kind: &crate::SystemTaskKind,
    ) -> Result<(), std::collections::TryReserveError> {
        self.try_prepare_signal_count_units()?;
        let rare = self
            .rare_opt_mut()
            .expect("system-task admission prepared the cold process state");
        match kind {
            crate::SystemTaskKind::GarbageCollect { .. } => rare.pending_system_gc.try_reserve(1),
            crate::SystemTaskKind::CheckProcessCode { .. } => {
                rare.pending_system_code_checks.try_reserve(1)
            }
        }
    }

    /// Whether accepted signal work still needs its original fold receipt.
    #[doc(hidden)]
    pub fn has_unsettled_signal_count_units(&self) -> bool {
        self.rare_opt()
            .is_some_and(|rare| rare.signal_count_units != 0)
    }

    /// Consume the committed raw units at one actual signal-fold boundary and
    /// apply OTP's single outer `/ 4 + 1` fold conversion.
    #[doc(hidden)]
    pub fn take_signal_count_reductions(&mut self) -> Option<SignalInvocationCharge> {
        let rare = self.rare_opt_mut()?;
        let raw_units = std::mem::take(&mut rare.signal_count_units);
        rare.signal_adjustment_raw_units = 0;
        rare.signal_invocation = None;
        if raw_units == 0 {
            return None;
        }
        let visible_reductions = u32::try_from(raw_units / 4 + 1).unwrap_or(u32::MAX);
        Some(SignalInvocationCharge { visible_reductions })
    }

    #[doc(hidden)]
    pub fn prepare_selected_message_trace_roots(
        &mut self,
        kind: crate::selected_message_trace_roots::SelectedMessageTraceKind,
        argument_count: usize,
        nil: ExecutionWord,
    ) -> Result<
        crate::selected_message_trace_roots::SelectedMessageTraceRootRequest,
        dreamvm_error::YieldingResumeFailure,
    > {
        if self.rare.is_none() {
            self.rare = Some(
                ProcessRareStateBox::try_new(self.identity_domain.clone())
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?,
            );
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("the original process cold holder is admitted");
        if rare.selected_message_trace_roots.is_none() {
            rare.selected_message_trace_roots = Some(
                crate::selected_message_trace_roots::SelectedMessageTraceRootBanksOwner::prepare(
                    self.pid.clone(),
                )
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?,
            );
        }
        rare.selected_message_trace_roots
            .as_mut()
            .expect("message bank storage was admitted")
            .prepare_primitive(kind, argument_count, nil)
    }

    #[doc(hidden)]
    pub fn selected_message_trace_roots_mut(
        &mut self,
        request: &crate::selected_message_trace_roots::SelectedMessageTraceRootRequest,
    ) -> Result<
        &mut crate::selected_message_trace_roots::SelectedMessageTraceRoots,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.rare
            .as_deref_mut()
            .and_then(|rare| rare.selected_message_trace_roots.as_mut())
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots_mut(request)
    }

    #[doc(hidden)]
    pub fn finish_selected_message_trace_roots(
        &mut self,
        request: &crate::selected_message_trace_roots::SelectedMessageTraceRootRequest,
    ) -> Result<
        crate::selected_message_trace_roots::SelectedMessageTraceRoots,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.rare
            .as_deref_mut()
            .and_then(|rare| rare.selected_message_trace_roots.as_mut())
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .finish_primitive(request)
    }

    /// Publish the original prepared trace result and aggregate under this
    /// exact live process owner. The callback is infallible and allocates no
    /// storage; its result is already admitted by the original caller.
    #[doc(hidden)]
    pub fn with_selected_tracee_aggregate<R>(
        &mut self,
        flags: u32,
        publish_prepared_result: impl FnOnce() -> R,
    ) -> Option<(u32, R)> {
        if !matches!(
            self.status,
            ProcessStatus::Created
                | ProcessStatus::Runnable
                | ProcessStatus::Running
                | ProcessStatus::Waiting
                | ProcessStatus::TrapWaiting
                | ProcessStatus::Hibernated
                | ProcessStatus::Suspended
        ) {
            return None;
        }
        let previous = self.flags.trace_flags;
        let result = publish_prepared_result();
        self.flags.trace_flags = flags;
        Some((previous, result))
    }

    /// Reserve the cold holder before an ordinary message becomes visible.
    ///
    /// Publication then moves a frozen route snapshot into this slot without
    /// allocating. A rejected reservation leaves the inbound source intact.
    #[doc(hidden)]
    pub fn prepare_selected_receive_trace_holder(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        if self.rare.is_none() {
            self.rare = Some(ProcessRareStateBox::try_new(self.identity_domain.clone())?);
        }
        Ok(())
    }

    /// Publish the exact receiver trace holder after inbox visibility.
    #[doc(hidden)]
    pub fn install_selected_receive_trace_holder(&mut self, holder: SelectedPendingReceiveTrace) {
        let rare = self
            .rare_opt_mut()
            .expect("the receive trace cold holder was reserved before publication");
        assert!(
            rare.selected_receive_trace.replace(holder).is_none(),
            "one receiver cannot advance to another arrival with a pending trace"
        );
    }

    /// Observe whether an earlier visible arrival still owns trace work.
    #[doc(hidden)]
    pub fn has_selected_receive_trace_holder(&self) -> bool {
        self.rare_opt()
            .is_some_and(|rare| rare.selected_receive_trace.is_some())
    }

    /// Borrow the source-free route and progress state of the visible event.
    #[doc(hidden)]
    pub fn selected_receive_trace_holder(&self) -> Option<&SelectedPendingReceiveTrace> {
        self.rare_opt()?.selected_receive_trace.as_ref()
    }

    /// Lend the holder's exact resident message through the receiver owner.
    ///
    /// The bookmark is checked against the inbox entry before its word enters
    /// the lexical term view. Neither the word nor the view can outlive this
    /// callback; the mailbox continues to root the message across retries.
    #[doc(hidden)]
    pub fn with_selected_receive_trace_message<R>(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        read: impl for<'view> FnOnce(&SelectedPendingReceiveTrace, RegionSetTermRef<'view>) -> R,
    ) -> Result<Option<R>, RegionSetTermRefRejection> {
        let Some(holder) = self
            .rare_opt()
            .and_then(|rare| rare.selected_receive_trace.as_ref())
        else {
            return Ok(None);
        };
        let result = self
            .inbox
            .with_selected_bookmarked_message(holder.bookmark, |word| {
                scope.with_term_ref(word, |message| read(holder, message))
            })
            .expect("a pending receive trace retains its exact published mailbox entry");
        result.map(Some)
    }

    /// Copy the exact visible message into an immutable trace source.
    ///
    /// The inbox retains its bookmarked root on every refusal. The scheduler
    /// can retry this operation before it admits another arrival or lets the
    /// receiver execute, without replaying the message publication.
    #[doc(hidden)]
    pub fn detach_selected_receive_trace_message(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<Option<OwnedTerm>, dreamvm_gc::ProcessOwnedTermDetachFailure> {
        let Some(holder) = self
            .rare_opt()
            .and_then(|rare| rare.selected_receive_trace.as_ref())
        else {
            return Ok(None);
        };
        self.inbox
            .with_selected_bookmarked_message(holder.bookmark, |word| {
                scope.detach_owned_term(lease, word, retirement)
            })
            .expect("a pending receive trace retains its exact published mailbox entry")
            .result
            .map(Some)
    }

    /// Take the process-owned holder for one bounded scheduler service step.
    #[doc(hidden)]
    pub fn take_selected_receive_trace_holder(&mut self) -> Option<SelectedPendingReceiveTrace> {
        self.rare_opt_mut()?.selected_receive_trace.take()
    }

    /// Restore the same event when destination admission or evaluation yields.
    #[doc(hidden)]
    pub fn restore_selected_receive_trace_holder(&mut self, holder: SelectedPendingReceiveTrace) {
        self.install_selected_receive_trace_holder(holder);
    }

    /// Preallocate and freeze one selected native mailbox-await state without
    /// changing this process.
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
            match crate::resident_ops::PreparedReceiveRareState::try_new(
                self.identity_domain.clone(),
            ) {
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
                .into_original()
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
    #[must_use]
    #[doc(hidden)]
    pub fn selected_mailbox_await_status(
        &self,
    ) -> Option<(core::num::NonZeroU64, SelectedMailboxAwaitPhase)> {
        self.rare_opt()
            .and_then(|rare| rare.selected_mailbox_await.as_ref())
            .map(|state| (state.common().generation, state.phase()))
    }

    /// Retain an observable exit selection while owner signal folding retries.
    /// Already selected message or terminal work keeps its original receipt.
    #[doc(hidden)]
    pub fn select_mailbox_await_interruption(&mut self) {
        let Some(rare) = self.rare_opt_mut() else {
            return;
        };
        let Some(state) = rare.selected_mailbox_await.take() else {
            return;
        };
        rare.selected_mailbox_await = Some(match state {
            SelectedMailboxAwaitState::Scanning { common, recipe, .. } => {
                SelectedMailboxAwaitState::Interrupted { common, recipe }
            }
            state => state,
        });
    }

    /// Clone the two watched reference identities and timeout state for one
    /// exact scanning generation. The process remains their sole lifecycle
    /// owner; this snapshot carries no cleanup or mailbox authority.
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

    /// Project the exact scanning holder only for immutable classification.
    /// The caller ends these loans before advancing or claiming a candidate.
    pub(crate) fn selected_mailbox_await_scan_view(
        &self,
        generation: core::num::NonZeroU64,
    ) -> Option<([&DreamRef; 2], bool)> {
        let SelectedMailboxAwaitState::Scanning { common, .. } =
            self.rare_opt()?.selected_mailbox_await.as_ref()?
        else {
            return None;
        };
        (common.generation == generation)
            .then_some(([&common.reply_alias, &common.monitor], common.timed_out))
    }

    /// Return the original generation for one still-unsettled exact deadline.
    ///
    /// This immutable observation carries no timer, recipe or cleanup owner.
    /// A stale reference, already observed timeout or non-scanning holder
    /// yields no generation; later admission and the timeout write remain
    /// independently generation-qualified.
    #[must_use]
    #[doc(hidden)]
    pub fn selected_mailbox_await_timeout_generation(
        &self,
        timer_ref: &DreamRef,
    ) -> Option<core::num::NonZeroU64> {
        let SelectedMailboxAwaitState::Scanning { common, .. } =
            self.rare_opt()?.selected_mailbox_await.as_ref()?
        else {
            return None;
        };
        (!common.timed_out && common.timeout_ref.as_ref() == Some(timer_ref))
            .then_some(common.generation)
    }

    /// Clone rootless cleanup identities for exact terminal preflight.
    ///
    /// The snapshot cannot remove an alias, monitor, timer, or mailbox entry.
    /// Final commit still consumes the process-owned authoritative identities.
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
                SelectedMailboxAwaitState::Interrupted { common, recipe },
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

    /// Freeze the original mailbox-await candidate and cancellation before
    /// receive tracing, alias withdrawal, or timer/relationship mutation.
    pub(crate) fn prepare_selected_mailbox_await_monitor_flush(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Result<(PreparedDeferredMonitorFlush, DeferredMonitorFlushRetirement), ()> {
        let state = self
            .rare_opt()
            .and_then(|rare| rare.selected_mailbox_await.as_ref())
            .ok_or(())?;
        let SelectedMailboxAwaitState::SelectingTerminal { common, source } = state else {
            return Err(());
        };
        if common.generation != generation {
            return Err(());
        }
        let receive = match source {
            SelectedMailboxAwaitSource::Message(message) => Some(
                self.inbox
                    .monitor_flush_mailbox_await_receive(
                        &message.removal.as_ref().ok_or(())?.candidate,
                    )
                    .map_err(|_| ())?,
            ),
            SelectedMailboxAwaitSource::Rootless => None,
        };
        let reference = common.monitor.clone();
        self.prepare_deferred_monitor_flushes_with_receive(
            std::slice::from_ref(&reference),
            receive,
        )
    }

    pub(crate) fn commit_selected_mailbox_await_terminal(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Option<(
        SelectedMailboxAwaitCleanup,
        Option<(ResidentInboxMsgToken, bool)>,
    )> {
        self.commit_selected_mailbox_await_terminal_with_flush(generation, None)
    }

    pub(crate) fn commit_selected_mailbox_await_terminal_with_flush(
        &mut self,
        generation: core::num::NonZeroU64,
        flush: Option<(
            PreparedDeferredMonitorFlush,
            &mut DeferredMonitorFlushRetirement,
        )>,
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
        let flushed_token = flush.map(|(prepared, retirement)| {
            self.commit_deferred_monitor_flush_with_receive(prepared, retirement)
        });
        let token = match &mut source {
            SelectedMailboxAwaitSource::Message(message) => {
                let removal = message
                    .removal
                    .take()
                    .expect("one selected mailbox terminal removes its message once");
                Some((
                    match flushed_token {
                        Some(token) => {
                            token.expect("the fused terminal retains its original await candidate")
                        }
                        None => self
                            .inbox
                            .commit_resident_mailbox_await_candidate(removal.candidate),
                    },
                    removal.live_token,
                ))
            }
            SelectedMailboxAwaitSource::Rootless => {
                assert!(
                    flushed_token.flatten().is_none(),
                    "a rootless await has no message removal"
                );
                None
            }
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
    #[doc(hidden)]
    pub fn take_selected_mailbox_await_cleanup(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Option<SelectedMailboxAwaitCleanup> {
        let rare = self.rare_opt_mut()?;
        let state = rare.selected_mailbox_await.as_ref()?;
        if state.common().generation != generation || state.message_root_count() != 0 {
            return None;
        }
        rare.selected_mailbox_await
            .take()
            .map(SelectedMailboxAwaitState::into_cleanup)
    }

    /// Reserve one selected distributed-spawn reply-state entry without a
    /// panic-on-allocation cold-state fallback.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
    pub fn try_prepare_selected_save_calls(&mut self) -> Result<(), ()> {
        if self.rare.is_none() {
            let rare =
                ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?;
            self.rare = Some(rare);
        }
        Ok(())
    }

    /// Reserve one custom selected monitor tag before publishing its origin.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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
    #[doc(hidden)]
    #[must_use]
    pub fn selected_port_monitor_origin(&self, monitor_ref: &DreamRef) -> Option<PortMonitorOut> {
        self.rare_opt()?.port_monitors_out.get(monitor_ref).cloned()
    }

    /// Withdraw the exact process-owned half of one selected port monitor.
    ///
    /// The caller prepares every target removal and optional DOWN sweep before
    /// this allocation-free commit. A foreign or absent reference is a no-op.
    #[doc(hidden)]
    pub fn take_selected_port_monitor_origin(
        &mut self,
        monitor_ref: &DreamRef,
    ) -> Option<PortMonitorOut> {
        self.rare_opt_mut()?.port_monitors_out.remove(monitor_ref)
    }

    /// Remove the complete target half of one incoming process monitor.
    pub fn remove_incoming_monitor(&mut self, monitor_ref: &DreamRef) -> bool {
        let Some(rare) = self.rare_opt_mut() else {
            return false;
        };
        let removed_process_monitor = rare.monitors_in.remove(monitor_ref).is_some();
        let removed_name_monitor = rare.name_monitors_in.remove(monitor_ref).is_some();
        removed_process_monitor || removed_name_monitor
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
    /// [`Inbox::message_len`] counts resident Inbox messages, including those
    /// not yet visible to a BEAM receive. A running process's `process_info`
    /// mailbox view reports only messages currently visible to that process.
    ///
    /// # Panics
    ///
    /// Panics if the resident and accepted-arrival message counts overflow.
    pub fn pending_message_len(&self) -> usize {
        let resident = self.inbox.pending_message_len();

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
    ///
    /// # Panics
    ///
    /// Panics if the resident and accepted-arrival signal counts overflow.
    pub fn pending_signal_len(&self) -> usize {
        let resident = self.inbox.pending_signal_len();

        resident
            .checked_add(
                self.arrival_owner
                    .as_ref()
                    .map_or(0, crate::ArrivalOwnerClaim::pending_signal_len),
            )
            .expect("resident and accepted arrival signal counts fit usize")
    }

    /// Install one selected deferred builder only after its exact placeholder
    /// and cold-map seats are available.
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
        let replaced = rare
            .deferred_message_builders
            .insert(id, DeferredMessageEntry::new(builder));
        assert!(replaced.is_none(), "live deferred-message ids never repeat");
        self.push_signal(Signal::DeferredMessage {
            id,
            publication: None,
        });
        Ok(())
    }

    /// Prepare one immutable selected slice and report this builder's root
    /// offset inside the complete deferred-message category.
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

    /// Withdraw only a source-free owned-input builder for one lexical build.
    /// Its original object returns on refusal or leaves through postlease retirement.
    #[doc(hidden)]
    pub fn take_owned_deferred_message_builder(&mut self, id: u64) -> Option<DeferredMessageEntry> {
        let builders = &mut self.rare.as_deref_mut()?.deferred_message_builders;
        let builder = builders.get(&id)?;
        if builder.owned_inputs().is_none() || builder.term_root_count() != 0 {
            return None;
        }
        builders.remove(&id)
    }

    /// Restore the exact original input without allocating or repeating preparation.
    #[doc(hidden)]
    pub fn restore_owned_deferred_message_builder(
        &mut self,
        id: u64,
        builder: DeferredMessageEntry,
    ) {
        assert!(
            self.rare_mut()
                .deferred_message_builders
                .insert(id, builder)
                .is_none()
        );
    }

    /// Publish one committed yielded slice into its private partial-root slot.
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
        let mut built = built;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(slot);
        builder.commit_selected_yield();
        drop(literal_area_admissions);
        self.reductions = self.reductions.saturating_add(u64::from(reductions));
    }

    /// Complete one selected deferred publication after the inbox atomically
    /// replaced its retained placeholder.
    #[doc(hidden)]
    pub fn finish_selected_deferred_message_builder(
        &mut self,
        id: u64,
        reductions: u32,
    ) -> DeferredMessageEntry {
        let removed = self
            .rare_opt_mut()
            .and_then(|rare| rare.deferred_message_builders.remove(&id));
        assert!(
            removed.is_some(),
            "completion retires its exact deferred builder"
        );
        self.reductions = self.reductions.saturating_add(u64::from(reductions));
        removed.expect("a completed deferred builder retains its original source")
    }

    /// Hand the already frozen ordered event to the original trace holder
    /// only after its exact deferred message acquires a final bookmark.
    #[doc(hidden)]
    pub fn complete_deferred_message_trace(
        &mut self,
        entry: &mut DeferredMessageEntry,
        bookmark: Option<SelectedInboxMessageBookmark>,
    ) {
        if let Some(trace) = entry.receive_trace.take() {
            self.install_selected_receive_trace_holder(SelectedPendingReceiveTrace {
                bookmark: bookmark.expect("a frozen signal event retains its original publication"),
                from: trace.from,
                routes: trace.routes,
                message_source: None,
                batch_prepared: false,
            });
        }
    }

    /// Whether this process owns unfinished mailbox construction.
    pub fn has_deferred_message_builders(&self) -> bool {
        self.rare_opt()
            .is_some_and(|rare| !rare.deferred_message_builders.is_empty())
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
    #[must_use]
    #[doc(hidden)]
    pub fn pending_selected_introspect_observed_status(&self) -> Option<ProcessStatus> {
        self.rare_opt()
            .and_then(|rare| rare.pending_introspect.first())
            .and_then(|request| request.observed_status.clone())
    }

    /// Whether the next drainable ordinary signal is process introspection.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_introspect_request(&self, encode_fenced: bool) -> bool {
        self.inbox
            .next_signal_is_selected_introspect_request(encode_fenced)
    }

    /// Whether the next drainable signal is an internal canonical system task.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_internal_system_task(&self, encode_fenced: bool) -> bool {
        self.inbox
            .next_signal_is_selected_internal_system_task(encode_fenced)
    }

    /// Whether the ordered queue-mode conversion marker can start or resume.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_message_queue_conversion(&self, encode_fenced: bool) -> bool {
        self.inbox
            .next_signal_is_selected_message_queue_conversion(encode_fenced)
    }

    /// Describe the target storage needed by the next selected monitor signal.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_selected_monitor_has_registered_name(
        &self,
        encode_fenced: bool,
    ) -> Option<bool> {
        self.inbox
            .next_signal_selected_monitor_has_registered_name(encode_fenced)
    }

    /// Fold one selected scalar monitor front under its original control fetch.
    /// Capacity and count admission precede removal from the exact FIFO slot.
    ///
    /// # Errors
    /// Returns refusal without consuming the signal when admission fails.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn try_fold_selected_scalar_relationship(
        &mut self,
        encode_fenced: bool,
    ) -> Result<bool, ()> {
        if let Some(named) = self
            .inbox
            .next_signal_selected_monitor_has_registered_name(encode_fenced)
        {
            self.try_reserve_selected_process_monitor_target(named)
                .map_err(|_| ())?;
        } else if !self.inbox.next_signal_is_selected_demonitor(encode_fenced) {
            return Ok(false);
        }
        self.try_prepare_signal_count_units().map_err(|_| ())?;
        let signal = self
            .next_signal(encode_fenced)
            .expect("the admitted scalar front remains selected");
        let outer = signal.otp_selected_outer_count_units();
        match signal {
            Signal::Monitor {
                ref_id,
                by,
                registered_name,
            } => {
                self.record_incoming_monitor(ref_id, by, registered_name);
                self.add_signal_count_units(outer + 2);
            }
            Signal::Demonitor { ref_id } => {
                let removed = self.remove_incoming_monitor(&ref_id);
                self.add_signal_count_units(outer + 1 + u64::from(removed));
            }
            _ => unreachable!("the scalar front cannot change during its exclusive fold"),
        }
        Ok(true)
    }

    /// Read the exact selected link and in-flight unlink state without
    /// materializing cold process storage.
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
    #[doc(hidden)]
    pub fn commit_selected_process_link(&mut self, target: Pid) {
        let rare = self.rare_mut();
        rare.links.insert(target.clone());
        rare.links_unlinking.remove(&target);
    }

    /// Reserve the cold caller option without publishing a Port relationship.
    #[doc(hidden)]
    pub fn try_reserve_selected_port_link_priority(
        &mut self,
        port: &DreamPort,
        priority: bool,
    ) -> Result<(), std::collections::TryReserveError> {
        if !priority || self.selected_port_link_priority(port) {
            return Ok(());
        }
        let rare_was_absent = self.rare.is_none();
        if rare_was_absent {
            self.rare = Some(ProcessRareStateBox::try_new(self.identity_domain.clone())?);
        }
        let result = self
            .rare
            .as_deref_mut()
            .expect("reserved cold state")
            .priority_port_links
            .try_reserve(1);
        if result.is_err() && rare_was_absent {
            self.rare = None;
        }
        result
    }

    /// Author one reserved caller option, or reset it for plain link/unlink.
    #[doc(hidden)]
    pub fn commit_selected_port_link_priority(&mut self, port: DreamPort, priority: bool) {
        if priority {
            self.rare_opt_mut()
                .expect("reserved priority Port storage")
                .priority_port_links
                .insert(port);
        } else if let Some(rare) = self.rare_opt_mut() {
            rare.priority_port_links.remove(&port);
        }
    }

    /// Observe the original caller's option without opening cold storage.
    #[doc(hidden)]
    pub fn selected_port_link_priority(&self, port: &DreamPort) -> bool {
        self.rare_opt()
            .is_some_and(|rare| rare.priority_port_links.contains(port))
    }

    /// Reserve an ordinary link and its optional caller-owned priority overlay.
    /// Capacity changes alone do not establish or change a relationship.
    #[doc(hidden)]
    pub fn try_reserve_selected_process_link_options(
        &mut self,
        priority: bool,
    ) -> Result<(), std::collections::TryReserveError> {
        self.try_reserve_selected_process_link()?;
        if priority {
            self.rare_mut().priority_links.try_reserve(1)?;
        }
        Ok(())
    }

    /// Publish a reserved link, cancelling any earlier unlink correlation.
    /// Plain linking removes an earlier priority overlay, as OTP does.
    #[doc(hidden)]
    pub fn commit_selected_process_link_options(&mut self, target: Pid, priority: bool) {
        self.commit_selected_process_link(target.clone());
        if priority {
            self.rare_mut().priority_links.insert(target);
        } else {
            self.rare_mut().priority_links.remove(&target);
        }
    }

    /// Admit only the seats a lexical link can add for its exact peer.
    #[doc(hidden)]
    pub fn try_reserve_selected_process_link_change(
        &mut self,
        target: &Pid,
        priority: bool,
    ) -> Result<(), std::collections::TryReserveError> {
        if !self.selected_process_link_state(target).0 {
            return self.try_reserve_selected_process_link_options(priority);
        }
        if priority
            && !self
                .rare_opt()
                .is_some_and(|rare| rare.priority_links.contains(target))
        {
            self.rare_mut().priority_links.try_reserve(1)?;
        }
        Ok(())
    }

    /// Remove one selected link half after a dead route or exact unlink.
    ///
    /// This rollback is allocation-free and clears every relationship marker
    /// attached to the same peer identity.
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
    #[doc(hidden)]
    pub fn commit_selected_process_unlink(&mut self, target: Pid, id: u64) {
        let rare = self.rare_mut();
        rare.priority_links.remove(&target);
        let displaced = rare.links_unlinking.insert(target, id);
        assert!(
            displaced.is_none(),
            "one selected peer cannot carry two concurrent unlink identifiers"
        );
    }

    /// Roll back one unpublished selected unlink identifier.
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

    /// Reserve the origin and alias-mode seats of one selected monitor.
    /// Refusal exposes neither the alias nor the monitor.
    #[doc(hidden)]
    pub fn try_reserve_selected_alias_monitor_origin(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        self.try_reserve_selected_process_monitor_origin()?;
        self.rare_mut().alias_monitors_out.try_reserve(1)
    }

    /// Commit the already-reserved origin half of one selected PID monitor.
    ///
    /// The scheduler calls this only after the target monitor signal has won
    /// its exact resident route admission. No allocation or target lookup is
    /// permitted at this publication point.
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
        assert!(
            displaced.is_none(),
            "a fresh local name monitor cannot displace an origin"
        );
    }

    /// Commit a preadmitted outgoing time-offset monitor origin.
    ///
    /// The scheduler commits its paired VM target locator under the same
    /// cohort guard. Tag, priority and alias ownership use the ordinary monitor
    /// overlays; this origin contains no process heap coordinate.
    #[doc(hidden)]
    pub fn commit_selected_time_offset_monitor_origin(&mut self, monitor_ref: DreamRef) {
        let displaced = self
            .rare_mut()
            .monitors_out
            .insert(monitor_ref, OutgoingMonitorTarget::TimeOffset);
        assert!(
            displaced.is_none(),
            "a fresh time-offset monitor cannot displace an origin"
        );
    }

    /// Qualify a persistent clock notification against its original origin.
    #[doc(hidden)]
    pub fn has_time_offset_monitor(&self, monitor_ref: &DreamRef) -> bool {
        self.rare_opt().is_some_and(|rare| {
            matches!(
                rare.monitors_out.get(monitor_ref),
                Some(OutgoingMonitorTarget::TimeOffset)
            )
        })
    }

    /// Remove one selected PID-monitor origin after its target cleanup commits.
    ///
    /// A missing reference is the ordinary dead-target and duplicate-cleanup
    /// result. This terminal never materializes cold state or allocates.
    #[doc(hidden)]
    pub fn take_selected_process_monitor_origin(
        &mut self,
        monitor_ref: &DreamRef,
    ) -> Option<OutgoingMonitorTarget> {
        let rare = self.rare_opt_mut()?;
        if rare.pending_local_monitor.as_ref() == Some(monitor_ref) {
            rare.pending_local_monitor = None;
        }
        rare.monitors_out.remove(monitor_ref)
    }

    /// Read the original DOWN purpose while its payload remains deferred.
    #[doc(hidden)]
    pub fn has_deferred_monitor_down(&self, reference: &DreamRef) -> bool {
        let Some(builders) = self
            .rare_opt()
            .map(|rare| &rare.deferred_message_builders)
            .filter(|builders| !builders.is_empty())
        else {
            return false;
        };
        self.inbox.has_deferred_message_matching(|id| {
            matches!(builders.get(&id)
                .and_then(|entry| entry.monitor_flush.as_ref()),
                Some(DeferredMonitorMessagePurpose::Down(candidate)) if candidate == reference)
        })
    }

    /// Preadmit cancellation before any monitor or mailbox mutation.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "source-free admission refusal preserves the original monitor cohort"
    )]
    pub fn prepare_deferred_monitor_flush(
        &mut self,
        monitor_ref: &DreamRef,
    ) -> Result<(PreparedDeferredMonitorFlush, DeferredMonitorFlushRetirement), ()> {
        self.prepare_deferred_monitor_flushes(std::slice::from_ref(monitor_ref))
    }

    /// Reserve one original inbox rewrite for a complete terminal reference
    /// cohort. Duplicate references select the same first DOWN only once.
    /// The caller keeps this cohort and its relationships stable until commit.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "source-free admission refusal preserves the original monitor cohort"
    )]
    pub fn prepare_deferred_monitor_flushes(
        &mut self,
        monitor_refs: &[DreamRef],
    ) -> Result<(PreparedDeferredMonitorFlush, DeferredMonitorFlushRetirement), ()> {
        self.prepare_deferred_monitor_flushes_with_receive(monitor_refs, None)
    }

    pub(crate) fn prepare_deferred_monitor_flushes_with_receive(
        &mut self,
        monitor_refs: &[DreamRef],
        receive: Option<crate::inbox::DeferredMonitorReceive>,
    ) -> Result<(PreparedDeferredMonitorFlush, DeferredMonitorFlushRetirement), ()> {
        if receive.is_none()
            && (monitor_refs.is_empty()
                || self
                    .rare_opt()
                    .is_none_or(|rare| rare.deferred_message_builders.is_empty()))
        {
            return Ok((
                PreparedDeferredMonitorFlush { inbox: None },
                DeferredMonitorFlushRetirement::default(),
            ));
        }
        // Allocate all selection state before reserving the original inbox.
        // One slot per supplied role avoids a second reference authority.
        let mut terminal_selected = Vec::new();
        terminal_selected
            .try_reserve_exact(monitor_refs.len())
            .map_err(|_| ())?;
        terminal_selected.resize(monitor_refs.len(), false);
        let builders = self
            .rare
            .as_deref()
            .map(|rare| &rare.deferred_message_builders);
        let inbox = self.inbox.prepare_deferred_monitor_flush(
            |id| match builders
                .and_then(|builders| builders.get(&id))
                .and_then(|entry| entry.monitor_flush.as_ref())
            {
                Some(DeferredMonitorMessagePurpose::Down(reference)) => {
                    let Some(index) = monitor_refs
                        .iter()
                        .position(|candidate| candidate == reference)
                    else {
                        return false;
                    };
                    if terminal_selected[index] {
                        return false;
                    }
                    terminal_selected[index] = true;
                    true
                }
                Some(DeferredMonitorMessagePurpose::Change(reference)) => {
                    monitor_refs.iter().any(|candidate| candidate == reference)
                }
                _ => false,
            },
            receive,
        )?;
        let mut retired = Vec::new();
        retired
            .try_reserve_exact(inbox.as_ref().map_or(0, |inbox| inbox.len()))
            .map_err(|_| ())?;
        Ok((
            PreparedDeferredMonitorFlush { inbox },
            DeferredMonitorFlushRetirement { retired },
        ))
    }

    /// Withdraw each exact original builder with its original signal token.
    #[doc(hidden)]
    pub fn commit_deferred_monitor_flush(
        &mut self,
        prepared: PreparedDeferredMonitorFlush,
        retirement: &mut DeferredMonitorFlushRetirement,
    ) {
        let token = self.commit_deferred_monitor_flush_with_receive(prepared, retirement);
        assert!(
            token.is_none(),
            "a standalone flush has no selected receive"
        );
    }

    pub(crate) fn commit_deferred_monitor_flush_with_receive(
        &mut self,
        prepared: PreparedDeferredMonitorFlush,
        retirement: &mut DeferredMonitorFlushRetirement,
    ) -> Option<ResidentInboxMsgToken> {
        if let Some(inbox) = prepared.inbox {
            assert!(
                retirement.retired.is_empty() && retirement.retired.capacity() >= inbox.len(),
                "the original postlease carrier owns every preadmitted retirement seat"
            );
            let builders = &mut self
                .rare
                .as_deref_mut()
                .expect("a reserved deferred message retains cold state")
                .deferred_message_builders;
            let token = self
                .inbox
                .commit_deferred_monitor_flush(inbox, |id, signal| {
                    let builder = builders
                        .remove(&id)
                        .expect("a reserved flush retains its original builder");
                    retirement.retired.push((builder, signal));
                });
            // Inbox indices retire backwards; source Drop retains FIFO order.
            retirement.retired.reverse();
            token
        } else {
            None
        }
    }

    /// Commit the observer half of one selected process demonitor.
    ///
    /// The scheduler prepares and publishes any target-side or distributed
    /// teardown before calling this terminal. The terminal is allocation-free:
    /// it removes the exact origin and its scalar overlays without exposing
    /// a mailbox word. Message flushing uses the separately preadmitted
    /// terminal and its original post-lease retirement carrier.
    #[doc(hidden)]
    pub fn commit_selected_process_demonitor_origin(&mut self, monitor_ref: &DreamRef) -> bool {
        self.rare_opt_mut().is_some_and(|rare| {
            if rare.pending_local_monitor.as_ref() == Some(monitor_ref) {
                rare.pending_local_monitor = None;
            }
            let active = rare.monitors_out.remove(monitor_ref).is_some();
            rare.priority_monitors_out.remove(monitor_ref);
            rare.alias_monitors_out.remove(monitor_ref);
            active
        })
    }

    /// Flush already materialized or queued resident monitor notifications.
    /// Converted source owners must first leave through their prepared terminal.
    #[doc(hidden)]
    pub fn flush_selected_materialized_monitor_messages(&mut self, monitor_ref: &DreamRef) {
        self.inbox.remove_delivered_monitor_down(monitor_ref);
        self.inbox.flush_down_signal(monitor_ref);
    }

    /// Commit one preadmitted monitor withdrawal and message flush.
    /// The original source carrier is seated outside the heap loan already.
    #[doc(hidden)]
    pub fn commit_prepared_process_demonitor_origin(
        &mut self,
        monitor_ref: &DreamRef,
        prepared: PreparedDeferredMonitorFlush,
        retirement: &mut DeferredMonitorFlushRetirement,
    ) -> bool {
        self.commit_deferred_monitor_flush(prepared, retirement);
        let active = self.commit_selected_process_demonitor_origin(monitor_ref);
        self.flush_selected_materialized_monitor_messages(monitor_ref);
        active
    }

    /// Reserve the target half of one selected process monitor.
    ///
    /// A registered-name monitor reserves both maps before its signal leaves
    /// the mailbox. The later target commit is allocation-free.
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
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing resident capability contract exposes admission or state refusal without allocating an error owner"
    )]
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
            self.try_reserve_selected_process_link_options(priority_link)
                .map_err(|_| ())?;
        }
        if monitor {
            self.try_reserve_selected_process_monitor_origin()
                .map_err(|_| ())?;
        }
        if tagged_monitor {
            self.try_reserve_selected_monitor_tag()?;
        }
        if priority_link && !link {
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
            self.commit_selected_process_link_options(child.clone(), priority_link);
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

    /// Reserve one internal task holder while its boxed signal remains installed.
    #[doc(hidden)]
    pub fn try_reserve_selected_internal_system_task(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        self.rare_mut().pending_internal_system_tasks.try_reserve(1)
    }

    /// Move the preclassified internal task into its pre-reserved holder.
    #[doc(hidden)]
    pub fn commit_next_selected_internal_system_task(&mut self, encode_fenced: bool) -> bool {
        let Some(mut request) = self
            .inbox
            .take_next_selected_internal_system_task(encode_fenced)
        else {
            return false;
        };
        // This typed source is the runtime's OTP-backed literal-release
        // operation in every process home. Its semantic signal work does not
        // depend on whether the target currently has a BEAM Task.
        let literal_release = matches!(&request, PendingInternalSystemTask::LiteralRelease(_));
        if !matches!(
            &request,
            PendingInternalSystemTask::MessageQueueDataConversion(_)
        ) {
            request.set_public_predecessors(
                self.rare_opt()
                    .map_or(0, |rare| rare.pending_system_code_checks.len()),
            );
        }
        self.rare_mut().pending_internal_system_tasks.push(request);
        if literal_release {
            // handle_cla's entry and its enclosing incoming-signal arm each
            // contribute one raw unit before the unread-message loop.
            self.add_signal_count_units(2);
            self.extend_signal_adjustment_limit(1);
        }
        true
    }

    /// Arm the rootless request-position status before fallible admission.
    #[doc(hidden)]
    pub fn prepare_selected_introspect_admission_status(&mut self) {
        let status = if self.synchronous_port_call
            && self.busy_port_wait.is_none()
            && matches!(
                self.status,
                ProcessStatus::Waiting | ProcessStatus::TrapWaiting
            ) {
            ProcessStatus::Running
        } else {
            self.status.clone()
        };
        let rare = self.rare_mut();
        if rare.selected_introspect_admission_status.is_none() {
            rare.selected_introspect_admission_status = Some(status);
        }
    }

    /// Reserve one pending introspection slot while its boxed signal remains.
    #[doc(hidden)]
    pub fn try_reserve_selected_pending_introspect(
        &mut self,
    ) -> Result<(), std::collections::TryReserveError> {
        self.pending_introspect_mut().try_reserve(1)
    }

    /// Move the preclassified request into its pre-reserved pending slot.
    #[doc(hidden)]
    pub fn commit_next_selected_introspect_request(&mut self, encode_fenced: bool) -> bool {
        let observed_status = self
            .rare_opt_mut()
            .and_then(|rare| rare.selected_introspect_admission_status.take())
            .unwrap_or_else(|| {
                if self.synchronous_port_call
                    && self.busy_port_wait.is_none()
                    && matches!(
                        self.status,
                        ProcessStatus::Waiting | ProcessStatus::TrapWaiting
                    )
                {
                    ProcessStatus::Running
                } else {
                    self.status.clone()
                }
            });
        let Some(mut request) = self
            .inbox
            .take_next_selected_introspect_request(encode_fenced)
        else {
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
            .map_or_else(Vec::new, |r| std::mem::take(&mut r.pending_introspect))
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
        self.flags
            .rare_flags
            .as_deref_mut()
            .and_then(|rare| rare.gc_request.take())
    }

    #[doc(hidden)]
    pub fn has_pending_owned_system_task_ids(&self) -> bool {
        self.rare_opt().is_some_and(|rare| {
            rare.pending_system_gc
                .iter()
                .any(|request| matches!(request.request_id, PendingSystemTaskRequestId::Owned(_)))
                || rare.pending_system_code_checks.iter().any(|request| {
                    matches!(request.request_id, PendingSystemTaskRequestId::Owned(_))
                })
        })
    }

    #[doc(hidden)]
    pub fn take_pending_owned_system_task_id(
        &mut self,
    ) -> Option<PendingSystemTaskIdMaterialization> {
        let rare = self.rare_opt_mut()?;
        if let Some(index) = rare
            .pending_system_gc
            .iter()
            .position(|request| matches!(request.request_id, PendingSystemTaskRequestId::Owned(_)))
        {
            return Some(PendingSystemTaskIdMaterialization::GarbageCollect {
                index,
                request: rare.pending_system_gc.remove(index),
            });
        }
        let index = rare.pending_system_code_checks.iter().position(|request| {
            matches!(request.request_id, PendingSystemTaskRequestId::Owned(_))
        })?;
        Some(PendingSystemTaskIdMaterialization::CodeCheck {
            index,
            request: rare.pending_system_code_checks.remove(index),
        })
    }

    #[doc(hidden)]
    pub fn restore_pending_owned_system_task_id(
        &mut self,
        materialization: PendingSystemTaskIdMaterialization,
    ) {
        let rare = self.rare_mut();
        match materialization {
            PendingSystemTaskIdMaterialization::GarbageCollect { index, request } => {
                rare.pending_system_gc.insert(index, request)
            }
            PendingSystemTaskIdMaterialization::CodeCheck { index, request } => {
                rare.pending_system_code_checks.insert(index, request)
            }
        }
    }

    #[doc(hidden)]
    pub fn complete_pending_owned_system_task_id(
        &mut self,
        mut materialization: PendingSystemTaskIdMaterialization,
        built: dreamvm_gc::ProcessBuiltTerm,
        mut word: ExecutionWord,
    ) -> OwnedTerm {
        let id = match &mut materialization {
            PendingSystemTaskIdMaterialization::GarbageCollect { request, .. } => {
                &mut request.request_id
            }
            PendingSystemTaskIdMaterialization::CodeCheck { request, .. } => {
                &mut request.request_id
            }
        };
        let mut built = built;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(&mut word);
        let PendingSystemTaskRequestId::Owned(original) = core::mem::replace(
            id,
            PendingSystemTaskRequestId::Resident(ResidentSignalRoot::unpublished(word)),
        ) else {
            unreachable!()
        };
        self.restore_pending_owned_system_task_id(materialization);
        drop(literal_area_admissions);
        original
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
    /// dispatcher slot. A retained collection purpose defers later GC requests
    /// without changing its frozen collection kind; their existing reply roots
    /// remain owned here until that collection commits or the process exits.
    #[doc(hidden)]
    pub fn accept_selected_taskless_system_task(
        &mut self,
        requester: Pid,
        request_id: crate::signal_queue::ResidentSignalRoot,
        kind: SystemTaskKind,
        defer_collection: bool,
    ) {
        self.accept_selected_system_task_id(requester, request_id.into(), kind, defer_collection);
    }

    fn accept_selected_system_task_id(
        &mut self,
        requester: Pid,
        request_id: PendingSystemTaskRequestId,
        kind: SystemTaskKind,
        defer_collection: bool,
    ) {
        match kind {
            SystemTaskKind::GarbageCollect { mode } => {
                if !defer_collection {
                    self.request_gc(mode);
                }
                self.push_pending_system_gc(PendingSystemGc {
                    requester,
                    request_id,
                    mode,
                    deferred_collection: defer_collection,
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

    /// Whether collection replies eligible for the current collection remain.
    /// Deferred requests remain rooted but cannot acknowledge an earlier sweep.
    #[must_use]
    pub fn has_pending_system_gc(&self) -> bool {
        self.rare_opt().is_some_and(|rare| {
            rare.pending_system_gc
                .iter()
                .any(|request| !request.deferred_collection)
        })
    }

    /// Whether one selected system task remains accepted but incomplete.
    #[doc(hidden)]
    pub fn has_pending_selected_system_tasks(&self) -> bool {
        self.has_pending_message_queue_data_conversion()
            || self.rare_opt().is_some_and(|rare| {
                !rare.pending_system_gc.is_empty()
                    || !rare.pending_system_code_checks.is_empty()
                    || !rare.pending_internal_system_tasks.is_empty()
                    || !rare.pending_introspect.is_empty()
            })
    }

    /// Effective sender placement includes a retained on-heap conversion.
    /// The requested process flag remains the user-visible authority; this
    /// derived value only prevents later arrivals from creating an uncovered
    /// on-heap suffix while the accepted conversion is still pending.
    #[must_use]
    #[doc(hidden)]
    pub fn effective_message_queue_data_off_heap(&self) -> bool {
        (match &self.mailbox_mode {
            ProcessMailboxMode::Private(mode) => *mode != 0,
            ProcessMailboxMode::Published(cell) => cell.effective_off_heap(),
        }) || self.has_pending_message_queue_data_conversion()
    }

    /// Whether the existing internal-task FIFO owns a queue conversion.
    #[must_use]
    #[doc(hidden)]
    pub fn has_pending_message_queue_data_conversion(&self) -> bool {
        let converting = match &self.mailbox_mode {
            ProcessMailboxMode::Private(mode) => *mode >= 2,
            ProcessMailboxMode::Published(cell) => cell.converting(),
        };
        converting
            || self.rare_opt().is_some_and(|rare| {
                rare.pending_internal_system_tasks.iter().any(|task| {
                    matches!(
                        task,
                        PendingInternalSystemTask::MessageQueueDataConversion(_)
                    )
                })
            })
    }

    /// Reserve the ordered continuation and task slot before changing the
    /// requested mode. A failed admission leaves both the flag and Inbox
    /// unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "all admission failures preserve the same requested-mode retry boundary"
    )]
    pub fn prepare_message_queue_data_conversion(
        &mut self,
    ) -> Result<PreparedMessageQueueDataConversion, ()> {
        if self.has_pending_message_queue_data_conversion() {
            return Err(());
        }
        // The following commit records the real OTP-backed conversion work in
        // the shared signal receipt. Admit that cold owner before preparing
        // either publication seat, so no selected work allocates after the
        // requested flag changes.
        self.try_prepare_signal_count_units().map_err(|_| ())?;
        let marker = self
            .inbox
            .try_prepare_message_queue_data_conversion_marker()?;
        let signal = crate::inbox::PreparedResidentSignalBatch::try_identity(
            Signal::MessageQueueDataConversion(PendingMessageQueueDataConversion::new()),
        )
        .map_err(|_| ())?;
        Ok(PreparedMessageQueueDataConversion { marker, signal })
    }

    /// Publish a prebuilt conversion control directly when no older staged
    /// arrival or installed shared ingress can precede it. The terminal callback
    /// runs only after this final admission is qualified.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn try_commit_direct_message_queue_data_conversion(
        &mut self,
        mut prepared: PreparedMessageQueueDataConversion,
        terminal: &mut impl FnMut() -> bool,
    ) -> Result<(), PreparedMessageQueueDataConversion> {
        let cell = match &self.mailbox_mode {
            ProcessMailboxMode::Private(_) => None,
            ProcessMailboxMode::Published(cell) => Some(cell.clone()),
        };
        let commit = |ingress_present: bool, mode: Option<&std::sync::atomic::AtomicU8>| {
            if ingress_present || self.arrival_owner.is_some() {
                return Err(prepared);
            }
            if !terminal() {
                return Err(prepared);
            }
            let entry = prepared
                .signal
                .into_uncommitted_entry()
                .expect("the conversion signal remains prepared");
            let crate::inbox::StagedEntry::Signal(signal) = entry else {
                unreachable!("the conversion admission owns one staged signal");
            };
            let crate::inbox::ResidentStagedSignal::Identity(Signal::MessageQueueDataConversion(
                request,
            )) = signal.into_resident_signal()
            else {
                unreachable!("the conversion admission retains its rootless record");
            };
            prepared.marker.install_record(request);
            self.inbox
                .commit_message_queue_data_conversion_marker(prepared.marker);
            match mode {
                Some(mode) => mode.store(3, std::sync::atomic::Ordering::Release),
                None => self.mailbox_mode = ProcessMailboxMode::Private(3),
            }
            Ok(())
        };
        match cell {
            Some(cell) => {
                cell.with_publication(|ingress, mode| commit(ingress.is_some(), Some(mode)))
            }
            None => commit(false, None),
        }
    }

    /// Publish the conversion control behind the exact installed ingress.
    /// A previously claimed prefix stays with its original owner and causes
    /// refusal before the caller's terminal is committed.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn try_commit_routed_message_queue_data_conversion(
        &mut self,
        prepared: PreparedMessageQueueDataConversion,
        wake: &crate::PreparedMailboxModeWake,
        terminal: &mut impl FnMut() -> bool,
    ) -> Result<Option<crate::ArrivalWakeClaim>, PreparedMessageQueueDataConversion> {
        let ProcessMailboxMode::Published(cell) = &self.mailbox_mode else {
            return Err(prepared);
        };
        if self.arrival_owner.is_some() {
            return Err(prepared);
        }
        cell.with_publication(|ingress, mode| {
            let Some(ingress) = ingress.filter(|ingress| wake.matches_ingress(ingress)) else {
                return Err(prepared);
            };
            let PreparedMessageQueueDataConversion { marker, signal } = prepared;
            let commit = match ingress.begin_prepared_resident_signal_commit(signal) {
                Ok(commit) => commit,
                Err(signal) => return Err(PreparedMessageQueueDataConversion { marker, signal }),
            };
            if !terminal() {
                let signal = commit.into_uncommitted_signal();
                return Err(PreparedMessageQueueDataConversion { marker, signal });
            }
            let claim = commit.commit_with(|| mode.store(3, std::sync::atomic::Ordering::Release));
            Ok(claim)
        })
    }

    /// Whether the retained conversion marker has a live OTP queue successor.
    /// Later ordinary signals are compared to their original Inbox slot;
    /// separately stored lanes use the cutoff captured at marker acceptance.
    #[doc(hidden)]
    pub fn message_queue_data_conversion_has_following_entry(&self) -> bool {
        let acceptance_frontier = self
            .rare_opt()
            .and_then(|rare| {
                rare.pending_internal_system_tasks
                    .iter()
                    .find_map(|task| match task {
                        PendingInternalSystemTask::MessageQueueDataConversion(request) => {
                            Some(request.acceptance_frontier)
                        }
                        PendingInternalSystemTask::CodeCheck(_)
                        | PendingInternalSystemTask::LiteralRelease(_) => None,
                    })
            })
            .expect("the conversion marker retains its original pending task");
        self.inbox
            .message_queue_data_conversion_has_following_otp_entry(acceptance_frontier)
    }

    /// Start or resume one OTP ADJ_MSGQ handler slice at the retained marker.
    /// A physical refusal preserves the same local allowance and cadence;
    /// only a true budget yield closes this slice and permits a new entry.
    #[doc(hidden)]
    pub fn begin_message_queue_data_conversion_adjustment_slice(&mut self) {
        let already_open = match self
            .rare_opt()
            .and_then(|rare| rare.pending_internal_system_tasks.first())
        {
            Some(PendingInternalSystemTask::MessageQueueDataConversion(request)) => {
                request.adjustment_slice_open
            }
            Some(_) => panic!("ADJ_MSGQ progress belongs to the original conversion FIFO task"),
            None => panic!("the accepted conversion marker retains its raw receipt owner"),
        };
        if already_open {
            return;
        }
        let has_following_entry = self.message_queue_data_conversion_has_following_entry();
        let Some(rare) = self.rare_opt_mut() else {
            panic!("the accepted conversion marker retains its raw receipt owner");
        };
        let raw_count_before = rare.signal_count_units;
        let invocation = rare.signal_invocation;
        let Some(PendingInternalSystemTask::MessageQueueDataConversion(request)) =
            rare.pending_internal_system_tasks.first_mut()
        else {
            panic!("ADJ_MSGQ progress belongs to the original conversion FIFO task");
        };
        assert!(!request.adjustment_slice_open);

        request.adjustment_slice_open = true;
        request.adjustment_slice_messages = 0;
        request.adjustment_slice_raw_units = 1;
        request.adjustment_active_candidate = None;
        let minimum = 4 * OTP_SIGNAL_CONTEXT_REDS / 6;
        request.adjustment_slice_raw_limit = invocation.map(|budget| {
            if has_following_entry {
                minimum
            } else {
                budget
                    .current_raw_limit
                    .saturating_sub(raw_count_before)
                    .max(minimum)
            }
        });

        // OTP accounts both the outer non-message arm and the inner
        // ADJ_MSGQ entry. Only the handler return stretches the shared limit.
        rare.signal_count_units = rare.signal_count_units.saturating_add(2);
        rare.signal_adjustment_raw_units = rare.signal_adjustment_raw_units.saturating_add(1);
        if let Some(budget) = rare.signal_invocation.as_mut() {
            budget.current_raw_limit = budget.current_raw_limit.saturating_add(1);
            budget.absolute_raw_limit = budget.absolute_raw_limit.max(budget.current_raw_limit);
        }
    }

    /// Charge one original queue message's scan cadence once, before any
    /// fallible copy attempt. A physical refusal resumes the same candidate.
    fn start_message_queue_data_conversion_candidate(
        &mut self,
        candidate: crate::InboxMessageConversionCandidate,
    ) {
        let Some(rare) = self.rare_opt_mut() else {
            panic!("ADJ_MSGQ candidate retains its raw receipt owner");
        };
        let Some(PendingInternalSystemTask::MessageQueueDataConversion(request)) =
            rare.pending_internal_system_tasks.first_mut()
        else {
            panic!("ADJ_MSGQ candidate belongs to the original conversion FIFO task");
        };
        assert!(
            request.adjustment_slice_open,
            "candidate follows ADJ_MSGQ entry"
        );
        let identity = (candidate.lane, candidate.ordinal);
        if let Some(active) = request.adjustment_active_candidate {
            assert_eq!(
                active, identity,
                "a refused candidate remains the original front"
            );
            return;
        }
        request.adjustment_active_candidate = Some(identity);
        request.adjustment_slice_messages = request.adjustment_slice_messages.saturating_add(1);
        let units = if request.adjustment_slice_messages % 25 == 0 {
            1
        } else {
            0
        };
        request.adjustment_slice_raw_units =
            request.adjustment_slice_raw_units.saturating_add(units);
        if units != 0 {
            rare.signal_count_units = rare.signal_count_units.saturating_add(units);
            rare.signal_adjustment_raw_units =
                rare.signal_adjustment_raw_units.saturating_add(units);
            if let Some(budget) = rare.signal_invocation.as_mut() {
                budget.current_raw_limit = budget.current_raw_limit.saturating_add(units);
                budget.absolute_raw_limit = budget.absolute_raw_limit.max(budget.current_raw_limit);
            }
        }
    }

    /// Commit one converted or already-attached row and its semantic copy
    /// debit. Returns a handler yield only after a whole message commits.
    #[doc(hidden)]
    pub fn commit_message_queue_data_conversion_candidate(
        &mut self,
        candidate: crate::InboxMessageConversionCandidate,
        copied_semantic_words: usize,
    ) -> MessageQueueDataConversionStep {
        let lane_index = match candidate.lane {
            dreamvm_term::RegionSetLiteralMessageLane::SameOwner => 0,
            dreamvm_term::RegionSetLiteralMessageLane::Priority => 1,
            dreamvm_term::RegionSetLiteralMessageLane::Ordinary => 2,
        };
        let copied_units = u64::try_from(copied_semantic_words / 16).unwrap_or(u64::MAX);
        let (scan, raw_units, raw_limit) = {
            let Some(rare) = self.rare_opt_mut() else {
                panic!("ADJ_MSGQ completion retains its raw receipt owner");
            };
            let Some(PendingInternalSystemTask::MessageQueueDataConversion(request)) =
                rare.pending_internal_system_tasks.first_mut()
            else {
                panic!("ADJ_MSGQ completion belongs to the original conversion FIFO task");
            };
            assert_eq!(
                request.adjustment_active_candidate,
                Some((candidate.lane, candidate.ordinal)),
                "only the admitted candidate can publish conversion progress"
            );
            let frontier = request
                .frontier
                .expect("ADJ_MSGQ progress follows marker activation");
            let cutoff = frontier[lane_index].expect("converted row is inside the frozen prefix");
            assert!(
                candidate.ordinal <= cutoff,
                "conversion progress cannot pass its original lane frontier"
            );
            request.cursors[lane_index] = Some(candidate.ordinal);
            request.lane_positions = candidate.next_lane_positions;
            request.lane_positions[lane_index] = candidate.row_index.saturating_add(1);
            request.adjustment_active_candidate = None;
            request.adjustment_slice_raw_units = request
                .adjustment_slice_raw_units
                .saturating_add(copied_units);
            (
                MessageQueueDataConversionScanState {
                    frontier,
                    cursors: request.cursors,
                    lane_positions: request.lane_positions,
                },
                request.adjustment_slice_raw_units,
                request.adjustment_slice_raw_limit,
            )
        };
        if copied_units != 0 {
            let rare = self
                .rare_opt_mut()
                .expect("ADJ_MSGQ keeps its admitted raw receipt owner");
            rare.signal_count_units = rare.signal_count_units.saturating_add(copied_units);
            rare.signal_adjustment_raw_units = rare
                .signal_adjustment_raw_units
                .saturating_add(copied_units);
            if let Some(budget) = rare.signal_invocation.as_mut() {
                budget.current_raw_limit = budget.current_raw_limit.saturating_add(copied_units);
                budget.absolute_raw_limit = budget.absolute_raw_limit.max(budget.current_raw_limit);
            }
        }

        if self
            .next_message_queue_data_conversion_candidate(scan)
            .is_none()
        {
            self.finish_message_queue_data_conversion();
            return MessageQueueDataConversionStep::Finished;
        }
        if raw_limit.is_some_and(|limit| raw_units > limit) {
            self.finish_message_queue_data_conversion_adjustment_slice(true);
            return MessageQueueDataConversionStep::BudgetYield;
        }
        MessageQueueDataConversionStep::Advanced
    }

    fn finish_message_queue_data_conversion_adjustment_slice(&mut self, budget_yield: bool) {
        let Some(rare) = self.rare_opt_mut() else {
            return;
        };
        let Some(PendingInternalSystemTask::MessageQueueDataConversion(request)) =
            rare.pending_internal_system_tasks.first_mut()
        else {
            return;
        };
        if !request.adjustment_slice_open {
            return;
        }
        let excess = if budget_yield {
            0
        } else {
            request
                .adjustment_slice_raw_units
                .saturating_sub(4 * OTP_SIGNAL_CONTEXT_REDS)
        };
        request.adjustment_slice_open = false;
        request.adjustment_slice_messages = 0;
        request.adjustment_slice_raw_units = 0;
        request.adjustment_slice_raw_limit = None;
        request.adjustment_active_candidate = None;
        if budget_yield {
            if let Some(budget) = rare.signal_invocation.as_mut() {
                budget.slice_yield = true;
            }
        } else if excess != 0 {
            rare.signal_count_units = rare.signal_count_units.saturating_sub(excess);
            rare.signal_adjustment_raw_units =
                rare.signal_adjustment_raw_units.saturating_sub(excess);
            if let Some(budget) = rare.signal_invocation.as_mut() {
                budget.current_raw_limit = budget.current_raw_limit.saturating_sub(excess);
                budget.absolute_raw_limit = budget.absolute_raw_limit.saturating_sub(excess);
                budget.absolute_raw_limit = budget.absolute_raw_limit.max(budget.current_raw_limit);
            }
        }
    }

    /// Whether publishing this staged source would withdraw an on-heap row
    /// that the active conversion still needs to visit.
    #[doc(hidden)]
    fn staged_same_owner_front_needs_message_queue_data_conversion(
        &self,
        front: &crate::GuardedResidentStagedFront<'_>,
    ) -> bool {
        if matches!(
            self.status,
            ProcessStatus::Exiting(_) | ProcessStatus::Exited
        ) {
            return false;
        }
        let Some(PendingInternalSystemTask::MessageQueueDataConversion(request)) = self
            .rare_opt()
            .and_then(|rare| rare.pending_internal_system_tasks.first())
        else {
            return false;
        };
        let Some(arrival) = front.same_owner_arrival() else {
            return false;
        };
        let Some(frontier) = request.frontier else {
            return false;
        };
        self.inbox
            .same_owner_arrival_is_unconverted_on_heap_prefix(arrival, frontier[0])
    }

    fn cancel_message_queue_data_conversion_for_direct_kill(&mut self, direct_kill: bool) -> bool {
        direct_kill && self.cancel_message_queue_data_conversion_for_owner_exit()
    }

    /// Retire the active queue conversion before terminal intake moves its
    /// original sources. The caller already owns an irrevocable owner exit
    /// or accepted unconditional kill; lifecycle status alone is not its proof.
    /// Committed raw work stays in the original signal receipt.
    #[doc(hidden)]
    pub fn cancel_message_queue_data_conversion_for_owner_exit(&mut self) -> bool {
        if !self.has_pending_message_queue_data_conversion() {
            return false;
        }
        let position = self.rare_opt().and_then(|rare| {
            rare.pending_internal_system_tasks.iter().position(|task| {
                matches!(
                    task,
                    PendingInternalSystemTask::MessageQueueDataConversion(_)
                )
            })
        });
        if position == Some(0) {
            self.finish_message_queue_data_conversion_adjustment_slice(false);
        }
        self.inbox.try_retire_message_queue_data_conversion_marker();
        if let Some(position) = position {
            self.rare_opt_mut()
                .expect("the conversion task remains resident")
                .pending_internal_system_tasks
                .remove(position);
        }
        match &mut self.mailbox_mode {
            ProcessMailboxMode::Private(mode) => {
                if *mode >= 2 {
                    *mode = 1;
                }
            }
            ProcessMailboxMode::Published(cell) => cell.cancel_conversion_for_exit(),
        }
        true
    }

    /// Capture the lane frontier only after the ordered marker reaches service.
    /// Earlier signals have then settled into their original message lanes.
    #[doc(hidden)]
    pub fn message_queue_data_conversion_work(
        &mut self,
        encode_fenced: bool,
    ) -> Option<MessageQueueDataConversionWork> {
        if !self
            .inbox
            .next_signal_is_selected_message_queue_conversion(encode_fenced)
        {
            return None;
        }
        let Some(rare) = self.rare_opt_mut() else {
            panic!("the queue-mode marker retains its pending task owner");
        };
        if !matches!(
            rare.pending_internal_system_tasks.first(),
            Some(PendingInternalSystemTask::MessageQueueDataConversion(_))
        ) {
            // Earlier internal work remains ahead of the conversion in its
            // existing FIFO. Its original marker stays installed meanwhile.
            return None;
        }
        if !self.message_queue_data_off_heap() {
            return Some(MessageQueueDataConversionWork::Cancel);
        }
        let current_frontier = self
            .rare_opt()
            .and_then(|rare| rare.pending_internal_system_tasks.first())
            .and_then(|task| match task {
                PendingInternalSystemTask::MessageQueueDataConversion(request) => request.frontier,
                PendingInternalSystemTask::CodeCheck(_)
                | PendingInternalSystemTask::LiteralRelease(_) => None,
            });
        let frozen_frontier = if let Some(frontier) = current_frontier {
            frontier
        } else {
            let frontier = self.inbox.literal_release_message_frontier();
            let Some(PendingInternalSystemTask::MessageQueueDataConversion(request)) = self
                .rare_opt_mut()
                .and_then(|rare| rare.pending_internal_system_tasks.first_mut())
            else {
                unreachable!("the queue conversion remains first after its frontier read");
            };
            *request.frontier.get_or_insert(frontier)
        };
        let Some(PendingInternalSystemTask::MessageQueueDataConversion(request)) = self
            .rare_opt()
            .and_then(|rare| rare.pending_internal_system_tasks.first())
        else {
            unreachable!("the queue conversion retains its original FIFO position");
        };
        Some(MessageQueueDataConversionWork::Copy(
            MessageQueueDataConversionScanState {
                frontier: frozen_frontier,
                cursors: request.cursors,
                lane_positions: request.lane_positions,
            },
        ))
    }

    /// Select the next original message row in the conversion's frozen lane
    /// prefixes. OffHeap rows are returned too so callers can advance over
    /// them without repeatedly rescanning the same prefix.
    #[must_use]
    #[doc(hidden)]
    pub fn next_message_queue_data_conversion_candidate(
        &self,
        scan: MessageQueueDataConversionScanState,
    ) -> Option<crate::InboxMessageConversionCandidate> {
        self.inbox
            .next_message_queue_conversion_candidate_from_positions(
                scan.frontier,
                scan.cursors,
                scan.lane_positions,
            )
    }

    /// Lend one selected installed source row together with its carrier
    /// accounting. The Inbox revalidates lane identity and root ordinals
    /// before exposing either mutable destination.
    #[doc(hidden)]
    pub fn prepare_message_queue_data_conversion_candidate(
        &mut self,
        candidate: crate::InboxMessageConversionCandidate,
    ) -> Option<crate::PreparedInboxMessageQueueDataConversion<'_>> {
        self.inbox
            .prepare_message_queue_data_conversion_candidate(candidate)
    }

    /// Resolve complete-root category ordinals only after a fitting copy has
    /// failed and the scheduler admits the owner-wide growth path.
    #[doc(hidden)]
    pub fn message_queue_data_conversion_root_ordinals(
        &self,
        candidate: crate::InboxMessageConversionCandidate,
    ) -> Option<(usize, Option<usize>)> {
        self.inbox.message_queue_conversion_root_ordinals(candidate)
    }

    /// Select the next scheduler action without consuming the original marker.
    /// OffHeap rows advance directly, while attached OnHeap rows are only
    /// reclassified because OTP skips their already attached payloads.
    #[doc(hidden)]
    pub fn next_message_queue_data_conversion_step(
        &mut self,
        encode_fenced: bool,
    ) -> Option<MessageQueueDataConversionStep> {
        let work = self.message_queue_data_conversion_work(encode_fenced)?;
        if self.cancel_message_queue_data_conversion_for_direct_kill(
            self.has_staged_arrival_high_priority_signal() || self.inbox.has_pending_direct_kill(),
        ) {
            return Some(MessageQueueDataConversionStep::Finished);
        }
        self.begin_message_queue_data_conversion_adjustment_slice();
        let MessageQueueDataConversionWork::Copy(scan) = work else {
            self.finish_message_queue_data_conversion();
            return Some(MessageQueueDataConversionStep::Finished);
        };
        let Some(candidate) = self.next_message_queue_data_conversion_candidate(scan) else {
            self.finish_message_queue_data_conversion();
            return Some(MessageQueueDataConversionStep::Finished);
        };
        self.start_message_queue_data_conversion_candidate(candidate);
        if !candidate.installed {
            return Some(MessageQueueDataConversionStep::Retry);
        }
        if candidate.data_mode == crate::InboxMessageDataMode::OffHeap {
            return Some(self.commit_message_queue_data_conversion_candidate(candidate, 0));
        }
        let Some(prepared) = self.prepare_message_queue_data_conversion_candidate(candidate) else {
            return Some(MessageQueueDataConversionStep::Retry);
        };
        if prepared.is_attached() {
            prepared.commit_already_attached();
            return Some(self.commit_message_queue_data_conversion_candidate(candidate, 0));
        }
        Some(MessageQueueDataConversionStep::Copy { scan, candidate })
    }

    /// Retire the marker and its task after completion, latest-mode
    /// cancellation, or irrevocable terminal selection. Converted entries stay
    /// OffHeap until an actual OnHeap collection incorporates them.
    #[doc(hidden)]
    pub fn finish_message_queue_data_conversion(&mut self) {
        self.finish_message_queue_data_conversion_adjustment_slice(false);
        let rare = self
            .rare_opt()
            .expect("the active queue conversion retains its rare owner");
        assert!(matches!(
            rare.pending_internal_system_tasks.first(),
            Some(PendingInternalSystemTask::MessageQueueDataConversion(_))
        ));
        self.inbox.retire_message_queue_data_conversion_marker();
        let removed = self
            .rare_opt_mut()
            .expect("the conversion task remains resident after marker retirement")
            .pending_internal_system_tasks
            .remove(0);
        assert!(matches!(
            removed,
            PendingInternalSystemTask::MessageQueueDataConversion(_)
        ));
        match &mut self.mailbox_mode {
            ProcessMailboxMode::Private(mode) => *mode &= 1,
            ProcessMailboxMode::Published(cell) => cell.finish_conversion(),
        }
    }

    /// Whether selected introspection ingress awaits off-slot owner folding.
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
            .map_or_else(Vec::new, |r| std::mem::take(&mut r.pending_system_gc))
    }

    /// Snapshot accepted selected collection replies without removing roots.
    #[doc(hidden)]
    pub fn prepare_selected_pending_system_gc(
        &self,
    ) -> Result<Vec<SelectedPendingSystemTask>, PendingSystemTaskPreparationRejection> {
        if self.has_pending_owned_system_task_ids() {
            return Err(PendingSystemTaskPreparationRejection::OwnedRequestId);
        }
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_gc.as_slice());
        let mut prepared = Vec::new();
        prepared.try_reserve_exact(pending.len())?;
        prepared.extend(
            pending
                .iter()
                .filter(|request| !request.deferred_collection)
                .map(|request| SelectedPendingSystemTask {
                    request_id: request.request_id.word(),
                    requester: request.requester.clone(),
                    kind: crate::SystemTaskKind::GarbageCollect { mode: request.mode },
                }),
        );
        Ok(prepared)
    }

    /// Refresh a preadmitted collection cohort after its resident roots move.
    ///
    /// The caller retains the same exclusive resident lease from preparation
    /// through collection. Count, order, requester and collection mode must
    /// remain unchanged; only the collector-rewritten root words are refreshed.
    /// This borrows the original cohort and allocates no storage.
    ///
    /// # Panics
    ///
    /// Panics if the prepared cohort differs in count, order, requester, or
    /// collection mode from the original requests held by the same lease.
    #[doc(hidden)]
    pub fn refresh_selected_pending_system_gc_after_collection(
        &self,
        prepared: &mut [SelectedPendingSystemTask],
    ) {
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_gc.as_slice());
        assert_eq!(
            pending
                .iter()
                .filter(|request| !request.deferred_collection)
                .count(),
            prepared.len()
        );
        for (request, snapshot) in pending
            .iter()
            .filter(|request| !request.deferred_collection)
            .zip(prepared)
        {
            assert_eq!(request.requester, snapshot.requester);
            assert!(
                matches!(snapshot.kind, crate::SystemTaskKind::GarbageCollect { mode } if mode == request.mode)
            );
            snapshot.request_id = request.request_id.word();
        }
    }

    /// Remove the exact selected collection replies after every publication
    /// carrier has been prepared.
    #[doc(hidden)]
    pub fn commit_selected_pending_system_gc(&mut self, prepared: &[SelectedPendingSystemTask]) {
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_gc.as_slice());
        assert_eq!(
            pending
                .iter()
                .filter(|request| !request.deferred_collection)
                .count(),
            prepared.len()
        );
        assert!(pending.iter().filter(|request| !request.deferred_collection).zip(prepared).all(|(request, snapshot)| {
            request.request_id.word() == snapshot.request_id
                && request.requester == snapshot.requester
                && matches!(snapshot.kind, crate::SystemTaskKind::GarbageCollect { mode } if mode == request.mode)
        }));
        let mut next_mode: Option<GcRequest> = None;
        if let Some(rare) = self.rare_opt_mut() {
            rare.pending_system_gc
                .retain(|request| request.deferred_collection);
            // The original collector has committed. Later requests keep their
            // roots and order, and now nominate their own collection.
            for request in &mut rare.pending_system_gc {
                request.deferred_collection = false;
                next_mode = Some(next_mode.map_or(request.mode, |mode| mode.merge(request.mode)));
            }
        }
        if let Some(mode) = next_mode {
            self.request_gc(mode);
        }
    }

    /// Queue a code check to be served with this target's interpreter state.
    pub fn push_pending_system_code_check(&mut self, request: PendingSystemCodeCheck) {
        self.rare_mut().pending_system_code_checks.push(request);
    }

    /// Number of public code checks before the first accepted literal release.
    fn selected_code_check_prefix_len(&self) -> usize {
        self.rare_opt().map_or(0, |rare| {
            rare.pending_internal_system_tasks
                .iter()
                .find_map(|request| match request {
                    PendingInternalSystemTask::LiteralRelease(request) => {
                        Some(request.public_predecessors)
                    }
                    PendingInternalSystemTask::CodeCheck(_)
                    | PendingInternalSystemTask::MessageQueueDataConversion(_) => None,
                })
                .unwrap_or(rare.pending_system_code_checks.len())
        })
    }

    /// Whether code checks precede the next accepted internal task boundary.
    pub fn has_pending_system_code_checks(&self) -> bool {
        self.selected_code_check_prefix_len() != 0
            || self.rare_opt().is_some_and(|rare| {
                matches!(
                    rare.pending_internal_system_tasks.first(),
                    Some(PendingInternalSystemTask::CodeCheck(_))
                )
            })
    }

    /// Drain code checks at the target-owned interpreter serve point.
    pub fn drain_pending_system_code_checks(&mut self) -> Vec<PendingSystemCodeCheck> {
        self.rare_opt_mut().map_or_else(Vec::new, |r| {
            std::mem::take(&mut r.pending_system_code_checks)
        })
    }

    /// Queue one rootless internal code check for owner-local service.
    #[doc(hidden)]
    pub fn push_pending_internal_system_code_check(
        &mut self,
        mut request: PendingInternalSystemCodeCheck,
    ) {
        request.public_predecessors = self
            .rare_opt()
            .map_or(0, |rare| rare.pending_system_code_checks.len());
        self.rare_mut()
            .pending_internal_system_tasks
            .push(PendingInternalSystemTask::CodeCheck(request));
    }

    /// Whether the selected purge coordinator has one unfinished code check.
    #[must_use]
    #[doc(hidden)]
    pub fn has_pending_internal_system_code_checks(&self) -> bool {
        self.rare_opt().is_some_and(|rare| {
            rare.pending_internal_system_tasks
                .iter()
                .any(|request| matches!(request, PendingInternalSystemTask::CodeCheck(_)))
        })
    }

    /// Withdraw only the prepared internal code-check prefix without allocation.
    ///
    /// # Panics
    ///
    /// Panics if the original accepted prefix changed after its preparation.
    #[doc(hidden)]
    pub fn drain_pending_internal_system_code_checks(
        &mut self,
        prepared: &mut PreparedInternalSystemCodeChecks,
    ) -> Vec<PendingInternalSystemCodeCheck> {
        let count = prepared.modules.len();
        let Some(rare) = self.rare_opt_mut() else {
            assert_eq!(count, 0);
            return std::mem::take(&mut prepared.requests);
        };
        assert!(prepared.requests.is_empty());
        assert!(prepared.requests.capacity() >= count);
        for (task, (module, predecessors)) in rare
            .pending_internal_system_tasks
            .drain(..count)
            .zip(&prepared.modules)
        {
            let PendingInternalSystemTask::CodeCheck(request) = task else {
                panic!("a prepared code-check prefix cannot cross literal release");
            };
            assert!(matches!(&request.kind,
                SystemTaskKind::CheckProcessCode { module: actual }
                    if actual == module));
            assert_eq!(request.public_predecessors, *predecessors);
            prepared.requests.push(request);
        }
        std::mem::take(&mut prepared.requests)
    }

    /// Probe the original internal CPC without withdrawing its reply source.
    #[doc(hidden)]
    pub fn has_retained_load_code_check(
        &self,
        module: &erly_symbols::Atom,
        coordinator: &Pid,
    ) -> bool {
        self.rare_opt().is_some_and(|rare| {
            rare.pending_internal_system_tasks.iter().any(|request| {
                matches!(request, PendingInternalSystemTask::CodeCheck(request)
                        if matches!(&request.kind,
                            SystemTaskKind::CheckProcessCode { module: requested }
                                if requested.atom() == module)
                            && request.reply.destination_pid() == coordinator)
            })
        }) || self.inbox.has_retained_load_code_check(module, coordinator)
    }

    /// Withdraw only the root-free CPC owed to an exact retained load runner.
    ///
    /// The scheduler first qualifies the original load operation and scans its
    /// saved execution. Public SystemTasks and unrelated internal requests stay
    /// installed. Publication needs no new result or graph allocation.
    #[doc(hidden)]
    pub fn take_retained_load_code_check(
        &mut self,
        module: &erly_symbols::Atom,
        coordinator: &Pid,
    ) -> Option<crate::PreparedResidentSignalDelivery> {
        if let Some(rare) = self.rare_opt_mut()
            && let Some(index) = rare
                .pending_internal_system_tasks
                .iter()
                .position(|request| {
                    matches!(request, PendingInternalSystemTask::CodeCheck(request)
                            if matches!(&request.kind,
                                SystemTaskKind::CheckProcessCode { module: requested }
                                    if requested.atom() == module)
                                && request.reply.destination_pid() == coordinator)
                })
        {
            let PendingInternalSystemTask::CodeCheck(request) =
                rare.pending_internal_system_tasks.remove(index)
            else {
                unreachable!("the retained-load probe selected a code check")
            };
            return Some(request.reply);
        }
        self.inbox
            .take_retained_load_code_check(module, coordinator)
    }

    /// Prepare the original internal code-check prefix and withdrawal storage.
    #[doc(hidden)]
    pub fn prepare_internal_system_code_check_modules(
        &self,
    ) -> Result<PreparedInternalSystemCodeChecks, std::collections::TryReserveError> {
        let pending = self.rare_opt().map_or(&[][..], |rare| {
            rare.pending_internal_system_tasks.as_slice()
        });
        let count = pending
            .iter()
            .take_while(|request| matches!(request, PendingInternalSystemTask::CodeCheck(_)))
            .count();
        let mut modules = Vec::new();
        modules.try_reserve_exact(count)?;
        let mut requests = Vec::new();
        requests.try_reserve_exact(count)?;
        for task in &pending[..count] {
            let PendingInternalSystemTask::CodeCheck(request) = task else {
                unreachable!("the prefix contains code checks only")
            };
            let SystemTaskKind::CheckProcessCode { module } = &request.kind else {
                unreachable!("purge fanout admits only canonical code checks")
            };
            modules.push((module.clone(), request.public_predecessors));
        }
        Ok(PreparedInternalSystemCodeChecks { modules, requests })
    }

    /// Snapshot accepted selected code-check replies without removing roots.
    #[doc(hidden)]
    pub fn prepare_selected_pending_system_code_checks(
        &self,
    ) -> Result<Vec<SelectedPendingSystemTask>, PendingSystemTaskPreparationRejection> {
        if self.has_pending_owned_system_task_ids() {
            return Err(PendingSystemTaskPreparationRejection::OwnedRequestId);
        }
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_code_checks.as_slice());
        let mut prepared = Vec::new();
        let count = self.selected_code_check_prefix_len();
        prepared.try_reserve_exact(count)?;
        prepared.extend(
            pending[..count]
                .iter()
                .map(|request| SelectedPendingSystemTask {
                    request_id: request.request_id.word(),
                    requester: request.requester.clone(),
                    kind: crate::SystemTaskKind::CheckProcessCode {
                        module: request.module.clone(),
                    },
                }),
        );
        Ok(prepared)
    }

    /// Capture or advance the finite dependency of the oldest literal release.
    ///
    /// A later request generation never replaces the captured original one.
    /// Readiness therefore permits collection once that original holder ends,
    /// even if another persistent-term call has since started.
    #[doc(hidden)]
    pub fn advance_persistent_literal_release_dependency(
        &mut self,
        current: Option<std::num::NonZeroU64>,
    ) -> bool {
        let Some(PendingInternalSystemTask::LiteralRelease(request)) = self
            .rare_opt_mut()
            .and_then(|rare| rare.pending_internal_system_tasks.first_mut())
        else {
            return false;
        };
        if request.public_predecessors != 0 {
            return false;
        }
        if request.kind == crate::RuntimeLiteralReleaseKind::Module {
            request.dependency = PersistentLiteralReleaseDependency::Ready;
            return true;
        }
        request.dependency = match (request.dependency, current) {
            (PersistentLiteralReleaseDependency::Uncaptured, Some(generation)) => {
                PersistentLiteralReleaseDependency::PersistentTerm(generation)
            }
            (PersistentLiteralReleaseDependency::Uncaptured, None) => {
                PersistentLiteralReleaseDependency::Ready
            }
            (PersistentLiteralReleaseDependency::PersistentTerm(original), current)
                if current != Some(original) =>
            {
                PersistentLiteralReleaseDependency::Ready
            }
            (dependency, _) => dependency,
        };
        request.dependency == PersistentLiteralReleaseDependency::Ready
    }

    /// Whether the original internal-task front is a literal release.
    #[must_use]
    #[doc(hidden)]
    pub fn has_pending_persistent_literal_release(&self) -> bool {
        self.rare_opt().is_some_and(|rare| {
            matches!(
                rare.pending_internal_system_tasks.first(),
                Some(PendingInternalSystemTask::LiteralRelease(_))
            )
        })
    }

    /// Whether the oldest release must let this exact original holder progress.
    #[must_use]
    #[doc(hidden)]
    pub fn persistent_literal_release_waits_for(&self, generation: std::num::NonZeroU64) -> bool {
        self.rare_opt().is_some_and(|rare| {
            matches!(rare.pending_internal_system_tasks.first(),
                Some(PendingInternalSystemTask::LiteralRelease(request))
                    if request.public_predecessors == 0
                        && request.dependency ==
                            PersistentLiteralReleaseDependency::PersistentTerm(generation))
        })
    }

    /// Borrow the ready source without consuming its retry or FIFO position.
    #[must_use]
    #[doc(hidden)]
    pub fn ready_persistent_literal_release(&self) -> Option<&dreamvm_term::ResidentLiteralArea> {
        match self.rare_opt()?.pending_internal_system_tasks.first()? {
            PendingInternalSystemTask::LiteralRelease(request)
                if request.public_predecessors == 0
                    && request.dependency == PersistentLiteralReleaseDependency::Ready =>
            {
                Some(&request.source)
            }
            _ => None,
        }
    }

    /// Whether the original retained CLA signal has an OTP queue successor
    /// now, including an arrival accepted during a physical retry.
    #[must_use]
    #[doc(hidden)]
    pub fn persistent_literal_release_has_following_entry(&self) -> bool {
        let Some(PendingInternalSystemTask::LiteralRelease(request)) = self
            .rare_opt()
            .and_then(|rare| rare.pending_internal_system_tasks.first())
        else {
            return false;
        };
        self.inbox
            .literal_release_has_following_otp_entry(request.unread_frontier)
    }

    /// Begin or resume one semantic CLA handler slice. The caller supplies
    /// whether the retained signal has any later OTP message-queue entry at
    /// this invocation, matching `sig->next` in the adjustment arm.
    #[doc(hidden)]
    pub fn begin_persistent_literal_release_semantic_slice(&mut self, has_following_entry: bool) {
        let Some(rare) = self.rare_opt_mut() else {
            return;
        };
        let cold = &mut *rare.cold;
        let Some(PendingInternalSystemTask::LiteralRelease(request)) =
            cold.pending_internal_system_tasks.first_mut()
        else {
            return;
        };
        if !request.unread_slice_open {
            request.unread_slice_open = true;
            request.unread_slice_raw_units = 1;
            request.unread_slice_messages = 0;
            // A true budget slice reenters handle_cla and its enclosing
            // non-message arm. Physical retries leave both entry units in
            // the original receipt instead.
            cold.signal_count_units = cold.signal_count_units.saturating_add(2);
            cold.signal_adjustment_raw_units = cold.signal_adjustment_raw_units.saturating_add(1);
            if let Some(budget) = cold.signal_invocation.as_mut() {
                budget.current_raw_limit = budget.current_raw_limit.saturating_add(1);
                budget.absolute_raw_limit = budget.absolute_raw_limit.max(budget.current_raw_limit);
            }
        }
        if request.unread_slice_raw_limit.is_none()
            && let Some(budget) = cold.signal_invocation
        {
            let minimum = 4 * OTP_SIGNAL_CONTEXT_REDS / 6;
            let remaining = budget
                .current_raw_limit
                .saturating_sub(cold.signal_count_units)
                .saturating_add(1);
            request.unread_slice_raw_limit = Some(if has_following_entry {
                minimum
            } else {
                remaining.max(minimum)
            });
        }
    }

    /// Complete only the CLA semantic slice that reached its real raw limit.
    /// The frozen message cursor remains on the same original request.
    #[doc(hidden)]
    pub fn finish_persistent_literal_release_semantic_slice(&mut self) {
        let Some(rare) = self.rare_opt_mut() else {
            panic!("CLA budget yield belongs to the original release request");
        };
        let Some(PendingInternalSystemTask::LiteralRelease(request)) =
            rare.pending_internal_system_tasks.first_mut()
        else {
            panic!("CLA budget yield belongs to the original release request");
        };
        request.unread_slice_open = false;
        request.unread_slice_raw_limit = None;
        request.unread_slice_raw_units = 0;
        request.unread_slice_messages = 0;
        if let Some(budget) = rare.signal_invocation.as_mut() {
            budget.slice_yield = true;
        }
    }

    /// The post-unread check's one entry unit and exact four-unit reduction
    /// receipt must fit this handler slice before its result commits.
    #[must_use]
    #[doc(hidden)]
    pub fn persistent_literal_release_gc_need_fits(&self, check_reductions: u32) -> bool {
        let Some(PendingInternalSystemTask::LiteralRelease(request)) = self
            .rare_opt()
            .and_then(|rare| rare.pending_internal_system_tasks.first())
        else {
            return false;
        };
        request.unread_gc_need_deferred_once
            || request.unread_slice_raw_limit.is_none_or(|limit| {
                request
                    .unread_slice_raw_units
                    .saturating_add(1)
                    .saturating_add(u64::from(check_reductions).saturating_mul(4))
                    <= limit
            })
    }

    /// A check that cannot fit still commits OTP's one raw check unit, then
    /// yields the same original CLA signal without publishing its result.
    #[doc(hidden)]
    pub fn defer_persistent_literal_release_gc_need(&mut self) {
        let Some(rare) = self.rare_opt_mut() else {
            panic!("deferred CLA check retains its original receipt");
        };
        let Some(PendingInternalSystemTask::LiteralRelease(request)) =
            rare.pending_internal_system_tasks.first_mut()
        else {
            panic!("deferred CLA check retains its original request");
        };
        request.unread_slice_raw_units = request.unread_slice_raw_units.saturating_add(1);
        request.unread_gc_need_deferred_once = true;
        rare.signal_count_units = rare.signal_count_units.saturating_add(1);
        rare.signal_adjustment_raw_units = rare.signal_adjustment_raw_units.saturating_add(1);
        if let Some(budget) = rare.signal_invocation.as_mut() {
            budget.current_raw_limit = budget.current_raw_limit.saturating_add(1);
            budget.absolute_raw_limit = budget.absolute_raw_limit.max(budget.current_raw_limit);
        }
        self.finish_persistent_literal_release_semantic_slice();
    }

    /// Frozen message-lane progress for the same original release signal.
    #[must_use]
    #[doc(hidden)]
    pub fn persistent_literal_release_scan_state(
        &mut self,
    ) -> Option<PersistentLiteralReleaseScanState> {
        let Some(PendingInternalSystemTask::LiteralRelease(request)) =
            self.rare_opt()?.pending_internal_system_tasks.first()
        else {
            return None;
        };
        let state = PersistentLiteralReleaseScanState {
            frontier: request.unread_frontier,
            cursors: request.unread_cursors,
            partial: request.unread_partial,
            budget: request.unread_slice_raw_limit.map(|limit| {
                dreamvm_term::RegionSetLiteralMessageBudget {
                    remaining_raw_units: limit.saturating_sub(request.unread_slice_raw_units),
                    scanned_messages_in_slice: request.unread_slice_messages,
                }
            }),
        };
        if !request.unread_started {
            let Some(PendingInternalSystemTask::LiteralRelease(request)) = self
                .rare_opt_mut()
                .and_then(|rare| rare.pending_internal_system_tasks.first_mut())
            else {
                unreachable!("the original release front remains installed")
            };
            request.unread_started = true;
        }
        Some(state)
    }

    /// Retain the exact semantic progress returned by an unread literal pass.
    #[doc(hidden)]
    pub fn record_persistent_literal_release_message_progress(
        &mut self,
        progress: &[dreamvm_term::RegionSetLiteralMessageProgress],
    ) {
        let Some(rare) = self.rare_opt_mut() else {
            panic!("unread-copy progress belongs to the original release front");
        };
        let Some(PendingInternalSystemTask::LiteralRelease(request)) =
            rare.pending_internal_system_tasks.first_mut()
        else {
            panic!("unread-copy progress belongs to the original release front");
        };
        let added = request.record_message_progress(progress);
        rare.signal_count_units = rare.signal_count_units.saturating_add(added);
        self.extend_signal_adjustment_limit(added);
    }

    /// Whether the original unread pass already completed the semantic
    /// literal-area GC-need check.
    #[must_use]
    #[doc(hidden)]
    pub fn persistent_literal_release_gc_need(&self) -> Option<bool> {
        let PendingInternalSystemTask::LiteralRelease(request) =
            self.rare_opt()?.pending_internal_system_tasks.first()?
        else {
            return None;
        };
        request.unread_gc_need
    }

    /// Whether the original CLA unread pass has finished its semantic
    /// reference check and may let the enclosing signal fold continue.
    #[must_use]
    #[doc(hidden)]
    pub fn persistent_literal_release_signal_check_complete(&self) -> bool {
        self.persistent_literal_release_gc_need().is_some()
    }

    /// Record the semantic check once and add its raw OTP units to the same
    /// selected signal-fold receipt as unread-message work.
    #[doc(hidden)]
    pub fn record_persistent_literal_release_gc_need(
        &mut self,
        needs_gc: bool,
        check_reductions: u32,
    ) {
        let Some(rare) = self.rare_opt_mut() else {
            panic!("literal GC-need progress belongs to the original release front");
        };
        let Some(PendingInternalSystemTask::LiteralRelease(request)) =
            rare.pending_internal_system_tasks.first_mut()
        else {
            panic!("literal GC-need progress belongs to the original release front");
        };
        assert!(
            request.unread_gc_need.replace(needs_gc).is_none(),
            "one unread literal pass checks its GC need once"
        );
        let check_units = u64::from(check_reductions).saturating_mul(4);
        rare.signal_count_units = rare
            .signal_count_units
            .saturating_add(1)
            .saturating_add(check_units);
        self.extend_signal_adjustment_limit(1 + check_units);
        self.inbox.retire_literal_release_continuation();
    }

    /// Native progress of the same ready request, without moving its source.
    #[must_use]
    #[doc(hidden)]
    pub fn persistent_literal_release_native_phase(
        &self,
    ) -> Option<PersistentLiteralReleaseNativePhase> {
        self.ready_persistent_literal_release()?;
        let PendingInternalSystemTask::LiteralRelease(request) =
            self.rare_opt()?.pending_internal_system_tasks.first()?
        else {
            unreachable!("the ready source belongs to the same literal request")
        };
        Some(request.native_phase)
    }

    /// Publish progress only on the original ready native request.
    ///
    /// # Panics
    /// Panics if the original accepted front is not ready.
    #[doc(hidden)]
    pub fn set_persistent_literal_release_native_phase(
        &mut self,
        phase: PersistentLiteralReleaseNativePhase,
    ) {
        assert!(self.ready_persistent_literal_release().is_some());
        let PendingInternalSystemTask::LiteralRelease(request) = self
            .rare_opt_mut()
            .unwrap()
            .pending_internal_system_tasks
            .first_mut()
            .unwrap()
        else {
            unreachable!("the ready source belongs to the same literal request")
        };
        request.native_phase = phase;
    }

    /// A native Major has completed and its following literal copy must retain
    /// the original mature heap, including across allocation refusal.
    #[must_use]
    #[doc(hidden)]
    pub fn persistent_literal_release_freezes_source(&self) -> bool {
        self.rare_opt().is_some_and(|rare| {
            matches!(
                rare.pending_internal_system_tasks.first(),
                Some(PendingInternalSystemTask::LiteralRelease(request))
                    if request.unread_started
                        || matches!(request.native_phase, PersistentLiteralReleaseNativePhase::Copy { .. })
            )
        })
    }

    /// Move the ready original source into its scheduler-owned collection seat.
    #[doc(hidden)]
    pub fn take_ready_persistent_literal_release(
        &mut self,
    ) -> Option<PendingPersistentLiteralRelease> {
        let rare = self.rare_opt_mut()?;
        if !matches!(rare.pending_internal_system_tasks.first(),
            Some(PendingInternalSystemTask::LiteralRelease(request))
                if request.public_predecessors == 0
                    && request.dependency == PersistentLiteralReleaseDependency::Ready)
        {
            return None;
        }
        let PendingInternalSystemTask::LiteralRelease(request) =
            rare.pending_internal_system_tasks.remove(0)
        else {
            unreachable!("the ready probe selected the original literal release")
        };
        Some(request)
    }

    /// Refresh preadmitted code-check IDs after the same exclusive collection.
    /// Count, order, requester and module remain exact; only moved roots change.
    ///
    /// # Panics
    ///
    /// Panics if the prepared cohort differs in count, order, requester, or
    /// module from the original requests held by the same lease.
    #[doc(hidden)]
    pub fn refresh_selected_pending_system_code_checks_after_collection(
        &self,
        prepared: &mut [SelectedPendingSystemTask],
    ) {
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_code_checks.as_slice());
        assert_eq!(self.selected_code_check_prefix_len(), prepared.len());
        for (request, snapshot) in pending.iter().zip(prepared) {
            assert_eq!(request.requester, snapshot.requester);
            assert!(
                matches!(&snapshot.kind, crate::SystemTaskKind::CheckProcessCode { module } if module == &request.module)
            );
            snapshot.request_id = request.request_id.word();
        }
    }

    /// Remove the exact selected code checks after every publication carrier
    /// has been prepared.
    #[doc(hidden)]
    pub fn commit_selected_pending_system_code_checks(
        &mut self,
        prepared: &[SelectedPendingSystemTask],
    ) {
        let pending = self
            .rare_opt()
            .map_or(&[][..], |rare| rare.pending_system_code_checks.as_slice());
        assert_eq!(self.selected_code_check_prefix_len(), prepared.len());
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
            rare.pending_system_code_checks.drain(..prepared.len());
            let mut after_release = false;
            for request in &mut rare.pending_internal_system_tasks {
                after_release |= matches!(request, PendingInternalSystemTask::LiteralRelease(_));
                if after_release
                    && !matches!(
                        request,
                        PendingInternalSystemTask::MessageQueueDataConversion(_)
                    )
                {
                    request.set_public_predecessors(
                        request
                            .public_predecessors()
                            .checked_sub(prepared.len())
                            .expect("completed public checks precede the retained suffix"),
                    );
                }
            }
        }
    }

    /// Admit one exact recipient timer slot before any wheel publication.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_recipient_bif_timer(
        &mut self,
    ) -> Result<std::sync::Weak<dyn dreamvm_timer::RecipientTimerRetirement>, ()> {
        if self.rare.is_none() {
            self.rare =
                Some(ProcessRareStateBox::try_new(self.identity_domain.clone()).map_err(|_| ())?);
        }
        let domain = self.identity_domain.clone();
        let cohort = self
            .rare
            .as_deref_mut()
            .expect("admitted cold timer state")
            .recipient_bif_timers
            .get_or_insert_with(|| Arc::new(RecipientBifTimerCohort::new(domain)));
        cohort
            .entries
            .lock()
            .expect("recipient timer cohort lock")
            .timers
            .try_reserve(1)
            .map_err(|_| ())?;
        Ok(self.recipient_bif_timer_retirement())
    }

    /// Borrow weak retirement from the original preadmitted timer cohort.
    #[doc(hidden)]
    pub fn recipient_bif_timer_retirement(
        &self,
    ) -> std::sync::Weak<dyn dreamvm_timer::RecipientTimerRetirement> {
        let cohort = self
            .rare_opt()
            .and_then(|rare| rare.recipient_bif_timers.as_ref())
            .expect("prepared timer cohort");
        Arc::downgrade(cohort) as std::sync::Weak<dyn dreamvm_timer::RecipientTimerRetirement>
    }

    /// Commit an admitted timer slot under the same original recipient.
    #[doc(hidden)]
    pub fn commit_recipient_bif_timer(&mut self, reference: DreamRef, timer: ResidentBifTimer) {
        let cohort = &self
            .rare
            .as_deref_mut()
            .expect("prepared timer cohort")
            .recipient_bif_timers
            .as_ref()
            .expect("admitted timer cohort");
        let mut entries = cohort.entries.lock().expect("recipient timer cohort lock");
        assert!(
            entries.timers.entries.len() < entries.timers.entries.capacity(),
            "recipient timer capacity is preadmitted"
        );
        let paused = matches!(&timer, ResidentBifTimer::Paused(_));
        assert!(
            entries.timers.insert(reference, timer).is_none(),
            "one exact active timer owns its cohort slot"
        );
        entries.paused += usize::from(paused);
        drop(entries);
    }

    /// Observe an unfired original receive deadline and its moved-home receipt.
    #[doc(hidden)]
    pub fn receive_timer_pause_snapshot(
        &self,
    ) -> Option<(DreamRef, Option<dreamvm_timer::TimerWheelRetirementReceipt>)> {
        if self.receive_timed_out.is_some() {
            return None;
        }
        let reference = self.receive_timer.as_ref()?;
        let receipt = self
            .rare_opt()
            .and_then(|rare| rare.timer_cancellations.as_ref())
            .and_then(|entries| {
                entries
                    .iter()
                    .flatten()
                    .find(|entry| entry.timer_ref == *reference)
            })
            .map(|entry| entry.retirement.clone());
        Some((reference.clone(), receipt))
    }

    /// Snapshot active timer identities before admitting an owner transition.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_recipient_active_timer_snapshot(
        &self,
    ) -> Result<Vec<(DreamRef, dreamvm_timer::TimerWheelRetirementReceipt)>, ()> {
        let Some(cohort) = self
            .rare_opt()
            .and_then(|rare| rare.recipient_bif_timers.as_ref())
        else {
            return Ok(Vec::new());
        };
        let entries = cohort.entries.lock().expect("recipient timer cohort lock");
        let mut timers = Vec::new();
        timers
            .try_reserve_exact(entries.timers.len())
            .map_err(|_| ())?;
        for (reference, timer) in entries.timers.iter() {
            if let ResidentBifTimer::Active { wheel } = timer {
                timers.push((reference.clone(), wheel.clone()));
            }
        }
        Ok(timers)
    }

    /// Settle the exact original wheel removal outside the cohort lock.
    #[doc(hidden)]
    pub fn commit_recipient_timer_pause(
        &mut self,
        reference: &DreamRef,
        timer: Option<dreamvm_timer::PausedTimer>,
    ) {
        if self.receive_timer.as_ref() == Some(reference) {
            if let Some(timer) = timer {
                assert_eq!(timer.original_ref(), reference);
                assert_eq!(timer.kind(), dreamvm_timer::DeliveryKind::ReceiveTimeout);
                assert!(
                    self.receive_timed_out.is_none(),
                    "a committed expiry cannot pause"
                );
                self.receive_timer = None;
                assert!(
                    self.rare_mut()
                        .paused_receive_timer
                        .replace(timer)
                        .is_none(),
                    "one original receive timer"
                );
            }
            return;
        }
        let Some(cohort) = self
            .rare_opt()
            .and_then(|rare| rare.recipient_bif_timers.as_ref())
        else {
            assert!(
                timer.is_none(),
                "a live original recipient retains its admitted cohort"
            );
            return;
        };
        let mut entries = cohort.entries.lock().expect("recipient timer cohort lock");
        if let Some(timer) = timer {
            assert_eq!(timer.original_ref(), reference);
            assert!(
                matches!(
                    entries.timers.get(reference),
                    Some(ResidentBifTimer::Active { .. })
                ),
                "successful pause retains exact original active membership"
            );
            entries
                .timers
                .insert(reference.clone(), ResidentBifTimer::Paused(timer));
            entries.paused += 1;
        } else {
            assert!(!matches!(
                entries.timers.get(reference),
                Some(ResidentBifTimer::Paused(_))
            ));
            entries.timers.remove(reference);
        }
    }

    /// Retain old-home pause requests under the original signal-fold owner.
    #[doc(hidden)]
    pub fn install_resident_timer_pauses(
        &mut self,
        request: ResidentSignalFoldRequest,
        pauses: Vec<crate::table::PreparedResidentTimerPause>,
    ) {
        let holder = self
            .rare_mut()
            .resident_signal_fold
            .as_mut()
            .expect("original suspension fold");
        assert_eq!(holder.request, request);
        assert!(holder.timer_pauses.is_none());
        holder.timer_pauses = Some(pauses);
    }

    /// Borrow no foreign owner while advancing the exact original pause receipts.
    #[doc(hidden)]
    pub fn take_resident_timer_pauses(
        &mut self,
        request: ResidentSignalFoldRequest,
    ) -> Option<Vec<crate::table::PreparedResidentTimerPause>> {
        let holder = self
            .rare_mut()
            .resident_signal_fold
            .as_mut()
            .expect("original suspension fold");
        assert_eq!(holder.request, request);
        holder.timer_pauses.take()
    }

    /// Number of sole paused payloads to admit before final release.
    #[doc(hidden)]
    pub fn recipient_paused_timer_count(&self) -> usize {
        usize::from(
            self.rare_opt()
                .is_some_and(|rare| rare.paused_receive_timer.is_some()),
        ) + self
            .rare_opt()
            .and_then(|rare| rare.recipient_bif_timers.as_ref())
            .map_or(0, |cohort| {
                cohort
                    .entries
                    .lock()
                    .expect("recipient timer cohort lock")
                    .paused
            })
    }

    /// Move the original paused cohort only after complete rearm admission.
    #[doc(hidden)]
    pub fn take_recipient_paused_timers(&mut self, timers: &mut Vec<dreamvm_timer::PausedTimer>) {
        if let Some(timer) = self
            .rare_opt_mut()
            .and_then(|rare| rare.paused_receive_timer.take())
        {
            assert!(
                timers.len() < timers.capacity(),
                "complete paused receive capacity"
            );
            timers.push(timer);
        }
        let Some(cohort) = self
            .rare_opt()
            .and_then(|rare| rare.recipient_bif_timers.as_ref())
        else {
            return;
        };
        let mut entries = cohort.entries.lock().expect("recipient timer cohort lock");
        assert!(
            entries
                .timers
                .values()
                .all(|timer| matches!(timer, ResidentBifTimer::Paused(_))),
            "final release follows every original active pause receipt"
        );
        assert!(
            timers.capacity() - timers.len() >= entries.timers.len(),
            "complete paused payload capacity"
        );
        for (_, timer) in entries.timers.drain() {
            let ResidentBifTimer::Paused(timer) = timer else {
                unreachable!("qualified original paused cohort")
            };
            timers.push(timer);
        }
        entries.paused = 0;
    }

    /// Whether removing this suspender's whole count is the final timer release.
    #[doc(hidden)]
    pub fn suspender_exit_releases_timers(&self, suspender: &Pid) -> bool {
        self.rare_opt().is_some_and(|rare| {
            rare.suspenders.len() == 1 && rare.suspenders.contains_key(suspender)
        }) && self.has_suspension_timer_custody()
    }

    /// Actual retained timer custody which must settle before execution resumes.
    #[doc(hidden)]
    pub fn has_suspension_timer_custody(&self) -> bool {
        self.recipient_paused_timer_count() != 0 || self.has_pending_suspension_timer_pause()
    }

    #[doc(hidden)]
    pub fn has_pending_suspension_timer_pause(&self) -> bool {
        self.rare_opt()
            .and_then(|rare| rare.resident_signal_fold.as_ref())
            .is_some_and(|holder| holder.timer_pauses.is_some())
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

    /// Read the caller-owned nested count without consulting another owner.
    #[doc(hidden)]
    pub fn selected_suspend_origin_count(&self, target: &Pid) -> u32 {
        self.rare_opt()
            .and_then(|rare| rare.suspending.get(target))
            .copied()
            .unwrap_or(0)
    }

    /// Admit one origin increment and its exact exit-release routing marker.
    #[doc(hidden)]
    pub fn prepare_selected_suspend_origin(
        &mut self,
        target: Pid,
        unless_suspending: bool,
        remote: bool,
    ) -> Result<Option<PreparedSelectedSuspendOrigin>, SelectedSuspendRejection> {
        let previous = self.selected_suspend_origin_count(&target);
        if unless_suspending && previous != 0 {
            return Ok(None);
        }
        let next = previous
            .checked_add(1)
            .ok_or(SelectedSuspendRejection::SystemLimit)?;
        if self.rare.is_none() {
            self.rare = Some(
                ProcessRareStateBox::try_new(self.identity_domain.clone())
                    .map_err(|_| SelectedSuspendRejection::SystemLimit)?,
            );
        }
        let rare = self
            .rare
            .as_deref_mut()
            .expect("admitted origin retains its cold state");
        if previous == 0 {
            rare.active_suspends
                .try_reserve(1)
                .map_err(|_| SelectedSuspendRejection::SystemLimit)?;
            rare.suspending
                .try_reserve(1)
                .map_err(|_| SelectedSuspendRejection::SystemLimit)?;
        }
        if remote && !rare.suspending_remote.contains(&target) {
            rare.suspending_remote
                .try_reserve(1)
                .map_err(|_| SelectedSuspendRejection::SystemLimit)?;
        }
        Ok(Some(PreparedSelectedSuspendOrigin {
            target,
            previous,
            next,
            remote,
        }))
    }

    /// Publish an admitted caller count before its target request becomes visible.
    #[doc(hidden)]
    pub fn commit_selected_suspend_origin(&mut self, origin: PreparedSelectedSuspendOrigin) {
        assert_eq!(
            self.selected_suspend_origin_count(&origin.target),
            origin.previous
        );
        let rare = self.rare_mut();
        if origin.remote {
            rare.suspending_remote.insert(origin.target.clone());
        }
        rare.suspending.insert(origin.target, origin.next);
    }

    /// Mark a first hold active only after its exact owner reply reaches this caller.
    #[doc(hidden)]
    pub fn activate_selected_suspend_origin(&mut self, target: &Pid) {
        if self.selected_suspend_origin_count(target) != 0 {
            self.rare_mut().active_suspends.insert(target.clone());
        }
    }

    /// Release one caller count after resume or a refused target increment.
    #[doc(hidden)]
    pub fn release_selected_suspend_origin(&mut self, target: &Pid) {
        let Some(rare) = self.rare_opt_mut() else {
            return;
        };
        let Some(count) = rare.suspending.get_mut(target) else {
            return;
        };
        assert!(*count != 0, "published suspension counts are positive");
        *count -= 1;
        if *count == 0 {
            rare.suspending.remove(target);
            rare.active_suspends.remove(target);
            rare.suspending_remote.remove(target);
        }
    }

    /// Retire every caller count when the canonical target is gone.
    #[doc(hidden)]
    pub fn retire_selected_suspend_origin(&mut self, target: &Pid) {
        if let Some(rare) = self.rare_opt_mut() {
            rare.suspending.remove(target);
            rare.active_suspends.remove(target);
            rare.suspending_remote.remove(target);
        }
    }

    /// Prepare one target-owned suspend hold without publishing its count.
    ///
    /// The receipt retains only canonical identity and scalar counts. Allocation
    /// failure and counter exhaustion both leave the relationship unchanged.
    #[doc(hidden)]
    pub fn prepare_selected_suspend_hold(
        &mut self,
        suspender: Pid,
    ) -> Result<PreparedSelectedSuspendHold, SelectedSuspendRejection> {
        let previous = self
            .rare_opt()
            .and_then(|rare| rare.suspenders.get(&suspender))
            .copied()
            .unwrap_or(0);
        let count = previous
            .checked_add(1)
            .ok_or(SelectedSuspendRejection::SystemLimit)?;
        let total = self
            .suspend_count()
            .checked_add(1)
            .ok_or(SelectedSuspendRejection::SystemLimit)?;
        if self.rare.is_none() {
            self.rare = Some(
                ProcessRareStateBox::try_new(self.identity_domain.clone())
                    .map_err(|_| SelectedSuspendRejection::SystemLimit)?,
            );
        }
        if previous == 0 {
            self.rare
                .as_deref_mut()
                .expect("successful cold-state admission installs its box")
                .suspenders
                .try_reserve(1)
                .map_err(|_| SelectedSuspendRejection::SystemLimit)?;
        }
        Ok(PreparedSelectedSuspendHold {
            suspender,
            previous,
            count,
            total,
        })
    }

    /// Publish one admitted hold under the same target owner.
    #[doc(hidden)]
    pub fn commit_selected_suspend_hold(&mut self, hold: PreparedSelectedSuspendHold) -> u32 {
        let current = self
            .rare_opt()
            .and_then(|rare| rare.suspenders.get(&hold.suspender))
            .copied()
            .unwrap_or(0);
        assert_eq!(
            current, hold.previous,
            "suspend admission retains its exact owner"
        );
        assert_eq!(self.suspend_count() + 1, hold.total);
        self.rare_mut()
            .suspenders
            .insert(hold.suspender, hold.count);
        hold.total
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
        let pending_fragment_spans = self.pending_signal_fold_fragment_span_count();
        self.inbox
            .push_signal_with_pending_fragment_spans(signal, pending_fragment_spans);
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
    pub fn next_signal(&mut self, encode_fenced: bool) -> Option<Signal> {
        self.inbox.next_signal(encode_fenced)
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

    /// Whether arrival-ordered control work remains after accepted data builders.
    #[doc(hidden)]
    pub fn has_pending_control_signals(&self) -> bool {
        self.inbox.has_pending_control_signals()
    }

    /// Whether selected scheduler service must accept queued system work.
    #[doc(hidden)]
    pub fn has_pending_system_task_signal(&self) -> bool {
        self.inbox.has_system_task_signal()
    }

    /// Whether owner service owes an ordered primitive Port connect grant.
    #[doc(hidden)]
    pub fn has_pending_primitive_port_connect_grant(&self) -> bool {
        self.inbox.has_pending_primitive_port_connect_grant()
    }

    /// Whether a direct kill must preempt selected parked owner service.
    #[doc(hidden)]
    pub fn has_high_priority_signal(&self) -> bool {
        self.inbox.has_pending_direct_kill()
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
            .has_pending_trap_interrupt_exit(self.flags.trap_exit, |from| self.link_is_active(from))
    }

    /// Whether owner-served signal work owes an ordered liveness answer.
    #[doc(hidden)]
    pub fn has_pending_process_liveness_barrier(&self) -> bool {
        self.inbox.has_pending_process_liveness_barrier()
    }

    /// Complete admitted control replies for this process's retained hard load.
    ///
    /// Only the exact hard `code:load_binary/3` scan may serve its own reply
    /// fences while fatal signals remain deferred. The scheduler first installs
    /// accepted staged ingress under its ordinary guarded owner authority.
    /// Unrelated replies, fatal exits, and mailbox entries remain untouched.
    /// Returns the number of exact caller waits settled by this service.
    #[doc(hidden)]
    pub fn complete_retained_hard_load_liveness_replies(&mut self) -> usize {
        let Some(scan) = self
            .rare
            .as_ref()
            .and_then(|rare| rare.pending_purge_scan.as_ref())
        else {
            return 0;
        };
        if !scan.is_hard || scan.purpose != PendingPurgePurpose::ResumeLoadBinary {
            return 0;
        }
        let mut settled = 0;
        for (_, wait) in &scan.replies {
            if let Some(fence) = self.inbox.take_hard_load_liveness_reply(wait) {
                fence.complete();
                settled += 1;
            }
        }
        settled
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
        self.inbox
            .pending_fatal_exit(self.flags.trap_exit, |from| self.link_is_active(from))
    }

    /// Whether a linked exit from `from` still has an effect: the link is held
    /// and not mid-unlink, the same test the ordered signal fold applies.
    fn link_is_active(&self, from: &Pid) -> bool {
        self.rare_opt().is_some_and(|rare| {
            rare.links.contains(from) && !rare.links_unlinking.contains_key(from)
        })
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
        self.push_saved_call(SavedCallEvent::Mfa(
            module.atom().clone(),
            function.atom().clone(),
            arity,
        ));
    }

    /// Record one committed event in the original bounded history.
    /// Sensitive execution preserves the existing history without appending.
    pub fn push_saved_call(&mut self, event: SavedCallEvent) {
        if self.flags.sensitive {
            return;
        }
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
        buf.push_back(event);
    }

    /// Try to consume one complete classified batch into an I/O reply waiter.
    ///
    /// The waiter is removed first. Only that successful one-shot admission
    /// permits selection of the reply body. A miss returns the entire batch,
    /// including its payload and optional trace-label roles, unchanged for
    /// ordinary mailbox installation.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns exact move-only publication owners without another allocation"
    )]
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

    /// Whether a newly delivered message uses an attached off-heap fragment.
    /// The production B5 mailbox uses heap-owned entries, so this remains
    /// `false` even when `message_queue_data` requests off-heap accounting.
    /// Attachment requires its own complete selected ownership cut.
    #[inline]
    fn message_stored_off_heap(&self) -> bool {
        false
    }

    /// Residency to use for a deferred mailbox builder installed right now.
    /// This is the same policy ordinary message copy observes, exposed for the
    /// scheduler-owned builder seam so construction starts in its final home.
    #[doc(hidden)]
    pub fn deferred_message_stored_off_heap(&self) -> bool {
        self.message_stored_off_heap()
    }

    /// Pop the next high-priority signal (a direct kill) for the receive-time
    /// drain. See [`Inbox::pop_high_prio_signal`].
    pub fn pop_high_prio_signal(&mut self, encode_fenced: bool) -> Option<Signal> {
        self.inbox.pop_high_prio_signal(encode_fenced)
    }

    /// Take the first arrival-ordered signal entry (with its slot index) for the
    /// receive-time drain to fold in place. See
    /// [`Inbox::take_next_queued_signal`].
    pub fn take_next_queued_signal(&mut self, encode_fenced: bool) -> Option<(usize, Signal)> {
        self.inbox.take_next_queued_signal(encode_fenced)
    }

    /// Settle a non-converting drained signal's vacated slot. See
    /// [`Inbox::discard_signal_slot`].
    pub fn discard_signal_slot(&mut self, index: usize) {
        self.inbox.discard_signal_slot(index);
    }

    /// Reset this process's active seq_trace token to `[]` (OTP
    /// `SEQ_TRACE_TOKEN(c_p) = NIL`). DREAM represents the empty token as
    /// `None`. Applied by the receive path on a message with no trace token.
    pub fn reset_seq_trace_token(&mut self) {
        if let Some(rare) = self.flags.rare_flags.as_deref_mut() {
            rare.seq_trace_token = None;
        }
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
        self.flags.receive_timeout_started = false;
        self.receive_timeout_ip = None;
        self.receive_timed_out = None;
        self.receive_timer.take()
    }
}

/// Inert original selected await admission and its fresh cold-state recipe.
#[doc(hidden)]
pub struct SelectedMailboxAwaitAdmissionTransfer {
    prepared_rare_domain: Option<VmIdentityDomain>,
    state: SelectedMailboxAwaitState,
}
/// Source-local original or preadmitted target fresh await storage.
#[doc(hidden)]
pub struct SelectedMailboxAwaitAdmissionInverse {
    prepared_rare: Option<crate::resident_ops::PreparedReceiveRareState>,
}
impl SelectedMailboxAwaitAdmission {
    /// Withdraw an uncommitted admission without moving live rare state.
    #[doc(hidden)]
    pub fn into_owner_transfer(
        self,
    ) -> (
        SelectedMailboxAwaitAdmissionTransfer,
        SelectedMailboxAwaitAdmissionInverse,
    ) {
        let Self {
            prepared_rare,
            state,
        } = self;
        let prepared_rare_domain = prepared_rare.as_ref().map(|rare| rare.domain().clone());
        (
            SelectedMailboxAwaitAdmissionTransfer {
                prepared_rare_domain,
                state,
            },
            SelectedMailboxAwaitAdmissionInverse { prepared_rare },
        )
    }
}
impl SelectedMailboxAwaitAdmissionTransfer {
    /// Preadmit fresh target storage before complete heap receipt consumption.
    #[doc(hidden)]
    pub fn prepare_owner_restore(
        &self,
    ) -> Result<SelectedMailboxAwaitAdmissionInverse, std::collections::TryReserveError> {
        let prepared_rare = self
            .prepared_rare_domain
            .as_ref()
            .map(|domain| crate::resident_ops::PreparedReceiveRareState::try_new(domain.clone()))
            .transpose()?;
        Ok(SelectedMailboxAwaitAdmissionInverse { prepared_rare })
    }
    /// Rejoin the original complete admission with its admitted fresh storage.
    #[doc(hidden)]
    pub fn restore(
        self,
        inverse: SelectedMailboxAwaitAdmissionInverse,
    ) -> SelectedMailboxAwaitAdmission {
        assert!(
            match (&self.prepared_rare_domain, &inverse.prepared_rare) {
                (Some(domain), Some(rare)) => domain.same_vm(rare.domain()),
                (None, None) => true,
                _ => false,
            },
            "await admission and original fresh storage retain the same VM"
        );
        SelectedMailboxAwaitAdmission {
            prepared_rare: inverse.prepared_rare,
            state: self.state,
        }
    }
}
struct ProcessUltraColdRareFlight {
    timer_cancellations: Option<Box<[Option<crate::table::PreparedResidentTimerCancellation>; 3]>>,
    recipient_bif_timers: Option<Arc<RecipientBifTimerCohort>>,
    paused_receive_timer: Option<dreamvm_timer::PausedTimer>,
    parked_process_dictionary: Option<NativeDictionaryStorage>,
    pending_work_limits: Option<PendingWorkLimits>,
    resident_send_detach_generation: u64,
    resident_send_detach: Option<(
        crate::ResidentSendSourceDetachRequest,
        crate::ResidentSendSourceDetachSessionTransfer,
    )>,
    resident_native_mailbox_detach_generation: u64,
    resident_native_mailbox_detach: Option<(
        crate::ResidentNativeMailboxDetachRequest,
        crate::ResidentNativeMailboxDetachSessionTransfer,
    )>,
    selected_native_ref_cursor: Option<ResidentMailboxAwaitCursor>,
    resident_signal_fold_generation: u64,
    resident_signal_fold: Option<ResidentSignalFoldHolder>,
    signal_count_units: u64,
    signal_adjustment_raw_units: u64,
    signal_invocation: Option<SignalInvocationBudget>,
    selected_mailbox_await_generation: u64,
    selected_mailbox_await: Option<SelectedMailboxAwaitState>,
    selected_receive_trace: Option<SelectedPendingReceiveTrace>,
    selected_message_trace_roots:
        Option<crate::selected_message_trace_roots::SelectedMessageTraceRootBanksFlight>,
    native_pending_messages: Option<PendingMessageTracker>,
    deferred_message_builders: HashMap<u64, DeferredMessageEntry>,
    next_deferred_message_id: u64,
    node_monitors: Vec<erly_symbols::Atom>,
    priority_links: PidRegistrySet,
    priority_port_links: PortRegistrySet,
    selected_monitor_tags: RefRegistryMap<OwnedTerm>,
    port_monitors_out: RefRegistryMap<PortMonitorOut>,
    dist_spawn_reply_state: RefRegistryMap<crate::table::DistSpawnReplyState>,
    name_monitors_in: RefRegistryMap<AtomIndex>,
    links_unlinking: PidRegistryMap<u64>,
    suspenders: PidRegistryMap<u32>,
    suspending: PidRegistryMap<u32>,
    active_suspends: PidRegistrySet,
    suspending_remote: PidRegistrySet,
    dist_busy_ports: PortRegistrySet,
    io_opts: HashMap<AtomIndex, ExecutionWord>,
    io_reply_waiters: RefRegistryMap<IoReplyCell>,
    introspect_reply_waiters: RefRegistryMap<IntrospectReplyCell>,
    pending_purge_scan: Option<PendingPurgeScan>,
    last_calls: VecDeque<SavedCallEvent>,
    pending_introspect: Vec<PendingIntrospect>,
    selected_introspect_admission_status: Option<ProcessStatus>,
    resident_introspect_source: Option<ExecutionWord>,
    pending_system_gc: Vec<PendingSystemGc>,
    pending_system_code_checks: Vec<PendingSystemCodeCheck>,
    pending_internal_system_tasks: Vec<PendingInternalSystemTask>,
    fiber_park: Option<FiberPark>,
    fiber_wake_timer: Option<DreamRef>,
}

// Complete original Process and rare-state custody. The original resident
// root inventory and exact installed heap remain upper scheduler authorities.
struct ProcessRareOwnerFlight {
    seq_trace_clock: u64,
    seq_trace_lastcnt: u64,
    seq_trace_counter_generation: Option<crate::SeqTraceGenerationStamp>,
    pending_local_monitor: Option<DreamRef>,
    links: PidRegistrySet,
    monitors_out: RefRegistryMap<OutgoingMonitorTarget>,
    priority_monitors_out: RefRegistrySet,
    alias_monitors_out: RefRegistryMap<AliasMonitorMode>,
    monitors_in: RefRegistryMap<Pid>,
    cold: Box<ProcessUltraColdRareFlight>,
}

const _: () = assert!(core::mem::size_of::<ProcessRareOwnerFlight>() <= 384);

impl std::ops::Deref for ProcessRareOwnerFlight {
    type Target = ProcessUltraColdRareFlight;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.cold
    }
}

impl std::ops::DerefMut for ProcessRareOwnerFlight {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.cold
    }
}
struct ProcessRareOwnerForward {
    flight: Vec<ProcessRareOwnerFlight>,
    trace: Option<crate::selected_message_trace_roots::SelectedMessageTraceRootBanksForward>,
    send: Option<crate::ResidentSendSourceDetachSessionOwnerTransferStorage>,
    native: Option<crate::ResidentNativeMailboxDetachSessionForward>,
}
struct ProcessRareOwnerInverse {
    trace: Option<crate::selected_message_trace_roots::SelectedMessageTraceRootBanksInverse>,
    original: Vec<ProcessRareState>,
    send: Option<crate::ResidentSendSourceDetachSessionOwnerRestoreStorage>,
    native: Option<crate::ResidentNativeMailboxDetachSessionInverse>,
}
impl ProcessRareStateBox {
    fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (ProcessRareOwnerForward, ProcessRareOwnerInverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let trace = self
            .selected_message_trace_roots
            .as_ref()
            .map(|owner| owner.prepare_owner_transfer_storage(scope, lease))
            .transpose()?;
        let (trace_forward, trace_inverse) = match trace {
            Some((forward, inverse)) => (Some(forward), Some(inverse)),
            None => (None, None),
        };
        let send = self
            .resident_send_detach
            .as_ref()
            .map(|(_, owner)| {
                let forward = owner.prepare_owner_transfer_storage(scope, lease)?;
                let inverse = owner.prepare_owner_rollback_storage(scope, lease)?;
                Ok::<_, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection>((
                    forward, inverse,
                ))
            })
            .transpose()?;
        let native = self
            .resident_native_mailbox_detach
            .as_ref()
            .map(|(_, owner)| owner.prepare_owner_transfer_storage(scope, lease))
            .transpose()?;
        let (send_forward, send_inverse) = match send {
            Some((f, i)) => (Some(f), Some(i)),
            None => (None, None),
        };
        let (native_forward, native_inverse) = match native {
            Some((f, i)) => (Some(f), Some(i)),
            None => (None, None),
        };
        let mut flight = Vec::new();
        flight
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        if flight.capacity() != 1 {
            return Err(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation);
        }
        Ok((
            ProcessRareOwnerForward {
                flight,
                trace: trace_forward,
                send: send_forward,
                native: native_forward,
            },
            ProcessRareOwnerInverse {
                trace: trace_inverse,
                original: Vec::new(),
                send: send_inverse,
                native: native_inverse,
            },
        ))
    }
    fn into_prepared_owner_transfer(
        self,
        storage: ProcessRareOwnerForward,
        inverse: &mut ProcessRareOwnerInverse,
    ) -> Box<[ProcessRareOwnerFlight; 1]> {
        let boxed: Box<[ProcessRareState]> = self.0;
        let mut original = boxed.into_vec();
        let payload = original.pop().expect("one original rare-state allocation");
        inverse.original = original;
        let ProcessRareState {
            seq_trace_clock,
            seq_trace_lastcnt,
            seq_trace_counter_generation,
            pending_local_monitor,
            links,
            monitors_out,
            priority_monitors_out,
            alias_monitors_out,
            monitors_in,
            cold,
        } = payload;
        let ProcessUltraColdRareState {
            timer_cancellations,
            recipient_bif_timers,
            paused_receive_timer,
            parked_process_dictionary,
            pending_work_limits,
            resident_send_detach_generation,
            resident_send_detach,
            resident_native_mailbox_detach_generation,
            resident_native_mailbox_detach,
            selected_native_ref_cursor,
            resident_signal_fold_generation,
            resident_signal_fold,
            signal_count_units,
            signal_adjustment_raw_units,
            signal_invocation,
            selected_mailbox_await_generation,
            selected_mailbox_await,
            selected_receive_trace,
            selected_message_trace_roots,
            native_pending_messages,
            deferred_message_builders,
            next_deferred_message_id,
            node_monitors,
            priority_links,
            priority_port_links,
            selected_monitor_tags,
            port_monitors_out,
            dist_spawn_reply_state,
            name_monitors_in,
            links_unlinking,
            suspenders,
            suspending,
            active_suspends,
            suspending_remote,
            dist_busy_ports,
            io_opts,
            io_reply_waiters,
            introspect_reply_waiters,
            pending_purge_scan,
            last_calls,
            pending_introspect,
            selected_introspect_admission_status,
            resident_introspect_source,
            pending_system_gc,
            pending_system_code_checks,
            pending_internal_system_tasks,
            fiber_park,
            fiber_wake_timer,
        } = *cold;
        let resident_send_detach = match (resident_send_detach, storage.send) {
            (Some((request, owner)), Some(storage)) => {
                Some((request, owner.into_prepared_owner_transfer(storage)))
            }
            (None, None) => None,
            _ => panic!("original send detach and forward storage must match"),
        };
        let resident_native_mailbox_detach = match (resident_native_mailbox_detach, storage.native)
        {
            (Some((request, owner)), Some(storage)) => {
                Some((request, owner.into_prepared_owner_transfer(storage)))
            }
            (None, None) => None,
            _ => panic!("original native detach and forward storage must match"),
        };
        let selected_message_trace_roots = match (
            selected_message_trace_roots,
            storage.trace,
            inverse.trace.as_mut(),
        ) {
            (Some(owner), Some(forward), Some(inverse)) => {
                Some(owner.into_prepared_owner_transfer(forward, inverse))
            }
            (None, None, None) => None,
            _ => panic!("message trace roots retain their prepared owner transfer"),
        };
        let cold_flight = Box::new(ProcessUltraColdRareFlight {
            timer_cancellations,
            recipient_bif_timers,
            paused_receive_timer,
            parked_process_dictionary,
            pending_work_limits,
            resident_send_detach_generation,
            resident_send_detach,
            resident_native_mailbox_detach_generation,
            resident_native_mailbox_detach,
            selected_native_ref_cursor,
            resident_signal_fold_generation,
            resident_signal_fold,
            signal_count_units,
            signal_adjustment_raw_units,
            signal_invocation,
            selected_mailbox_await_generation,
            selected_mailbox_await,
            selected_receive_trace,
            selected_message_trace_roots,
            native_pending_messages,
            deferred_message_builders,
            next_deferred_message_id,
            node_monitors,
            priority_links,
            priority_port_links,
            selected_monitor_tags,
            port_monitors_out,
            dist_spawn_reply_state,
            name_monitors_in,
            links_unlinking,
            suspenders,
            suspending,
            active_suspends,
            suspending_remote,
            dist_busy_ports,
            io_opts,
            io_reply_waiters,
            introspect_reply_waiters,
            pending_purge_scan,
            last_calls,
            pending_introspect,
            selected_introspect_admission_status,
            resident_introspect_source,
            pending_system_gc,
            pending_system_code_checks,
            pending_internal_system_tasks,
            fiber_park,
            fiber_wake_timer,
        });
        let flight = ProcessRareOwnerFlight {
            seq_trace_clock,
            seq_trace_lastcnt,
            seq_trace_counter_generation,
            pending_local_monitor,
            links,
            monitors_out,
            priority_monitors_out,
            alias_monitors_out,
            monitors_in,
            cold: cold_flight,
        };
        let mut boxed_flight = storage.flight;
        boxed_flight.push(flight);
        let Ok(boxed_flight) = boxed_flight.into_boxed_slice().try_into() else {
            unreachable!("pre-reserved capacity-1 ProcessRareOwnerFlight box");
        };
        boxed_flight
    }
}
impl ProcessRareOwnerFlight {
    fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<ProcessRareOwnerInverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection>
    {
        let trace = self
            .selected_message_trace_roots
            .as_ref()
            .map(|owner| owner.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let send = self
            .resident_send_detach
            .as_ref()
            .map(|(_, owner)| owner.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let native = self
            .resident_native_mailbox_detach
            .as_ref()
            .map(|(_, owner)| owner.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let mut original = Vec::new();
        original
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        if original.capacity() != 1 {
            return Err(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation);
        }
        Ok(ProcessRareOwnerInverse {
            trace,
            original,
            send,
            native,
        })
    }
    fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(owner) = &self.selected_message_trace_roots {
            owner.validate_owner_restore(scope, lease)?;
        }
        if let Some((_, owner)) = &self.resident_send_detach {
            owner.validate_owner_restore(scope, lease)?;
        }
        if let Some((_, owner)) = &self.resident_native_mailbox_detach {
            owner.validate_owner_restore(scope, lease)?;
        }
        Ok(())
    }
    fn into_prepared_owner_restore(self, inverse: ProcessRareOwnerInverse) -> ProcessRareStateBox {
        let Self {
            seq_trace_clock,
            seq_trace_lastcnt,
            seq_trace_counter_generation,
            pending_local_monitor,
            links,
            monitors_out,
            priority_monitors_out,
            alias_monitors_out,
            monitors_in,
            cold,
        } = self;
        let ProcessUltraColdRareFlight {
            timer_cancellations,
            recipient_bif_timers,
            paused_receive_timer,
            parked_process_dictionary,
            pending_work_limits,
            resident_send_detach_generation,
            resident_send_detach,
            resident_native_mailbox_detach_generation,
            resident_native_mailbox_detach,
            selected_native_ref_cursor,
            resident_signal_fold_generation,
            resident_signal_fold,
            signal_count_units,
            signal_adjustment_raw_units,
            signal_invocation,
            selected_mailbox_await_generation,
            selected_mailbox_await,
            selected_receive_trace,
            selected_message_trace_roots,
            native_pending_messages,
            deferred_message_builders,
            next_deferred_message_id,
            node_monitors,
            priority_links,
            priority_port_links,
            selected_monitor_tags,
            port_monitors_out,
            dist_spawn_reply_state,
            name_monitors_in,
            links_unlinking,
            suspenders,
            suspending,
            active_suspends,
            suspending_remote,
            dist_busy_ports,
            io_opts,
            io_reply_waiters,
            introspect_reply_waiters,
            pending_purge_scan,
            last_calls,
            pending_introspect,
            selected_introspect_admission_status,
            resident_introspect_source,
            pending_system_gc,
            pending_system_code_checks,
            pending_internal_system_tasks,
            fiber_park,
            fiber_wake_timer,
        } = *cold;
        let ProcessRareOwnerInverse {
            mut original,
            send,
            native,
            trace,
        } = inverse;
        let resident_send_detach = match (resident_send_detach, send) {
            (Some((request, owner)), Some(inverse)) => {
                Some((request, owner.into_prepared_owner_restore(inverse)))
            }
            (None, None) => None,
            _ => panic!("original send detach and inverse storage must match"),
        };
        let resident_native_mailbox_detach = match (resident_native_mailbox_detach, native) {
            (Some((request, owner)), Some(inverse)) => {
                Some((request, owner.into_prepared_owner_restore(inverse)))
            }
            (None, None) => None,
            _ => panic!("original native detach and inverse storage must match"),
        };
        let selected_message_trace_roots = match (selected_message_trace_roots, trace) {
            (Some(owner), Some(storage)) => Some(owner.into_prepared_owner_restore(storage)),
            (None, None) => None,
            _ => panic!("message trace roots retain their prepared owner restoration"),
        };
        let cold = Box::new(ProcessUltraColdRareState {
            timer_cancellations,
            recipient_bif_timers,
            paused_receive_timer,
            parked_process_dictionary,
            pending_work_limits,
            resident_send_detach_generation,
            resident_send_detach,
            resident_native_mailbox_detach_generation,
            resident_native_mailbox_detach,
            selected_native_ref_cursor,
            resident_signal_fold_generation,
            resident_signal_fold,
            signal_count_units,
            signal_adjustment_raw_units,
            signal_invocation,
            selected_mailbox_await_generation,
            selected_mailbox_await,
            selected_receive_trace,
            selected_message_trace_roots,
            native_pending_messages,
            deferred_message_builders,
            next_deferred_message_id,
            node_monitors,
            priority_links,
            priority_port_links,
            selected_monitor_tags,
            port_monitors_out,
            dist_spawn_reply_state,
            name_monitors_in,
            links_unlinking,
            suspenders,
            suspending,
            active_suspends,
            suspending_remote,
            dist_busy_ports,
            io_opts,
            io_reply_waiters,
            introspect_reply_waiters,
            pending_purge_scan,
            last_calls,
            pending_introspect,
            selected_introspect_admission_status,
            resident_introspect_source,
            pending_system_gc,
            pending_system_code_checks,
            pending_internal_system_tasks,
            fiber_park,
            fiber_wake_timer,
        });
        original.push(ProcessRareState {
            seq_trace_clock,
            seq_trace_lastcnt,
            seq_trace_counter_generation,
            pending_local_monitor,
            links,
            monitors_out,
            priority_monitors_out,
            alias_monitors_out,
            monitors_in,
            cold,
        });
        ProcessRareStateBox(
            original.into_boxed_slice().try_into().unwrap_or_else(|_| {
                unreachable!("one original rare state fills its exact allocation")
            }),
        )
    }
}
/// Inert complete original lifecycle record, requiring its original heap join.
#[doc(hidden)]
pub struct ProcessOwnerTransfer {
    pid: Pid,
    identity_domain: VmIdentityDomain,
    parent: Option<Pid>,
    scheduler_binding: Option<core::num::NonZeroUsize>,
    inbox: Inbox,
    arrival_owner: Option<crate::ArrivalOwnerClaim>,
    generation_claim: Option<crate::ResidentGenerationClaim>,
    mailbox_mode: ProcessMailboxMode,
    unlink_id_counter: AtomicU64,
    flags: ProcessFlags,
    status: ProcessStatus,
    spawn_intent: Option<Box<SpawnIntent>>,
    receive_timer: Option<DreamRef>,
    receive_timeout_ip: Option<usize>,
    receive_timed_out: Option<usize>,
    pinned_code_gen: Option<Box<CodePin>>,
    group_leader: Option<Pid>,
    pending_trap: Option<TrapFuture>,
    pending_owner_exit_reason: Option<Box<ExitReason>>,
    trap_wants_mailbox: bool,
    busy_port_wait: Option<dreamvm_error::BusyPortWait>,
    synchronous_port_call: bool,
    initial_call: Option<(AtomIndex, AtomIndex, u32)>,
    reductions: u64,
    rare: Option<Box<[ProcessRareOwnerFlight; 1]>>,
}
const _: () = assert!(core::mem::size_of::<ProcessOwnerTransfer>() <= 1024);
/// Complete preadmitted lifecycle conversion storage while source stays intact.
#[doc(hidden)]
pub struct ProcessOwnerTransferStorage {
    rare: Option<(ProcessRareOwnerForward, ProcessRareOwnerInverse)>,
}
/// Source-local original rare allocation and lower inverse buffers.
#[doc(hidden)]
pub struct ProcessOwnerRollbackStorage {
    rare: Option<ProcessRareOwnerInverse>,
}
impl Process {
    /// Admit both conversion directions without consuming original lifecycle state.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let rare = self
            .rare
            .as_ref()
            .map(|rare| rare.prepare_owner_transfer_storage(scope, lease))
            .transpose()?;
        Ok(ProcessOwnerTransferStorage { rare })
    }
    /// Withdraw complete original lifecycle state with its admitted storage.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: ProcessOwnerTransferStorage,
    ) -> (ProcessOwnerTransfer, ProcessOwnerRollbackStorage) {
        let Self {
            pid,
            identity_domain,
            parent,
            scheduler_binding,
            inbox,
            arrival_owner,
            generation_claim,
            mailbox_mode,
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
            pending_owner_exit_reason,
            trap_wants_mailbox,
            busy_port_wait,
            synchronous_port_call,
            initial_call,
            reductions,
            rare,
        } = self;
        let (rare, inverse) = match (rare, storage.rare) {
            (Some(rare), Some((forward, mut inverse))) => {
                let flight = rare.into_prepared_owner_transfer(forward, &mut inverse);
                (Some(flight), Some(inverse))
            }
            (None, None) => (None, None),
            _ => panic!("original rare state and source storage must match"),
        };
        (
            ProcessOwnerTransfer {
                pid,
                identity_domain,
                parent,
                scheduler_binding,
                inbox,
                arrival_owner,
                generation_claim,
                mailbox_mode,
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
                pending_owner_exit_reason,
                trap_wants_mailbox,
                busy_port_wait,
                synchronous_port_call,
                initial_call,
                reductions,
                rare,
            },
            ProcessOwnerRollbackStorage { rare: inverse },
        )
    }
}
impl ProcessOwnerTransfer {
    /// Borrow the generation authority retained by this complete flight.
    #[doc(hidden)]
    pub fn generation_claim_mut(&mut self) -> Option<&mut crate::ResidentGenerationClaim> {
        self.generation_claim.as_mut()
    }

    /// Exact original process identity for destination seating.
    #[doc(hidden)]
    pub fn pid(&self) -> &Pid {
        &self.pid
    }
    /// Original explicit scheduling affinity, without granting execution.
    #[doc(hidden)]
    pub fn scheduler_binding(&self) -> Option<usize> {
        self.scheduler_binding.map(core::num::NonZeroUsize::get)
    }
    /// Original priority used by the canonical destination lane admission.
    #[doc(hidden)]
    pub fn priority(&self) -> ProcessPriority {
        self.flags.priority
    }
    /// Original explicit pending-work constraints for canonical seat admission.
    #[doc(hidden)]
    pub fn pending_work_limits(&self) -> PendingWorkLimits {
        self.rare
            .as_ref()
            .and_then(|rare| rare[0].pending_work_limits)
            .unwrap_or_default()
    }
    /// Qualify retained lower holders and preadmit destination rare storage.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnerRollbackStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let rare = self
            .rare
            .as_ref()
            .map(|rare| rare[0].prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        Ok(ProcessOwnerRollbackStorage { rare })
    }
    /// Validate source restoration without allocating or consuming custody.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(rare) = &self.rare {
            rare[0].validate_owner_restore(scope, lease)?;
        }
        Ok(())
    }
    /// Restore all original fields under the same qualified heap install.
    /// Whole resident restoration must finish before execution or collection.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(self, inverse: ProcessOwnerRollbackStorage) -> Process {
        let Self {
            pid,
            identity_domain,
            parent,
            scheduler_binding,
            inbox,
            arrival_owner,
            generation_claim,
            mailbox_mode,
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
            pending_owner_exit_reason,
            trap_wants_mailbox,
            busy_port_wait,
            synchronous_port_call,
            initial_call,
            reductions,
            rare,
        } = self;
        let rare = match (rare, inverse.rare) {
            (Some(rare), Some(inverse)) => {
                let [rare] = *rare;
                Some(rare.into_prepared_owner_restore(inverse))
            }
            (None, None) => None,
            _ => panic!("original rare state and restore storage must match"),
        };
        Process {
            pid,
            identity_domain,
            parent,
            scheduler_binding,
            inbox,
            arrival_owner,
            generation_claim,
            mailbox_mode,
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
            pending_owner_exit_reason,
            trap_wants_mailbox,
            busy_port_wait,
            synchronous_port_call,
            initial_call,
            reductions,
            rare,
        }
    }
}

#[cfg(test)]
#[path = "process_info_snapshot_tests.rs"]
mod process_info_snapshot_tests;

#[cfg(test)]
mod migration_tests {
    use core::convert::Infallible;

    use super::*;
    use crate::{ProcessTermContext, ResidentSignalExitOrigin, SelectedInboundDistExitReasonKind};
    use dreamvm_term::OwnedTermCohort;

    #[test]
    fn spawn_defaults_cache_does_not_retain_a_retired_store_snapshot() {
        let defaults = SpawnDefaultsStore::new();
        let snapshot = Arc::downgrade(&defaults.current.load_full());
        assert_eq!(defaults.get().min_heap_size, dreamvm_gc::INITIAL_HEAP_SIZE);
        assert_eq!(defaults.get().min_heap_size, dreamvm_gc::INITIAL_HEAP_SIZE);
        drop(defaults);
        assert!(
            snapshot.upgrade().is_none(),
            "a warm scheduler-thread cache must not retain the dead VM's snapshot"
        );
    }

    #[test]
    fn system_flag_default_preparation_reentry_retries_current_snapshot() {
        let defaults = SpawnDefaultsStore::new();
        let mut first = true;
        let prior = defaults
            .commit_system_flag_after(
                |next| next.backtrace_depth = 11,
                |prior| {
                    if first {
                        first = false;
                        defaults.with_mut(|next| next.backtrace_depth = 7);
                    }
                    Ok::<_, core::convert::Infallible>(prior.backtrace_depth)
                },
                Ok,
            )
            .expect("reentrant preparation completes");
        assert_eq!(prior, 7);
        assert_eq!(defaults.get().backtrace_depth, 11);
        let generation = defaults.generation.load(Ordering::Acquire);
        let refused = defaults.commit_system_flag_after(
            |next| next.backtrace_depth = 13,
            |prior| Ok::<_, &str>(prior.backtrace_depth),
            |_| Err::<(), _>("publication refusal"),
        );
        assert_eq!(refused, Err("publication refusal"));
        assert_eq!(defaults.get().backtrace_depth, 11);
        assert_eq!(defaults.generation.load(Ordering::Acquire), generation);
    }

    #[test]
    fn system_flag_default_result_refusal_preserves_snapshot_and_generation() {
        let defaults = SpawnDefaultsStore::new();
        let before = defaults.get();
        let generation = defaults.generation.load(Ordering::Acquire);
        let refused = defaults.commit_system_flag_after(
            |next| next.backtrace_depth = 11,
            |prior| {
                assert_eq!(prior.backtrace_depth, before.backtrace_depth);
                Err::<(), _>("terminal refusal")
            },
            Ok,
        );
        assert_eq!(refused, Err("terminal refusal"));
        assert_eq!(defaults.get().backtrace_depth, before.backtrace_depth);
        assert_eq!(defaults.generation.load(Ordering::Acquire), generation);
        let accepted = defaults
            .commit_system_flag_after(
                |next| next.backtrace_depth = 11,
                |prior| Ok::<_, Infallible>(prior.backtrace_depth),
                Ok,
            )
            .expect("accepted prior value");
        assert_eq!(accepted, before.backtrace_depth);
        assert_eq!(defaults.get().backtrace_depth, 11);
        assert_eq!(defaults.generation.load(Ordering::Acquire), generation + 1);
    }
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
        assert_eq!(
            process
                .prepare_scheduler_resident_inbox_postcommit(postcommit)
                .publish(),
            (false, 0)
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
    fn signal_invocation_without_counted_work_keeps_cold_state_absent() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        assert!(process.rare_opt().is_none());
        process.begin_signal_invocation(Some(SignalInvocationLimit {
            preferred_reductions: 100,
            absolute_reductions: 100,
            receive_fetch: true,
        }));
        assert!(process.rare_opt().is_none());
        assert_eq!(process.take_signal_count_reductions(), None);
    }

    #[test]
    fn signal_invocation_retry_retains_raw_remainder_and_original_limit() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        process.try_prepare_signal_count_units().unwrap();
        process.begin_signal_invocation(Some(SignalInvocationLimit {
            preferred_reductions: 2,
            absolute_reductions: 8,
            receive_fetch: true,
        }));
        process.add_signal_count_units(9);
        assert!(!process.signal_invocation_yield(true, false));

        // A physical retry has neither consumed the receipt nor opened a new
        // allowance. Even a larger offered limit cannot replace the original.
        process.begin_signal_invocation(Some(SignalInvocationLimit {
            preferred_reductions: 100,
            absolute_reductions: 100,
            receive_fetch: true,
        }));
        process.add_signal_count_units(24);
        assert!(process.signal_invocation_yield(true, false));
        assert_eq!(
            process.take_signal_count_reductions(),
            Some(SignalInvocationCharge {
                visible_reductions: 9,
            })
        );
        assert_eq!(process.take_signal_count_reductions(), None);
    }

    #[test]
    fn signal_adjustment_extends_limits_without_replacing_visible_count() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        process.try_prepare_signal_count_units().unwrap();
        process.begin_signal_invocation(Some(SignalInvocationLimit {
            preferred_reductions: 2,
            absolute_reductions: 3,
            receive_fetch: false,
        }));
        process.extend_signal_adjustment_limit(20);
        process.add_signal_count_units(27);
        assert!(!process.signal_invocation_yield(true, true));
        process.add_signal_count_units(2);
        assert!(process.signal_invocation_yield(true, true));
        assert_eq!(
            process.take_signal_count_reductions(),
            Some(SignalInvocationCharge {
                visible_reductions: 8,
            })
        );

        // Taskless work keeps the same single rounding rule without creating
        // a BEAM allowance or carrying an earlier adjustment into a new pass.
        process.add_signal_count_units(3);
        assert!(!process.signal_invocation_yield(true, false));
        assert_eq!(
            process.take_signal_count_reductions(),
            Some(SignalInvocationCharge {
                visible_reductions: 1,
            })
        );
    }

    fn prepared_timer_cancellation(
        process: &Process,
        wheel: &mut dreamvm_timer::TimerWheel,
        sender: dreamvm_resources::cross_sched::Sender<
            dreamvm_resources::cross_sched::CrossSchedSignal,
        >,
        timer_ref: DreamRef,
    ) -> crate::table::PreparedResidentTimerCancellation {
        let mut batch =
            dreamvm_resources::cross_sched::PreparedOwnedBatch::try_with_capacity(1).unwrap();
        batch.push_prepared(
            dreamvm_resources::cross_sched::CrossSchedSignal::SelectedTimerAccess {
                requester: process.pid.clone(),
                arming_home: 0,
                timer_ref: timer_ref.clone(),
                cancel: true,
                completion: dreamvm_resources::SelectedTimerAccessCompletion::Async { info: false },
            },
        );
        crate::table::PreparedResidentTimerCancellation {
            timer_ref,
            home: 0,
            sender,
            batch: Some(batch),
            retirement: wheel.retirement_receipt(),
        }
    }

    #[test]
    fn moved_timer_cancellation_retains_alive_wheel_refusal_and_accepts_exact_teardown() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let mut wheel = dreamvm_timer::TimerWheel::new_in_domain(process.identity_domain.clone());
        let reference = wheel.reserve_selected_ref();
        process.receive_timer = Some(reference.clone());
        let (sender, receiver) = dreamvm_resources::cross_sched::Channel::new();
        let entry = prepared_timer_cancellation(process, &mut wheel, sender, reference.clone());
        process
            .install_prepared_timer_cancellations(
                process.armed_owner_transfer_timer_refs(),
                [Some(entry), None, None],
            )
            .unwrap();
        drop(receiver);
        assert_eq!(
            process.commit_prepared_timer_cancellation(&reference),
            Some(Err(()))
        );
        assert!(process.has_prepared_timer_cancellation(&reference));
        assert_eq!(process.receive_timer, Some(reference.clone()));
        drop(wheel);
        assert_eq!(
            process.commit_prepared_timer_cancellation(&reference),
            Some(Ok(None))
        );
        assert!(!process.has_prepared_timer_cancellation(&reference));
        assert_eq!(process.commit_prepared_timer_cancellation(&reference), None);
    }

    #[test]
    fn moved_timer_cancellation_posts_original_control_once_without_reconstruction() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let mut wheel = dreamvm_timer::TimerWheel::new_in_domain(process.identity_domain.clone());
        let reference = wheel.reserve_selected_ref();
        process.receive_timer = Some(reference.clone());
        let (sender, receiver) = dreamvm_resources::cross_sched::Channel::new();
        let entry = prepared_timer_cancellation(process, &mut wheel, sender, reference.clone());
        process
            .install_prepared_timer_cancellations(
                process.armed_owner_transfer_timer_refs(),
                [Some(entry), None, None],
            )
            .unwrap();
        assert_eq!(
            process.commit_prepared_timer_cancellation(&reference),
            Some(Ok(Some(0)))
        );
        assert_eq!(process.commit_prepared_timer_cancellation(&reference), None);
        let control = receiver.take_front().unwrap();
        let dreamvm_resources::cross_sched::CrossSchedSignal::SelectedTimerAccess {
            requester,
            arming_home,
            timer_ref,
            cancel,
            completion,
        } = control
        else {
            panic!("the original rootless cancellation is retained");
        };
        assert_eq!(requester, process.pid);
        assert_eq!(arming_home, 0);
        assert_eq!(timer_ref, reference);
        assert!(cancel);
        assert!(matches!(
            completion,
            dreamvm_resources::SelectedTimerAccessCompletion::Async { info: false }
        ));
        assert!(receiver.take_front().is_none());
    }

    #[test]
    fn self_message_pins_use_inner_while_complete_roots_retain_middle() {
        let mut fixture = process_admission();
        let admission = &mut fixture.0;
        let proof = dreamvm_term::execution_word_proof();
        let publish = |process: &mut Process, value| {
            let reservation = process
                .inbox
                .reserve_message_insertion(crate::InboxMessageTokenPurpose::Preserve, false, 1)
                .unwrap();
            process
                .inbox
                .publish_reserved_messages(reservation, Box::new([proof.small(value).unwrap()]));
        };
        publish(&mut admission.process, 1);
        admission.process.inbox.fetch_normalized_receive_prefix();
        publish(&mut admission.process, 2);
        admission.process.inbox.push_signal(Signal::UnlinkAck {
            from: admission.process.pid.clone(),
            id: 1,
        });
        admission.process.inbox.fetch_normalized_receive_prefix();
        assert_eq!(admission.process.inbox.inner_message_count(), 1);
        assert_eq!(
            admission
                .process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::InboxMessage),
            2
        );
        admission.heap.with_term_scope(|mut scope| {
            let (pins, messages, _) = admission
                .process
                .selected_inner_process_info_pins(&mut scope, 3, true, false)
                .unwrap();
            assert_eq!(pins.len(), 1);
            assert_eq!(messages, vec![3]);
            let (pins, messages, _) = admission
                .process
                .selected_process_info_pins(&mut scope, 3, true, false)
                .unwrap();
            assert_eq!(pins.len(), 2, "foreign/native full view is unchanged");
            assert_eq!(messages, vec![3, 4]);
        });
    }

    #[test]
    fn selected_plain_relink_cancels_unlink_and_priority_without_accepting_stale_ack() {
        let mut fixture = process_admission();
        let heap = fixture.0.heap.observation();
        let process = fixture.0.process_mut();
        let peer = process.identity_domain.mint_pid(2, 0).unwrap();
        process
            .try_reserve_selected_process_link_options(true)
            .unwrap();
        process.commit_selected_process_link_options(peer.clone(), true);
        let scalar = process.selected_process_info_snapshot_fields_at(
            heap,
            &process.status,
            SelectedProcessInfoFields::default(),
        );
        assert!(scalar.priority_messages);
        assert!(scalar.links.is_empty(), "unrequested links stay omitted");
        let fields = SelectedProcessInfoFields {
            links: true,
            ..SelectedProcessInfoFields::default()
        };
        process.try_reserve_selected_process_unlink().unwrap();
        process.commit_selected_process_unlink(peer.clone(), 7);
        assert_eq!(process.selected_process_link_state(&peer), (true, true));
        assert!(
            process
                .selected_process_info_snapshot(heap)
                .links
                .is_empty()
        );
        let selected =
            process.selected_process_info_snapshot_fields_at(heap, &process.status, fields);
        assert!(selected.links.is_empty());
        assert_eq!(
            selected.priority_messages,
            process
                .selected_process_info_snapshot(heap)
                .priority_messages
        );
        process
            .try_reserve_selected_process_link_options(false)
            .unwrap();
        process.commit_selected_process_link_options(peer.clone(), false);
        assert_eq!(process.selected_process_link_state(&peer), (true, false));
        assert!(!process.rare_opt().unwrap().priority_links.contains(&peer));
        assert!(matches!(
            process.selected_process_info_snapshot(heap).links.as_slice(),
            [SelectedProcessInfoLink::Pid(linked)] if linked == &peer
        ));
        let selected =
            process.selected_process_info_snapshot_fields_at(heap, &process.status, fields);
        assert!(!selected.priority_messages);
        assert!(
            matches!(selected.links.as_slice(), [SelectedProcessInfoLink::Pid(linked)] if linked == &peer)
        );
        assert!(!process.take_selected_process_unlink(&peer, 7));
        assert_eq!(process.selected_process_link_state(&peer), (true, false));
    }

    #[test]
    fn selected_suspend_admission_refuses_count_overflow_without_a_new_hold() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let first = process.identity_domain.mint_pid(2, 0).unwrap();
        let second = process.identity_domain.mint_pid(3, 0).unwrap();
        process
            .rare_mut()
            .suspenders
            .insert(first.clone(), u32::MAX);
        assert!(matches!(
            process.prepare_selected_suspend_hold(first.clone()),
            Err(SelectedSuspendRejection::SystemLimit)
        ));
        assert!(matches!(
            process.prepare_selected_suspend_hold(second.clone()),
            Err(SelectedSuspendRejection::SystemLimit)
        ));
        assert_eq!(process.suspend_count(), u32::MAX);
        assert_eq!(
            process.rare_opt().unwrap().suspenders.get(&first),
            Some(&u32::MAX)
        );
        assert!(!process.is_suspended_by(&second));
    }

    #[test]
    fn selected_suspend_origin_admission_cancel_and_nested_release_keep_one_owner() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let target = process.identity_domain.mint_pid(2, 0).unwrap();
        let prepared = process
            .prepare_selected_suspend_origin(target.clone(), false, true)
            .unwrap()
            .unwrap();
        drop(prepared);
        assert_eq!(process.selected_suspend_origin_count(&target), 0);
        assert!(
            !process
                .rare_opt()
                .unwrap()
                .suspending_remote
                .contains(&target)
        );
        for _ in 0..2 {
            let prepared = process
                .prepare_selected_suspend_origin(target.clone(), false, true)
                .unwrap()
                .unwrap();
            process.commit_selected_suspend_origin(prepared);
        }
        assert_eq!(process.selected_suspend_origin_count(&target), 2);
        assert!(
            process
                .prepare_selected_suspend_origin(target.clone(), true, true)
                .unwrap()
                .is_none()
        );
        process.release_selected_suspend_origin(&target);
        assert_eq!(process.selected_suspend_origin_count(&target), 1);
        process.release_selected_suspend_origin(&target);
        assert_eq!(process.selected_suspend_origin_count(&target), 0);
        assert!(
            !process
                .rare_opt()
                .unwrap()
                .suspending_remote
                .contains(&target)
        );
    }

    fn queue_linked_abnormal_exit(process: &mut Process, from: &Pid) {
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
    }

    #[test]
    fn a_linked_exit_is_predicted_fatal_only_while_its_link_is_active() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let peer = process.pid.clone();

        queue_linked_abnormal_exit(process, &peer);
        assert!(
            !process.has_pending_fatal_exit() && !process.has_pending_trap_interrupt_exit(),
            "an exit over a link this process never held is ignored by the fold"
        );

        process.rare_mut().links.insert(peer.clone());
        assert!(process.has_pending_fatal_exit());
        assert!(process.has_pending_trap_interrupt_exit());

        process.rare_mut().links_unlinking.insert(peer, 1);
        assert!(
            !process.has_pending_fatal_exit() && !process.has_pending_trap_interrupt_exit(),
            "an unlinking link no longer delivers its exit, so a parked trap must survive"
        );
    }

    #[test]
    fn direct_normal_exit_interrupts_trap_only_when_observable() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let other = process
            .identity_domain
            .mint_pid(99, 0)
            .expect("other process pid");

        // 1. Direct exit(Other, normal) when trap_exit == false is inert:
        // does NOT interrupt a pending I/O trap and is not fatal.
        process.push_signal(Signal::Exit {
            from: other.clone(),
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Normal,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        assert!(
            !process.has_pending_trap_interrupt_exit(),
            "inert exit(P, normal) with trap_exit=false must not interrupt pending trap"
        );
        assert!(
            !process.has_pending_fatal_exit(),
            "inert exit(P, normal) with trap_exit=false is not fatal"
        );

        // 2. Direct exit(self(), normal) where normal_kills == true:
        // DOES interrupt pending trap.
        let mut fixture2 = process_admission();
        let process2 = fixture2.0.process_mut();
        process2.push_signal(Signal::Exit {
            from: process2.pid.clone(),
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Normal,
            link_exit: false,
            normal_kills: true,
            trace_token: None,
            priority: false,
        });
        assert!(
            process2.has_pending_trap_interrupt_exit(),
            "direct exit(self, normal) with normal_kills=true must interrupt pending trap"
        );

        // 3. Direct exit(Other, normal) when trap_exit == true:
        // DOES interrupt pending trap (delivered as message to mailbox).
        let mut fixture3 = process_admission();
        let process3 = fixture3.0.process_mut();
        process3.flags.trap_exit = true;
        process3.push_signal(Signal::Exit {
            from: other,
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Normal,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        assert!(
            process3.has_pending_trap_interrupt_exit(),
            "exit(P, normal) with trap_exit=true delivers message and interrupts pending trap"
        );
    }

    #[test]
    fn an_alias_exit_is_never_predicted_fatal() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let from = process.pid.clone();
        let alias = process
            .identity_domain
            .clone()
            .mint_ref([76, 0, 0])
            .expect("the alias reference is local");
        process.push_signal(Signal::Exit {
            from,
            origin: ResidentSignalExitOrigin::LocalAlias(alias),
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        assert!(
            !process.has_pending_fatal_exit() && !process.has_pending_trap_interrupt_exit(),
            "an alias is qualified only at the ordered fold"
        );
    }

    #[test]
    fn self_alias_snapshot_obligation_follows_only_its_captured_marker() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let alias = process.identity_domain.mint_ref([122, 0, 0]).unwrap();
        let word = dreamvm_term::execution_word_proof().small(73).unwrap();
        process.push_signal(Signal::AliasMsg {
            alias,
            from: dreamvm_resources::SelectedMessageFrom::Process(process.pid.clone()),
            msg: ResidentSignalRoot::unpublished(word),
            token: ResidentInboxMsgToken::Undefined,
            message_data: crate::signal_queue::ResidentSignalMessageData::empty(
                crate::inbox::InboxMessageDataMode::OnHeap,
            ),
            priority: true,
            publication_epoch: None,
        });
        assert!(
            !process.has_private_self_alias_signal(),
            "outer is not captured"
        );
        let ResidentSignalFoldAdmission::Accepted(request) =
            process.admit_next_resident_signal_fold(false)
        else {
            panic!("the exact self alias enters its original fold")
        };
        assert!(
            !process.has_private_self_alias_signal(),
            "an outer marker is still outer"
        );
        process.inbox.fetch_normalized_receive_prefix();
        assert!(
            process.has_private_self_alias_signal(),
            "the captured marker retains its self sender"
        );
        assert!(process.cancel_resident_signal_fold(request));
        assert!(
            process.has_private_self_alias_signal(),
            "rollback restores the same captured source"
        );

        let mut foreign_fixture = process_admission();
        let foreign_process = foreign_fixture.0.process_mut();
        let foreign = foreign_process.identity_domain.mint_pid(2, 0).unwrap();
        let alias = foreign_process
            .identity_domain
            .mint_ref([123, 0, 0])
            .unwrap();
        foreign_process.push_signal(Signal::AliasMsg {
            alias,
            from: dreamvm_resources::SelectedMessageFrom::Process(foreign),
            msg: ResidentSignalRoot::unpublished(word),
            token: ResidentInboxMsgToken::Undefined,
            message_data: crate::signal_queue::ResidentSignalMessageData::empty(
                crate::inbox::InboxMessageDataMode::OnHeap,
            ),
            priority: true,
            publication_epoch: None,
        });
        foreign_process.inbox.fetch_normalized_receive_prefix();
        assert!(!foreign_process.has_private_self_alias_signal());
        assert!(matches!(
            foreign_process.admit_next_resident_signal_fold(false),
            ResidentSignalFoldAdmission::Accepted(_)
        ));
        assert!(!foreign_process.has_private_self_alias_signal());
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
            process.admit_next_resident_signal_fold(false)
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
            process.admit_next_resident_signal_fold(false),
            ResidentSignalFoldAdmission::Accepted(request),
            "earlier original marker remains the admitted fold before kill"
        );
        assert!(
            process.has_pending_fatal_exit(),
            "pending kill vetoes execution"
        );
        assert!(process.pop_high_prio_signal(false).is_none());
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::ResidentSignalFold),
            1,
            "the earlier exact reason remains inventoried while kill waits"
        );
        assert!(process.cancel_resident_signal_fold(request));
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::ResidentSignalFold),
            0,
            "cancellation restores the reason to its original arrival slot"
        );
        assert!(matches!(
            process.next_signal(false),
            Some(Signal::Exit {
                reason: ExitReason::Abnormal(_),
                ..
            })
        ));
        assert!(matches!(
            process.pop_high_prio_signal(false),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                link_exit: false,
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
        process.push_signal(Signal::link(from.clone()));
        let ResidentSignalFoldAdmission::Accepted(request) =
            process.admit_next_resident_signal_fold(false)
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
        assert!(
            matches!(process.next_signal(false), Some(Signal::Link { from: peer, .. }) if peer == from)
        );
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
            admission.process.admit_next_resident_signal_fold(false)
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
            admission.process.admit_next_resident_signal_fold(false)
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
                home: 0,
                port: port.clone(),
                name: Some(name.clone()),
            });

        assert_eq!(
            process.selected_port_monitor_origin(&monitor_ref),
            Some(PortMonitorOut {
                home: 0,
                port: port.clone(),
                name: Some(name.clone()),
            })
        );
        assert_eq!(
            process.take_selected_port_monitor_origin(&monitor_ref),
            Some(PortMonitorOut {
                home: 0,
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

    fn defer_test_monitor_signal(process: &mut Process, reference: &DreamRef, change: bool) {
        let proof = dreamvm_term::execution_word_proof();
        let signal = if change {
            Signal::TimeOffsetChange {
                ref_id: reference.clone(),
                offset: crate::ResidentSignalRoot::unpublished(proof.small(19).unwrap()),
                tag: None,
            }
        } else {
            Signal::Down {
                ref_id: reference.clone(),
                object: crate::MonitorObject::Pid(process.pid.clone()),
                reason: crate::ResidentSignalRoot::unpublished(proof.small(23).unwrap()),
                tag: None,
            }
        };
        process.push_signal(signal);
        let ResidentSignalFoldAdmission::Accepted(request) =
            process.admit_next_resident_signal_fold(true)
        else {
            panic!("the original monitor signal enters its real ordered fold");
        };
        process
            .defer_resident_signal_fold_message(
                request,
                false,
                (!change).then(|| reference.clone()),
            )
            .unwrap();
    }

    #[test]
    fn deferred_monitor_flush_cohort_refusal_preserves_all_originals() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let first = process.identity_domain.mint_ref([201, 0, 0]).unwrap();
        let later = process.identity_domain.mint_ref([202, 0, 0]).unwrap();
        let timer = process.identity_domain.mint_ref([203, 0, 0]).unwrap();
        let target = process.pid.clone();
        for reference in [&first, &later] {
            process.commit_selected_process_monitor_origin(reference.clone(), target.clone());
            process
                .rare_mut()
                .alias_monitors_out
                .insert(reference.clone(), AliasMonitorMode::Demonitor);
            defer_test_monitor_signal(process, reference, false);
        }
        process.set_fiber_wake_timer(timer.clone());
        let before = (
            process.inbox.message_len(),
            process.inbox.signal_len(),
            process.inbox.entry_count(),
            process.inbox.removals(),
            process.inbox.resident_root_counts(),
        );
        let ids: Vec<_> = process
            .rare_opt()
            .unwrap()
            .deferred_message_builders
            .keys()
            .copied()
            .collect();
        crate::inbox::refuse_deferred_monitor_flush_match_for_test(2);
        assert!(
            process
                .prepare_deferred_monitor_flushes(&[first.clone(), later.clone()])
                .is_err()
        );
        assert_eq!(
            before,
            (
                process.inbox.message_len(),
                process.inbox.signal_len(),
                process.inbox.entry_count(),
                process.inbox.removals(),
                process.inbox.resident_root_counts()
            )
        );
        let rare = process.rare_opt().unwrap();
        assert_eq!(
            ids,
            rare.deferred_message_builders
                .keys()
                .copied()
                .collect::<Vec<_>>()
        );
        for reference in [&first, &later] {
            assert!(rare.monitors_out.contains_key(reference));
            assert!(rare.alias_monitors_out.contains_key(reference));
            assert!(process.has_deferred_monitor_down(reference));
        }
        assert_eq!(process.fiber_wake_timer(), Some(&timer));
        // Releasing the refused reservation leaves the exact cohort retryable.
        let (prepared, mut retirement) = process
            .prepare_deferred_monitor_flushes(&[first.clone(), later.clone()])
            .unwrap();
        process.commit_deferred_monitor_flush(prepared, &mut retirement);
        assert_eq!(retirement.retired.len(), 2);
        assert_eq!(process.inbox.message_len(), 0);
        assert_eq!(process.inbox.signal_len(), 0);
        retirement.retire().unwrap();
    }

    #[test]
    fn deferred_monitor_flush_empty_builder_or_reference_cohort_keeps_original_owner() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let reference = process.identity_domain.mint_ref([214, 0, 0]).unwrap();
        let (prepared, retirement) = process.prepare_deferred_monitor_flush(&reference).unwrap();
        assert!(prepared.inbox.is_none());
        assert!(!retirement.has_reserved_capacity());
        assert!(process.rare_opt().is_none());
        assert!(!process.has_deferred_monitor_down(&reference));
        retirement.retire().unwrap();
        defer_test_monitor_signal(process, &reference, false);
        crate::inbox::refuse_deferred_monitor_flush_match_for_test(1);
        let (prepared, mut retirement) = process.prepare_deferred_monitor_flushes(&[]).unwrap();
        assert!(prepared.inbox.is_none());
        assert!(!retirement.has_reserved_capacity());
        process.commit_deferred_monitor_flush(prepared, &mut retirement);
        assert_eq!(process.inbox.message_len(), 1);
        assert!(process.has_deferred_monitor_down(&reference));
        assert!(
            process.prepare_deferred_monitor_flush(&reference).is_err(),
            "empty preparation never consumes the original matching-source refusal"
        );
        assert_eq!(process.inbox.message_len(), 1);
    }

    #[test]
    fn deferred_monitor_flush_duplicate_refs_withdraw_down_once_and_all_changes() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let down = process.identity_domain.mint_ref([211, 0, 0]).unwrap();
        let change = process.identity_domain.mint_ref([212, 0, 0]).unwrap();
        let unrelated = process.identity_domain.mint_ref([213, 0, 0]).unwrap();
        defer_test_monitor_signal(process, &down, false);
        defer_test_monitor_signal(process, &change, true);
        defer_test_monitor_signal(process, &down, false);
        defer_test_monitor_signal(process, &change, true);
        defer_test_monitor_signal(process, &unrelated, false);
        let (prepared, mut retirement) = process
            .prepare_deferred_monitor_flushes(&[down.clone(), change, down.clone()])
            .unwrap();
        process.commit_deferred_monitor_flush(prepared, &mut retirement);
        assert_eq!(retirement.retired.len(), 3);
        assert_eq!(process.inbox.message_len(), 2);
        assert_eq!(process.inbox.signal_len(), 2);
        assert!(
            process.has_deferred_monitor_down(&down),
            "only the first one-shot DOWN is flushed"
        );
        assert!(process.has_deferred_monitor_down(&unrelated));
        assert_eq!(
            process.rare_opt().unwrap().deferred_message_builders.len(),
            2
        );
        retirement.retire().unwrap();
    }

    #[test]
    fn deferred_monitor_flush_owned_resources_retire_after_heap_loan_and_unwind() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        struct Payload {
            loaned: Arc<AtomicBool>,
            drops: Arc<AtomicUsize>,
            panics: Arc<AtomicUsize>,
            panic: bool,
        }
        impl Drop for Payload {
            fn drop(&mut self) {
                assert!(
                    !self.loaned.load(Ordering::SeqCst),
                    "original resource retires after the actual heap scope"
                );
                self.drops.fetch_add(1, Ordering::SeqCst);
                if self.panic {
                    self.panics.fetch_add(1, Ordering::SeqCst);
                    panic!("injected original source retirement panic");
                }
            }
        }
        impl dreamvm_term::ErasedResource for Payload {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        for unwind in [false, true] {
            let (mut admission, lease, _owner, _runtime) = process_admission();
            let loaned = Arc::new(AtomicBool::new(false));
            let drops = Arc::new(AtomicUsize::new(0));
            let panics = Arc::new(AtomicUsize::new(0));
            let mut references = Vec::new();
            for ordinal in 0..2 {
                let resource = dreamvm_term::ResourceRef::from_erased(
                    Arc::new(Payload {
                        loaned: Arc::clone(&loaned),
                        drops: Arc::clone(&drops),
                        panics: Arc::clone(&panics),
                        panic: ordinal == 0,
                    }),
                    "deferred_monitor_cancellation",
                );
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
                    let value = builder.resource(resource)?;
                    builder.select_result(value)
                })
                .unwrap();
                let (reason, incident) = ProcessHeap::build_off_vm_owned_plan(
                    &lease,
                    plan,
                    |atom: erly_symbols::Atom| Ok::<_, Infallible>(AtomIndex::pack(atom, 0, 0)),
                )
                .unwrap();
                assert!(!incident);
                let reference = admission
                    .process
                    .identity_domain
                    .mint_ref([220 + ordinal, 0, 0])
                    .unwrap();
                let recipe = crate::ResidentSignalPublicationRecipe::down(
                    reference.clone(),
                    crate::MonitorObject::Pid(admission.process.pid.clone()),
                    OwnedTermCohort::new(vec![reason]).unwrap(),
                )
                .unwrap();
                // Construct the exact admitted owned-fold unit state. The real
                // producer and conversion retain one original recipe owner.
                let generation = core::num::NonZeroU64::new(u64::from(ordinal) + 1).unwrap();
                let request = ResidentSignalFoldRequest { generation };
                admission
                    .process
                    .push_signal(Signal::ResidentSignalFold { generation });
                let rare = admission.process.rare_mut();
                rare.resident_signal_fold_generation = generation.get();
                rare.resident_signal_fold = Some(ResidentSignalFoldHolder {
                    request,
                    signal: ResidentSignalFoldSource::Staged(recipe),
                    timer_pauses: None,
                });
                admission
                    .process
                    .defer_resident_signal_fold_message(request, false, Some(reference.clone()))
                    .unwrap();
                references.push(reference);
            }
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert_eq!(
                admission.process.inbox.resident_root_counts(),
                (0, 0),
                "owned payloads are not resident roots"
            );
            let (prepared, mut retirement) = admission
                .process
                .prepare_deferred_monitor_flushes(&references)
                .unwrap();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let ProcessAdmission { process, heap } = &mut admission;
                heap.with_term_scope(|_scope| {
                    loaned.store(true, Ordering::SeqCst);
                    process.commit_deferred_monitor_flush(prepared, &mut retirement);
                    assert_eq!(drops.load(Ordering::SeqCst), 0);
                    assert_eq!(process.inbox.message_len(), 0);
                    assert!(
                        !unwind,
                        "injected terminal unwind after original source withdrawal"
                    );
                });
            }));
            loaned.store(false, Ordering::SeqCst);
            assert_eq!(result.is_err(), unwind);
            assert_eq!(
                drops.load(Ordering::SeqCst),
                0,
                "unwind retains the original outer carrier"
            );
            // TERM's selected ContainedResourceRef owns destructor panic
            // containment. The outer source carrier preserves that result.
            assert!(retirement.retire().is_ok());
            assert_eq!(
                panics.load(Ordering::SeqCst),
                1,
                "the real first resource destructor panics once"
            );
            assert_eq!(
                drops.load(Ordering::SeqCst),
                2,
                "later original owners retire despite the first panic"
            );
            assert_eq!(admission.process.inbox.message_len(), 0);
            assert!(
                admission
                    .process
                    .rare_opt()
                    .unwrap()
                    .deferred_message_builders
                    .is_empty()
            );
        }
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

        assert!(process.commit_selected_process_demonitor_origin(&monitor_ref));
        let rare = process
            .rare_opt()
            .expect("the monitor state remains materialised");
        assert!(!rare.monitors_out.contains_key(&monitor_ref));
        assert!(!rare.priority_monitors_out.contains(&monitor_ref));
        assert!(!rare.alias_monitors_out.contains_key(&monitor_ref));
        assert!(!process.commit_selected_process_demonitor_origin(&monitor_ref));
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
            process.next_signal_selected_monitor_has_registered_name(false),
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
            .next_signal(false)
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
            process.next_signal_selected_monitor_has_registered_name(false),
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
            .next_signal(false)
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
            process.next_signal_selected_monitor_has_registered_name(false),
            None,
            "a later monitor cannot be preflighted across an older signal"
        );
        assert!(matches!(
            process.next_signal(false),
            Some(Signal::Demonitor { .. })
        ));
        assert_eq!(
            process.next_signal_selected_monitor_has_registered_name(false),
            Some(false)
        );
    }

    #[test]
    fn process_admission_rejects_a_scheduler_lease_from_another_vm() {
        let (admission, _lease, _term_owner, _runtime_owner) = process_admission();
        assert!(
            admission.process().initial_call.is_none(),
            "private process admission has no initial MFA before BEAM entry",
        );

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
    fn parked_native_dictionary_moves_its_bucket_owner_and_relocates_roots() {
        let mut fixture = process_admission();
        let proof = dreamvm_term::execution_word_proof();
        let process = fixture.0.process_mut();
        process.prepare_native_process_dictionary().unwrap();
        let mut dictionary = dreamvm_term::ResidentProcessDictionary::default();
        let mut candidate = dictionary
            .prepare_candidate(proof.nil(), 8, 1, &[3])
            .unwrap();
        candidate
            .publish_changed_root(0, proof.small(42).unwrap())
            .unwrap();
        candidate.commit(&mut dictionary).unwrap();
        process.restore_native_process_dictionary(dictionary);
        let counts = process.execution_root_counts();
        assert_eq!(
            counts.get(ProcessExecutionRootKind::ProcessDictionaryBucket),
            8
        );
        let mut visited = Vec::new();
        process
            .visit_execution_roots_mut(|role, slot| {
                visited.push(role);
                if role == ProcessExecutionRootKind::ProcessDictionaryBucket {
                    *slot = proof.small(43).unwrap();
                }
            })
            .retain_selected();
        assert_eq!(
            visited,
            vec![ProcessExecutionRootKind::ProcessDictionaryBucket; 8]
        );
        let dictionary = process.take_native_process_dictionary();
        assert_eq!(dictionary.used_slots(), 8);
        assert_eq!(dictionary.bucket_root(3), Some(proof.small(43).unwrap()));
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::ProcessDictionaryBucket),
            0
        );
        process.restore_native_process_dictionary(dictionary);
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::ProcessDictionaryBucket),
            8
        );
    }

    #[test]
    fn process_execution_root_counts_and_visitor_share_one_role_census() {
        let mut fixture = process_admission();
        let proof = dreamvm_term::execution_word_proof();
        let process = fixture.0.process_mut();
        let rare = process.rare_mut();
        rare.io_opts.insert(
            AtomIndex::pack(erly_symbols::Atom::known("encoding"), 0, 0),
            proof.small(14).expect("small option"),
        );

        let counts = process.execution_root_counts();
        assert_eq!(counts.get(ProcessExecutionRootKind::InboxMessage), 0);
        assert_eq!(counts.get(ProcessExecutionRootKind::IoOption), 1);
        assert_eq!(counts.total(), 1);

        let mut roles = Vec::new();
        let authority = process.visit_execution_roots_mut(|kind, _slot| roles.push(kind));
        authority.retain_selected();
        assert_eq!(roles, vec![ProcessExecutionRootKind::IoOption]);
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
    fn literal_release_captures_one_original_holder_and_retains_code_check_order() {
        use dreamvm_gc::Rootset;
        use dreamvm_term::{
            PreparedTermBuildPlan, ResidentPersistentTermStoreVersion, TermBuildRootMap,
        };

        let mut fixture = process_admission();
        let (admission, lease, _, _) = &mut fixture;
        let mut resident_value = admission.heap.with_term_scope(|scope| scope.nil());
        admission.heap.with_term_scope(|mut scope| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let field = builder.small(7)?;
                let value = builder.tuple(&[field])?;
                builder.select_result(value)
            })
            .unwrap();
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
                .publish_into(&mut resident_value);
        });
        let mut detach_retirement = None;
        let detached = admission.heap.with_term_scope(|mut scope| {
            scope.detach_owned_term(lease, resident_value, &mut detach_retirement)
        });
        if let Some(cancellation) = detach_retirement.take() {
            cancellation
                .retire()
                .expect("resident fixture cancellation retires after heap scope");
        }
        let value = detached.result.unwrap();
        let key = || OwnedTerm::portable_small(1).unwrap();
        let version = ResidentPersistentTermStoreVersion::new(lease.fragment_publication_domain())
            .put(key(), value)
            .unwrap()
            .into_version()
            .unwrap();
        let old = version.lookup(key()).unwrap().unwrap();
        let (_, source) = version.erase(key()).unwrap().into_parts();
        let source = source.unwrap();
        let area = source.area().unwrap().clone();
        source.retire();

        let process = &mut admission.process;
        let requester = process.identity_domain.mint_pid(2, 0).unwrap();
        let module = AtomIndex::pack(erly_symbols::Atom::known("fixture"), 0, 0);
        let public_request = |id| PendingSystemCodeCheck {
            requester: requester.clone(),
            request_id: ResidentSignalRoot::unpublished(
                dreamvm_term::execution_word_proof().small(id).unwrap(),
            )
            .into(),
            module: module.clone(),
        };
        process.push_pending_system_code_check(public_request(41));
        process.push_signal(Signal::LiteralRelease {
            area: area.clone(),
            kind: crate::RuntimeLiteralReleaseKind::PersistentTerm,
            frontier: None,
            completion: crate::LiteralReleaseCompletionReceipt::new(Arc::new(
                std::sync::atomic::AtomicBool::new(false),
            )),
        });
        process.try_reserve_selected_internal_system_task().unwrap();
        assert!(process.commit_next_selected_internal_system_task(false));
        assert!(
            process.has_pending_signals(),
            "the rootless continuation keeps the original CLA signal position"
        );
        assert!(!process.persistent_literal_release_signal_check_complete());
        process.record_persistent_literal_release_gc_need(false, 0);
        assert!(process.persistent_literal_release_signal_check_complete());
        assert!(
            !process.has_pending_signals(),
            "the committed semantic check retires the anchor before later GC"
        );
        process.push_pending_system_code_check(public_request(42));
        let _admitted = process
            .inbox
            .try_prepare_message_queue_data_conversion_marker()
            .unwrap();
        process.push_signal(Signal::MessageQueueDataConversion(
            PendingMessageQueueDataConversion {
                frontier: None,
                acceptance_frontier: [None; 3],
                cursors: [None; 3],
                lane_positions: [0; 3],
                adjustment_slice_messages: 0,
                adjustment_slice_raw_units: 0,
                adjustment_slice_raw_limit: None,
                adjustment_slice_open: false,
                adjustment_active_candidate: None,
            },
        ));
        process.try_reserve_selected_internal_system_task().unwrap();
        assert!(process.commit_next_selected_internal_system_task(false));
        process.set_message_queue_data_requested(true);

        let before_release = process
            .prepare_selected_pending_system_code_checks()
            .unwrap();
        assert_eq!(before_release.len(), 1);
        assert!(!process.advance_persistent_literal_release_dependency(None));
        process.commit_selected_pending_system_code_checks(&before_release);
        assert!(!process.has_pending_system_code_checks());
        let original = std::num::NonZeroU64::new(17).unwrap();
        let later = std::num::NonZeroU64::new(18).unwrap();
        assert!(!process.advance_persistent_literal_release_dependency(Some(original)));
        assert!(process.persistent_literal_release_waits_for(original));
        assert!(!process.advance_persistent_literal_release_dependency(Some(original)));
        assert!(process.take_ready_persistent_literal_release().is_none());
        assert!(process.advance_persistent_literal_release_dependency(Some(later)));
        assert!(!process.persistent_literal_release_waits_for(later));
        let release = process.take_ready_persistent_literal_release().unwrap();
        assert!(release.source.same_source(&area));
        assert_eq!(old.persistent_value_is_published(), Some(false));
        let after_release = process
            .prepare_selected_pending_system_code_checks()
            .unwrap();
        assert_eq!(after_release.len(), 1);
        assert_eq!(
            after_release[0].request_id,
            dreamvm_term::execution_word_proof().small(42).unwrap()
        );
        process.commit_selected_pending_system_code_checks(&after_release);
        assert!(process.has_pending_message_queue_data_conversion());
        process.finish_message_queue_data_conversion();
        assert!(!process.has_pending_selected_system_tasks());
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
            request_id: ResidentSignalRoot::unpublished(gc_id).into(),
            mode: GcRequest::Minor,
            deferred_collection: false,
        });
        process.push_pending_system_code_check(PendingSystemCodeCheck {
            requester: code_requester.clone(),
            request_id: ResidentSignalRoot::unpublished(code_id).into(),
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

        // A major request folded while the original minor collection is
        // retained stays rooted without changing that collection's request.
        let later_id = proof.small(43).expect("later GC request identifier");
        process.accept_selected_taskless_system_task(
            gc_requester.clone(),
            ResidentSignalRoot::unpublished(later_id),
            SystemTaskKind::GarbageCollect {
                mode: GcRequest::Major,
            },
            true,
        );
        assert_eq!(process.flags.gc_request, None);
        assert_eq!(
            process.prepare_selected_pending_system_gc().unwrap().len(),
            1
        );
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::PendingSystemGcRequestId),
            2
        );
        process.commit_selected_pending_system_gc(&gc);
        assert_eq!(process.take_gc_request(), Some(GcRequest::Major));
        let later = process.prepare_selected_pending_system_gc().unwrap();
        assert_eq!(later.len(), 1);
        assert_eq!(later[0].request_id, later_id);
        assert!(matches!(
            later[0].kind,
            SystemTaskKind::GarbageCollect {
                mode: GcRequest::Major
            }
        ));
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::PendingSystemGcRequestId),
            1
        );
        process.commit_selected_pending_system_gc(&later);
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

        // An automatic collection can own the retained purpose without any
        // original system-GC reply. Its empty completion still arms later work.
        process.accept_selected_taskless_system_task(
            gc_requester,
            ResidentSignalRoot::unpublished(later_id),
            SystemTaskKind::GarbageCollect {
                mode: GcRequest::Major,
            },
            true,
        );
        assert!(!process.has_pending_system_gc());
        assert!(process.has_pending_selected_system_tasks());
        assert_eq!(process.flags.gc_request, None);
        let original = process.prepare_selected_pending_system_gc().unwrap();
        assert!(original.is_empty());
        process.commit_selected_pending_system_gc(&original);
        assert_eq!(process.flags.gc_request, Some(GcRequest::Major));
        assert!(process.has_pending_system_gc());
        assert_eq!(process.take_gc_request(), Some(GcRequest::Major));
        let later = process.prepare_selected_pending_system_gc().unwrap();
        assert_eq!(later.len(), 1);
        process.commit_selected_pending_system_gc(&later);
        assert!(!process.has_pending_selected_system_tasks());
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

    fn portable_alias_payload(
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
    ) -> dreamvm_term::PortableSmallMessage {
        heap.with_term_scope(|mut scope| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(31)?;
                let payload = builder.tuple(&[value])?;
                builder.select_result(payload)
            })
            .unwrap();
            let (built, _, _, incident) = scope
                .prepare_term_build(
                    lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |_| -> Result<dreamvm_term::AtomIndex, Infallible> { unreachable!() },
                    |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts();
            assert!(!incident);
            let mut payload = scope.nil();
            built.publish_into(&mut payload);
            scope
                .try_detach_portable_small_message(lease, payload)
                .unwrap()
        })
    }

    #[test]
    fn portable_alias_install_keeps_payload_root_category() {
        let (admission, lease, _term_owner, _runtime_owner) = process_admission();
        let (mut process, mut heap) = admission.into_parts();
        let small = portable_alias_payload(&mut heap, &lease);
        let alias = process.identity_domain.mint_ref([1, 2, 3]).unwrap();
        let recipe = ResidentSignalPublicationRecipe::from_portable_small_alias(
            alias,
            small,
            dreamvm_resources::SelectedMessageFrom::Process(process.pid.clone()),
            false,
        );
        let prepared = process
            .prepare_resident_signal_publication(heap.with_term_scope(|scope| scope.nil()), recipe)
            .unwrap();
        let prevalidated = process
            .inbox
            .prevalidate_resident_signal_publication(prepared)
            .unwrap();
        let atoms = dreamvm_atom_table::AtomTable::default();
        let postcommit = heap.with_term_scope(|mut scope| {
            prevalidated
                .install_for_scheduler_terminal(&mut scope, &lease, &atoms, |_| {
                    Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0))
                })
                .unwrap()
        });
        assert_eq!(
            process
                .prepare_scheduler_resident_inbox_postcommit(postcommit)
                .publish(),
            (false, 0)
        );
        assert_eq!(
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::InboxSignalAliasMessage),
            1
        );
    }

    #[test]
    fn portable_alias_fragment_refusal_preserves_recipe_for_retry() {
        let (admission, lease, _term_owner, _runtime_owner) = process_admission();
        let (mut process, mut heap) = admission.into_parts();
        let small = portable_alias_payload(&mut heap, &lease);
        let alias = process.identity_domain.mint_ref([1, 2, 3]).unwrap();
        let mut recipe = ResidentSignalPublicationRecipe::from_portable_small_alias(
            alias,
            small,
            dreamvm_resources::SelectedMessageFrom::Process(process.pid.clone()),
            false,
        );
        recipe.set_selected_alias_fragment_mode(crate::InboxMessageDataMode::OffHeap);
        let atoms = dreamvm_atom_table::AtomTable::default();
        for refuse in [true, false] {
            let prepared = process
                .prepare_resident_signal_publication(
                    heap.with_term_scope(|scope| scope.nil()),
                    recipe,
                )
                .unwrap();
            let prevalidated = process
                .inbox
                .prevalidate_resident_signal_publication(prepared)
                .unwrap();
            let result = heap
                .with_term_scope(|mut scope| {
                    prevalidated
                        .install_for_scheduler_terminal_with_fragment_slot(
                            &mut scope,
                            &lease,
                            &atoms,
                            |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                            || {
                                if refuse {
                                    Err(RegionSetTermBuildRejection::Allocation)
                                } else {
                                    process
                                        .try_reserve_next_inbox_fragment_slot()
                                        .map_err(|_| RegionSetTermBuildRejection::Allocation)
                                }
                            },
                        )
                        .map_err(Box::new)
                })
                .map_err(|failure| *failure);
            if refuse {
                let Err(crate::inbox::ResidentInboxPublicationInstallFailure::RetrySignal {
                    recipe: retained,
                    ..
                }) = result
                else {
                    panic!("Fragment refusal must return the portable alias recipe");
                };
                assert_eq!(retained.deferred_message_root_count(), 1);
                assert_eq!(
                    retained.accepted_placement.unwrap().mode(),
                    crate::InboxMessageDataMode::OffHeap
                );
                recipe = retained;
                assert_eq!(process.inbox.signal_len(), 0);
            } else {
                process
                    .prepare_scheduler_resident_inbox_postcommit(result.unwrap())
                    .publish();
                let Some(Signal::AliasMsg { message_data, .. }) = process.next_signal(false) else {
                    panic!("one retry publishes the original alias signal");
                };
                assert_eq!(message_data.data_mode, crate::InboxMessageDataMode::OffHeap);
                assert_eq!(message_data.fragment_words, 2);
                assert!(message_data.fragment_span.is_some());
                break;
            }
        }
    }

    #[test]
    fn deferred_portable_alias_retains_selected_cohort_and_fragment_mode() {
        for mode in [
            None,
            Some(crate::InboxMessageDataMode::OnHeap),
            Some(crate::InboxMessageDataMode::OffHeap),
        ] {
            let (admission, lease, _term_owner, _runtime_owner) = process_admission();
            let (mut process, mut heap) = admission.into_parts();
            let small = portable_alias_payload(&mut heap, &lease);
            let alias = process.identity_domain.mint_ref([1, 2, 3]).unwrap();
            let from = dreamvm_resources::SelectedMessageFrom::Process(process.pid.clone());
            let mut recipe = ResidentSignalPublicationRecipe::from_portable_small_alias(
                alias,
                small,
                from.clone(),
                true,
            );
            if let Some(mode) = mode {
                recipe.set_selected_alias_fragment_mode(mode);
            }
            let generation = core::num::NonZeroU64::new(1).unwrap();
            let request = ResidentSignalFoldRequest { generation };
            let marker = process
                .inbox
                .prepare_arrival_signal_fold_marker(generation)
                .unwrap();
            process.rare_mut().resident_signal_fold = Some(ResidentSignalFoldHolder {
                request,
                signal: ResidentSignalFoldSource::Staged(recipe),
                timer_pauses: None,
            });
            process.inbox.publish_arrival_signal_fold_marker(marker);
            process
                .defer_alias_signal_fold_message(request, true, from, Vec::new())
                .unwrap();
            assert!(process.resident_signal_fold_request().is_none());
            let entry = process
                .rare_opt()
                .unwrap()
                .deferred_message_builders
                .values()
                .next()
                .unwrap();
            assert_eq!(entry.accepted_fragment_mode(), mode);
            assert_eq!(entry.term_root_count(), 0);
            assert!(entry.owned_inputs().unwrap().is_empty());
            assert!(entry.monitor_flush.is_none());
            let (plan, roots, _, disposition) = entry.prepare_selected().unwrap().into_parts();
            assert!(roots.is_empty());
            assert_eq!(
                disposition,
                dreamvm_error::DeferredMessageBuildDisposition::CompleteSignal {
                    has_trace_label: false
                }
            );
            heap.with_term_scope(|mut scope| {
                let (built, _, _, incident) = scope
                    .prepare_term_build(
                        &lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |_| -> Result<dreamvm_term::AtomIndex, Infallible> { unreachable!() },
                        |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .build()
                    .unwrap()
                    .into_parts();
                assert!(!incident);
                let mut payload = scope.nil();
                if mode.is_some() {
                    let (cohort, _) = built.into_cohort_and_fragment_span().unwrap();
                    assert_eq!(cohort.len(), 1, "selected aliases return a payload cohort");
                    cohort
                        .into_values()
                        .next()
                        .unwrap()
                        .publish_into(&mut payload);
                } else {
                    let _admissions = scope
                        .unpack_built_tuple_into_slice(built, std::slice::from_mut(&mut payload))
                        .unwrap();
                }
                scope
                    .with_term_ref(payload, |value| {
                        assert_eq!(value.tuple_arity().unwrap(), Some(1));
                        assert_eq!(
                            value
                                .with_tuple_element(0, |child| child.as_small())
                                .unwrap(),
                            Some(Some(31))
                        );
                    })
                    .unwrap();
            });
        }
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
            dreamvm_resources::SelectedMessageFrom::Process(process.pid.clone()),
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
    fn stale_counter_retirement_preserves_fresh_counters_after_token_clear() {
        let mut fixture = process_admission();
        let process = fixture.0.process_mut();
        let generation = crate::SeqTraceResetGeneration::new();
        {
            let rare = process.rare_mut();
            rare.seq_trace_clock = 20;
            rare.seq_trace_lastcnt = 5;
            rare.seq_trace_counter_generation = Some(generation.stamp());
        }
        process.flags.seq_trace_token = None;
        process.retire_stale_seq_trace_state();
        assert_eq!(process.rare_opt().unwrap().seq_trace_clock, 20);
        assert_eq!(process.rare_opt().unwrap().seq_trace_lastcnt, 5);
        generation.advance().expect("one checked VM reset");
        process.retire_stale_seq_trace_state();
        assert_eq!(process.rare_opt().unwrap().seq_trace_clock, 0);
        assert_eq!(process.rare_opt().unwrap().seq_trace_lastcnt, 0);
        assert!(
            process
                .rare_opt()
                .unwrap()
                .seq_trace_counter_generation
                .is_none()
        );
    }

    #[test]
    fn resident_seq_trace_send_projects_signed_sixty_bits_and_retains_full_counter() {
        let mut fixture = process_admission();
        let proof = dreamvm_term::execution_word_proof();
        let process = fixture.0.process_mut();
        process.flags.seq_trace_token = Some(ResidentSeqTraceToken::fixture(
            proof.small(17).expect("small label"),
            0,
            0,
        ));
        let mask = (1_u64 << 60) - 1;
        process.rare_mut().seq_trace_clock = mask;
        process.rare_mut().seq_trace_lastcnt = mask;
        let serials = process
            .with_prepared_resident_seq_trace_for_send(|token| {
                Ok::<_, ()>(token.expect("the source has one token").serial_pair())
            })
            .expect("the prepared source commits");
        assert_eq!(serials, (-1, 0));
        assert_eq!(process.rare_opt().unwrap().seq_trace_clock, 1_u64 << 60);
        let token = ResidentSeqTraceToken::fixture(proof.small(17).unwrap(), 0, -1);
        assert_eq!(token.metadata.arriving_serial(), mask);
        process.rare_mut().seq_trace_clock = u64::MAX;
        process
            .with_prepared_resident_seq_trace_for_send(|token| {
                assert_eq!(
                    token
                        .expect("the source token remains active")
                        .serial_pair(),
                    (-1, 0)
                );
                Ok::<_, ()>(())
            })
            .expect("the full Uint wraps without saturation");
        assert_eq!(process.rare_opt().unwrap().seq_trace_clock, 0);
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
        let mut session = admission.heap.with_term_scope(|mut scope| {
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
                .finish_exact_resident_send_source_detach(
                    &mut admission.process,
                    lease,
                    &mut session,
                )
                .result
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
                    .advance_exact_resident_send_source_detach(lease, &mut session, 1)
                    .result
                    .expect("portable label roles advance")
            });
            match progress {
                crate::ResidentSendSourceDetachProgress::Pending => continue,
                crate::ResidentSendSourceDetachProgress::Ready => break,
            }
        }
        let sources = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .finish_exact_resident_send_source_detach(
                    &mut admission.process,
                    lease,
                    &mut session,
                )
                .result
                .expect("the alias-attempt source finishes")
        });
        let (payload, ordinary, seq, authored_targets, copy_observation) = sources.into_parts();
        assert!(copy_observation.is_empty());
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
                    Some(crate::ResidentSendAuthoredTargetSource::from_request_rooted_word(target)),
                    false,
                )
                .expect("the rooted target joins the bounded detach")
        });
        let mut ready = false;
        for _ in 0..512 {
            let progress = admission.heap.with_term_scope(|mut scope| {
                ProcessTermContext::new(&mut scope)
                    .advance_exact_resident_send_source_detach(lease, &mut session, 1)
                    .result
                    .expect("portable immediate roles advance")
            });
            match progress {
                crate::ResidentSendSourceDetachProgress::Pending => continue,
                crate::ResidentSendSourceDetachProgress::Ready => {
                    ready = true;
                    break;
                }
            }
        }
        assert!(ready, "the bounded detach reaches Ready");
        let sources = admission.heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .finish_exact_resident_send_source_detach(
                    &mut admission.process,
                    lease,
                    &mut session,
                )
                .result
                .expect("the ready detach finishes exactly once")
        });
        let (payload, ordinary, seq, authored_targets, copy_observation) = sources.into_parts();
        assert!(copy_observation.is_empty());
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

#[cfg(test)]
mod alias_entry_tests {
    use super::*;

    #[test]
    fn keyed_entry_keeps_stored_wrapper_and_rejects_a_foreign_internal_ref() {
        let domain = VmIdentityDomain::new();
        let stored = domain.mint_ref([7, 0, 0]).unwrap();
        let query = domain.mint_ref_words(&[7]).unwrap();
        assert_eq!(stored, query);
        let mut entries = RefRegistryMap::new(domain.clone());
        entries.insert(stored, 42_u32);
        let (reference, value) = entries.get_key_value(&query).unwrap();
        assert_eq!(reference.ids(), &[7, 0, 0]);
        assert!(std::ptr::eq(reference, entries.keys().next().unwrap()));
        assert_eq!(*value, 42);
        assert_eq!(entries.len(), 1);
        assert!(
            entries
                .get_key_value(&domain.mint_ref([8, 0, 0]).unwrap())
                .is_none()
        );
        let foreign = VmIdentityDomain::new().mint_ref([7, 0, 0]).unwrap();
        assert!(entries.get_key_value(&foreign).is_none());
    }
}

#[cfg(test)]
mod owner_transfer_layout_tests {
    use super::*;

    #[test]
    fn owner_transfer_and_cache_aligned_layout_bounds() {
        let transfer_bytes = core::mem::size_of::<ProcessOwnerTransfer>();
        assert!(
            transfer_bytes <= 1024,
            "ProcessOwnerTransfer exceeded 1024 bytes: {transfer_bytes}"
        );
        eprintln!("ProcessOwnerTransfer size = {transfer_bytes} bytes");
        assert_eq!(
            core::mem::align_of::<crate::live_set::CacheAligned<core::sync::atomic::AtomicU64>>(),
            64
        );
        assert_eq!(
            core::mem::size_of::<crate::live_set::CacheAligned<core::sync::atomic::AtomicU64>>(),
            64
        );
    }
}

#[cfg(test)]
#[path = "message_queue_data_conversion_tests.rs"]
mod message_queue_data_conversion_tests;
