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
//! changing process-aware BIF signatures. Backend dispatch is one borrowed
//! private vtable with no selector, allocation, or retained backend state.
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
mod mailbox;
pub(crate) use mailbox::PreparedReceiveRareState;
use mailbox::{
    NativeMailboxTakeMode, NativeMailboxTaken, ResidentNativeMailboxCandidate,
    commit_prepared_resident_fiber_receive_removal_from,
    commit_prepared_resident_receive_payload_from, commit_prepared_resident_receive_removal_from,
    commit_selected_mailbox_await_token, take_native_mailbox_message_owned_from,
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
use backend::{
    CallbackBackend, visit_process_by_key_mut_owned, visit_process_by_key_owned,
    visit_process_mut_owned, visit_process_owned,
};
pub use backend::{
    CurrentResident, FittingOwnerLocalSend, ResidentCallbackBackend, ResidentCallbacks,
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

trait ResidentBackend: ResidentSemanticBackend {
    fn try_fitting_owner_local_send(
        &mut self,
        _source: &mut dreamvm_gc::ProcessTermScope<'_>,
        _sender: &Pid,
        _target: &Pid,
        _message: ExecutionWord,
        _priority: bool,
    ) -> FittingOwnerLocalSend {
        FittingOwnerLocalSend::Miss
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

    fn visit_process_by_key(
        &self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    );

    fn visit_process_by_key_mut(
        &mut self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    );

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

/// Boolean component of a process sequential-trace token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeqTraceFlag {
    /// Emit send events.
    Send,
    /// Emit receive events.
    Receive,
    /// Emit explicit print events.
    Print,
    /// Attach an ordinary timestamp.
    Timestamp,
    /// Attach a monotonic timestamp.
    MonotonicTimestamp,
    /// Attach a strict monotonic timestamp.
    StrictMonotonicTimestamp,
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
    /// [`ResidentOps`] validates the VM, key, and exact seated row before it
    /// exposes any operation scope.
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

    fn with_fitting_send_source(
        &mut self,
        visit: &mut dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>),
    );

    fn try_rooted_cons_build(
        &mut self,
        lease: &SchedulerTermLease,
        prepare: &mut dyn FnMut(
            &mut dreamvm_term::RegionSetConsBuildLoan<'_>,
        ) -> Result<[ExecutionWord; 2], ()>,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessBuiltTerm>, ()>,
        dreamvm_term::RegionSetTermBuildRejection,
    >;

    fn try_rooted_tuple_build(
        &mut self,
        lease: &SchedulerTermLease,
        prepare: &mut dyn FnMut(&mut dreamvm_term::RegionSetTupleBuildLoan<'_>) -> Result<(), ()>,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessBuiltTerm>, ()>,
        dreamvm_term::RegionSetTermBuildRejection,
    >;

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
        tail: OwnedBitstringBytes,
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

impl CurrentProcessHeapBackend for dreamvm_gc::ProcessTermScope<'_> {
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
    > {
        dreamvm_gc::ProcessTermScope::try_binary_match_source_tail_build(self, lease, word, prepare)
    }

    fn with_fitting_send_source(
        &mut self,
        visit: &mut dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>),
    ) {
        visit(self);
    }

    fn with_yielding_semantic_pair_loan(
        &mut self,
        visit: &mut dyn for<'loan> FnMut(&mut dreamvm_term::RegionSetSemanticPairLoan<'loan>),
    ) {
        dreamvm_gc::ProcessTermScope::with_yielding_semantic_pair_loan(self, |loan| visit(loan));
    }

    fn with_term_read_loan(
        &mut self,
        visit: &mut dyn for<'loan> FnMut(&dreamvm_term::RegionSetTermReadLoan<'loan>),
    ) {
        dreamvm_gc::ProcessTermScope::with_term_read_loan(self, |loan| visit(loan));
    }

    fn try_rooted_cons_build(
        &mut self,
        lease: &SchedulerTermLease,
        prepare: &mut dyn FnMut(
            &mut dreamvm_term::RegionSetConsBuildLoan<'_>,
        ) -> Result<[ExecutionWord; 2], ()>,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessBuiltTerm>, ()>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        dreamvm_gc::ProcessTermScope::try_rooted_cons_build(self, lease, |loan| prepare(loan))
    }

    fn try_rooted_tuple_build(
        &mut self,
        lease: &SchedulerTermLease,
        prepare: &mut dyn FnMut(&mut dreamvm_term::RegionSetTupleBuildLoan<'_>) -> Result<(), ()>,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessBuiltTerm>, ()>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        dreamvm_gc::ProcessTermScope::try_rooted_tuple_build(self, lease, |loan| prepare(loan))
    }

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
    > {
        self.try_term_tail_build(lease, plan, pins, |atom: erly_symbols::Atom| {
            atoms.intern(atom.as_str())
        })
    }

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
    > {
        dreamvm_gc::ProcessTermScope::try_install_resident_get_map_elements_selection(
            self, lease, selection, capability,
        )
    }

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
    > {
        dreamvm_gc::ProcessTermScope::try_install_nonmoving_map_update_point(
            self,
            lease,
            update_generation,
            current_map,
            key,
            value,
            hash,
            route,
            promotion,
        )
    }

    fn nil(&self) -> ExecutionWord {
        self.nil()
    }

    fn small_word(&self, value: i64) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError> {
        self.small(value)
    }

    fn atom_word(
        &self,
        atom: &AtomIndex,
    ) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError> {
        self.atom(atom)
    }

    fn project_list_cell_into(
        &mut self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetResidentListCell,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        self.project_list_cell_into(source_slot, head_slot)
    }

    fn project_tuple_element_into(
        &mut self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.project_tuple_element_into(tuple, index, output_slot)
    }

    fn project_fun_environment_into(
        &mut self,
        fun: ExecutionWord,
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.project_fun_environment_into(fun, output_slots)
    }

    fn project_native_record_fields_into(
        &mut self,
        record: ExecutionWord,
        fields: &[AtomIndex],
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.project_native_record_fields_into(record, fields, output_slots)
    }

    fn project_native_record_field_into(
        &mut self,
        record: ExecutionWord,
        identity: &dreamvm_term::RegionSetNativeRecordFieldIdentity,
        field: &AtomIndex,
        output_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetNativeRecordFieldProjection,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        self.project_native_record_field_into(record, identity, field, output_slot)
    }

    fn committed_allocation_words(&self) -> u64 {
        dreamvm_gc::ProcessTermScope::committed_allocation_words(self)
    }

    fn observation(&self) -> ProcessHeapObservation {
        ProcessHeapObservation::from_gc(self.observation())
    }

    fn set_max_minor_gcs(&mut self, value: u16) {
        self.set_max_minor_gcs(value);
    }

    fn set_min_bin_vheap_size(&mut self, value: usize) -> usize {
        self.set_min_bin_vheap_size(value)
    }

    fn with_atom_word(&mut self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord)) {
        let word = self
            .atom(atom)
            .expect("an AtomIndex always fits the execution-word atom payload");
        install(word);
    }

    fn with_term_ref(
        &mut self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.with_term_ref(word, read)
    }

    fn owner_lexical_class(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::LexicalTermClass, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        dreamvm_gc::ProcessTermScope::owner_lexical_class(self, word)
    }

    fn owner_lexical_small(
        &mut self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        dreamvm_gc::ProcessTermScope::owner_lexical_small(self, word)
    }

    fn owner_lexical_exact_probe(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::RegionSetExactProbe, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        dreamvm_gc::ProcessTermScope::owner_lexical_exact_probe(self, word)
    }

    fn with_term_ref_pair(
        &mut self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.with_term_ref_pair(left, right, read)
    }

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
    > {
        self.start_or_resume_lexical_semantic_pair(
            workspace,
            capability,
            purpose,
            left,
            right,
            work_budget,
        )
    }

    fn start_or_resume_lexical_semantic_hash(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.start_or_resume_lexical_semantic_hash(workspace, capability, operand, work_budget)
    }

    fn prepare_map_update_semantic_plan_receipt(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.prepare_map_update_semantic_plan_receipt(lease, source, update_generation, source_role)
    }

    fn map_update_source_kind(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSourceKind,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.map_update_source_kind(lease, source)
    }

    fn map_update_flat_pair_count(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.map_update_flat_pair_count(lease, source)
    }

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
    > {
        self.prepare_map_update_flat_key_root_need(
            lease,
            update_generation,
            source_role,
            source,
            pair,
            workspace,
        )
    }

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
    > {
        self.prepare_map_update_flat_key_order(
            lease,
            update_generation,
            source_role,
            pair,
            incoming_role,
            roots,
            capability,
            workspace,
            work_budget,
        )
    }

    fn map_update_candidate_count(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.map_update_candidate_count(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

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
    > {
        self.map_update_candidate_route_report(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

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
    > {
        self.prepare_map_update_resident_semantic_root_need(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
            candidate,
        )
    }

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
    > {
        self.start_or_resume_map_update_candidate_equality(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
            candidate,
            workspace,
            resident_roots,
            capability,
            incoming,
            incoming_role,
            resident_candidate,
            resident_candidate_role,
            work_budget,
        )
    }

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
    > {
        self.start_or_resume_map_update_rooted_hash(
            lease,
            update_generation,
            root_role,
            roots,
            workspace,
            capability,
            work_budget,
        )
    }

    fn start_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        algorithm: dreamvm_term::RegionSetPortableHashAlgorithm,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSession,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.start_portable_hash_session(lease, source, algorithm)
    }

    fn refresh_portable_hash_session_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<usize, dreamvm_term::RegionSetPortableHashRejection> {
        self.refresh_portable_hash_session_after_collection(lease, session)
    }

    fn advance_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashProgress,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.advance_portable_hash_session(lease, session, work_budget)
    }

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
    > {
        self.start_or_resume_map_update_semantic_pair(
            lease,
            update_generation,
            workspace,
            roots,
            capability,
            purpose,
            left,
            left_resident_role,
            left_activated_ordinal,
            right,
            right_resident_role,
            right_activated_ordinal,
            work_budget,
        )
    }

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
    > {
        self.start_or_resume_yielding_map_update_semantic_pair(
            lease,
            update_generation,
            workspace,
            roots,
            capability,
            purpose,
            left,
            left_resident_role,
            left_activated_ordinal,
            right,
            right_resident_role,
            right_activated_ordinal,
            work_budget,
        )
    }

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
    > {
        self.start_or_resume_resident_map_snapshot(
            lease,
            snapshot_generation,
            workspace,
            roots,
            capability,
            source_role,
            position,
            direction,
            role,
            order,
            work_budget,
        )
    }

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
    > {
        self.finish_map_update_get_map_elements_selection(
            lease,
            update_generation,
            workspace,
            roots,
            capability,
            map,
            map_resident_role,
            map_activated_ordinal,
        )
    }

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
    > {
        self.start_or_resume_map_update_activated_hash(
            lease,
            update_generation,
            activated_ordinal,
            workspace,
            capability,
            operand,
            work_budget,
        )
    }

    fn finish_get_map_elements_selection(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedLexicalSemanticWorkspaceRejection,
    > {
        self.finish_get_map_elements_selection(workspace, capability, map)
    }

    fn install_active_writable_append<'roots>(
        &mut self,
        lease: &SchedulerTermLease,
        roots: dreamvm_gc::Rootset<'roots>,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
    ) -> Result<dreamvm_gc::ProcessRegionWritableAppendCommit, ResidentWritableAppendFailure> {
        self.prepare_active_writable_append_from_roots(
            lease,
            source_root_ordinal,
            tail,
            mode,
            roots,
        )
        .map_err(ResidentWritableAppendFailure::Preparation)?
        .install()
        .map_err(ResidentWritableAppendFailure::Install)
    }

    fn finish_active_writable_tail(
        &mut self,
        writer: ExecutionWord,
        tail_start: u64,
        tail: OwnedBitstringBytes,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.finish_active_writable_tail(writer, tail_start, tail)
    }

    fn finalize_fresh_writable_binary(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.finalize_fresh_writable_binary(writer)
    }

    fn detach_owned_term_cohort(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.detach_owned_term_cohort(lease, roots)
    }

    fn start_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.start_owned_term_cohort_detach(lease, roots)
    }

    fn advance_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.advance_owned_term_cohort_detach(lease, session)
    }

    fn reserve_owned_term_cohort_detach_capacity(
        &mut self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.reserve_owned_term_cohort_detach_capacity(session, need)
    }

    fn prepare_owned_term_cohort_detach_semantic_root(
        &mut self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.prepare_owned_term_cohort_detach_semantic_root(session, need)
    }

    fn fulfill_owned_term_cohort_detach_semantic_root(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.fulfill_owned_term_cohort_detach_semantic_root(lease, session, need)
    }

    fn refresh_owned_term_cohort_detach_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.refresh_owned_term_cohort_detach_after_collection(lease, session)
    }

    fn finish_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.finish_owned_term_cohort_detach(lease, session)
    }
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

impl<'scope> ProcessTermContext<'scope> {
    /// Attempt the original binary-match transaction inside this heap loan.
    /// Capacity misses retain their plan and require the ordinary stopped path.
    /// # Errors
    /// Returns the original source, callback or tail-install refusal.
    /// # Panics
    /// Panics if the backend does not invoke preparation exactly once.
    #[doc(hidden)]
    #[allow(clippy::type_complexity)]
    pub fn try_binary_match_source_tail_build<E>(
        &self,
        lease: &SchedulerTermLease,
        word: ExecutionWord,
        prepare: impl for<'source> FnOnce(
            Result<
                Option<dreamvm_term::ResidentBinaryMatchSource<'source>>,
                dreamvm_term::RegionSetTermBuildRejection,
            >,
        ) -> Result<
            dreamvm_term::PreparedResidentBinaryMatchCompletion,
            E,
        >,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessRegionTermTailBuildAttempt>, E>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        let mut prepare = Some(prepare);
        let mut failure = None;
        let result = self.heap.borrow_mut().try_binary_match_source_tail_build(
            lease,
            word,
            &mut |source| match prepare.take().expect("one original match preparation")(source) {
                Ok(plan) => Ok(plan),
                Err(error) => {
                    failure = Some(error);
                    Err(())
                }
            },
        )?;
        Ok(match result {
            Ok(built) => Ok(built),
            Err(()) => Err(failure.expect("original match preparation refusal")),
        })
    }

    /// Prepare one original fitting cons through this exact current heap lender.
    /// A miss publishes nothing and retains the original opcode inputs.
    /// # Errors
    /// Returns original source, callback or canonical writer refusal.
    /// # Panics
    /// Panics if the backend violates its exactly-once preparation contract.
    #[doc(hidden)]
    pub fn try_rooted_cons_build<E>(
        &self,
        lease: &SchedulerTermLease,
        prepare: impl FnOnce(
            &mut dreamvm_term::RegionSetConsBuildLoan<'_>,
        ) -> Result<[ExecutionWord; 2], E>,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessBuiltTerm>, E>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        let mut prepare = Some(prepare);
        let mut failure = None;
        let result =
            self.heap
                .borrow_mut()
                .try_rooted_cons_build(lease, &mut |loan| match prepare
                    .take()
                    .expect("one original construction preparation")(
                    loan
                ) {
                    Ok(value) => Ok(value),
                    Err(error) => {
                        failure = Some(error);
                        Err(())
                    }
                })?;
        Ok(match result {
            Ok(built) => Ok(built),
            Err(()) => Err(failure.expect("original preparation refusal")),
        })
    }

    /// Prepare one original fitting tuple through this exact current heap lender.
    /// A miss publishes nothing and retains the original opcode inputs.
    /// # Errors
    /// Returns original source, callback or canonical writer refusal.
    /// # Panics
    /// Panics if the backend violates its exactly-once preparation contract.
    #[doc(hidden)]
    pub fn try_rooted_tuple_build<E>(
        &self,
        lease: &SchedulerTermLease,
        prepare: impl FnOnce(&mut dreamvm_term::RegionSetTupleBuildLoan<'_>) -> Result<(), E>,
    ) -> Result<
        Result<Option<dreamvm_gc::ProcessBuiltTerm>, E>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        let mut prepare = Some(prepare);
        let mut failure = None;
        let result =
            self.heap
                .borrow_mut()
                .try_rooted_tuple_build(lease, &mut |loan| match prepare
                    .take()
                    .expect("one original construction preparation")(
                    loan
                ) {
                    Ok(value) => Ok(value),
                    Err(error) => {
                        failure = Some(error);
                        Err(())
                    }
                })?;
        Ok(match result {
            Ok(built) => Ok(built),
            Err(()) => Err(failure.expect("original preparation refusal")),
        })
    }

    /// Attempt the canonical nonmoving stateless result transaction through this
    /// exact lender. A miss retains its original prepared plan and local roots.
    ///
    /// # Errors
    /// Returns original qualification or construction refusal before mutation.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original canonical plan or prepared receipt"
    )]
    pub fn try_stateless_term_tail_build(
        &self,
        lease: &SchedulerTermLease,
        plan: dreamvm_term::PreparedTermBuildPlan,
        pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<
        dreamvm_gc::ProcessRegionTermTailBuildAttempt,
        dreamvm_gc::ProcessRegionTermTailBuildFailure<dreamvm_atom_table::AtomTableError>,
    > {
        self.heap
            .borrow_mut()
            .try_stateless_term_tail_build(lease, plan, pins, atoms)
    }

    /// Resolve one original resident map selection without moving its source.
    /// A miss or refusal returns that same selection to its owning transaction.
    /// # Errors
    /// Returns the canonical activation, pin or allocation refusal.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the original selection remains owned on miss and refusal"
    )]
    pub fn try_install_resident_get_map_elements_selection(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .try_install_resident_get_map_elements_selection(lease, selection, capability)
    }

    /// Try one original map-update point under this lexical heap borrower.
    ///
    /// # Errors
    /// Returns the canonical refusal with original promotion custody.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "the original point and promotion remain owned on refusal"
    )]
    pub fn try_install_nonmoving_map_update_point(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .try_install_nonmoving_map_update_point(
                lease,
                update_generation,
                current_map,
                key,
                value,
                hash,
                route,
                promotion,
            )
    }

    /// Bind one exact process term scope for this run slice.
    #[must_use]
    pub fn new(scope: &'scope mut dreamvm_gc::ProcessTermScope<'_>) -> Self {
        Self {
            heap: RefCell::new(scope),
            _thread_bound: PhantomData,
        }
    }

    fn nil(&self) -> ExecutionWord {
        self.heap.borrow().nil()
    }

    /// Construct one small integer under this exact process scope.
    ///
    /// # Errors
    ///
    /// Rejects a value outside the signed i61 immediate range.
    #[doc(hidden)]
    pub fn small_word(
        &self,
        value: i64,
    ) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError> {
        self.heap.borrow().small_word(value)
    }

    /// Construct one canonical atom under this exact process scope.
    ///
    /// # Errors
    ///
    /// Rejects an atom registry index that cannot fit the selected word.
    #[doc(hidden)]
    pub fn atom_word(
        &self,
        atom: &AtomIndex,
    ) -> Result<ExecutionWord, dreamvm_term::ExecutionWordError> {
        self.heap.borrow().atom_word(atom)
    }

    /// Project one resident cons into caller-owned unpublished slots.
    ///
    /// The exact process owner classifies and copies both children before
    /// either caller slot changes. The operation performs no allocation and
    /// no child word escapes a heap-owner borrow.
    #[doc(hidden)]
    pub fn project_list_cell_into(
        &self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetResidentListCell,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        self.heap
            .borrow_mut()
            .project_list_cell_into(source_slot, head_slot)
    }

    /// Validate the complete selected `hibernate/3` source without exposing a
    /// process word or owner capability.
    #[doc(hidden)]
    pub fn classify_hibernate3_arguments(
        &self,
        module: ExecutionWord,
        function: ExecutionWord,
        arguments: ExecutionWord,
        max_arity: usize,
    ) -> Result<ResidentHibernate3ArgumentShape, ResidentHibernate3ArgumentFailure> {
        let mut identity = None;
        self.with_term_ref_pair(module, function, &mut |module, function| {
            identity = Some(match (module.as_atom(), function.as_atom()) {
                (Ok(Some(module)), Ok(Some(function))) => Ok(Some((module, function))),
                (Ok(_), Ok(_)) => Ok(None),
                (Err(failure), _) | (_, Err(failure)) => Err(failure),
            });
        })
        .map_err(ResidentHibernate3ArgumentFailure::Source)?;
        let identity = identity
            .expect("the exact pair lender invokes its callback once")
            .map_err(ResidentHibernate3ArgumentFailure::Projection)?;
        let Some((module, function)) = identity else {
            return Ok(ResidentHibernate3ArgumentShape::Badarg);
        };

        let mut shape = None;
        self.with_term_ref(arguments, &mut |arguments| {
            shape = Some(resident_hibernate3_list_arity(arguments, 0, max_arity));
        })
        .map_err(ResidentHibernate3ArgumentFailure::Source)?;
        let shape = shape
            .expect("the exact term lender invokes its callback once")
            .map_err(ResidentHibernate3ArgumentFailure::Projection)?;
        Ok(match shape {
            ResidentHibernate3ListShape::Ready(arity) => ResidentHibernate3ArgumentShape::Ready {
                module,
                function,
                arity,
            },
            ResidentHibernate3ListShape::Badarg => ResidentHibernate3ArgumentShape::Badarg,
            ResidentHibernate3ListShape::SystemLimit => {
                ResidentHibernate3ArgumentShape::SystemLimit
            }
        })
    }

    /// Copy one already classified proper argument list into unpublished
    /// caller slots under the same exact process owner.
    #[doc(hidden)]
    pub fn project_hibernate3_arguments_into(
        &self,
        arguments: ExecutionWord,
        output: &mut [ExecutionWord],
    ) -> Result<(), ResidentHibernate3ArgumentFailure> {
        let mut cursor = arguments;
        for slot in output {
            match self
                .project_list_cell_into(&mut cursor, slot)
                .map_err(ResidentHibernate3ArgumentFailure::Projection)?
            {
                dreamvm_term::RegionSetResidentListCell::Cons => {}
                dreamvm_term::RegionSetResidentListCell::Nil
                | dreamvm_term::RegionSetResidentListCell::Improper => {
                    return Err(ResidentHibernate3ArgumentFailure::ShapeChanged);
                }
            }
        }
        let mut terminal_is_nil = false;
        self.with_term_ref(cursor, &mut |terminal| {
            terminal_is_nil = terminal.is_nil();
        })
        .map_err(ResidentHibernate3ArgumentFailure::Source)?;
        if !terminal_is_nil {
            return Err(ResidentHibernate3ArgumentFailure::ShapeChanged);
        }
        Ok(())
    }

    /// Copy one resident tuple child into a caller-owned unpublished slot.
    ///
    /// The exact process owner validates the tuple and child before the output
    /// changes. The operation performs no allocation and no child word escapes
    /// the process heap borrow.
    #[doc(hidden)]
    pub fn project_tuple_element_into(
        &self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.heap
            .borrow_mut()
            .project_tuple_element_into(tuple, index, output_slot)
    }

    /// Copy one resident fun's complete captured environment into caller-owned
    /// unpublished roots.
    ///
    /// The exact process owner validates the source, extent, and every child
    /// before changing any output slot.
    #[doc(hidden)]
    pub fn project_fun_environment_into(
        &self,
        fun: ExecutionWord,
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.heap
            .borrow_mut()
            .project_fun_environment_into(fun, output_slots)
    }

    /// Copy named native-record fields into caller-owned unpublished slots.
    ///
    /// Every field and child is validated before any output changes. The
    /// operation performs no allocation and no child word escapes the exact
    /// process heap borrow.
    #[doc(hidden)]
    pub fn project_native_record_fields_into(
        &self,
        record: ExecutionWord,
        fields: &[AtomIndex],
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
        self.heap
            .borrow_mut()
            .project_native_record_fields_into(record, fields, output_slots)
    }

    /// Classify and copy one native-record field into an unpublished slot.
    ///
    /// The exact identity, field presence, and child word are validated before
    /// the output changes. Failure returns only rootless canonical metadata.
    #[doc(hidden)]
    pub fn project_native_record_field_into(
        &self,
        record: ExecutionWord,
        identity: &dreamvm_term::RegionSetNativeRecordFieldIdentity,
        field: &AtomIndex,
        output_slot: &mut ExecutionWord,
    ) -> Result<
        dreamvm_term::RegionSetNativeRecordFieldProjection,
        dreamvm_term::RegionSetTermProjectionRejection,
    > {
        self.heap.borrow_mut().project_native_record_field_into(
            record,
            identity,
            field,
            output_slot,
        )
    }

    /// Read cumulative semantic construction from this exact process heap.
    #[doc(hidden)]
    #[must_use]
    pub fn committed_allocation_words(&self) -> u64 {
        self.heap.borrow().committed_allocation_words()
    }

    fn observation(&self) -> ProcessHeapObservation {
        self.heap.borrow().observation()
    }

    fn set_max_minor_gcs(&self, value: u16) {
        self.heap.borrow_mut().set_max_minor_gcs(value);
    }

    fn set_min_bin_vheap_size(&self, value: usize) -> usize {
        self.heap.borrow_mut().set_min_bin_vheap_size(value)
    }

    fn with_atom_word(&self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord)) {
        self.heap.borrow_mut().with_atom_word(atom, install);
    }

    /// Lend one execution word through a non-escaping resident term view.
    ///
    /// # Errors
    ///
    /// Returns a rejection if the word cannot be projected by this resident owner.
    pub fn with_term_ref(
        &self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.heap.borrow_mut().with_term_ref(word, read)
    }

    /// Project the existing scalar lexical class decision without exposing a
    /// general resident term view.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_class(
        &self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::LexicalTermClass, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        // The joined context already owns the process scope. These canonical
        // immediate bits need no backing loan; compound and atom qualification
        // still belongs to the original heap consumer below.
        match dreamvm_term::execution_word_proof().classify_public(word) {
            Ok(dreamvm_term::DecodedExecutionWord::Small(_)) => {
                return Ok(Ok(dreamvm_term::LexicalTermClass::Integer));
            }
            Ok(dreamvm_term::DecodedExecutionWord::Nil) => {
                return Ok(Ok(dreamvm_term::LexicalTermClass::Nil));
            }
            _ => {}
        }
        self.heap.borrow_mut().owner_lexical_class(word)
    }

    /// Project the existing Small ordering guard result for one resident word.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_small(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        match dreamvm_term::execution_word_proof().classify_public(word) {
            Ok(dreamvm_term::DecodedExecutionWord::Small(value)) => return Ok(Some(value)),
            Ok(
                dreamvm_term::DecodedExecutionWord::Atom(_)
                | dreamvm_term::DecodedExecutionWord::Nil,
            ) => {
                return Ok(None);
            }
            _ => {}
        }
        self.heap.borrow_mut().owner_lexical_small(word)
    }

    /// Complete the existing resident exact-equality scalar probe.
    #[doc(hidden)]
    #[inline]
    pub fn owner_lexical_exact_probe(
        &self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::RegionSetExactProbe, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        let immediate = match dreamvm_term::execution_word_proof().classify_public(word) {
            Ok(dreamvm_term::DecodedExecutionWord::Small(value)) => {
                Some(dreamvm_term::RegionSetExactImmediate::Small(value))
            }
            Ok(dreamvm_term::DecodedExecutionWord::Nil) => {
                Some(dreamvm_term::RegionSetExactImmediate::Nil)
            }
            _ => None,
        };
        if let Some(immediate) = immediate {
            return Ok(Ok(dreamvm_term::RegionSetExactProbe::Immediate(immediate)));
        }
        self.heap.borrow_mut().owner_lexical_exact_probe(word)
    }

    /// Return the watched-ref ordinal and fixed OTP reply or DOWN
    /// classification with the exact owned matched message. Both are fixed
    /// while the inbox root is installed and retained through detach retries.
    #[doc(hidden)]
    pub fn take_native_mailbox_matching_owned_with_kind(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
    ) -> Result<Option<ResidentNativeOwnedMatch>, ResidentNativeMailboxTakeFailure> {
        self.take_native_mailbox_matching_owned_with_mode(process, lease, refs, false)
    }

    /// Select only OTP gen-call reply and DOWN shapes for watched refs.
    /// Other tuples carrying a watched ref remain in mailbox order.
    #[doc(hidden)]
    pub fn take_native_gen_call_matching_owned_with_kind(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
    ) -> Result<Option<ResidentNativeOwnedMatch>, ResidentNativeMailboxTakeFailure> {
        self.take_native_mailbox_matching_owned_with_mode(process, lease, refs, true)
    }

    fn take_native_mailbox_matching_owned_with_mode(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
        strict_gen_call: bool,
    ) -> Result<Option<ResidentNativeOwnedMatch>, ResidentNativeMailboxTakeFailure> {
        take_native_mailbox_message_owned_from(
            process,
            self,
            lease,
            NativeMailboxTakeMode::Refs {
                refs,
                strict_gen_call,
            },
        )
        .map(|matched| {
            matched.map(|taken| {
                let NativeMailboxTaken::Message(message, token, selected, _) = taken else {
                    unreachable!("ref selection does not request system metadata");
                };
                let (watched_index, kind) =
                    selected.expect("one ref-selected message retains its matched ordinal");
                (message, watched_index, kind, token)
            })
        })
    }

    /// Lend two execution words through one non-escaping owner borrow.
    ///
    /// # Errors
    ///
    /// Returns a rejection if either word cannot be projected by this resident owner.
    pub fn with_term_ref_pair(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.heap.borrow_mut().with_term_ref_pair(left, right, read)
    }

    /// Run one bounded operand-local semantic read against this exact heap.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_pair(
        &self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.heap
            .borrow_mut()
            .start_or_resume_lexical_semantic_pair(
                workspace,
                capability,
                purpose,
                left,
                right,
                work_budget,
            )
    }

    /// Run one bounded exact hash against this exact heap.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_hash(
        &self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.heap
            .borrow_mut()
            .start_or_resume_lexical_semantic_hash(workspace, capability, operand, work_budget)
    }

    /// Retain the selected source map's payload-owner-free semantic plan.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_plan_receipt(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap
            .borrow_mut()
            .prepare_map_update_semantic_plan_receipt(lease, source, update_generation, source_role)
    }

    /// Classify one current resident map source.
    #[doc(hidden)]
    pub fn map_update_source_kind(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSourceKind,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap.borrow_mut().map_update_source_kind(lease, source)
    }

    /// Return one current resident Flat map's exact pair count.
    #[doc(hidden)]
    pub fn map_update_flat_pair_count(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.heap
            .borrow_mut()
            .map_update_flat_pair_count(lease, source)
    }

    /// Prepare one Flat point-order candidate root.
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_root_need(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        source: ExecutionWord,
        pair: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap
            .borrow_mut()
            .prepare_map_update_flat_key_root_need(
                lease,
                update_generation,
                source_role,
                source,
                pair,
                workspace,
            )
    }

    /// Compare a Flat insertion candidate or request its ordinary key root.
    ///
    /// The heap loan ends before either scalar ordering or root admission is
    /// returned. No candidate word is retained by this context.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_order(
        &self,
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
    > {
        self.heap.borrow_mut().prepare_map_update_flat_key_order(
            lease,
            update_generation,
            source_role,
            pair,
            incoming_role,
            roots,
            capability,
            workspace,
            work_budget,
        )
    }

    /// Count one exact overlay-first candidate route.
    #[doc(hidden)]
    pub fn map_update_candidate_count(
        &self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.heap.borrow_mut().map_update_candidate_count(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    /// Report exact overlay and immutable-base route counts.
    #[doc(hidden)]
    pub fn map_update_candidate_route_report(
        &self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateRouteReport,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap.borrow_mut().map_update_candidate_route_report(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    /// Prepare one source-free current-overlay candidate-root need.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn prepare_map_update_resident_semantic_root_need(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .prepare_map_update_resident_semantic_root_need(
                lease,
                receipt,
                source,
                update_generation,
                source_role,
                hash,
                candidate,
            )
    }

    /// Resume one bounded candidate comparison without lending heap authority.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_candidate_equality(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .start_or_resume_map_update_candidate_equality(
                lease,
                receipt,
                source,
                update_generation,
                source_role,
                hash,
                candidate,
                workspace,
                resident_roots,
                capability,
                incoming,
                incoming_role,
                resident_candidate,
                resident_candidate_role,
                work_budget,
            )
    }

    /// Resume one bounded rooted map-update operand hash.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator keeps exact owner, activation, root geometry, workspace, and budget explicit"
    )]
    pub fn start_or_resume_map_update_rooted_hash(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .start_or_resume_map_update_rooted_hash(
                lease,
                update_generation,
                root_role,
                roots,
                workspace,
                capability,
                work_budget,
            )
    }

    /// Start one source-preserving resident portable-hash cursor.
    #[doc(hidden)]
    pub fn start_portable_hash_session(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        algorithm: dreamvm_term::RegionSetPortableHashAlgorithm,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSession,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.heap
            .borrow_mut()
            .start_portable_hash_session(lease, source, algorithm)
    }

    /// Refresh one inventoried portable-hash cursor after collection.
    #[doc(hidden)]
    pub fn refresh_portable_hash_session_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<usize, dreamvm_term::RegionSetPortableHashRejection> {
        self.heap
            .borrow_mut()
            .refresh_portable_hash_session_after_collection(lease, session)
    }

    /// Advance one bounded resident portable-hash slice.
    #[doc(hidden)]
    pub fn advance_portable_hash_session(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashProgress,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.heap
            .borrow_mut()
            .advance_portable_hash_session(lease, session, work_budget)
    }

    /// Resume one bounded pair over exact map-update operand loci.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_semantic_pair(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .start_or_resume_map_update_semantic_pair(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                purpose,
                left,
                left_resident_role,
                left_activated_ordinal,
                right,
                right_resident_role,
                right_activated_ordinal,
                work_budget,
            )
    }

    /// Resume one yielding pair through the original process heap owner.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_yielding_map_update_semantic_pair(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .start_or_resume_yielding_map_update_semantic_pair(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                purpose,
                left,
                left_resident_role,
                left_activated_ordinal,
                right,
                right_resident_role,
                right_activated_ordinal,
                work_budget,
            )
    }

    /// Advance one bounded process-resident map snapshot schedule.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_resident_map_snapshot(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .start_or_resume_resident_map_snapshot(
                lease,
                snapshot_generation,
                workspace,
                roots,
                capability,
                source_role,
                position,
                direction,
                role,
                order,
                work_budget,
            )
    }

    /// Reproject one completed rooted GetMapElements selection.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn finish_map_update_get_map_elements_selection(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .finish_map_update_get_map_elements_selection(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                map,
                map_resident_role,
                map_activated_ordinal,
            )
    }

    /// Resume one bounded activated map-update operand hash.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator keeps exact owner, activation, root geometry, workspace, and budget explicit"
    )]
    pub fn start_or_resume_map_update_activated_hash(
        &self,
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
    > {
        self.heap
            .borrow_mut()
            .start_or_resume_map_update_activated_hash(
                lease,
                update_generation,
                activated_ordinal,
                workspace,
                capability,
                operand,
                work_budget,
            )
    }

    /// Complete one GetMapElements selection in the final lexical read before
    /// scheduler settlement.
    #[doc(hidden)]
    pub fn finish_get_map_elements_selection(
        &self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedLexicalSemanticWorkspaceRejection,
    > {
        self.heap
            .borrow_mut()
            .finish_get_map_elements_selection(workspace, capability, map)
    }

    /// Install one active-writable result through a sealed complete rootset.
    ///
    /// The tail remains in `tail` on preparation failure. A lower install
    /// failure returns the exact tail in [`ResidentWritableAppendFailure`].
    #[doc(hidden)]
    pub fn install_active_writable_append<'roots>(
        &self,
        lease: &SchedulerTermLease,
        roots: dreamvm_gc::Rootset<'roots>,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
    ) -> Result<dreamvm_gc::ProcessRegionWritableAppendCommit, ResidentWritableAppendFailure> {
        self.heap.borrow_mut().install_active_writable_append(
            lease,
            roots,
            source_root_ordinal,
            tail,
            mode,
        )
    }

    /// Fill one committed unpublished writer suffix allocation-free.
    #[doc(hidden)]
    pub fn finish_active_writable_tail(
        &self,
        writer: ExecutionWord,
        tail_start: u64,
        tail: OwnedBitstringBytes,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.heap
            .borrow_mut()
            .finish_active_writable_tail(writer, tail_start, tail)
    }

    /// Retire one exact-capacity temporary writer before ordinary publication.
    #[doc(hidden)]
    pub fn finalize_fresh_writable_binary(
        &self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.heap
            .borrow_mut()
            .finalize_fresh_writable_binary(writer)
    }

    /// Start one bounded immutable detach for a selected Rustler load-info root.
    #[doc(hidden)]
    pub fn start_resident_nif_init_detach(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.start_owned_term_cohort_detach(lease, &[source])
    }

    /// Advance at most one charged unit of a selected load-info detach.
    #[doc(hidden)]
    pub fn advance_resident_nif_init_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.advance_owned_term_cohort_detach(lease, session)
    }

    /// Reserve an unchanged load-info detach capacity request.
    #[doc(hidden)]
    pub fn reserve_resident_nif_init_detach_capacity(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.reserve_owned_term_cohort_detach_capacity(session, need)
    }

    /// Add one inventoried semantic placeholder to the load-info detach.
    #[doc(hidden)]
    pub fn prepare_resident_nif_init_detach_semantic_root(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.prepare_owned_term_cohort_detach_semantic_root(session, need)
    }

    /// Fill one already inventoried semantic load-info root.
    #[doc(hidden)]
    pub fn fulfill_resident_nif_init_detach_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.fulfill_owned_term_cohort_detach_semantic_root(lease, session, need)
    }

    /// Rebind retained load-info detach identities after collection.
    #[doc(hidden)]
    pub fn refresh_resident_nif_init_detach_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.refresh_owned_term_cohort_detach_after_collection(lease, session)
    }

    /// Finish one ready load-info detach and enforce exact-one cardinality.
    #[doc(hidden)]
    pub fn finish_resident_nif_init_detach(
        &self,
        lease: &SchedulerTermLease,
        session: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTerm, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        let cohort = self.finish_owned_term_cohort_detach(lease, session)?;
        let mut terms = cohort.into_terms();
        let source = terms.next().ok_or(
            dreamvm_gc::ProcessOwnedTermCohortDetachFailure::RootCardinality {
                expected: 1,
                observed: 0,
            },
        )?;
        if terms.next().is_some() {
            return Err(
                dreamvm_gc::ProcessOwnedTermCohortDetachFailure::RootCardinality {
                    expected: 1,
                    observed: 2,
                },
            );
        }
        Ok(source)
    }

    fn detach_owned_term_cohort(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.heap
            .borrow_mut()
            .detach_owned_term_cohort(lease, roots)
    }

    fn start_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.heap
            .borrow_mut()
            .start_owned_term_cohort_detach(lease, roots)
    }

    fn advance_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        self.heap
            .borrow_mut()
            .advance_owned_term_cohort_detach(lease, session)
    }

    fn reserve_owned_term_cohort_detach_capacity(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.heap
            .borrow_mut()
            .reserve_owned_term_cohort_detach_capacity(session, need)
    }

    fn prepare_owned_term_cohort_detach_semantic_root(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.heap
            .borrow_mut()
            .prepare_owned_term_cohort_detach_semantic_root(session, need)
    }

    fn fulfill_owned_term_cohort_detach_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.heap
            .borrow_mut()
            .fulfill_owned_term_cohort_detach_semantic_root(lease, session, need)
    }

    fn refresh_owned_term_cohort_detach_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.heap
            .borrow_mut()
            .refresh_owned_term_cohort_detach_after_collection(lease, session)
    }

    fn finish_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        self.heap
            .borrow_mut()
            .finish_owned_term_cohort_detach(lease, session)
    }
}

