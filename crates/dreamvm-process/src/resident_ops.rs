//! Call-scoped semantic process operations for an executing resident.
//!
//! [`ResidentOps`] is the process-aware BIF boundary. It deliberately hides
//! the resident store and exposes only named process effects and owned
//! observations. A production scheduler binds the callback backend to its
//! exact `ResidentStore` lease for a run slice and to the unleased store at a
//! scheduler boundary. [`ProcessTable`] implements the same private operation
//! interface for standalone process-layer consumers and conformance tests. A
//! scheduler slot also supplies the exact current pid and packed local key so
//! self-directed operations do not have to recover identity from visible pid
//! fields.
//!
//! The type is neither cloneable nor transferable between threads. No method
//! returns a resident, table, collection, queue, route, or home handle, and no
//! borrowed resident state may escape a call. Those constraints let the
//! scheduler change the physical owner to an executing resident lease without
//! changing process-aware BIF signatures. Dispatch crosses the borrowed
//! resident backend once, while the exact heap scope stays statically typed
//! behind a checked, panic-safe reborrow.
//!
//! Mailbox and signal publication joins the exact process term scope and
//! complete root inventory around each purpose-specific prepare, install,
//! and publish sequence.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;

use std::sync::Arc;

use dreamvm_bif_traits::{ExportLookup, TraceCodeBarrier};

use dreamvm_term::{AtomIndex, Pid, Port as DreamPort, Ref as DreamRef, VmIdentityDomain};

use dreamvm_term::{
    ExecutionWord, OwnedBitstringBytes, OwnedTerm, OwnedTermCohort,
    RegionSetTermProjectionRejection, RegionSetTermRef, RegionSetTermRefRejection,
    RegionSetWritableAppendMode, RegionSetWritableTailFinishRejection, SchedulerTermLease,
};

use crate::ProcessHeapObservation;

use crate::inbox::{
    PreparedResidentInboxPublication, PreparedResidentSignalPublication, ResidentInboxMsgToken,
    ResidentInboxPublicationPreparationError, ResidentMailboxAwaitCandidate,
    ResidentOwnedSendPayload, ResidentReceiveCandidate, ResidentSeqTraceMetadata,
    ResidentSignalPublicationPreparationError, ResidentSignalPublicationRecipe,
    ResidentStagedMessage,
};

use crate::name_registry::SelectedNameRegistryRejection;
use crate::{
    AliasMonitorMode, DistMonitorTarget, DistSpawnCleanupState, DistSpawnReplyState,
    GcInfoSnapshot, IntrospectReplyCell, IoReplyCell, MonitorNodesOpts, MonitorRef, NameRegError,
    OutgoingMonitorTarget, PendingDistDemonitor, PendingDistExit, PendingDistLink,
    PendingDistMonitor, PendingDistRelationshipNoproc, PendingDistSpawnRequest, PendingDistUnlink,
    PortMonitorOut, Process, ProcessPriority, ProcessStatus, RegName, Signal, SignalDispatch,
    SpawnOpts,
};

use crate::{FreshPidReservation, LocalPidKey, ProcessTable};
mod mailbox;
mod ops_mailbox;
mod term_context;
pub(crate) use mailbox::PreparedReceiveRareState;
pub use mailbox::{
    LoopRecResidentStep, PreparedResidentFiberReceiveRemoval,
    PreparedResidentFiberReceiveRemovalTransfer, PreparedResidentInetControlForward,
    PreparedResidentInetControlForwardTransfer, PreparedResidentReceiveRemoval,
    PreparedResidentReceiveRemovalInverse, PreparedResidentReceiveRemovalTransfer,
    ResidentDetachStep, ResidentFiberReceiveMatchKind, ResidentFiberReceivePreparation,
    ResidentFiberReceivePreparationFailure, ResidentFiberReceiveSelection,
    ResidentInetControlMailboxPreparation, ResidentInetControlMailboxPreparationFailure,
    ResidentMailboxAwaitPreparation, ResidentMailboxAwaitPreparationFailure,
    ResidentMailboxAwaitProjectionFailure, ResidentMailboxAwaitReceiveTracePreparationFailure,
    ResidentNativeMailboxDetachRequest, ResidentNativeMailboxDetachSession,
    ResidentNativeMailboxTakeFailure, ResidentNativeMailboxTakeOutcome, ResidentNativeMessageKind,
    ResidentNativeOwnedMatch, ResidentNativeSendPaidSources, ResidentNativeSysMetadata,
    ResidentOwnedSendSourcePreparationFailure, ResidentReceiveRemovalPreparationFailure,
    ResidentSendAuthoredTargetSource, ResidentSendSeqTraceEffect, ResidentSendSourceDetachProgress,
    ResidentSendSourceDetachRequest, ResidentSendSourceDetachSession,
    ResidentSendSourceDetachSessionTransfer, ResidentSendSourceDetachStep,
    ResidentSendSourcePreparationFailure, ResidentSendSourceRetirement, ResidentSendSources,
    TokenlessReceiveRemoval,
};
use mailbox::{
    NativeMailboxTakeMode, NativeMailboxTaken, ResidentNativeMailboxCandidate,
    commit_prepared_resident_fiber_receive_removal_from,
    commit_prepared_resident_receive_payload_from, commit_prepared_resident_receive_removal_from,
    commit_prepared_resident_receive_token_from, commit_selected_mailbox_await_token,
    take_native_mailbox_message_owned_from,
};
mod backend;
use backend::ResidentSemanticBackend;
pub use backend::ResidentSemanticCallbacks;
use backend::{CallbackBackend, visit_process_mut_owned, visit_process_owned};
pub use backend::{
    CurrentResident, FittingOwnerLocalEffect, FittingOwnerLocalEffectResult,
    FittingOwnerLocalEffects, FittingOwnerLocalSendTarget, FittingProcessBifTerminal,
    FittingTimerTerminal, ResidentCallbackBackend, ResidentCallbacks,
};
mod custody;
mod ops_relationships;
mod ops_signals;
mod ops_trace;
pub use custody::{
    ResidentNativeMailboxDetachSessionForward, ResidentNativeMailboxDetachSessionInverse,
    ResidentNativeMailboxDetachSessionTransfer, ResidentSendSourceDetachSessionOwnerRestoreStorage,
    ResidentSendSourceDetachSessionOwnerTransferStorage,
};
mod ops_introspection;
mod ops_process_flags;

