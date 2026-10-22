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
//! changing process-aware BIF signatures. Dispatch crosses three borrowed
//! private vtables with no selector, allocation, or retained backend state:
//! the resident backend, and two single-implementor traits that erase the
//! lifetime of the heap scope so the `for<'scope>` facade stays sound.
//!
//! Mailbox and signal publication joins the exact process term scope and
//! complete root inventory around each purpose-specific prepare, install,
//! and publish sequence.

use std::cell::RefCell;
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
mod heap_backend;
mod mailbox;
mod ops_mailbox;
mod term_context;
pub(crate) use mailbox::PreparedReceiveRareState;
use mailbox::{
    NativeMailboxTakeMode, NativeMailboxTaken, ResidentNativeMailboxCandidate,
    commit_prepared_resident_fiber_receive_removal_from,
    commit_prepared_resident_receive_payload_from, commit_prepared_resident_receive_removal_from,
    commit_prepared_resident_receive_token_from, commit_selected_mailbox_await_token,
    take_native_mailbox_message_owned_from,
};
pub use mailbox::{
    PreparedResidentFiberReceiveRemoval, PreparedResidentFiberReceiveRemovalTransfer,
    PreparedResidentInetControlForward, PreparedResidentInetControlForwardTransfer,
    PreparedResidentReceiveRemoval, PreparedResidentReceiveRemovalInverse,
    PreparedResidentReceiveRemovalTransfer, ResidentFiberReceiveMatchKind,
    ResidentFiberReceivePreparation, ResidentFiberReceivePreparationFailure,
    ResidentFiberReceiveSelection, ResidentInetControlMailboxPreparation,
    ResidentInetControlMailboxPreparationFailure, ResidentMailboxAwaitPreparation,
    ResidentMailboxAwaitPreparationFailure, ResidentMailboxAwaitProjectionFailure,
    ResidentMailboxAwaitReceiveTracePreparationFailure, ResidentNativeMailboxDetachRequest,
    ResidentNativeMailboxDetachSession, ResidentNativeMailboxTakeFailure,
    ResidentNativeMessageKind, ResidentNativeOwnedMatch, ResidentNativeSysMetadata,
    ResidentOwnedSendSourcePreparationFailure, ResidentReceiveRemovalPreparationFailure,
    ResidentSendAuthoredTargetSource, ResidentSendSeqTraceEffect, ResidentSendSourceDetachProgress,
    ResidentSendSourceDetachRequest, ResidentSendSourceDetachSession,
    ResidentSendSourceDetachSessionTransfer, ResidentSendSourcePreparationFailure,
    ResidentSendSources,
};
mod backend;
use backend::ResidentSemanticBackend;
pub use backend::ResidentSemanticCallbacks;
use backend::{CallbackBackend, visit_process_mut_owned, visit_process_owned};
pub use backend::{
    CurrentResident, FittingOwnerLocalEffect, FittingOwnerLocalEffectResult,
    FittingOwnerLocalEffects, FittingOwnerLocalSendTarget, FittingProcessBifTerminal,
    ResidentCallbackBackend, ResidentCallbacks,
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
pub type VisitProcess<C> = fn(&C, &Pid, &mut dyn for<'resident> FnMut(Option<&'resident Process>));
#[doc(hidden)]
pub type VisitProcessMut<C> =
    fn(&mut C, &Pid, &mut dyn for<'resident> FnMut(Option<&'resident mut Process>));
#[doc(hidden)]
pub type VisitProcessByKey<C> =
    fn(&C, &LocalPidKey, &mut dyn for<'resident> FnMut(Option<&'resident Process>));