trait ProcessTermLender {
    fn with_fitting_send_source(
        &self,
        visit: &mut dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>),
    );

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

impl ProcessTermLender for ProcessTermContext<'_> {
    fn with_fitting_send_source(
        &self,
        visit: &mut dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>),
    ) {
        self.heap.borrow_mut().with_fitting_send_source(visit);
    }

    fn nil(&self) -> ExecutionWord {
        ProcessTermContext::nil(self)
    }

    fn observation(&self) -> ProcessHeapObservation {
        ProcessTermContext::observation(self)
    }

    fn set_max_minor_gcs(&self, value: u16) {
        ProcessTermContext::set_max_minor_gcs(self, value);
    }

    fn set_min_bin_vheap_size(&self, value: usize) -> usize {
        ProcessTermContext::set_min_bin_vheap_size(self, value)
    }

    fn with_atom_word(&self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord)) {
        ProcessTermContext::with_atom_word(self, atom, install);
    }

    fn with_term_ref(
        &self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        ProcessTermContext::with_term_ref(self, word, read)
    }

    fn with_term_ref_pair(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        ProcessTermContext::with_term_ref_pair(self, left, right, read)
    }

    fn start_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        ProcessTermContext::start_owned_term_cohort_detach(self, lease, roots)
    }

    fn advance_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    > {
        ProcessTermContext::advance_owned_term_cohort_detach(self, lease, session)
    }

    fn reserve_owned_term_cohort_detach_capacity(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::reserve_owned_term_cohort_detach_capacity(self, session, need)
    }

    fn prepare_owned_term_cohort_detach_semantic_root(
        &self,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::prepare_owned_term_cohort_detach_semantic_root(self, session, need)
    }

    fn fulfill_owned_term_cohort_detach_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::fulfill_owned_term_cohort_detach_semantic_root(
            self, lease, session, need,
        )
    }

    fn refresh_owned_term_cohort_detach_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::refresh_owned_term_cohort_detach_after_collection(self, lease, session)
    }

    fn finish_owned_term_cohort_detach(
        &self,
        lease: &SchedulerTermLease,
        session: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, dreamvm_gc::ProcessOwnedTermCohortDetachFailure> {
        ProcessTermContext::finish_owned_term_cohort_detach(self, lease, session)
    }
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
    /// Try the original slot's non-suspending same-owner send consumer.
    /// A miss publishes nothing and leaves owning settlement available.
    #[doc(hidden)]
    pub fn try_fitting_owner_local_send(
        &mut self,
        target: &Pid,
        message: ExecutionWord,
        priority: bool,
    ) -> FittingOwnerLocalSend {
        let Some(current) = self.current else {
            return FittingOwnerLocalSend::Miss;
        };
        let Some(source) = self.current_heap else {
            return FittingOwnerLocalSend::Miss;
        };
        let mut result = FittingOwnerLocalSend::Miss;
        source.with_fitting_send_source(&mut |scope| {
            result = self.backend.try_fitting_owner_local_send(
                scope,
                current.pid,
                target,
                message,
                priority,
            );
        });
        result
    }

    fn validate_current(backend: &dyn ResidentBackend, current: Option<CurrentResident<'_>>) {
        let Some(current) = current else {
            return;
        };
        let domain = backend.identity_domain();
        let supplied_parts = current
            .pid
            .local_parts(domain)
            .expect("a current resident pid must retain provenance for the exact resident VM");
        visit_process_by_key_owned(backend, current.key, |seated| {
            let seated =
                seated.expect("a current resident key must resolve in the exact resident backend");
            let seated_parts = seated
                .pid
                .local_parts(domain)
                .expect("a seated process must retain exact VM-local pid provenance");
            assert_eq!(
                supplied_parts, seated_parts,
                "a current resident pid and key must identify the same exact resident row"
            );
        });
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

    #[inline]
    fn read_process<R>(
        &self,
        pid: &Pid,
        read: impl for<'resident> FnOnce(Option<&'resident Process>) -> R,
    ) -> R {
        if let Some(current) = self.current.filter(|_| self.addresses_current(pid)) {
            visit_process_by_key_owned(self.backend, current.key, read)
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
        if let Some(current) = self.current.filter(|_| self.addresses_current(pid)) {
            visit_process_by_key_mut_owned(self.backend, current.key, write)
        } else {
            visit_process_mut_owned(self.backend, pid, write)
        }
    }

    /// Retire canceled native receive preparation while leaving its source unread.
    #[doc(hidden)]
    pub fn cancel_native_mailbox_receive(&mut self, pid: &Pid) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                if let Some(request) = process.resident_native_mailbox_detach_request() {
                    process.cancel_resident_native_mailbox_detach(request);
                }
                process.clear_selected_native_ref_scan();
            }
        });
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
            fitting_send: None,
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
            fitting_send: None,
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

    /// Reserve one exact current-process mailbox publication and mint its
    /// inert destination slots under the already-bound heap controller.
    ///
    /// The returned transaction exposes no word or slot. Its only fill
    /// terminal consumes a prepared GC installer for this same process.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns exact move-only publication owners without another allocation"
    )]
    pub fn prepare_exact_current_resident_message(
        &mut self,
        message: ResidentStagedMessage,
    ) -> Result<PreparedResidentInboxPublication, ResidentInboxPublicationPreparationError> {
        let pid = self
            .current_pid()
            .cloned()
            .expect("resident mailbox preparation requires one exact current process");
        let placeholder = self
            .current_heap
            .expect("resident mailbox preparation requires the exact current heap controller")
            .nil();
        self.write_process(&pid, |process| {
            process
                .expect("the exact current resident remains seated during mailbox preparation")
                .prepare_resident_message_publication(placeholder, message)
        })
    }

    /// Whether the exact current resident retains a delivered monitor `DOWN`.
    ///
    /// This reads only purpose-specific scalar metadata. It never opens the
    /// process term heap or exposes the resident message word.
    #[doc(hidden)]
    pub fn has_exact_current_delivered_monitor_down(&self, monitor_ref: &DreamRef) -> bool {
        let pid = self
            .current_pid()
            .expect("selected monitor-DOWN lookup requires one exact current process");
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.inbox.has_delivered_monitor_down(monitor_ref))
        })
    }

    /// Remove one delivered monitor `DOWN` from the exact current resident.
    ///
    /// The terminal is allocation-free and operates only on the inbox's
    /// private scalar DOWN identity. A wrong ref leaves every mailbox cursor,
    /// message count, and resident root count unchanged.
    #[doc(hidden)]
    pub fn remove_exact_current_delivered_monitor_down(&mut self, monitor_ref: &DreamRef) -> bool {
        let pid = self
            .current_pid()
            .cloned()
            .expect("selected monitor-DOWN removal requires one exact current process");
        self.write_process(&pid, |process| {
            process.is_some_and(|process| process.inbox.remove_delivered_monitor_down(monitor_ref))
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

    /// Seat one already reserved runtime mailbox as a taskless resident.
    ///
    /// The nonresident file-device bridge is the only host that mints its PID
    /// before its mailbox is seated, so the reservation arrives already
    /// armed and private and this call is what makes it resident. Answers
    /// `false`, consuming the reservation, when the supposedly fresh pid is
    /// already resident.
    ///
    /// The process record is built by the owner rather than the caller: the
    /// spawn defaults and identity domain it needs live in the owner's
    /// resident-independent half, and a caller that has neither half cannot
    /// reach them.
    pub fn publish_runtime_mailbox(&mut self, pid: &Pid, reservation: FreshPidReservation) -> bool {
        self.backend.publish_runtime_mailbox(pid, reservation)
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

    /// Whether the exact current selected receive cursor has an unread entry.
    ///
    /// The result is scalar and read-only. The mailbox payload, token, lane,
    /// and save position remain private to the resident owner; LoopRec is the
    /// sole operation that may install an exact candidate into a Task root.
    #[doc(hidden)]
    #[must_use]
    pub fn exact_current_has_unscanned_message(&self, pid: &Pid) -> bool {
        if !self.addresses_current(pid) {
            return false;
        }
        let current = self
            .current
            .expect("addresses_current qualifies the current resident");
        visit_process_by_key_owned(self.backend, current.key, |process| {
            process.is_some_and(|process| process.inbox.has_unscanned_message())
        })
    }

    /// Take a pending I/O reply slot after its monitor reports DOWN.
    pub fn take_io_reply_waiter(
        &mut self,
        pid: &Pid,
        monitor_ref: &DreamRef,
    ) -> Option<IoReplyCell> {
        self.write_process(pid, |process| {
            process?.take_io_reply_waiter_for_resident_down(monitor_ref)
        })
    }

    /// Settle the one-shot observer half of a DOWN signal.
    ///
    /// Returns `(priority, deactivate_alias)`.
    pub fn settle_monitor_down(&mut self, pid: &Pid, monitor_ref: &DreamRef) -> (bool, bool) {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return (false, false);
            };
            let rare = process.rare_mut();
            rare.monitors_out.remove(monitor_ref);
            let priority = rare.priority_monitors_out.remove(monitor_ref);
            let deactivate_alias = rare.alias_monitors_out.remove(monitor_ref).is_some();
            (priority, deactivate_alias)
        })
    }

    /// Install the exact current selected receive candidate into one already
    /// reserved interpreter root slot.
    ///
    /// This operation is current-resident only. It returns one opaque scalar
    /// candidate and exposes no mailbox word or trace label to the caller.
    #[doc(hidden)]
    pub fn install_exact_current_receive_candidate(
        &self,
        pid: &Pid,
        target: &mut ExecutionWord,
    ) -> Result<Option<crate::ResidentReceiveCandidate>, crate::ResidentReceiveCandidateRejection>
    {
        if !self.addresses_current(pid) {
            return Err(crate::ResidentReceiveCandidateRejection::Stale);
        }
        self.read_process(pid, |process| {
            process
                .ok_or(crate::ResidentReceiveCandidateRejection::Stale)?
                .inbox
                .install_current_resident_receive_candidate(target)
        })
    }

    /// Advance past one exact selected receive candidate without allocation.
    #[doc(hidden)]
    pub fn advance_exact_current_receive_candidate(
        &mut self,
        pid: &Pid,
        candidate: &crate::ResidentReceiveCandidate,
    ) -> Result<(), crate::ResidentReceiveCandidateRejection> {
        if !self.addresses_current(pid) {
            return Err(crate::ResidentReceiveCandidateRejection::Stale);
        }
        self.write_process(pid, |process| {
            process
                .ok_or(crate::ResidentReceiveCandidateRejection::Stale)?
                .inbox
                .advance_resident_receive_candidate(candidate)
        })
    }

    /// Remove the exact current tokenless candidate inside its original loan.
    ///
    /// Traced candidates and armed timers retain owning settlement. A refusal
    /// changes neither the candidate nor its process-local timeout bookkeeping.
    ///
    /// # Panics
    /// Panics if the canonical commit loses its prevalidated candidate despite
    /// the exclusive current-process loan.
    #[doc(hidden)]
    pub fn try_remove_tokenless_current_receive(
        &mut self,
        pid: &Pid,
        candidate: &crate::ResidentReceiveCandidate,
    ) -> bool {
        if !self.addresses_current(pid) {
            return false;
        }
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            if process.receive_timer.is_some() || process.has_selected_seq_trace_token() {
                return false;
            }
            let prepared =
                process
                    .inbox
                    .with_resident_receive_candidate_words(candidate, |_, live_trace| {
                        live_trace.is_none().then(|| {
                            PreparedResidentReceiveRemoval::tokenless(candidate.generation())
                        })
                    });
            let Ok(Some(prepared)) = prepared else {
                return false;
            };
            // The original candidate loan has ended; the sole process remains
            // exclusively borrowed through canonical removal and timer reset.
            commit_prepared_resident_receive_payload_from(process, prepared);
            let timer = process.take_armed_receive_timer();
            debug_assert!(timer.is_none());
            true
        })
    }

    /// Commit one trace-settled selected receive without allocation.
    #[doc(hidden)]
    pub fn commit_exact_current_receive_removal(
        &mut self,
        pid: &Pid,
        prepared: PreparedResidentReceiveRemoval,
    ) -> Option<DreamRef> {
        assert!(
            self.addresses_current(pid),
            "a selected receive commit remains bound to the exact current resident"
        );
        self.write_process(pid, |process| {
            let process = process.expect("the exact current resident remains installed");
            commit_prepared_resident_receive_removal_from(process, prepared)
        })
    }

    /// Commit one trace-settled selected BEAM-fiber receive without allocating.
    #[doc(hidden)]
    pub fn commit_exact_current_fiber_receive_removal(
        &mut self,
        pid: &Pid,
        prepared: PreparedResidentFiberReceiveRemoval,
    ) -> Option<DreamRef> {
        assert!(
            self.addresses_current(pid),
            "a selected fiber receive commit remains bound to the exact current resident"
        );
        self.write_process(pid, |process| {
            let process = process.expect("the exact current resident remains installed");
            commit_prepared_resident_fiber_receive_removal_from(process, prepared)
        })
    }

    /// Commit the exact selected mailbox-await terminal after its return,
    /// cleanup, and optional receive tracing have been prepared.
    ///
    /// This removes the nil placeholder, applies the retained sequential-trace
    /// token, clears the process holder, and returns only rootless cleanup
    /// identities. It performs no allocation.
    #[doc(hidden)]
    pub fn commit_exact_current_selected_mailbox_await(
        &mut self,
        pid: &Pid,
        generation: core::num::NonZeroU64,
    ) -> Option<crate::SelectedMailboxAwaitCleanup> {
        assert!(
            self.addresses_current(pid),
            "a selected mailbox-await commit remains bound to the exact resident"
        );
        self.write_process(pid, |process| {
            let process = process.expect("the exact mailbox-await resident remains installed");
            let (cleanup, token) = process
                .commit_selected_mailbox_await_terminal(generation)
                .expect("one selected mailbox terminal remains exact through commit");
            if let Some((token, live_token)) = token {
                commit_selected_mailbox_await_token(process, token, live_token, &cleanup.monitor);
            }
            Some(cleanup)
        })
    }

    /// Commit one selected inet mailbox forwarding removal without changing
    /// the old owner's unrelated receive timer.
    #[doc(hidden)]
    pub fn commit_exact_current_inet_control_forward(
        &mut self,
        pid: &Pid,
        prepared: PreparedResidentInetControlForward,
    ) {
        assert!(
            self.addresses_current(pid),
            "an inet mailbox commit remains bound to the exact current resident"
        );
        self.write_process(pid, |process| {
            let process = process.expect("the exact inet old owner remains installed");
            commit_prepared_resident_receive_payload_from(process, prepared.removal);
        });
    }

    /// Detach and remove one exact current native-resident mailbox message.
    ///
    /// The payload and optional live sequential-trace label become immutable
    /// owners before the inbox entry, save pointers, root accounting, or
    /// receiver token changes. A detach rejection leaves all of those source
    /// fields unchanged. The resident label moves directly from the removed
    /// entry into the receiver's active token; only an owned copy paired with
    /// rootless scalar metadata can cross this call.
    #[doc(hidden)]
    pub fn take_native_mailbox_message_owned(
        &mut self,
        pid: &Pid,
    ) -> Result<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
        ResidentNativeMailboxTakeFailure,
    > {
        self.take_native_mailbox_message_with_selection(
            pid,
            NativeMailboxTakeMode::Any,
            NativeMailboxOutput::Message(None),
        )
    }

    /// Detach one service message with its original-parent classification.
    /// Suspended services select only system envelopes and that exact exit.
    #[doc(hidden)]
    pub fn take_native_service_message_owned(
        &mut self,
        pid: &Pid,
        suspended: bool,
    ) -> Result<
        Option<(
            OwnedTerm,
            Option<crate::OwnedSeqTraceToken>,
            ResidentNativeMessageKind,
        )>,
        ResidentNativeMailboxTakeFailure,
    > {
        let mut kind = ResidentNativeMessageKind::Message;
        let mode = if suspended {
            NativeMailboxTakeMode::System
        } else {
            NativeMailboxTakeMode::Service
        };
        self.take_native_mailbox_message_with_selection(
            pid,
            mode,
            NativeMailboxOutput::Message(Some(&mut kind)),
        )
        .map(|message| message.map(|(message, token)| (message, token, kind)))
    }

    /// Detach the original native dictionary without withdrawing inbox mail.
    #[doc(hidden)]
    pub fn take_native_sys_metadata_owned(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<ResidentNativeSysMetadata>, ResidentNativeMailboxTakeFailure> {
        let mut metadata = None;
        self.take_native_mailbox_message_with_selection(
            pid,
            NativeMailboxTakeMode::Metadata,
            NativeMailboxOutput::Metadata(&mut metadata),
        )?;
        Ok(metadata)
    }

    fn take_native_mailbox_message_with_selection(
        &mut self,
        pid: &Pid,
        purpose: NativeMailboxTakeMode<'static>,
        output: NativeMailboxOutput<'_>,
    ) -> Result<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
        ResidentNativeMailboxTakeFailure,
    > {
        let Some(_current) = self.current.filter(|_| self.addresses_current(pid)) else {
            return Ok(None);
        };
        let Some(heap) = self.current_heap else {
            return Ok(None);
        };
        self.backend.take_native_mailbox_message_owned(
            pid,
            ResidentNativeMailboxTermScope {
                heap,
                purpose,
                output,
            },
        )
    }

    /// Advance a resident's selective-receive save position.
    pub fn advance_receive_save(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.inbox.advance_save();
            true
        })
    }

    /// Reset a resident's selective-receive cursor to the inbox head.
    pub fn reset_receive_save(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.inbox.reset_save();
            true
        })
    }

    /// Whether a resident already owns a receive-after timer.
    #[must_use]
    pub fn receive_timer_armed(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.receive_timer.is_some())
        })
    }

    /// Whether one resident owns unfinished deferred message builders.
    #[must_use]
    pub fn has_deferred_message_builders(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(Process::has_deferred_message_builders)
        })
    }

    /// Whether one resident has an exit whose observation interrupts an await.
    #[must_use]
    pub fn has_pending_observable_exit(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(Process::has_pending_observable_exit)
        })
    }

    /// Apply one exact receive-after expiry and publish its wake obligation.
    pub fn fire_receive_timeout(&mut self, pid: &Pid, timer_ref: &DreamRef) -> bool {
        let wake = self.write_process(pid, |process| {
            let process = process?;
            if process.receive_timer.as_ref() != Some(timer_ref) {
                return None;
            }
            process.receive_timer = None;
            process.receive_timed_out = process.receive_timeout_ip.take();
            if process.wake_eligible() {
                process.status = ProcessStatus::Runnable;
            }
            Some(process.pid.clone())
        });
        let Some(wake) = wake else {
            return false;
        };

        drop(wake);
        true
    }

    /// Republish one exact native-fiber trap after its deadline expires.
    pub fn fire_fiber_wake(&mut self, pid: &Pid, timer_ref: &DreamRef) -> bool {
        let accepted = self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            if process.fiber_wake_timer() != Some(timer_ref) {
                return false;
            }
            process.take_fiber_wake_timer();
            process.flags.is_fiber && process.pending_trap.is_some()
        });
        accepted && self.backend.publish_pending_trap(pid)
    }

    /// Register a one-shot I/O reply completion slot on a process.
    pub fn register_io_reply_waiter(
        &mut self,
        pid: &Pid,
        reply_ref: DreamRef,
        slot: IoReplyCell,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().io_reply_waiters.insert(reply_ref, slot);
            true
        })
    }

    /// Cancel an exact receive timer reference.
    pub fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        self.backend.cancel_receive_timer_ref(timer_ref);
    }

    /// Record one selective-receive scan when observability is enabled.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_selective_receive_scan(&mut self, found: bool) {
        self.backend.record_selective_receive_scan(found);
    }

    /// Record one selective-receive removal when observability is enabled.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_selective_receive_removal(&mut self) {
        self.backend.record_selective_receive_removal();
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

    /// Replace the mailbox storage policy and return whether it was off-heap.
    pub fn set_message_queue_data_off_heap(&mut self, pid: &Pid, value: bool) -> Option<bool> {
        self.write_process(pid, |process| {
            Some(std::mem::replace(
                &mut process?.flags.message_queue_data_off_heap,
                value,
            ))
        })
    }

    /// Whether the target is resident on this scheduler home.
    #[must_use]
    pub fn target_is_home_local(&self, target: &Pid) -> bool {
        self.backend.target_is_home_local(target)
    }

    /// Restore a deferred-message signal to its original arrival slot.
    pub fn restore_deferred_message_signal(&mut self, pid: &Pid, index: usize, id: u64) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process
                    .inbox
                    .restore_signal_in_place(index, Signal::DeferredMessage { id });
            }
        });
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