#[doc(hidden)]
pub type VisitProcess<C> =
    fn(&C, Option<&Process>, &Pid, &mut dyn for<'resident> FnMut(Option<&'resident Process>));
#[doc(hidden)]
pub type VisitProcessMut<C> = fn(
    &mut C,
    Option<&mut Process>,
    &Pid,
    &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
);
#[doc(hidden)]
pub type IdentityDomain<C> = for<'context> fn(&'context C) -> &'context VmIdentityDomain;
#[doc(hidden)]
pub type AtomTable<C> = for<'context> fn(&'context C) -> &'context dreamvm_atom_table::AtomTable;
#[doc(hidden)]
pub type ExportLookupCallback<C> =
    for<'context> fn(&'context C) -> Option<&'context Arc<dyn ExportLookup>>;
#[doc(hidden)]
pub type TraceCodeBarrierCallback<C> = fn(&C) -> Option<TraceCodeBarrier>;
#[doc(hidden)]
pub type TakeNativeMailboxMessageOwned<C> =
    for<'output, 'scope> fn(
        &mut C,
        &mut Process,
        &Pid,
        ResidentNativeMailboxTermScope<'output, 'scope>,
        &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentNativeMailboxTakeOutcome<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
    >;

/// Result of preparing and committing the next selected introspection or
/// purge-CPC signal.
///
/// The backend performs both pending-holder reservations while the boxed
/// signal remains installed. `Accepted` therefore means the later take and
/// pending push were allocation-free and the interpreter must stop at the
/// request's exact service boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedSignalAdmission {
    /// The next drainable signal has another semantic purpose.
    NotFront,
    /// The request moved exactly once, allocation-free, into its published
    /// pending holder.
    Accepted,
    /// A fallible reservation rejected before the boxed source moved.
    Retry,
    /// Lifecycle exit already dominates and retains the request for cleanup.
    Exiting,
}

/// Next owner-local action after one completed interpreter instruction.
///
/// Selection consumes only the highest-priority original request. Yield
/// obligations remain pending when the interpreter is not preemptible.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentInstructionAction {
    /// No owner-local action is requested.
    Continue,
    /// Yield for the original self-GC or system-task request.
    Yield,
    /// Drain the original self-directed signal request before another opcode.
    DrainSignals,
}

/// Inline one-shot requests attached to the resident's executing slot.
///
/// GC and system-task requests are preemptible one-shots. Required inbox-prefix
/// service is a separate level that remains set until its owner acknowledges
/// the work, so clearing one-shots cannot lose selected service.
#[doc(hidden)]
pub struct ResidentSlotRequests {
    one_shots: Cell<u8>,
    required_prefix_service_pending: Cell<bool>,
}

impl ResidentSlotRequests {
    const SELF_GC: u8 = 1 << 0;
    const SELF_SYSTEM_TASK: u8 = 1 << 1;

    /// Construct an empty request cell for one resident body.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            one_shots: Cell::new(0),
            required_prefix_service_pending: Cell::new(false),
        }
    }

    /// Arm the current resident's next preemptible GC yield.
    #[doc(hidden)]
    pub fn request_self_gc(&self) {
        self.one_shots.set(self.one_shots.get() | Self::SELF_GC);
    }

    /// Arm the current resident's next preemptible system-task yield.
    #[doc(hidden)]
    pub fn request_self_system_task(&self) {
        self.one_shots
            .set(self.one_shots.get() | Self::SELF_SYSTEM_TASK);
    }

    /// Record selected self-signal work until its Service completes.
    #[doc(hidden)]
    pub fn request_self_signal_drain(&self) {
        self.set_required_prefix_service_pending(true);
    }

    #[doc(hidden)]
    pub fn set_required_prefix_service_pending(&self, pending: bool) {
        self.required_prefix_service_pending.set(pending);
    }

    /// Consume a pending self-GC request.
    #[doc(hidden)]
    pub fn take_self_gc(&self) -> bool {
        self.take_bit(Self::SELF_GC)
    }

    /// Consume a pending self system-task request.
    #[doc(hidden)]
    pub fn take_self_system_task(&self) -> bool {
        self.take_bit(Self::SELF_SYSTEM_TASK)
    }

    fn take_bit(&self, bit: u8) -> bool {
        let bits = self.one_shots.get();
        if bits & bit == 0 {
            false
        } else {
            self.one_shots.set(bits & !bit);
            true
        }
    }

    /// Clear the preemptible one-shot yield requests when a slot starts.
    #[doc(hidden)]
    pub fn reset_one_shots_at_slot_entry(&self) {
        self.one_shots.set(0);
    }

    /// Select and consume the next instruction action from inline request state.
    #[doc(hidden)]
    pub fn take_instruction_action(
        &self,
        preemptible: bool,
        prefix_service_is_retained: bool,
    ) -> ResidentInstructionAction {
        let bits = self.one_shots.get();
        if preemptible && bits & Self::SELF_GC != 0 {
            self.one_shots.set(bits & !Self::SELF_GC);
            ResidentInstructionAction::Yield
        } else if preemptible && bits & Self::SELF_SYSTEM_TASK != 0 {
            self.one_shots.set(bits & !Self::SELF_SYSTEM_TASK);
            ResidentInstructionAction::Yield
        } else if self.required_prefix_service_pending.get() {
            if !prefix_service_is_retained {
                self.required_prefix_service_pending.set(false);
            }
            ResidentInstructionAction::DrainSignals
        } else {
            ResidentInstructionAction::Continue
        }
    }

    /// Whether a preemptible one-shot yield request remains pending.
    #[doc(hidden)]
    #[must_use]
    pub fn has_pending_yield_requests(&self) -> bool {
        self.one_shots.get() != 0
    }
}