#[doc(hidden)]
pub type VisitProcessByKeyMut<C> =
    fn(&mut C, &LocalPidKey, &mut dyn for<'resident> FnMut(Option<&'resident mut Process>));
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
#[doc(hidden)]
pub type TakeNativeMailboxMessageOwned<C> = for<'heap> fn(
    &mut C,
    &Pid,
    ResidentNativeMailboxTermScope<'heap>,
) -> Result<
    Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
    ResidentNativeMailboxTakeFailure,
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
    fn try_fitting_owner_local_effect(
        &mut self,
        _source: &mut dreamvm_gc::ProcessTermScope<'_>,
        _sender: &Pid,
        _effect: FittingOwnerLocalEffect<'_>,
    ) -> FittingOwnerLocalEffectResult {
        FittingOwnerLocalEffectResult::Miss
    }

    fn visit_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    );

    fn visit_process_mut(
        &mut self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    );

    /// Visit the binding already validated by `validate_current`.
    /// The key supports backends without a dedicated current projection.
    fn visit_current(
        &self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    );

    fn visit_current_mut(
        &mut self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    );

    /// Actual current/store work at one native budget boundary. A table-only
    /// context has no running Store lease and declines.
    fn native_quiet_ready(
        &self,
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
        _pid: &Pid,
        _heap: ResidentNativeMailboxTermScope<'_>,
    ) -> Result<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
        ResidentNativeMailboxTakeFailure,
    > {
        Ok(None)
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
    /// Pair a scheduler-owned pid with its claimed local resident key.
    ///
    /// [`ResidentOps`] validates the VM, key and backend's actual current
    /// projection before it exposes any operation scope.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(pid: &'a Pid, key: &'a LocalPidKey) -> Self {
        Self { pid, key }
    }

    /// Borrow the exact current pid identity.
    #[must_use]
    pub const fn pid(&self) -> &'a Pid {
        self.pid
    }
}

trait CurrentProcessHeapBackend {
    fn is_encode_fenced(&self) -> bool;
    #[allow(clippy::type_complexity)]
    fn try_binary_match_source_tail_build(
        &mut self,
        lease: &SchedulerTermLease,
        word: ExecutionWord,
        prepare: &mut dyn for<'source> FnMut(
            Result<
                Option<dreamvm_term::ResidentBinaryMatchSource<'source>>,
                dreamvm_term::RegionSetTermBuildRejection,
            >,
        ) -> Result<
            dreamvm_term::PreparedResidentBinaryMatchCompletion,
            (),
        >,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessRegionTermTailBuildAttempt>, ()>,
        dreamvm_term::RegionSetTermBuildRejection,
    >;