impl Default for ResidentSlotRequests {
    fn default() -> Self {
        Self::new()
    }
}

/// The existing resident prefix owner serves either a receive fetch or a
/// VM operation whose outer-queue fetch has no receive-helper debit.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentInboxFetchKind {
    /// The exhausted private receive cursor fetches the outer queue.
    Receive,
    /// A marker, self observation or hibernate fetches the outer queue.
    Free,
}

/// Admission or acknowledgment of one exact current-resident fetch.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentInboxFetchStep {
    /// The original prefix is private and the opcode may continue.
    Complete {
        /// This invocation began a receive-driven fetch and owes its debit.
        charge: bool,
    },
    /// The same instruction waits for its existing resident prefix Service.
    Service {
        /// This invocation began a receive-driven fetch and owes its debit.
        charge: bool,
    },
}

trait ResidentBackend: ResidentSemanticBackend {
    fn matches_current_process(&self, _current: &Process) -> bool {
        false
    }

    fn try_fitting_owner_local_effect(
        &mut self,
        _current: &mut Process,
        _source: &mut dreamvm_gc::ProcessTermScope<'_>,
        _sender: &Pid,
        _effect: FittingOwnerLocalEffect<'_>,
    ) -> FittingOwnerLocalEffectResult {
        FittingOwnerLocalEffectResult::Miss
    }

    fn visit_process(
        &self,
        current: Option<&Process>,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    );

    fn visit_process_mut(
        &mut self,
        current: Option<&mut Process>,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    );

    /// Actual current/store work at one native budget boundary. A table-only
    /// context has no running Store lease and declines.
    fn native_quiet_ready(
        &self,
        _current: &Process,
        _key: &LocalPidKey,
        _now_ms: u64,
        _stack_words: usize,
        _heap: dreamvm_gc::ProcessHeapObservation,
    ) -> bool {
        false
    }

    fn identity_domain(&self) -> &VmIdentityDomain;

    fn atom_table(&self) -> &dreamvm_atom_table::AtomTable;

    fn atom_table_handle(&self) -> Arc<dreamvm_atom_table::AtomTable>;

    fn export_lookup(&self) -> Option<&Arc<dyn ExportLookup>>;

    fn trace_code_barrier(&self) -> Option<TraceCodeBarrier>;

    fn take_native_mailbox_message_owned(
        &mut self,
        _current: &mut Process,
        _pid: &Pid,
        _heap: ResidentNativeMailboxTermScope<'_, '_>,
        _retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>>
    {
        ResidentNativeMailboxTakeOutcome {
            work_performed: 0,
            result: Ok(None),
        }
    }

    #[cfg(feature = "test-observability")]
    fn record_selective_receive_scan(&mut self, found: bool);

    #[cfg(feature = "test-observability")]
    fn record_selective_receive_removal(&mut self);
}

/// Owned native-process metadata for DREAM-only diagnostics.
#[derive(Clone)]
pub struct NativeResidentSnapshot {
    /// Exact resident pid.
    pub pid: Pid,
    /// Registered native execution-kind atom.
    pub type_name: erly_symbols::Atom,
    /// Current native park classification.
    pub pending: &'static str,
}

impl NativeResidentSnapshot {
    /// Capture only the native kind and park fields measured by this owner.
    #[doc(hidden)]
    pub fn capture(process: &crate::Process) -> Option<Self> {
        let type_name = if process.flags.is_fiber {
            erly_symbols::Atom::known("fiber")
        } else {
            match process.initial_call.as_ref() {
                Some((module, function, _)) if module.atom().as_str() == "dreamvm_native" => {
                    function.atom().clone()
                }
                _ => return None,
            }
        };
        let pending = if process.flags.is_fiber && process.fiber_park().is_some() {
            "await"
        } else if process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some() {
            "trap"
        } else {
            "none"
        };
        Some(Self {
            pid: process.pid.clone(),
            type_name,
            pending,
        })
    }
}

/// Owned layer-6 fields combined with an in-flight interpreter snapshot.
#[derive(Clone)]
pub struct ResidentExecutionSnapshot {
    /// Cumulative reductions folded at the last slot boundary.
    pub reductions: u64,
    /// Detailed resident GC counters.
    pub gc_info: GcInfoSnapshot,
    /// Whether diagnostics must scrub sensitive state.
    pub sensitive: bool,
}

/// Owned semantic probe for waiting until selected residents have exited.
///
/// A trap may retain this handle across scheduler calls. It exposes no
/// resident, route, movement, queue, or lifecycle mutation authority.
#[derive(Clone)]
pub struct ResidentExitWatch {
    live_set: crate::SharedLiveSet,
}

impl ResidentExitWatch {
    /// Whether every selected resident has left the VM live set.
    #[must_use]
    pub fn all_absent(&self, residents: &[Pid]) -> bool {
        residents.iter().all(|pid| !self.live_set.contains(pid))
    }

    /// Retain only residents that remain observable as live.
    pub fn retain_live(&self, residents: &mut Vec<Pid>) {
        residents.retain(|pid| self.live_set.contains(pid));
    }
}

impl<'a> CurrentResident<'a> {
    /// Join the original process with its claimed VM-local identity.
    /// The owner and callbacks preserve this process's PID and the VM runtime
    /// owner until the binding and all short loans have ended.
    ///
    /// # Panics
    /// Panics if the pid, key and process do not identify the same VM-local
    /// resident.
    #[doc(hidden)]
    #[must_use]
    pub fn new(
        pid: &'a Pid,
        key: &'a LocalPidKey,
        domain: &VmIdentityDomain,
        process: &'a mut Process,
    ) -> Self {
        let parts = pid
            .local_parts(domain)
            .expect("current pid belongs to the resident VM");
        assert_eq!(
            key.local_parts(domain),
            Some(parts),
            "current key identifies the resident"
        );
        assert_eq!(
            process.pid.local_parts(domain),
            Some(parts),
            "current process identifies the resident"
        );
        Self {
            pid,
            key,
            process,
            _thread_bound: PhantomData,
        }
    }

    /// Borrow the exact current pid identity.
    #[must_use]
    pub const fn pid(&self) -> &'a Pid {
        self.pid
    }
}

/// One typed lender for the running process's exact term scope.
///
/// The scheduler creates this beside one withdrawn run lease. It owns a typed
/// reborrow of that lease's scope, so synchronous semantic operations and
/// lexical BIF reads share its segment. Higher-ranked callbacks prevent term
/// views from escaping, and the guard restores the scope during unwinding.
#[doc(hidden)]
pub struct ProcessTermContext<'scope> {
    heap: Cell<Option<dreamvm_gc::ProcessTermScope<'scope>>>,
    _thread_bound: PhantomData<Rc<()>>,
}

struct ProcessTermScopeBorrow<'context, 'scope> {
    context: &'context ProcessTermContext<'scope>,
    scope: Option<dreamvm_gc::ProcessTermScope<'scope>>,
}

impl<'context, 'scope> std::ops::Deref for ProcessTermScopeBorrow<'context, 'scope> {
    type Target = dreamvm_gc::ProcessTermScope<'scope>;

    fn deref(&self) -> &Self::Target {
        self.scope
            .as_ref()
            .expect("a live term-scope borrow retains its scope")
    }
}

impl std::ops::DerefMut for ProcessTermScopeBorrow<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.scope
            .as_mut()
            .expect("a live term-scope borrow retains its scope")
    }
}

impl Drop for ProcessTermScopeBorrow<'_, '_> {
    fn drop(&mut self) {
        let scope = self
            .scope
            .take()
            .expect("a term-scope borrow restores its scope exactly once");
        assert!(
            self.context.heap.replace(Some(scope)).is_none(),
            "a term-scope borrow restores into its empty lender"
        );
    }
}

/// Purpose-bound writable append failure through the resident term lender.
#[doc(hidden)]
#[derive(Debug)]
pub enum ResidentWritableAppendFailure {
    /// Complete-root scratch or destination-domain preparation rejected.
    Preparation(
        dreamvm_gc::ProcessRegionWritableAppendPreparationFailure<core::convert::Infallible>,
    ),
    /// The lower RegionSet transaction rejected and returned its exact tail.
    Install(dreamvm_gc::ProcessRegionWritableAppendFailure),
}

/// Rootless result of validating one selected `erlang:hibernate/3` request.
#[doc(hidden)]
pub enum ResidentHibernate3ArgumentShape {
    /// Canonical resume identity and the proper argument-list length.
    Ready {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: usize,
    },
    /// Module or function is not an atom, or Args is not a proper list.
    Badarg,
    /// Args exceeds OTP's caller-supplied argument limit.
    SystemLimit,
}

/// Exact owner failure while reading or projecting hibernate arguments.
#[doc(hidden)]
#[derive(Debug)]
pub enum ResidentHibernate3ArgumentFailure {
    /// One input word is not a live root of this exact process owner.
    Source(RegionSetTermRefRejection),
    /// Owner storage rejected a checked semantic projection.
    Projection(RegionSetTermProjectionRejection),
    /// The already classified list changed before purpose projection.
    ShapeChanged,
}

enum ResidentHibernate3ListShape {
    Ready(usize),
    Badarg,
    SystemLimit,
}

fn resident_hibernate3_list_arity(
    value: RegionSetTermRef<'_>,
    arity: usize,
    max_arity: usize,
) -> Result<ResidentHibernate3ListShape, RegionSetTermProjectionRejection> {
    if value.is_nil() {
        return Ok(ResidentHibernate3ListShape::Ready(arity));
    }
    let next = value.with_cons(|_, tail| {
        if arity >= max_arity {
            return Ok(ResidentHibernate3ListShape::SystemLimit);
        }
        resident_hibernate3_list_arity(tail, arity + 1, max_arity)
    })?;
    match next {
        Some(result) => result,
        None => Ok(ResidentHibernate3ListShape::Badarg),
    }
}

/// Semantic process effects available for one executing resident call.
///
/// The private operation backend is intentionally not exposed through
/// `Deref`, conversion, or an accessor.
enum SlotRequestBinding<'a> {
    Borrowed(&'a ResidentSlotRequests),
    Owned(ResidentSlotRequests),
}

impl SlotRequestBinding<'_> {
    fn requests(&self) -> &ResidentSlotRequests {
        match self {
            Self::Borrowed(requests) => requests,
            Self::Owned(requests) => requests,
        }
    }

    fn prefix_service_is_retained(&self) -> bool {
        matches!(self, Self::Borrowed(_))
    }
}

/// Call-scoped resident operations bound to one optional process heap lender.
///
/// The facade borrow and term-context lifetime are independent so a callback
/// can borrow operations briefly while reusing the scheduler's current slot.
pub struct ResidentOps<'a, 'heap> {
    backend: &'a mut dyn ResidentBackend,
    current: Option<CurrentResident<'a>>,