    fn with_current_scope(&mut self, visit: &mut dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>));

    fn try_put_list(
        &mut self,
        head: ExecutionWord,
        tail: ExecutionWord,
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection>;

    fn try_put_tuple(
        &mut self,
        fields: &[ExecutionWord],
    ) -> Result<Option<ExecutionWord>, dreamvm_term::RegionSetTermBuildRejection>;

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original canonical plan or prepared receipt"
    )]
    fn try_stateless_term_tail_build(
        &mut self,
        lease: &SchedulerTermLease,
        plan: dreamvm_term::PreparedTermBuildPlan,
        pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<
        dreamvm_gc::ProcessRegionTermTailBuildAttempt,
        dreamvm_gc::ProcessRegionTermTailBuildFailure<dreamvm_atom_table::AtomTableError>,
    >;

    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the original selection remains owned on miss and refusal"
    )]
    fn try_install_resident_get_map_elements_selection(
        &mut self,
        lease: &SchedulerTermLease,
        selection: dreamvm_term::PreparedGetMapElementsSelectionBatch,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
    ) -> Result<
        Result<
            dreamvm_gc::ProcessBuiltTermCohort,
            dreamvm_term::PreparedGetMapElementsSelectionBatch,
        >,
        (
            dreamvm_term::PreparedGetMapElementsSelectionBatch,
            dreamvm_term::RegionSetPersistentMapPairFailure<core::convert::Infallible>,
        ),
    >;

    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "the original point and promotion remain owned on refusal"
    )]
    fn try_install_nonmoving_map_update_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map: &mut ExecutionWord,
        key: ExecutionWord,
        value: ExecutionWord,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    ) -> Result<
        dreamvm_gc::ProcessRegionMapUpdatePointAttempt,
        dreamvm_gc::ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    >;

    fn nil(&self) -> ExecutionWord;
    fn reused_module_literal_word(
        &self,
        selection: &dreamvm_term::ActivatedModuleLiteralSelection<'_>,
    ) -> Option<ExecutionWord>;
    fn small_word(&self, value: i64) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError>;
    fn atom_word(
        &self,
        atom: &AtomIndex,
    ) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError>;
    fn project_list_cell_into(
        &mut self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetResidentListCell,
        dreamvm_term::RegionSetTermProjectionRejection,
    >;
    fn project_tuple_element_into(
        &mut self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection>;
    fn project_fun_environment_into(
        &mut self,
        fun: ExecutionWord,
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection>;
    fn project_fun_environment_element_into(
        &mut self,
        fun: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, dreamvm_term::RegionSetFunEnvironmentProjectionRejection>;
    fn project_native_record_fields_into(
        &mut self,
        record: ExecutionWord,
        fields: &[AtomIndex],
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection>;
    fn project_native_record_field_into(
        &mut self,
        record: ExecutionWord,
        identity: &dreamvm_term::RegionSetNativeRecordFieldIdentity,
        field: &AtomIndex,
        output_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetNativeRecordFieldProjection,
        dreamvm_term::RegionSetTermProjectionRejection,
    >;
    fn observation(&self) -> ProcessHeapObservation;
    fn committed_allocation_words(&self) -> u64;
    fn set_max_minor_gcs(&mut self, value: u16);
    fn set_min_bin_vheap_size(&mut self, value: usize) -> usize;
    fn with_atom_word(&mut self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord));
    fn with_term_ref(
        &mut self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection>;
    fn owner_lexical_class(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::LexicalTermClass, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    >;
    fn owner_lexical_small(
        &mut self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection>;
    fn owner_lexical_exact_probe(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::RegionSetExactProbe, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    >;
    fn with_term_ref_pair(
        &mut self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection>;
    fn start_or_resume_lexical_semantic_pair(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    >;
    fn start_or_resume_lexical_semantic_hash(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    >;
    fn prepare_map_update_semantic_plan_receipt(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    >;
    fn map_update_source_kind(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSourceKind,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    >;
    fn map_update_flat_pair_count(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection>;
    fn prepare_map_update_flat_key_root_need(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        source: ExecutionWord,
        pair: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    >;
    #[allow(clippy::too_many_arguments)]
    fn prepare_map_update_flat_key_order(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        pair: usize,
        incoming_role: usize,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >;
    fn map_update_candidate_count(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection>;
    fn map_update_candidate_route_report(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateRouteReport,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    >;
    #[allow(clippy::too_many_arguments)]
    fn prepare_map_update_resident_semantic_root_need(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
        candidate: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    >;
    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_map_update_candidate_equality(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
        candidate: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        resident_roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        incoming: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        incoming_role: Option<usize>,
        resident_candidate: Option<ExecutionWord>,
        resident_candidate_role: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >;
    // Keep the exact semantic coordinates and rooted roles in one admission call.
    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_map_update_rooted_hash(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        root_role: usize,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >;
    fn start_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        algorithm: dreamvm_term::RegionSetPortableHashAlgorithm,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSession,
        dreamvm_term::RegionSetPortableHashRejection,
    >;
    fn refresh_portable_hash_session_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<usize, dreamvm_term::RegionSetPortableHashRejection>;
    fn advance_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashProgress,
        dreamvm_term::RegionSetPortableHashRejection,
    >;
    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_map_update_semantic_pair(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >;
    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_yielding_map_update_semantic_pair(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >;
    fn with_yielding_semantic_pair_loan(
        &mut self,
        visit: &mut dyn for<'loan> FnMut(&mut dreamvm_term::RegionSetSemanticPairLoan<'loan>),
    );
    fn with_term_read_loan(
        &mut self,
        visit: &mut dyn for<'loan> FnMut(&dreamvm_term::RegionSetTermReadLoan<'loan>),
    );
    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_resident_map_snapshot(
        &mut self,
        lease: &SchedulerTermLease,
        snapshot_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        source_role: usize,
        position: usize,
        direction: dreamvm_term::RegionSetPersistentMapSnapshotDirection,
        role: dreamvm_term::RegionSetPersistentMapSnapshotRole,
        order: dreamvm_term::PreparedResidentMapSnapshotOrder,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedResidentMapSnapshotProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >;
    #[allow(clippy::too_many_arguments)]
    fn finish_map_update_get_map_elements_selection(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        map_resident_role: Option<usize>,
        map_activated_ordinal: Option<usize>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >;
    // Keep the exact semantic coordinates and rooted roles in one admission call.
    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_map_update_activated_hash(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        activated_ordinal: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: &dreamvm_term::ActivatedModuleLiteralTermRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    >;
    fn finish_get_map_elements_selection(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedLexicalSemanticWorkspaceRejection,
    >;
    fn install_active_writable_append<'roots>(
        &mut self,
        lease: &SchedulerTermLease,
        roots: dreamvm_gc::Rootset<'roots>,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
    ) -> Result<dreamvm_gc::ProcessRegionWritableAppendCommit, ResidentWritableAppendFailure>;
    fn finish_active_writable_tail(
        &mut self,
        writer: ExecutionWord,
        tail_start: u64,
        tail: &OwnedBitstringBytes,
    ) -> Result<(), RegionSetWritableTailFinishRejection>;
    fn finalize_fresh_writable_binary(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetWritableTailFinishRejection>;
    fn detach_owned_term_cohort(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn start_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    >;
    fn advance_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    >;
    fn reserve_owned_term_cohort_detach_capacity(
        &mut self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn prepare_owned_term_cohort_detach_semantic_root(
        &mut self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn fulfill_owned_term_cohort_detach_semantic_root(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn refresh_owned_term_cohort_detach_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn finish_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
}

/// One lexical lender for the running process's exact term scope.
///
/// The scheduler creates this beside one withdrawn run lease. Semantic
/// [`ResidentOps`] and selected lexical [`dreamvm_bif_traits::BifArgs`]
/// backends may share the lender, but every operation acquires its sole
/// dynamic mutable borrow. Higher-ranked callbacks prevent a term view from
/// escaping that borrow, so argument reads and semantic heap mutation cannot
/// overlap even though neither consumer owns the scope.
#[doc(hidden)]
pub struct ProcessTermContext<'scope> {
    heap: RefCell<&'scope mut dyn CurrentProcessHeapBackend>,
    _thread_bound: PhantomData<Rc<()>>,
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

trait ProcessTermLender {
    fn with_current_scope(&self, visit: &mut dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>));

    fn nil(&self) -> ExecutionWord;
    fn observation(&self) -> ProcessHeapObservation;
    fn set_max_minor_gcs(&self, value: u16);
    fn set_min_bin_vheap_size(&self, value: usize) -> usize;
    fn with_atom_word(&self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord));
    fn with_term_ref(
        &self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection>;
    fn with_term_ref_pair(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection>;
    fn start_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    >;
    fn advance_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    >;
    fn reserve_owned_term_cohort_detach_capacity(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn prepare_owned_term_cohort_detach_semantic_root(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn fulfill_owned_term_cohort_detach_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn refresh_owned_term_cohort_detach_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
    fn finish_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure>;
}

/// Semantic process effects available for one executing resident call.
///
/// The private operation backend is intentionally not exposed through
/// `Deref`, conversion, or an accessor.
pub struct ResidentOps<'a> {
    backend: &'a mut dyn ResidentBackend,
    current: Option<CurrentResident<'a>>,

    current_heap: Option<&'a dyn ProcessTermLender>,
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
pub struct ResidentNativeMailboxTermScope<'scope> {
    heap: &'scope dyn ProcessTermLender,
    purpose: NativeMailboxTakeMode<'static>,
    output: NativeMailboxOutput<'scope>,
}

enum NativeMailboxOutput<'scope> {
    Message(Option<&'scope mut ResidentNativeMessageKind>),
    Metadata(&'scope mut Option<ResidentNativeSysMetadata>),
}

impl<'a> ResidentOps<'a> {
    fn validate_current(backend: &dyn ResidentBackend, current: Option<CurrentResident<'_>>) {
        let Some(current) = current else {
            return;
        };
        let domain = backend.identity_domain();
        let supplied_parts = current
            .pid
            .local_parts(domain)
            .expect("a current resident pid must retain provenance for the exact resident VM");
        assert_eq!(
            current.key.local_parts(domain),
            Some(supplied_parts),
            "a current resident key must qualify the supplied pid in the exact VM"
        );
        let mut visited = false;
        backend.visit_current(current.key, &mut |seated| {
            assert!(!visited, "one current resident binding visit");
            visited = true;
            let seated =
                seated.expect("a current resident key must resolve in the exact resident backend");
            let seated_parts = seated
                .pid
                .local_parts(domain)
                .expect("a seated process must retain exact VM-local pid provenance");
            assert_eq!(
                supplied_parts, seated_parts,
                "a current resident binding must identify the backend's current process"
            );
        });
        assert!(visited, "a resident backend must invoke its visitor once");
    }

    fn with_backend<R>(
        backend: &mut dyn ResidentBackend,
        current: Option<CurrentResident<'_>>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R,
    ) -> R {
        Self::validate_current(backend, current);
        let mut residents = ResidentOps {
            backend,
            current,

            current_heap: None,
            _thread_bound: PhantomData,
        };
        run(&mut residents)
    }

    fn with_backend_and_current_heap<R>(
        backend: &mut dyn ResidentBackend,
        current: CurrentResident<'_>,
        current_heap: &ProcessTermContext<'_>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R,
    ) -> R {
        Self::validate_current(backend, Some(current));
        let mut residents = ResidentOps {
            backend,
            current: Some(current),
            current_heap: Some(current_heap),
            _thread_bound: PhantomData,
        };
        run(&mut residents)
    }

    fn read_current_process<R>(
        &self,
        read: impl for<'resident> FnOnce(Option<&'resident Process>) -> R,
    ) -> R {
        let Some(current) = self.current else {
            return read(None);
        };
        let mut read = Some(read);
        let mut output = None;
        self.backend.visit_current(current.key, &mut |process| {
            output = Some(read.take().expect("one current resident visit")(process));
        });
        output.expect("a resident backend must invoke its visitor once")
    }

    fn write_current_process<R>(
        &mut self,
        write: impl for<'resident> FnOnce(Option<&'resident mut Process>) -> R,
    ) -> R {
        let Some(current) = self.current else {
            return write(None);
        };
        let mut write = Some(write);
        let mut output = None;
        self.backend.visit_current_mut(current.key, &mut |process| {
            output = Some(write.take().expect("one current resident visit")(process));
        });
        output.expect("a resident backend must invoke its visitor once")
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
            visit_process_owned(self.backend, pid, read)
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
            visit_process_mut_owned(self.backend, pid, write)
        }
    }

    #[inline]
    fn addresses_current(&self, pid: &Pid) -> bool {
        let Some(current) = self.current else {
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
        self.backend.process_heap_observation(pid)
    }

    /// Run one lexical semantic-operation scope over typed callbacks.
    ///
    /// The backend must resolve any supplied current pid and key to the same
    /// exact VM-local resident row before the continuation runs.
    ///
    /// The higher-ranked continuation cannot retain this facade, its callback
    /// backend, or any resident reference visited through it.
    #[doc(hidden)]
    pub fn with_callbacks<C, R>(
        context: &mut C,
        callbacks: &ResidentCallbacks<C>,
        current: Option<CurrentResident<'_>>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R,
    ) -> R {
        let mut backend = CallbackBackend {
            context,
            callbacks,
            fitting_effect: None,
        };
        Self::with_backend(&mut backend, current, run)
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
        current_heap: &ProcessTermContext<'_>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R,
    ) -> R {
        let mut backend = CallbackBackend {
            context,
            callbacks,
            fitting_effect: None,
        };
        Self::with_backend_and_current_heap(&mut backend, current, current_heap, run)
    }

    /// Bind one caller-held callback backend for a scheduler slice.
    ///
    /// The value-shaped counterpart of [`Self::with_callbacks`], for a
    /// consumer that must retain the facade past the call that made it. The
    /// backend must resolve any supplied current pid and key to the same exact
    /// VM-local resident row before this returns.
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
        Self::validate_current(&backend.inner, current);
        Self {
            backend: &mut backend.inner,
            current,

            current_heap: None,
            _thread_bound: PhantomData,
        }
    }

    /// Bind callbacks beside the exact current process's heap controller.
    ///
    /// The controller remains borrowed from the scheduler's active slot and
    /// supplies only scalar observation and named policy updates. The resident
    /// backend continues to own nonheap process state and every peer lookup.
    #[doc(hidden)]
    #[must_use]
    pub fn bind_callbacks_with_current_heap<'context, 'callbacks, C>(
        backend: &'a mut ResidentCallbackBackend<'context, 'callbacks, C>,
        current: CurrentResident<'a>,
        current_heap: &'a ProcessTermContext<'a>,
    ) -> Self
    where
        'context: 'a,
        'callbacks: 'a,
        C: 'a,
    {
        Self::validate_current(&backend.inner, Some(current));
        Self {
            backend: &mut backend.inner,
            current: Some(current),
            current_heap: Some(current_heap),
            _thread_bound: PhantomData,
        }
    }

    /// Bind the current process table for one interpreter or test call.
    ///
    /// Runtime callers provide `current`; constructed interpreter tests may
    /// omit it and use the explicit caller pid carried by each BIF dispatch.
    #[doc(hidden)]
    #[must_use]
    pub fn bind(table: &'a mut ProcessTable, current: Option<CurrentResident<'a>>) -> Self {
        Self::validate_current(table, current);
        Self {
            backend: table,
            current,

            current_heap: None,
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
            self.backend
                .native_quiet_ready(current.key, now_ms, stack_words, heap)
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
        self.backend.is_alive(pid)
    }

    /// Whether a process is observably live in this VM.
    #[must_use]
    pub fn is_alive_observed(&self, pid: &Pid) -> bool {
        self.backend.is_alive_observed(pid)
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
        self.backend.register_name(name, pid)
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
        self.backend.target_is_home_local(target)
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