    current_heap: Option<&'a ProcessTermContext<'heap>>,
    native_mailbox_detach_retirement:
        Option<&'a mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>>,
    slot_requests: SlotRequestBinding<'a>,
    // A process operation context belongs to one scheduler call. Keep that
    // property structural even if every field happens to become Send + Sync.
    _thread_bound: PhantomData<Rc<()>>,
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<ResidentSendSourceDetachSessionTransfer>();
};

/// Purpose-only selected term lender for one native mailbox detach.
///
/// The wrapper exposes no lexical reads, raw words, heap mutation, or storage
/// owner. Its higher-ranked callback lifetime prevents retention.
#[doc(hidden)]
pub struct ResidentNativeMailboxTermScope<'output, 'scope> {
    heap: &'output ProcessTermContext<'scope>,
    purpose: NativeMailboxTakeMode<'static>,
    request_ref: Option<DreamRef>,
    request_cleanup: bool,
    output: NativeMailboxOutput<'output>,
}

enum NativeMailboxOutput<'scope> {
    Message(Option<&'scope mut ResidentNativeMessageKind>),
    Metadata(&'scope mut Option<ResidentNativeSysMetadata>),
}

impl<'a, 'heap> ResidentOps<'a, 'heap> {
    fn validate_current(backend: &dyn ResidentBackend, current: Option<&CurrentResident<'_>>) {
        let Some(current) = current else {
            return;
        };
        assert!(
            backend.matches_current_process(current.process),
            "the current lender belongs to this resident backend"
        );
        assert!(
            current.key.local_parts(backend.identity_domain()).is_some(),
            "the current lender belongs to the resident backend VM"
        );
    }

    fn with_backend<'ops, R>(
        backend: &'ops mut dyn ResidentBackend,
        current: Option<CurrentResident<'ops>>,
        native_mailbox_detach_retirement: Option<
            &'ops mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
        >,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope, 'heap>) -> R,
    ) -> R {
        Self::validate_current(backend, current.as_ref());
        let mut residents = ResidentOps {
            backend,
            current,

            current_heap: None,
            native_mailbox_detach_retirement,
            slot_requests: SlotRequestBinding::Owned(ResidentSlotRequests::new()),
            _thread_bound: PhantomData,
        };
        run(&mut residents)
    }

    fn with_backend_and_current_heap<'ops, R>(
        backend: &'ops mut dyn ResidentBackend,
        current: CurrentResident<'ops>,
        current_heap: &'ops ProcessTermContext<'heap>,
        native_mailbox_detach_retirement: Option<
            &'ops mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
        >,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope, 'heap>) -> R,
    ) -> R {
        Self::validate_current(backend, Some(&current));
        let mut residents = ResidentOps {
            backend,
            current: Some(current),
            current_heap: Some(current_heap),
            native_mailbox_detach_retirement,
            slot_requests: SlotRequestBinding::Owned(ResidentSlotRequests::new()),
            _thread_bound: PhantomData,
        };
        run(&mut residents)
    }

    fn read_current_process<R>(
        &self,
        read: impl for<'resident> FnOnce(Option<&'resident Process>) -> R,
    ) -> R {
        let Some(current) = self.current.as_ref() else {
            return read(None);
        };
        read(Some(&*current.process))
    }

    fn write_current_process<R>(
        &mut self,
        write: impl for<'resident> FnOnce(Option<&'resident mut Process>) -> R,
    ) -> R {
        let Some(current) = self.current.as_mut() else {
            return write(None);
        };
        write(Some(&mut *current.process))
    }

    // Constructed unleased interpreter fixtures still name their actor by PID.
    // An active scope already joins the actor to its original process lender.
    fn read_actor_process<R>(
        &self,
        pid: &Pid,
        read: impl for<'resident> FnOnce(Option<&'resident Process>) -> R,
    ) -> R {
        if self.current.is_some() {
            self.read_current_process(read)
        } else {
            visit_process_owned(self.backend, None, pid, read)
        }
    }

    fn write_actor_process<R>(
        &mut self,
        pid: &Pid,
        write: impl for<'resident> FnOnce(Option<&'resident mut Process>) -> R,
    ) -> R {
        if self.current.is_some() {
            self.write_current_process(write)
        } else {
            visit_process_mut_owned(self.backend, None, pid, write)
        }
    }

    #[inline]
    fn read_process<R>(
        &self,
        pid: &Pid,
        read: impl for<'resident> FnOnce(Option<&'resident Process>) -> R,
    ) -> R {
        if self.addresses_current(pid) {
            self.read_current_process(read)
        } else {
            visit_process_owned(
                self.backend,
                self.current.as_ref().map(|current| &*current.process),
                pid,
                read,
            )
        }
    }

    #[inline]
    fn write_process<R>(
        &mut self,
        pid: &Pid,
        write: impl for<'resident> FnOnce(Option<&'resident mut Process>) -> R,
    ) -> R {
        if self.addresses_current(pid) {
            self.write_current_process(write)
        } else {
            visit_process_mut_owned(
                self.backend,
                self.current.as_mut().map(|current| &mut *current.process),
                pid,
                write,
            )
        }
    }

    #[inline]
    fn addresses_current(&self, pid: &Pid) -> bool {
        let Some(current) = self.current.as_ref() else {
            return false;
        };
        let domain = self.backend.identity_domain();
        let Some(candidate_parts) = pid.local_parts(domain) else {
            return false;
        };
        // Binding validates the immutable current pid and key together. The
        // candidate still qualifies against the live VM lifecycle on each call.
        candidate_parts == (current.pid.id(), current.pid.serial())
    }

    fn process_heap_observation(&self, pid: &Pid) -> Option<ProcessHeapObservation> {
        if self.addresses_current(pid)
            && let Some(heap) = self.current_heap
        {
            return Some(heap.observation());
        }
        self.backend
            .process_heap_observation(self.current.as_ref().map(|current| &*current.process), pid)
    }

    /// Run one lexical semantic-operation scope over typed callbacks.
    ///
    /// A supplied current lender and callback context must come from the same
    /// active resident owner. Binding checks their VM-local identity.
    ///
    /// The higher-ranked continuation cannot retain this facade, its callback
    /// backend, or any resident reference visited through it.
    #[doc(hidden)]
    pub fn with_callbacks<C, R>(
        context: &mut C,
        callbacks: &ResidentCallbacks<C>,
        current: Option<CurrentResident<'_>>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope, 'heap>) -> R,
    ) -> R {
        let mut backend = CallbackBackend {
            context,
            callbacks,
            fitting_effect: None,
        };
        Self::with_backend(&mut backend, current, None, run)
    }

    /// Run callbacks with post-loan custody for native mailbox cancellation.
    #[doc(hidden)]
    pub fn with_callbacks_and_native_mailbox_detach_retirement<C, R>(
        context: &mut C,
        callbacks: &ResidentCallbacks<C>,
        current: Option<CurrentResident<'_>>,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope, 'heap>) -> R,
    ) -> R {
        let mut backend = CallbackBackend {
            context,
            callbacks,
            fitting_effect: None,
        };
        Self::with_backend(&mut backend, current, Some(retirement), run)
    }

    /// Run one callback-backed operation beside the exact current heap scope.
    ///
    /// This is the higher-ranked counterpart of
    /// [`Self::bind_callbacks_with_current_heap`] for off-slot services. The
    /// callback cannot retain either resident or heap authority.
    #[doc(hidden)]
    pub fn with_callbacks_with_current_heap<C, R>(
        context: &mut C,
        callbacks: &ResidentCallbacks<C>,
        current: CurrentResident<'_>,
        current_heap: &ProcessTermContext<'heap>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope, 'heap>) -> R,
    ) -> R {
        let mut backend = CallbackBackend {
            context,
            callbacks,
            fitting_effect: None,
        };
        Self::with_backend_and_current_heap(&mut backend, current, current_heap, None, run)
    }

    /// Run callbacks beside the exact heap scope with native detach retirement.
    #[doc(hidden)]
    pub fn with_callbacks_with_current_heap_and_native_mailbox_detach_retirement<C, R>(
        context: &mut C,
        callbacks: &ResidentCallbacks<C>,
        current: CurrentResident<'_>,
        current_heap: &ProcessTermContext<'heap>,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope, 'heap>) -> R,
    ) -> R {
        let mut backend = CallbackBackend {
            context,
            callbacks,
            fitting_effect: None,
        };
        Self::with_backend_and_current_heap(
            &mut backend,
            current,
            current_heap,
            Some(retirement),
            run,
        )
    }

    /// Bind one caller-held callback backend for a scheduler slice.
    ///
    /// The value-shaped counterpart of [`Self::with_callbacks`], for a
    /// consumer that must retain the facade past the call that made it. The
    /// caller supplies a current lender from the same active resident owner
    /// as the callback context. Binding checks their VM-local identity.
    #[doc(hidden)]
    #[must_use]
    pub fn bind_callbacks<'context, 'callbacks, C>(
        backend: &'a mut ResidentCallbackBackend<'context, 'callbacks, C>,
        current: Option<CurrentResident<'a>>,
    ) -> Self
    where
        'context: 'a,
        'callbacks: 'a,
        C: 'a,
    {
        Self::validate_current(&backend.inner, current.as_ref());
        Self {
            backend: &mut backend.inner,
            current,

            current_heap: None,
            native_mailbox_detach_retirement: None,
            slot_requests: SlotRequestBinding::Owned(ResidentSlotRequests::new()),
            _thread_bound: PhantomData,
        }
    }

    /// Bind callbacks beside the exact current process's heap controller.
    ///
    /// The controller remains borrowed from the scheduler's active slot and
    /// supplies only scalar observation and named policy updates. The resident
    /// current lender owns the original process borrow, while the backend
    /// retains lease metadata and every peer lookup.
    #[doc(hidden)]
    #[must_use]
    pub fn bind_callbacks_with_current_heap<'context, 'callbacks, C>(
        backend: &'a mut ResidentCallbackBackend<'context, 'callbacks, C>,
        current: CurrentResident<'a>,
        current_heap: &'a ProcessTermContext<'heap>,
        slot_requests: &'a ResidentSlotRequests,
    ) -> Self
    where
        'context: 'a,
        'callbacks: 'a,
        C: 'a,
    {
        Self::validate_current(&backend.inner, Some(&current));
        Self {
            backend: &mut backend.inner,
            current: Some(current),
            current_heap: Some(current_heap),
            native_mailbox_detach_retirement: None,
            slot_requests: SlotRequestBinding::Borrowed(slot_requests),
            _thread_bound: PhantomData,
        }
    }

    /// Bind an unleased process table for one interpreter or test call.
    /// Operations use their explicit target pid to find a resident.
    #[doc(hidden)]
    #[must_use]
    pub fn bind(table: &'a mut ProcessTable) -> Self {
        Self {
            backend: table,
            current: None,

            current_heap: None,
            native_mailbox_detach_retirement: None,
            slot_requests: SlotRequestBinding::Owned(ResidentSlotRequests::new()),
            _thread_bound: PhantomData,
        }
    }

    /// Bind an unleased process table with the exact current resident and heap.
    #[doc(hidden)]
    #[must_use]
    pub fn bind_with_current_and_heap(
        table: &'a mut ProcessTable,
        current: CurrentResident<'a>,
        current_heap: &'a ProcessTermContext<'heap>,
    ) -> Self {
        Self::validate_current(table, Some(&current));
        Self {
            backend: table,
            current: Some(current),
            current_heap: Some(current_heap),
            native_mailbox_detach_retirement: None,
            slot_requests: SlotRequestBinding::Owned(ResidentSlotRequests::new()),
            _thread_bound: PhantomData,
        }
    }

    /// Bind callbacks and current heap with fitting effects for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn bind_callbacks_fitting<'context, 'callbacks, C>(
        backend: &'a mut ResidentCallbackBackend<'context, 'callbacks, C>,
        current: CurrentResident<'a>,
        current_heap: &'a ProcessTermContext<'heap>,
    ) -> Self
    where
        'context: 'a,
        'callbacks: 'a,
        C: 'a,
    {
        Self::validate_current(&backend.inner, Some(&current));
        Self {
            backend: &mut backend.inner,
            current: Some(current),
            current_heap: Some(current_heap),
            native_mailbox_detach_retirement: None,
            slot_requests: SlotRequestBinding::Owned(ResidentSlotRequests::new()),
            _thread_bound: PhantomData,
        }
    }

    /// Borrow the exact current pid when the scheduler installed one.
    ///
    /// The reference remains valid for the bound operation scope and can be
    /// used with mutable operations on this handle.
    #[must_use]
    pub fn current_pid(&self) -> Option<&'a Pid> {
        self.current.as_ref().map(CurrentResident::pid)
    }

    /// Ask the exact current backend whether its resident and Store have
    /// owner-local work due at this native budget boundary. A constructed
    /// table context or absent current binding always declines.
    #[doc(hidden)]
    #[must_use]
    pub fn native_quiet_ready(
        &self,
        now_ms: u64,
        stack_words: usize,
        heap: dreamvm_gc::ProcessHeapObservation,
    ) -> bool {
        self.current.as_ref().is_some_and(|current| {
            self.backend.native_quiet_ready(
                &*current.process,
                current.key,
                now_ms,
                stack_words,
                heap,
            )
        })
    }

    /// Charge a completed private native budget to the exact current process.
    /// The scheduler calls this only after its quiet predicate succeeds and
    /// before opening the next logical budget turn.
    #[doc(hidden)]
    pub fn add_current_native_reductions(&mut self, spent: u64) -> bool {
        self.write_current_process(|process| {
            let Some(process) = process else {
                return false;
            };
            process.reductions = process.reductions.saturating_add(spent);
            true
        })
    }

    /// Lend one current-process word to an exact lexical term reader.
    ///
    /// This operation is valid only on the scheduler facade bound beside the
    /// exact current heap controller. Constructed and heapless callback
    /// facades must not call it. The callback cannot retain the view or any
    /// nested child projection.
    #[doc(hidden)]
    pub fn with_exact_current_term_ref<R>(
        &mut self,
        word: ExecutionWord,
        read: impl for<'term> FnOnce(RegionSetTermRef<'term>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        let heap = self.current_heap.expect(
            "an exact-current term read requires the scheduler-bound current heap controller",
        );
        let mut read = Some(read);
        let mut output = None;
        heap.with_term_ref(word, &mut |term| {
            output = Some(read
                .take()
                .expect("the term backend invokes one lexical callback")(
                term
            ));
        })?;
        Ok(output.expect("a successful term backend invokes its lexical callback"))
    }

    /// Install the canonical `ok` atom for the current hibernate/0 handoff.
    ///
    /// This purpose-named scalar mint exists only for the private interpreter
    /// register transition. It is valid only on the exact-current scheduler
    /// facade and does not expose heap or RegionSet authority.
    #[doc(hidden)]
    pub fn with_exact_current_hibernate_ok<R>(
        &mut self,
        ok: &AtomIndex,
        install: impl FnOnce(ExecutionWord) -> R,
    ) -> R {
        let heap = self.current_heap.expect(
            "hibernate/0 result installation requires the scheduler-bound current heap controller",
        );
        let mut install = Some(install);
        let mut output = None;
        heap.with_atom_word(ok, &mut |word| {
            output =
                Some(install.take().expect(
                    "the term backend invokes one scalar install callback",
                )(word));
        });
        output.expect("the term backend invokes its scalar install callback")
    }

    /// Lend two current-process holder words through one exact owner borrow.
    ///
    /// This operation has the same exact-current precondition as
    /// [`Self::with_exact_current_term_ref`]. It is the only pair authority
    /// for later owner-internal equality and ordering and exposes neither raw
    /// word nor owner.
    #[doc(hidden)]
    pub fn with_exact_current_term_ref_pair<R>(
        &mut self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: impl for<'term> FnOnce(RegionSetTermRef<'term>, RegionSetTermRef<'term>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        let heap = self.current_heap.expect(
            "an exact-current term-pair read requires the scheduler-bound current heap controller",
        );
        let mut read = Some(read);
        let mut output = None;
        heap.with_term_ref_pair(left, right, &mut |left, right| {
            output = Some(read
                .take()
                .expect("the pair backend invokes one lexical callback")(
                left, right
            ));
        })?;
        Ok(output.expect("a successful pair backend invokes its lexical callback"))
    }

    /// Return this VM's canonical identity domain.
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        self.backend.identity_domain()
    }

    /// Return the VM's canonical atom table.
    #[must_use]
    pub fn atom_table(&self) -> &dreamvm_atom_table::AtomTable {
        self.backend.atom_table()
    }

    /// Clone the VM atom-table handle for work that outlives this call.
    #[must_use]
    pub fn atom_table_handle(&self) -> Arc<dreamvm_atom_table::AtomTable> {
        self.backend.atom_table_handle()
    }

    /// Return the VM's wire-visible local node atom.
    #[must_use]
    pub fn local_node(&self) -> erly_symbols::Atom {
        crate::process_services::local_node(self.backend.identity_domain())
    }

    /// Whether `node` is the VM's wire-visible local node.
    #[must_use]
    pub fn is_local_node(&self, node: &erly_symbols::Atom) -> bool {
        crate::process_services::is_local_node(self.backend.identity_domain(), node)
    }

    /// Return the VM identity retained by native local-PID handles.
    #[must_use]
    pub fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        crate::process_services::local_pid_domain(self.backend.identity_domain())
    }

    /// Return the provenance-bearing identity of a resident process.
    #[must_use]
    pub fn resident_pid(&self, pid: &Pid) -> Option<Pid> {
        self.read_process(pid, |process| process.map(|process| process.pid.clone()))
    }

    /// Whether a process is resident and has not begun exit.
    #[must_use]
    pub fn is_alive(&self, pid: &Pid) -> bool {
        self.backend
            .is_alive(self.current.as_ref().map(|current| &*current.process), pid)
    }

    /// Whether a process is observably live in this VM.
    #[must_use]
    pub fn is_alive_observed(&self, pid: &Pid) -> bool {
        self.backend
            .is_alive_observed(self.current.as_ref().map(|current| &*current.process), pid)
    }

    /// Whether `pid` is the exact resident currently completing exit.
    #[must_use]
    pub fn is_exiting(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| matches!(process.status, ProcessStatus::Exiting(_)))
        })
    }

    /// Mark an exact live resident as exiting before its terminal owner runs.
    pub fn transition_to_exiting(&mut self, pid: &Pid, reason: crate::ExitStatusReason) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.transition_to_exiting(reason);
            true
        })
    }

    /// Return the registered atom associated with a pid.
    #[must_use]
    pub fn registered_name(&self, pid: &Pid) -> Option<erly_symbols::Atom> {
        self.backend.registered_name(pid)
    }

    /// Resolve a registered name to its owned target identity.
    #[must_use]
    pub fn whereis_name(&self, name: &AtomIndex) -> Option<RegName> {
        self.backend.whereis_name(name)
    }

    /// Return the registered name owned by a process.
    #[must_use]
    pub fn name_of_pid(&self, pid: &Pid) -> Option<AtomIndex> {
        self.backend.name_of_pid(pid)
    }

    /// Return an owned snapshot of registered names.
    #[must_use]
    pub fn registered_names(&self) -> Vec<AtomIndex> {
        self.backend.registered_names()
    }

    /// Snapshot canonical registered atoms under the sole registry read lock.
    #[doc(hidden)]
    pub fn selected_registered_atoms(
        &self,
    ) -> Result<Vec<erly_symbols::Atom>, SelectedNameRegistryRejection> {
        self.backend.selected_registered_atoms()
    }

    /// Register a process name.
    ///
    /// # Errors
    ///
    /// Returns [`NameRegError`] when the name or process already has a
    /// registration, the name is reserved, or the process is not alive.
    pub fn register_name(&mut self, name: AtomIndex, pid: Pid) -> Result<(), NameRegError> {
        self.backend.register_name(
            self.current.as_mut().map(|current| &mut *current.process),
            name,
            pid,
        )
    }

    /// Register a port name.
    ///
    /// # Errors
    ///
    /// Returns [`NameRegError`] when the name or port already has a
    /// registration or the name is reserved.
    pub fn register_port(&mut self, name: AtomIndex, port: DreamPort) -> Result<(), NameRegError> {
        self.backend.register_port(name, port)
    }

    /// Remove a registered name.
    pub fn unregister_name(&mut self, name: &AtomIndex) -> bool {
        self.backend.unregister_name(name)
    }

    /// Borrow the installed export lookup for a synchronous code query.
    #[must_use]
    pub fn export_lookup(&self) -> Option<&Arc<dyn ExportLookup>> {
        self.backend.export_lookup()
    }

    /// Whether staged cross-scheduler delivery is installed.
    #[must_use]
    pub fn inbox_directory_installed(&self) -> bool {
        self.backend.inbox_directory_installed()
    }

    /// Whether one resident has an exit whose observation interrupts an await.
    #[must_use]
    pub fn has_pending_observable_exit(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(Process::has_pending_observable_exit)
        })
    }

    /// Lend this scheduler's exact term-domain lease for one resident
    /// operation without storing or returning it.
    #[doc(hidden)]
    pub fn with_term_domain_lease<R>(&mut self, run: impl FnOnce(&SchedulerTermLease) -> R) -> R {
        let mut run = Some(run);
        let mut result = None;
        self.backend.with_term_domain_lease(&mut |lease| {
            let run = run
                .take()
                .expect("term-domain lease callback runs exactly once");
            result = Some(run(lease));
        });
        result.expect("resident backend lends one term-domain lease")
    }

    /// Whether the target is resident on this scheduler home.
    #[must_use]
    pub fn target_is_home_local(&self, target: &Pid) -> bool {
        self.backend.target_is_home_local(
            self.current.as_ref().map(|current| &*current.process),
            target,
        )
    }
}

impl ProcessTable {
    /// Return a resident callback set for testing.
    #[doc(hidden)]
    pub fn resident_callbacks_for_test() -> ResidentCallbacks<ProcessTable> {
        let callbacks = ResidentCallbacks::new(
            |table, _current, pid, visit| visit(table.get(pid)),
            |table, _current, pid, visit| visit(table.get_mut(pid)),
            |_, _| true,
            |_, _, _, _, _, _| false,
            ProcessTable::identity_domain,
            ProcessTable::atom_table,
            |table| crate::ProcessState::arc_atom_table(table),
            ProcessTable::export_lookup,
            ProcessTable::trace_code_barrier,
            backend::ResidentSemanticCallbacks::for_process_table_test(),
        );
        #[cfg(feature = "test-observability")]
        let callbacks = callbacks.observing_selective_receive(
            ProcessTable::record_selective_receive_scan,
            ProcessTable::record_selective_receive_removal,
        );
        callbacks
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod selected_term_context_tests;

#[cfg(test)]
mod native_mailbox_tests;

#[cfg(test)]
mod receive_removal_transfer_tests;

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<ResidentNativeMailboxDetachSessionTransfer>();
};
