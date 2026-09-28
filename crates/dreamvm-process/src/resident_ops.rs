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
//! The migration-selected mailbox and signal preparation methods below are
//! the only process-layer resident publication precursors. Operations which
//! still accept or return `Term`, `OffHeapTerm`, or `MsgToken` exist only in
//! the unselected implementation. Selected upper layers must join the exact
//! process term scope and complete root inventory around the purpose-specific
//! prepare, install, and publish sequence instead of entering through a
//! compatibility callback.
//! The unselected `Term` bridge remains an explicit paired scheduler conversion boundary
//! until that producer and consumer move together.

#[cfg(feature = "term-heap-kernel-migration")]
use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;

use std::sync::Arc;

use dreamvm_bif_traits::{ExportLookup, TraceCodeBarrier, TraceMatchSpecValidator};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_mailbox::SweepAction;
use dreamvm_resources::cross_sched::CrossSchedSignal;
use dreamvm_term::{
    AtomIndex, OffHeapTerm, Pid, Port as DreamPort, Ref as DreamRef, Term, VmIdentityDomain,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    ExecutionWord, OwnedBitstringBytes, OwnedTerm, OwnedTermCohort,
    RegionSetFragmentDetachRejection, RegionSetTermProjectionRejection, RegionSetTermRef,
    RegionSetTermRefRejection, RegionSetWritableAppendMode, RegionSetWritableTailFinishRejection,
    SchedulerTermLease,
};

use crate::ProcessHeapObservation;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::inbox::{
    PreparedResidentInboxPublication, PreparedResidentSignalPublication, ResidentInboxMsgToken,
    ResidentInboxPublicationPreparationError, ResidentMailboxAwaitCandidate,
    ResidentMessageTokenIntent, ResidentOwnedSendPayload, ResidentReceiveCandidate,
    ResidentSeqTraceMetadata, ResidentSignalPublicationPreparationError,
    ResidentSignalPublicationRecipe, ResidentStagedMessage, ResidentStagedSeqTrace,
};
use crate::{
    AliasMonitorMode, DistMonitorTarget, DistSpawnCleanupState, DistSpawnReplyState,
    GcInfoSnapshot, IntrospectReplyCell, IoReplyCell, MonitorNodesOpts, MonitorRef, NameRegError,
    OutgoingMonitorTarget, PendingDistDemonitor, PendingDistExit, PendingDistLink,
    PendingDistMonitor, PendingDistRelationshipNoproc, PendingDistSpawnRequest, PendingDistUnlink,
    PortMonitorOut, Process, ProcessPriority, ProcessStatus, RegName, Signal, SignalDispatch,
    SpawnOpts,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::{
    ExitDelivery, ExitReason, FastSend, MailboxAwaitResolution, MailboxAwaitState, MsgToken,
    PreparedNifSend, SendError, SeqTraceToken, SpawnIntent, SpawnLimitError,
};
use crate::{FreshPidReservation, LocalPidKey, ProcessTable};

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
pub type TraceMatchSpecValidatorCallback<C> = fn(&C) -> Option<TraceMatchSpecValidator>;
#[doc(hidden)]
pub type TraceCodeBarrierCallback<C> = fn(&C) -> Option<TraceCodeBarrier>;
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type NativeSpawnerCallback<C> =
    for<'context> fn(&'context C) -> Option<&'context Arc<dyn dreamvm_bif_traits::NativeSpawner>>;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub type TakeNativeMailboxMessageOwned<C> = for<'heap> fn(
    &mut C,
    &Pid,
    ResidentNativeMailboxTermScope<'heap>,
) -> Result<
    Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
    ResidentNativeMailboxTakeFailure,
>;

/// Result of preparing and committing the next selected introspection signal.
///
/// The backend performs both pending-holder reservations while the boxed
/// signal remains installed. `Accepted` therefore means the later take and
/// pending push were allocation-free and the interpreter must stop at the
/// request's exact service boundary.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedIntrospectSignalAdmission {
    /// The next drainable signal has another semantic purpose.
    NotFront,
    /// The request moved exactly once into its published pending holder.
    Accepted,
    /// A fallible reservation rejected before the boxed source moved.
    Retry,
    /// Lifecycle exit already dominates and retains the request for cleanup.
    Exiting,
}

/// Result of admitting one selected purge CPC while its signal remains boxed.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedInternalSystemTaskAdmission {
    /// The next drainable signal has another purpose.
    NotFront,
    /// The request moved allocation-free into its target-owned holder.
    Accepted,
    /// Holder reservation rejected while the exact signal remained installed.
    Retry,
    /// Target exit already dominates the request.
    Exiting,
}

macro_rules! declare_resident_semantic_callbacks {
    (
        shared { $($(#[$shared_meta:meta])* fn $shared:ident($($shared_arg:ident: $shared_ty:ty),*) -> $shared_ret:ty;)* }
        mutable { $($(#[$mutable_meta:meta])* fn $mutable:ident($($mutable_arg:ident: $mutable_ty:ty),*) -> $mutable_ret:ty;)* }
    ) => {
        /// Typed semantic callbacks supplied by a resident-store owner.
        #[doc(hidden)]
        pub struct ResidentSemanticCallbacks<C> {
            $($(#[$shared_meta])* pub $shared: fn(&C $(, $shared_ty)*) -> $shared_ret,)*
            $($(#[$mutable_meta])* pub $mutable: fn(&mut C $(, $mutable_ty)*) -> $mutable_ret,)*
        }

        #[cfg(test)]
        impl ResidentSemanticCallbacks<ProcessTable> {
            fn for_process_table_test() -> Self {
                Self {
                    $($(#[$shared_meta])* $shared: <ProcessTable as ResidentSemanticBackend>::$shared,)*
                    $($(#[$mutable_meta])* $mutable: <ProcessTable as ResidentSemanticBackend>::$mutable,)*
                }
            }
        }

        trait ResidentSemanticBackend {
            $($(#[$shared_meta])* fn $shared(&self, $($shared_arg: $shared_ty),*) -> $shared_ret;)*
            $($(#[$mutable_meta])* fn $mutable(&mut self, $($mutable_arg: $mutable_ty),*) -> $mutable_ret;)*
        }

        impl<C> ResidentSemanticBackend for CallbackBackend<'_, '_, C> {
            $(
                $(#[$shared_meta])*
                fn $shared(&self, $($shared_arg: $shared_ty),*) -> $shared_ret {
                    (self.callbacks.semantics.$shared)(self.context $(, $shared_arg)*)
                }
            )*
            $(
                $(#[$mutable_meta])*
                fn $mutable(&mut self, $($mutable_arg: $mutable_ty),*) -> $mutable_ret {
                    (self.callbacks.semantics.$mutable)(self.context $(, $mutable_arg)*)
                }
            )*
        }
    };
}

declare_resident_semantic_callbacks! {
    shared {
        fn is_alive(pid: &Pid) -> bool;
        fn is_alive_observed(pid: &Pid) -> bool;
        fn registered_name(pid: &Pid) -> Option<erly_symbols::Atom>;
        fn whereis_name(name: &AtomIndex) -> Option<RegName>;
        fn name_of_pid(pid: &Pid) -> Option<AtomIndex>;
        fn registered_names() -> Vec<AtomIndex>;
        fn resolve_alias(alias: &DreamRef) -> Option<Pid>;
        fn is_priority_alias(alias: &DreamRef) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn stage_prepared_nif_send_trace(
            prepared: &PreparedNifSend,
            tracer: &Pid,
            event: &Term
        ) -> bool;
        fn record_dist_spawn_cleanup(
            requester: Pid,
            request_ref: DreamRef,
            state: DistSpawnCleanupState
        ) -> bool;
        fn inbox_directory_installed() -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn route_cross_sched(signal: CrossSchedSignal) -> bool;
        fn resident_pids() -> Vec<Pid>;
        fn resident_count() -> usize;
        fn process_limit() -> u32;
        fn process_snapshots() -> Vec<crate::ProcessSnapshot>;
        fn process_summary(pid: &Pid) -> Option<dreamvm_bif_traits::ProcessSummary>;
        fn memory_stats() -> dreamvm_bif_traits::MemoryStats;
        fn pid_directory_handle() -> Arc<crate::PidDirectory>;
        fn live_set_handle() -> crate::SharedLiveSet;
        fn spawn_defaults() -> crate::SpawnDefaults;
        fn process_heap_observation(pid: &Pid) -> Option<ProcessHeapObservation>;
        fn set_default_fullsweep_after(value: u32) -> u32;
        fn set_default_min_heap_size(value: usize) -> usize;
        fn set_default_min_bin_vheap_size(value: usize) -> usize;
        fn set_default_backtrace_depth(value: usize) -> usize;
        fn set_default_max_heap(
            size: usize,
            kill: bool,
            error_logger: bool,
            include_shared_binaries: bool
        ) -> (usize, bool, bool, bool);
        fn target_is_home_local(target: &Pid) -> bool;
        fn timer_is_sibling_owned(arming_home: usize) -> bool;
        fn route_control_to_home(home: usize, signal: CrossSchedSignal) -> bool;
        fn has_due_timer() -> bool;
        fn has_pending_trap_candidates() -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn has_pending_wakeups() -> bool;
        #[cfg(feature = "term-heap-kernel-migration")]
        fn has_pending_resident_actions() -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn route_or_deliver_introspect_reply(
            requester: &Pid,
            request_ref: &DreamRef,
            result: Term,
            reply: &dreamvm_resources::cross_sched::IntrospectReply
        ) -> ();
    }
    mutable {
        #[cfg(feature = "term-heap-kernel-migration")]
        fn with_term_domain_lease(
            visit: &mut dyn for<'lease> FnMut(&'lease SchedulerTermLease)
        ) -> ();
        fn register_name(name: AtomIndex, pid: Pid) -> Result<(), NameRegError>;
        fn set_process_fullsweep_after(pid: &Pid, value: u32) -> Option<u32>;
        fn set_process_min_bin_vheap_size(pid: &Pid, value: usize, vm_floor: usize) -> Option<usize>;
        fn register_port(name: AtomIndex, port: DreamPort) -> Result<(), NameRegError>;
        fn unregister_name(name: &AtomIndex) -> bool;
        fn insert_alias(alias: DreamRef, owner: Pid) -> bool;
        fn insert_priority_alias(alias: DreamRef, owner: Pid) -> bool;
        fn remove_alias(alias: &DreamRef) -> Option<Pid>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn deliver_send(
            caller: &Pid,
            to: &Term,
            msg: &Term,
            wake_target_on_success: bool
        ) -> Result<Option<Pid>, SendError>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn deliver_send_prio(
            caller: &Pid,
            to: &Term,
            msg: &Term,
            wake_target_on_success: bool,
            priority: bool
        ) -> Result<Option<Pid>, SendError>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn send(target: &Pid, msg: Term) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn deliver_routed(target: &Pid, msg: Term) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn deliver_external(target: &Pid, msg: Term) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn deliver_exit_reset(target: &Pid, msg: Term) -> Option<Pid>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn try_deliver_local_pid_user_fast(caller: &Pid, target: &Pid, msg: &Term) -> FastSend;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn prepare_nif_send(caller: &Pid, target: &Pid) -> Option<PreparedNifSend>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn prepare_nif_callback_send(target: &Pid) -> Option<PreparedNifSend>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn commit_nif_send(prepared: PreparedNifSend, msg: &Term) -> ();
        fn publish_runtime_mailbox(pid: &Pid, reservation: FreshPidReservation) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn try_spawn_beam_from(
            parent: &Pid,
            opts: SpawnOpts,
            intent: SpawnIntent
        ) -> Result<Pid, SpawnLimitError>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn try_spawn_beam_link(
            parent: &Pid,
            opts: SpawnOpts,
            intent: SpawnIntent
        ) -> Result<Option<Pid>, SpawnLimitError>;
        fn link(left: &Pid, right: &Pid) -> bool;
        fn unlink(left: &Pid, right: &Pid) -> bool;
        fn mark_link_priority(linker: &Pid, peer: &Pid) -> ();
        fn monitor(
            observer: &Pid,
            target: &Pid,
            monitor_ref: DreamRef,
            registered_name: Option<AtomIndex>
        ) -> Option<MonitorRef>;
        fn mark_monitor_priority(observer: &Pid, monitor_ref: &DreamRef) -> ();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn demonitor(
            observer: &Pid,
            target: &Pid,
            monitor_ref: &MonitorRef,
            flush: bool
        ) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn demonitor_without_pid(
            observer: &Pid,
            monitor_ref: &MonitorRef,
            flush: bool
        ) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn flush_down(observer: &Pid, monitor_ref: &DreamRef) -> ();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn deliver_immediate_named_down(
            observer: &Pid,
            monitor_ref: &DreamRef,
            name: &AtomIndex,
            reason: &str
        ) -> ();
        fn suspend_target(suspender: &Pid, target: &Pid) -> u32;
        fn resume_target(suspender: &Pid, target: &Pid) -> Option<u32>;
        fn record_dist_spawn_reply_state(
            requester: &Pid,
            request_ref: DreamRef,
            state: DistSpawnReplyState
        ) -> bool;
        fn take_dist_spawn_reply_state(
            requester: &Pid,
            request_ref: &DreamRef
        ) -> Option<DistSpawnReplyState>;
        fn queue_dist_spawn_request(request: PendingDistSpawnRequest) -> ();
        fn cancel_queued_dist_spawn_request(requester: &Pid, request_ref: &DreamRef) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn clear_all_seq_trace_tokens() -> ();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn ingest(pid: &Pid) -> ();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn seal_ingress_and_ingest(pid: &Pid) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn ingest_and_has_signals(pid: &Pid, current_key: Option<&LocalPidKey>) -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn sweep_self_mailbox(
            pid: &Pid,
            decide: &mut dyn FnMut(&Term) -> SweepAction<Pid>
        ) -> (usize, usize);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn push_pending_introspect(pid: &Pid, request: crate::PendingIntrospect) -> bool;
        #[cfg(feature = "term-heap-kernel-migration")]
        fn admit_next_selected_introspect(
            pid: &Pid
        ) -> SelectedIntrospectSignalAdmission;
        fn publish_pending_trap(pid: &Pid) -> bool;
        #[cfg(feature = "term-heap-kernel-migration")]
        fn publish_process_liveness_reply(
            reply: crate::PreparedResidentSignalDelivery,
            alive: bool
        ) -> std::thread::Result<bool>;
        #[cfg(feature = "term-heap-kernel-migration")]
        fn request_internal_system_code_check(
            requester: &Pid,
            target: &Pid,
            module: AtomIndex
        ) -> Result<dreamvm_resources::ProcessLivenessWait, ()>;
        #[cfg(feature = "term-heap-kernel-migration")]
        fn publish_hard_purge_kills(residents: &[Pid]) -> Result<bool, ()>;
        fn insert_monitor_tag(monitor_ref: DreamRef, tag: OffHeapTerm) -> ();
        fn take_monitor_tag(monitor_ref: &DreamRef) -> Option<OffHeapTerm>;
        fn take_monitor_tag_of(
            observer: &Pid,
            monitor_ref: &DreamRef
        ) -> Option<OffHeapTerm>;
        fn remove_monitor_tag(monitor_ref: &DreamRef) -> ();
        fn subscribe_signal(pid: Pid, signal: &str) -> ();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn arm_native_timer(
            destination: &Term,
            delay_ms: u64,
            message: Term,
            wrapped: bool
        ) -> Result<DreamRef, SendError>;
        fn access_native_timer(timer_ref: &DreamRef, cancel: bool) -> Option<u64>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn deliver_port_badsig(port: &DreamPort, owner: &Pid, sender: &Pid) -> ();
        fn cancel_receive_timer_ref(timer_ref: &DreamRef) -> ();
        fn prepare_receive_trace(target: &Pid) -> Option<PreparedReceiveTrace>;
        fn take_pending_self_gc() -> bool;
        fn take_pending_self_system_task() -> bool;
        fn take_pending_self_signal_drain() -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn take_pending_wakeups() -> Vec<Pid>;
        fn clear_slot_entry_one_shots() -> ();
        fn arm_pending_self_gc() -> ();
        fn arm_pending_self_system_task() -> ();
        fn arm_pending_self_signal_drain() -> ();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn queue_wakeups(wakeups: &mut dyn Iterator<Item = Pid>) -> ();
        fn queue_dist_monitor(pending: PendingDistMonitor) -> ();
        fn queue_dist_demonitor(pending: PendingDistDemonitor) -> ();
        fn queue_dist_link(pending: PendingDistLink) -> ();
        fn queue_dist_unlink(pending: PendingDistUnlink) -> ();
        fn queue_dist_exit(pending: PendingDistExit) -> ();
        fn queue_dist_relationship_noproc(pending: PendingDistRelationshipNoproc) -> ();
        fn access_local_timer(timer_ref: &DreamRef, now: u64, cancel: bool) -> Option<u64>;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn start_timer(
            now: u64,
            delay: u64,
            destination: OffHeapTerm,
            message: OffHeapTerm,
            delivery: dreamvm_timer::DeliveryKind
        ) -> DreamRef;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn start_timer_abs(
            deadline: u64,
            destination: OffHeapTerm,
            message: OffHeapTerm,
            delivery: dreamvm_timer::DeliveryKind
        ) -> DreamRef;
    }
}

/// Stack-borrowed callbacks which implement one resident-operation scope.
///
/// This table carries semantic operations only. It has no backend tag, raw
/// resident pointer, heap allocation, or lifetime erasure. The higher-ranked
/// visitors prevent a borrowed [`Process`] from escaping the callback that
/// receives it.
#[doc(hidden)]
pub struct ResidentCallbacks<C> {
    visit_process: VisitProcess<C>,
    visit_process_mut: VisitProcessMut<C>,
    visit_process_by_key: VisitProcessByKey<C>,
    visit_process_by_key_mut: VisitProcessByKeyMut<C>,
    identity_domain: IdentityDomain<C>,
    atom_table: AtomTable<C>,
    atom_table_handle: fn(&C) -> Arc<dreamvm_atom_table::AtomTable>,
    export_lookup: ExportLookupCallback<C>,
    trace_match_spec_validator: TraceMatchSpecValidatorCallback<C>,
    trace_code_barrier: TraceCodeBarrierCallback<C>,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    native_spawner: NativeSpawnerCallback<C>,
    #[cfg(feature = "term-heap-kernel-migration")]
    take_native_mailbox_message_owned: Option<TakeNativeMailboxMessageOwned<C>>,
    #[cfg(feature = "test-observability")]
    record_selective_receive_scan: fn(&mut C, bool),
    #[cfg(feature = "test-observability")]
    record_selective_receive_removal: fn(&mut C),
    /// Semantic operations which cannot be expressed as one resident visit.
    pub semantics: ResidentSemanticCallbacks<C>,
}

impl<C> ResidentCallbacks<C> {
    /// Assemble the primitive resident callbacks for one scoped backend.
    #[doc(hidden)]
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        visit_process: VisitProcess<C>,
        visit_process_mut: VisitProcessMut<C>,
        visit_process_by_key: VisitProcessByKey<C>,
        visit_process_by_key_mut: VisitProcessByKeyMut<C>,
        identity_domain: IdentityDomain<C>,
        atom_table: AtomTable<C>,
        atom_table_handle: fn(&C) -> Arc<dreamvm_atom_table::AtomTable>,
        export_lookup: ExportLookupCallback<C>,
        trace_match_spec_validator: TraceMatchSpecValidatorCallback<C>,
        trace_code_barrier: TraceCodeBarrierCallback<C>,
        #[cfg(not(feature = "term-heap-kernel-migration"))] native_spawner: NativeSpawnerCallback<
            C,
        >,
        semantics: ResidentSemanticCallbacks<C>,
    ) -> Self {
        Self {
            visit_process,
            visit_process_mut,
            visit_process_by_key,
            visit_process_by_key_mut,
            identity_domain,
            atom_table,
            atom_table_handle,
            export_lookup,
            trace_match_spec_validator,
            trace_code_barrier,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            native_spawner,
            #[cfg(feature = "term-heap-kernel-migration")]
            take_native_mailbox_message_owned: None,
            #[cfg(feature = "test-observability")]
            record_selective_receive_scan: |_, _| {},
            #[cfg(feature = "test-observability")]
            record_selective_receive_removal: |_| {},
            semantics,
        }
    }

    /// Install the sole selected current-resident native mailbox terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[must_use]
    pub const fn with_native_mailbox_take(
        mut self,
        take: TakeNativeMailboxMessageOwned<C>,
    ) -> Self {
        self.take_native_mailbox_message_owned = Some(take);
        self
    }

    /// Install the selective-receive observation callbacks for this backend.
    ///
    /// The observation fields exist only when `dreamvm-process` itself is
    /// built with `test-observability`, and a scheduler may be built without
    /// it while a sibling dependency turns it on. Supplying them through a
    /// separate step rather than through [`Self::new`] keeps this
    /// constructor's shape independent of any consumer's feature set; a
    /// backend that does not install them simply records nothing.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    #[must_use]
    pub const fn observing_selective_receive(
        mut self,
        record_selective_receive_scan: fn(&mut C, bool),
        record_selective_receive_removal: fn(&mut C),
    ) -> Self {
        self.record_selective_receive_scan = record_selective_receive_scan;
        self.record_selective_receive_removal = record_selective_receive_removal;
        self
    }
}

trait ResidentBackend: ResidentSemanticBackend {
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

    fn trace_match_spec_validator(&self) -> Option<TraceMatchSpecValidator>;

    fn trace_code_barrier(&self) -> Option<TraceCodeBarrier>;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn native_spawner(&self) -> Option<&Arc<dyn dreamvm_bif_traits::NativeSpawner>>;

    #[cfg(feature = "term-heap-kernel-migration")]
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

struct CallbackBackend<'context, 'callbacks, C> {
    context: &'context mut C,
    callbacks: &'callbacks ResidentCallbacks<C>,
}

/// One caller-held callback backend, for a consumer that needs a
/// [`ResidentOps`] VALUE rather than a lexically scoped one.
///
/// [`ResidentOps::with_callbacks`] lends the facade for the duration of one
/// call, which is exactly what a boundary consumer wants: nothing outlives the
/// operation. A SCHEDULER SLICE cannot use it. The interpreter's
/// `ProcessBifCtx` holds its `ResidentOps` by value and is built once per slot
/// from a struct literal with dozens of other fields, so the backend has to
/// live on the slot's own stack and outlive the facade built from it.
///
/// The alternative is to make that field a `&mut ResidentOps`, which ripples
/// through every BIF in `dreamvm-interp`. Holding the backend is the smaller
/// change, and it keeps the facade's own guarantees intact: the backend is
/// still opaque, still exposes no resident storage, and still cannot outlive
/// the context it borrows.
#[doc(hidden)]
pub struct ResidentCallbackBackend<'context, 'callbacks, C> {
    inner: CallbackBackend<'context, 'callbacks, C>,
}

impl<'context, 'callbacks, C> ResidentCallbackBackend<'context, 'callbacks, C> {
    /// Hold one context and its callback table for as long as the caller needs
    /// a facade over them.
    #[doc(hidden)]
    #[must_use]
    pub fn new(context: &'context mut C, callbacks: &'callbacks ResidentCallbacks<C>) -> Self {
        Self {
            inner: CallbackBackend { context, callbacks },
        }
    }
}

impl<C> ResidentBackend for CallbackBackend<'_, '_, C> {
    fn visit_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        (self.callbacks.visit_process)(self.context, pid, visit);
    }

    fn visit_process_mut(
        &mut self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        (self.callbacks.visit_process_mut)(self.context, pid, visit);
    }

    fn visit_process_by_key(
        &self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        (self.callbacks.visit_process_by_key)(self.context, key, visit);
    }

    fn visit_process_by_key_mut(
        &mut self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        (self.callbacks.visit_process_by_key_mut)(self.context, key, visit);
    }

    fn identity_domain(&self) -> &VmIdentityDomain {
        (self.callbacks.identity_domain)(self.context)
    }

    fn atom_table(&self) -> &dreamvm_atom_table::AtomTable {
        (self.callbacks.atom_table)(self.context)
    }

    fn atom_table_handle(&self) -> Arc<dreamvm_atom_table::AtomTable> {
        (self.callbacks.atom_table_handle)(self.context)
    }

    fn export_lookup(&self) -> Option<&Arc<dyn ExportLookup>> {
        (self.callbacks.export_lookup)(self.context)
    }

    fn trace_match_spec_validator(&self) -> Option<TraceMatchSpecValidator> {
        (self.callbacks.trace_match_spec_validator)(self.context)
    }

    fn trace_code_barrier(&self) -> Option<TraceCodeBarrier> {
        (self.callbacks.trace_code_barrier)(self.context)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn native_spawner(&self) -> Option<&Arc<dyn dreamvm_bif_traits::NativeSpawner>> {
        (self.callbacks.native_spawner)(self.context)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn take_native_mailbox_message_owned(
        &mut self,
        pid: &Pid,
        heap: ResidentNativeMailboxTermScope<'_>,
    ) -> Result<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
        ResidentNativeMailboxTakeFailure,
    > {
        let Some(take) = self.callbacks.take_native_mailbox_message_owned else {
            return Ok(None);
        };
        take(self.context, pid, heap)
    }

    #[cfg(feature = "test-observability")]
    fn record_selective_receive_scan(&mut self, found: bool) {
        (self.callbacks.record_selective_receive_scan)(self.context, found);
    }

    #[cfg(feature = "test-observability")]
    fn record_selective_receive_removal(&mut self) {
        (self.callbacks.record_selective_receive_removal)(self.context);
    }
}

fn visit_process_owned<R>(
    backend: &dyn ResidentBackend,
    pid: &Pid,
    read: impl for<'resident> FnOnce(Option<&'resident Process>) -> R,
) -> R {
    let mut read = Some(read);
    let mut output = None;
    backend.visit_process(pid, &mut |process| {
        output = Some(read
            .take()
            .expect("a resident backend must invoke its visitor once")(
            process
        ));
    });
    output.expect("a resident backend must invoke its visitor once")
}

fn visit_process_mut_owned<R>(
    backend: &mut dyn ResidentBackend,
    pid: &Pid,
    write: impl for<'resident> FnOnce(Option<&'resident mut Process>) -> R,
) -> R {
    let mut write = Some(write);
    let mut output = None;
    backend.visit_process_mut(pid, &mut |process| {
        output = Some(write
            .take()
            .expect("a resident backend must invoke its visitor once")(
            process
        ));
    });
    output.expect("a resident backend must invoke its visitor once")
}

fn visit_process_by_key_owned<R>(
    backend: &dyn ResidentBackend,
    key: &LocalPidKey,
    read: impl for<'resident> FnOnce(Option<&'resident Process>) -> R,
) -> R {
    let mut read = Some(read);
    let mut output = None;
    backend.visit_process_by_key(key, &mut |process| {
        output = Some(read
            .take()
            .expect("a resident backend must invoke its visitor once")(
            process
        ));
    });
    output.expect("a resident backend must invoke its visitor once")
}

fn visit_process_by_key_mut_owned<R>(
    backend: &mut dyn ResidentBackend,
    key: &LocalPidKey,
    write: impl for<'resident> FnOnce(Option<&'resident mut Process>) -> R,
) -> R {
    let mut write = Some(write);
    let mut output = None;
    backend.visit_process_by_key_mut(key, &mut |process| {
        output = Some(write
            .take()
            .expect("a resident backend must invoke its visitor once")(
            process
        ));
    });
    output.expect("a resident backend must invoke its visitor once")
}

impl ResidentBackend for ProcessTable {
    fn visit_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        visit(ProcessTable::get(self, pid));
    }

    fn visit_process_mut(
        &mut self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        visit(ProcessTable::get_mut(self, pid));
    }

    fn visit_process_by_key(
        &self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        visit(ProcessTable::get_by_local_key(self, key));
    }

    fn visit_process_by_key_mut(
        &mut self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        visit(ProcessTable::get_mut_by_local_key(self, key));
    }

    fn identity_domain(&self) -> &VmIdentityDomain {
        ProcessTable::identity_domain(self)
    }

    fn atom_table(&self) -> &dreamvm_atom_table::AtomTable {
        ProcessTable::atom_table(self)
    }

    fn atom_table_handle(&self) -> Arc<dreamvm_atom_table::AtomTable> {
        ProcessTable::arc_atom_table(self)
    }

    fn export_lookup(&self) -> Option<&Arc<dyn ExportLookup>> {
        ProcessTable::export_lookup(self)
    }

    fn trace_match_spec_validator(&self) -> Option<TraceMatchSpecValidator> {
        crate::ProcessState::trace_match_spec_validator(self)
    }

    fn trace_code_barrier(&self) -> Option<TraceCodeBarrier> {
        crate::ProcessState::trace_code_barrier(self)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn native_spawner(&self) -> Option<&Arc<dyn dreamvm_bif_traits::NativeSpawner>> {
        ProcessTable::native_spawner(self)
    }

    #[cfg(feature = "test-observability")]
    fn record_selective_receive_scan(&mut self, found: bool) {
        ProcessTable::record_selective_receive_scan(self, found);
    }

    #[cfg(feature = "test-observability")]
    fn record_selective_receive_removal(&mut self) {
        ProcessTable::record_selective_receive_removal(self);
    }
}

impl ResidentSemanticBackend for ProcessTable {
    #[cfg(feature = "term-heap-kernel-migration")]
    fn with_term_domain_lease(
        &mut self,
        visit: &mut dyn for<'lease> FnMut(&'lease SchedulerTermLease),
    ) {
        visit(self.term_domain_lease());
    }

    fn is_alive(&self, pid: &Pid) -> bool {
        ProcessTable::is_alive(self, pid)
    }

    fn is_alive_observed(&self, pid: &Pid) -> bool {
        ProcessTable::is_alive_observed(self, pid)
    }

    fn registered_name(&self, pid: &Pid) -> Option<erly_symbols::Atom> {
        ProcessTable::registered_name(self, pid)
    }

    fn whereis_name(&self, name: &AtomIndex) -> Option<RegName> {
        ProcessTable::whereis_name(self, name)
    }

    fn name_of_pid(&self, pid: &Pid) -> Option<AtomIndex> {
        ProcessTable::name_of_pid(self, pid)
    }

    fn registered_names(&self) -> Vec<AtomIndex> {
        ProcessTable::registered_names(self)
    }

    fn resolve_alias(&self, alias: &DreamRef) -> Option<Pid> {
        ProcessTable::resolve_alias(self, alias)
    }

    fn is_priority_alias(&self, alias: &DreamRef) -> bool {
        // Naming `ProcessTable` here would resolve to THIS method: the inherent
        // duplicate is gone, so the qualified path finds the trait impl and
        // recurses forever. The state half owns the single body.
        crate::ProcessState::is_priority_alias(self, alias)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn stage_prepared_nif_send_trace(
        &self,
        prepared: &PreparedNifSend,
        tracer: &Pid,
        event: &Term,
    ) -> bool {
        ProcessTable::stage_prepared_nif_send_trace(self, prepared, tracer, event)
    }

    fn record_dist_spawn_cleanup(
        &self,
        requester: Pid,
        request_ref: DreamRef,
        state: DistSpawnCleanupState,
    ) -> bool {
        // The table keeps no copy of this: the cleanup registry is state, and
        // the qualified path would retarget to THIS trait method and recurse.
        (**self).record_dist_spawn_cleanup(requester, request_ref, state)
    }

    fn inbox_directory_installed(&self) -> bool {
        ProcessTable::inbox_directory_installed(self)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_cross_sched(&self, signal: CrossSchedSignal) -> bool {
        ProcessTable::try_route_cross_sched(self, signal)
    }

    fn resident_pids(&self) -> Vec<Pid> {
        ProcessTable::iter_pids(self).collect()
    }

    fn resident_count(&self) -> usize {
        ProcessTable::len(self)
    }

    fn process_limit(&self) -> u32 {
        ProcessTable::max_processes(self)
    }

    fn process_snapshots(&self) -> Vec<crate::ProcessSnapshot> {
        ProcessTable::process_snapshot(self)
    }

    fn process_summary(&self, pid: &Pid) -> Option<dreamvm_bif_traits::ProcessSummary> {
        ProcessTable::process_summary(self, pid)
    }

    fn memory_stats(&self) -> dreamvm_bif_traits::MemoryStats {
        ProcessTable::memory_stats(self)
    }

    fn pid_directory_handle(&self) -> Arc<crate::PidDirectory> {
        ProcessTable::pid_directory_handle(self)
    }

    fn live_set_handle(&self) -> crate::SharedLiveSet {
        ProcessTable::live_set_handle(self)
    }

    fn spawn_defaults(&self) -> crate::SpawnDefaults {
        ProcessTable::spawn_defaults(self).get()
    }

    fn process_heap_observation(&self, pid: &Pid) -> Option<ProcessHeapObservation> {
        ProcessTable::process_heap_observation(self, pid)
    }

    fn set_default_fullsweep_after(&self, value: u32) -> u32 {
        ProcessTable::spawn_defaults(self)
            .with_mut(|defaults| std::mem::replace(&mut defaults.fullsweep_after, value))
    }

    fn set_default_min_heap_size(&self, value: usize) -> usize {
        ProcessTable::spawn_defaults(self)
            .with_mut(|defaults| std::mem::replace(&mut defaults.min_heap_size, value))
    }

    fn set_default_min_bin_vheap_size(&self, value: usize) -> usize {
        let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, 0);
        ProcessTable::spawn_defaults(self)
            .with_mut(|defaults| std::mem::replace(&mut defaults.min_bin_vheap_size, rounded))
    }

    fn set_default_backtrace_depth(&self, value: usize) -> usize {
        ProcessTable::spawn_defaults(self)
            .with_mut(|defaults| std::mem::replace(&mut defaults.backtrace_depth, value))
    }

    fn set_default_max_heap(
        &self,
        size: usize,
        kill: bool,
        error_logger: bool,
        include_shared_binaries: bool,
    ) -> (usize, bool, bool, bool) {
        ProcessTable::spawn_defaults(self).with_mut(|defaults| {
            let prior = (
                defaults.max_heap_size,
                defaults.max_heap_size_kill,
                defaults.max_heap_size_error_logger,
                defaults.max_heap_size_include_shared_binaries,
            );
            defaults.max_heap_size = size;
            defaults.max_heap_size_kill = kill;
            defaults.max_heap_size_error_logger = error_logger;
            defaults.max_heap_size_include_shared_binaries = include_shared_binaries;
            prior
        })
    }

    fn target_is_home_local(&self, target: &Pid) -> bool {
        ProcessTable::home_is_local(self, target)
    }

    fn timer_is_sibling_owned(&self, arming_home: usize) -> bool {
        ProcessTable::cross_sched_home(self).is_some_and(|current| current != arming_home)
    }

    fn route_control_to_home(&self, home: usize, signal: CrossSchedSignal) -> bool {
        ProcessTable::route_control_to_home(self, home, signal)
    }

    fn has_due_timer(&self) -> bool {
        ProcessTable::has_due_timer(self)
    }

    fn has_pending_trap_candidates(&self) -> bool {
        ProcessTable::has_pending_trap_candidates(self)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_or_deliver_introspect_reply(
        &self,
        requester: &Pid,
        request_ref: &DreamRef,
        result: Term,
        reply: &dreamvm_resources::cross_sched::IntrospectReply,
    ) {
        ProcessTable::route_or_deliver_introspect_reply(
            self,
            requester,
            request_ref,
            result,
            reply,
        );
    }

    fn register_name(&mut self, name: AtomIndex, pid: Pid) -> Result<(), NameRegError> {
        ProcessTable::register_name(self, name, pid)
    }

    fn set_process_fullsweep_after(&mut self, pid: &Pid, value: u32) -> Option<u32> {
        ProcessTable::set_process_fullsweep_after(self, pid, value)
    }

    fn set_process_min_bin_vheap_size(
        &mut self,
        pid: &Pid,
        value: usize,
        vm_floor: usize,
    ) -> Option<usize> {
        ProcessTable::set_process_min_bin_vheap_size(self, pid, value, vm_floor)
    }

    fn register_port(&mut self, name: AtomIndex, port: DreamPort) -> Result<(), NameRegError> {
        ProcessTable::register_port(self, name, port)
    }

    fn unregister_name(&mut self, name: &AtomIndex) -> bool {
        ProcessTable::unregister_name(self, name)
    }

    fn insert_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        ProcessTable::insert_alias(self, alias, owner)
    }

    fn insert_priority_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        ProcessTable::insert_priority_alias(self, alias, owner)
    }

    fn remove_alias(&mut self, alias: &DreamRef) -> Option<Pid> {
        ProcessTable::remove_alias(self, alias)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_send(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
    ) -> Result<Option<Pid>, SendError> {
        ProcessTable::deliver_send(self, caller, to, msg, wake_target_on_success)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_send_prio(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
        priority: bool,
    ) -> Result<Option<Pid>, SendError> {
        ProcessTable::deliver_send_prio(self, caller, to, msg, wake_target_on_success, priority)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn send(&mut self, target: &Pid, msg: Term) -> bool {
        ProcessTable::send(self, target, msg)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_routed(&mut self, target: &Pid, msg: Term) -> bool {
        ProcessTable::deliver_routed(self, target, msg)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_external(&mut self, target: &Pid, msg: Term) -> bool {
        ProcessTable::deliver_external(self, target, msg)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_exit_reset(&mut self, target: &Pid, msg: Term) -> Option<Pid> {
        ProcessTable::deliver_exit_reset(self, target, msg)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn try_deliver_local_pid_user_fast(
        &mut self,
        caller: &Pid,
        target: &Pid,
        msg: &Term,
    ) -> FastSend {
        ProcessTable::try_deliver_local_pid_user_fast(self, caller, target, msg)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn prepare_nif_send(&mut self, caller: &Pid, target: &Pid) -> Option<PreparedNifSend> {
        ProcessTable::prepare_nif_send(self, caller, target)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn prepare_nif_callback_send(&mut self, target: &Pid) -> Option<PreparedNifSend> {
        ProcessTable::prepare_nif_callback_send(self, target)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn commit_nif_send(&mut self, prepared: PreparedNifSend, msg: &Term) {
        ProcessTable::commit_nif_send(self, prepared, msg);
    }

    fn publish_runtime_mailbox(&mut self, pid: &Pid, reservation: FreshPidReservation) -> bool {
        if ProcessTable::owns(self, pid) {
            drop(reservation);
            return false;
        }
        let defaults = ProcessTable::spawn_defaults(self).get();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let process = Process::new_with_defaults(
            ProcessTable::identity_domain(self).clone(),
            pid.clone(),
            SpawnOpts::default(),
            &defaults,
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        let process = Process::new_with_defaults_in_term_domain(
            ProcessTable::identity_domain(self).clone(),
            pid.clone(),
            SpawnOpts::default(),
            &defaults,
            self.term_domain_lease(),
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        let Ok(process) = process else {
            drop(reservation);
            return false;
        };
        ProcessTable::install_reserved_process(self, process, reservation);
        true
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn try_spawn_beam_from(
        &mut self,
        parent: &Pid,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        ProcessTable::try_spawn_beam_from(self, parent, opts, intent)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn try_spawn_beam_link(
        &mut self,
        parent: &Pid,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Option<Pid>, SpawnLimitError> {
        ProcessTable::try_spawn_beam_link(self, parent, opts, intent)
    }

    fn link(&mut self, left: &Pid, right: &Pid) -> bool {
        ProcessTable::link(self, left, right)
    }

    fn unlink(&mut self, left: &Pid, right: &Pid) -> bool {
        ProcessTable::unlink(self, left, right)
    }

    fn mark_link_priority(&mut self, linker: &Pid, peer: &Pid) {
        ProcessTable::mark_link_priority(self, linker, peer);
    }

    fn monitor(
        &mut self,
        observer: &Pid,
        target: &Pid,
        monitor_ref: DreamRef,
        registered_name: Option<AtomIndex>,
    ) -> Option<MonitorRef> {
        ProcessTable::monitor_with_registered_name(
            self,
            observer,
            target,
            monitor_ref,
            registered_name,
        )
    }

    fn mark_monitor_priority(&mut self, observer: &Pid, monitor_ref: &DreamRef) {
        ProcessTable::mark_monitor_priority(self, observer, monitor_ref);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn demonitor(
        &mut self,
        observer: &Pid,
        target: &Pid,
        monitor_ref: &MonitorRef,
        flush: bool,
    ) -> bool {
        ProcessTable::demonitor(self, observer, target, monitor_ref, flush)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn demonitor_without_pid(
        &mut self,
        observer: &Pid,
        monitor_ref: &MonitorRef,
        flush: bool,
    ) -> bool {
        ProcessTable::demonitor_without_pid(self, observer, monitor_ref, flush)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn flush_down(&mut self, observer: &Pid, monitor_ref: &DreamRef) {
        ProcessTable::flush_down(self, observer, monitor_ref);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_immediate_named_down(
        &mut self,
        observer: &Pid,
        monitor_ref: &DreamRef,
        name: &AtomIndex,
        reason: &str,
    ) {
        ProcessTable::deliver_immediate_named_down(self, observer, monitor_ref, name, reason);
    }

    fn suspend_target(&mut self, suspender: &Pid, target: &Pid) -> u32 {
        ProcessTable::suspend_target(self, suspender, target)
    }

    fn resume_target(&mut self, suspender: &Pid, target: &Pid) -> Option<u32> {
        ProcessTable::resume_target(self, suspender, target)
    }

    fn record_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: DreamRef,
        state: DistSpawnReplyState,
    ) -> bool {
        ProcessTable::record_dist_spawn_reply_state(self, requester, request_ref, state)
    }

    fn take_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Option<DistSpawnReplyState> {
        ProcessTable::take_dist_spawn_reply_state(self, requester, request_ref)
    }

    fn queue_dist_spawn_request(&mut self, request: PendingDistSpawnRequest) {
        crate::ProcessState::queue_dist_spawn_request(self, request);
    }

    fn cancel_queued_dist_spawn_request(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> bool {
        crate::ProcessState::cancel_queued_dist_spawn_request(self, requester, request_ref)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn clear_all_seq_trace_tokens(&mut self) {
        ProcessTable::clear_all_seq_trace_tokens(self);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn ingest(&mut self, pid: &Pid) {
        ProcessTable::ingest(self, pid);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn seal_ingress_and_ingest(&mut self, pid: &Pid) -> bool {
        ProcessTable::close_inbox_and_ingest(self, pid)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn ingest_and_has_signals(&mut self, pid: &Pid, current_key: Option<&LocalPidKey>) -> bool {
        if let Some(key) = current_key {
            ProcessTable::ingest_by_local_key_and_check(self, key)
        } else {
            ProcessTable::ingest_and_check(self, pid)
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn sweep_self_mailbox(
        &mut self,
        pid: &Pid,
        decide: &mut dyn FnMut(&Term) -> SweepAction<Pid>,
    ) -> (usize, usize) {
        ProcessTable::sweep_self_mailbox(self, pid, decide)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn push_pending_introspect(&mut self, pid: &Pid, request: crate::PendingIntrospect) -> bool {
        ProcessTable::push_pending_introspect(self, pid, request)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn admit_next_selected_introspect(&mut self, pid: &Pid) -> SelectedIntrospectSignalAdmission {
        ProcessTable::admit_next_selected_introspect(self, pid)
    }

    fn publish_pending_trap(&mut self, pid: &Pid) -> bool {
        if ProcessTable::get(self, pid).is_none() {
            return false;
        }
        ProcessTable::publish_pending_trap(self, pid);
        true
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn publish_process_liveness_reply(
        &mut self,
        mut reply: crate::PreparedResidentSignalDelivery,
        alive: bool,
    ) -> std::thread::Result<bool> {
        if alive {
            reply.mark_process_liveness_alive();
        }
        crate::commit_prepared_resident_signal_delivery(self, reply)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn request_internal_system_code_check(
        &mut self,
        requester: &Pid,
        target: &Pid,
        module: AtomIndex,
    ) -> Result<dreamvm_resources::ProcessLivenessWait, ()> {
        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let request_route = self.prepare_resident_delivery_route(target)?;
        let reply_route = if request_route.is_some() {
            self.prepare_transferable_resident_delivery_route(requester)?
        } else {
            self.prepare_resident_delivery_route(requester)?
        };
        let reply = reply_route.ok_or(())?.prepare_process_liveness_reply(ack)?;
        let request = match request_route {
            Some(route) => route.prepare_internal_system_task_request(
                crate::SystemTaskKind::CheckProcessCode { module },
                reply,
            )?,
            None => {
                crate::commit_prepared_resident_signal_delivery(self, reply).map_err(|_| ())?;
                return Ok(wait);
            }
        };
        crate::commit_prepared_resident_signal_delivery(self, request).map_err(|_| ())?;
        Ok(wait)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn publish_hard_purge_kills(&mut self, residents: &[Pid]) -> Result<bool, ()> {
        let from = Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("nonode@nohost"),
            0,
            0,
            0,
        ));
        let mut deliveries = Vec::new();
        deliveries
            .try_reserve_exact(residents.len())
            .map_err(|_| ())?;
        for resident in residents {
            if resident.local_parts(self.identity_domain()).is_none() {
                continue;
            }
            let Some(route) = self
                .prepare_resident_delivery_route(resident)
                .map_err(|_| ())?
            else {
                continue;
            };
            deliveries.push(
                route
                    .prepare_hard_purge_kill(from.clone())
                    .map_err(|_| ())?,
            );
        }
        let mut retirement_incident = false;
        for delivery in deliveries {
            if crate::commit_prepared_resident_signal_delivery(self, delivery).is_err() {
                retirement_incident = true;
            }
        }
        Ok(retirement_incident)
    }

    fn insert_monitor_tag(&mut self, monitor_ref: DreamRef, tag: OffHeapTerm) {
        self.monitor_tags.insert(monitor_ref, tag);
    }

    fn take_monitor_tag(&mut self, monitor_ref: &DreamRef) -> Option<OffHeapTerm> {
        self.monitor_tags.remove(monitor_ref)
    }

    fn take_monitor_tag_of(
        &mut self,
        observer: &Pid,
        monitor_ref: &DreamRef,
    ) -> Option<OffHeapTerm> {
        // One scheduler-global map: the ref alone identifies the tag.
        let _ = observer;
        self.monitor_tags.remove(monitor_ref)
    }

    fn remove_monitor_tag(&mut self, monitor_ref: &DreamRef) {
        self.monitor_tags.remove(monitor_ref);
    }

    fn subscribe_signal(&mut self, pid: Pid, signal: &str) {
        ProcessTable::subscribe_signal(self, pid, signal);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn arm_native_timer(
        &mut self,
        destination: &Term,
        delay_ms: u64,
        message: Term,
        wrapped: bool,
    ) -> Result<DreamRef, SendError> {
        // As in `is_priority_alias`: the state half owns the body, and naming
        // `ProcessTable` would resolve back to this trait method.
        crate::ProcessState::arm_native_timer(self, destination, delay_ms, message, wrapped)
    }

    fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        ProcessTable::access_native_timer(self, timer_ref, cancel)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_port_badsig(&mut self, port: &DreamPort, owner: &Pid, sender: &Pid) {
        ProcessTable::deliver_port_badsig(self, port, owner, sender);
    }

    fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        ProcessTable::cancel_receive_timer_ref(self, timer_ref);
    }

    fn prepare_receive_trace(&mut self, target: &Pid) -> Option<PreparedReceiveTrace> {
        ProcessTable::prepare_receive_trace(self, target)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn has_pending_wakeups(&self) -> bool {
        !self.pending_wakeups.is_empty()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn has_pending_resident_actions(&self) -> bool {
        false
    }

    fn take_pending_self_gc(&mut self) -> bool {
        ProcessTable::take_pending_self_gc(self)
    }

    fn take_pending_self_system_task(&mut self) -> bool {
        ProcessTable::take_pending_self_system_task(self)
    }

    fn take_pending_self_signal_drain(&mut self) -> bool {
        ProcessTable::take_pending_self_signal_drain(self)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn take_pending_wakeups(&mut self) -> Vec<Pid> {
        ProcessTable::take_pending_wakeups(self)
    }

    fn clear_slot_entry_one_shots(&mut self) {
        self.pending_self_gc = false;
        self.pending_self_system_task = false;
        self.pending_self_signal_drain = false;
    }

    fn arm_pending_self_gc(&mut self) {
        self.pending_self_gc = true;
    }

    fn arm_pending_self_system_task(&mut self) {
        self.pending_self_system_task = true;
    }

    fn arm_pending_self_signal_drain(&mut self) {
        self.pending_self_signal_drain = true;
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn queue_wakeups(&mut self, wakeups: &mut dyn Iterator<Item = Pid>) {
        for wake in wakeups {
            self.pending_wakeups.push(wake);
        }
    }

    fn queue_dist_monitor(&mut self, pending: PendingDistMonitor) {
        crate::ProcessState::queue_dist_monitor(self, pending);
    }

    fn queue_dist_demonitor(&mut self, pending: PendingDistDemonitor) {
        crate::ProcessState::queue_dist_demonitor(self, pending);
    }

    fn queue_dist_link(&mut self, pending: PendingDistLink) {
        crate::ProcessState::queue_dist_link(self, pending);
    }

    fn queue_dist_unlink(&mut self, pending: PendingDistUnlink) {
        crate::ProcessState::queue_dist_unlink(self, pending);
    }

    fn queue_dist_exit(&mut self, pending: PendingDistExit) {
        crate::ProcessState::queue_dist_exit(self, pending);
    }

    fn queue_dist_relationship_noproc(&mut self, pending: PendingDistRelationshipNoproc) {
        crate::ProcessState::queue_dist_relationship_noproc(self, pending);
    }

    fn access_local_timer(&mut self, timer_ref: &DreamRef, now: u64, cancel: bool) -> Option<u64> {
        if cancel {
            ProcessTable::timers_mut(self).cancel(timer_ref, now)
        } else {
            ProcessTable::timers_mut(self).read(timer_ref, now)
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn start_timer(
        &mut self,
        now: u64,
        delay: u64,
        destination: OffHeapTerm,
        message: OffHeapTerm,
        delivery: dreamvm_timer::DeliveryKind,
    ) -> DreamRef {
        ProcessTable::timers_mut(self).start(now, delay, destination, message, delivery)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn start_timer_abs(
        &mut self,
        deadline: u64,
        destination: OffHeapTerm,
        message: OffHeapTerm,
        delivery: dreamvm_timer::DeliveryKind,
    ) -> DreamRef {
        ProcessTable::timers_mut(self).start_abs(deadline, destination, message, delivery)
    }
}

/// Exact identity of the process executing the current scheduler call.
///
/// This carries identity only. It grants no resident, route, lifecycle, or
/// queue authority.
#[derive(Clone, Copy)]
pub struct CurrentResident<'a> {
    pid: &'a Pid,
    key: &'a LocalPidKey,
}

/// Exact current-resident authority for one native child request.
///
/// Only [`ResidentOps`] constructs this value. The host runtime consumes it
/// into the scheduler's generation-bound child request and cannot reconstruct
/// it from visible PID fields.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub struct NativeSpawnAuthority {
    pid: Pid,
    key: LocalPidKey,
    generation: crate::DirectoryGeneration,
    route: Option<crate::ResolvedPidRoute>,
    directory: Arc<crate::PidDirectory>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl NativeSpawnAuthority {
    /// Consume the authority into its exact retained route and VM directory.
    #[doc(hidden)]
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        Pid,
        LocalPidKey,
        crate::DirectoryGeneration,
        Option<crate::ResolvedPidRoute>,
        Arc<crate::PidDirectory>,
    ) {
        (
            self.pid,
            self.key,
            self.generation,
            self.route,
            self.directory,
        )
    }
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

/// Owned process-control observation used by `process_info`.
///
/// This is a value snapshot, not a resident or collection capability. It lets
/// the BIF format OTP terms after the process-store borrow has ended and will
/// remain valid when the resident itself moves into scheduler-local storage.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Clone)]
pub struct ResidentInfoSnapshot {
    /// Whether sensitive payloads must be scrubbed.
    pub sensitive: bool,
    /// Arrival-ordered message payloads.
    pub messages: Vec<Term>,
    /// Stable sorted link identities.
    pub links: Vec<Pid>,
    /// Outgoing process-monitor objects.
    pub monitors: Vec<OutgoingMonitorTarget>,
    /// Outgoing port-monitor objects.
    pub port_monitors: Vec<PortMonitorOut>,
    /// Current scheduler priority.
    pub priority: ProcessPriority,
    /// Whether exit signals are trapped.
    pub trap_exit: bool,
    /// Current lifecycle status.
    pub status: ProcessStatus,
    /// Message queue length, including sensitive residents.
    pub message_queue_len: usize,
    /// Young-generation capacity.
    pub heap_size: usize,
    /// Young plus old-generation capacity.
    pub total_heap_size: usize,
    /// Cumulative reductions at the last owner boundary.
    pub reductions: u64,
    /// Approximate resident memory footprint.
    pub memory_bytes: usize,
    /// Minor collections since the last major collection.
    pub minor_gcs: u16,
    /// Major-collection threshold.
    pub fullsweep_after: u16,
    /// Configured minimum heap size.
    pub min_heap_size: usize,
    /// Configured binary virtual-heap floor.
    pub min_bin_vheap_size: usize,
    /// Configured maximum heap size, if any.
    pub max_heap_size: Option<usize>,
    /// Maximum-heap kill policy.
    pub max_heap_size_kill: bool,
    /// Maximum-heap logging policy.
    pub max_heap_size_error_logger: bool,
    /// Process-specific error-handler module.
    pub error_handler: Option<AtomIndex>,
    /// Original spawn MFA.
    pub initial_call: Option<(AtomIndex, AtomIndex, u32)>,
    /// Incoming monitor observer identities.
    pub monitored_by: Vec<Pid>,
    /// Whether saved-call recording is enabled.
    pub save_calls_enabled: bool,
    /// Saved external calls, oldest first.
    pub last_calls: Vec<(AtomIndex, AtomIndex, u32)>,
    /// Explicit group leader, or `None` for self.
    pub group_leader: Option<Pid>,
    /// Raw process trace flags.
    pub trace_flags: u32,
    /// Active sequential-trace token.
    pub seq_trace_token: Option<SeqTraceToken>,
    /// Spawning parent.
    pub parent: Option<Pid>,
    /// Async-distribution behavior flag.
    pub async_dist: bool,
    /// Off-heap message-queue policy flag.
    pub message_queue_data_off_heap: bool,
    /// Detailed GC counters.
    pub gc_info: GcInfoSnapshot,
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

/// Owned mailbox cursor state for optional alias diagnostics.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Clone)]
pub struct AliasReceiveSnapshot {
    /// Current selective-receive save position.
    pub save_ptr: usize,
    /// Message at the save position, if any.
    pub current_message: Option<Term>,
    /// Physical inbox entry count, including signal entries.
    pub entry_count: usize,
    /// Active monitor aliases held by the resident.
    pub held_aliases: Vec<DreamRef>,
}

/// Result of applying one exit signal to its exact resident.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub enum ResidentExitSignalOutcome {
    /// The resident disappeared after the signal was dequeued.
    Missing,
    /// The signal was stale or absorbed without a mailbox message.
    Discard,
    /// A trapping resident converted the exit into a mailbox message.
    Convert {
        /// Trapped `{'EXIT', From, Reason}` message.
        message: Term,
        /// Sequential-trace token attached to the exit.
        token: MsgToken,
        /// Whether the message belongs in the priority prefix.
        priority: bool,
    },
    /// The resident died and execution must unwind with this reason.
    Died(Term),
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

#[cfg(feature = "term-heap-kernel-migration")]
trait CurrentProcessHeapBackend {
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
    fn set_max_minor_gcs(&mut self, value: u16);
    fn set_min_bin_vheap_size(&mut self, value: usize) -> usize;
    fn with_atom_word(&mut self, atom: &AtomIndex, install: &mut dyn FnMut(ExecutionWord));
    fn with_term_ref(
        &mut self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection>;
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
    fn detach_exact_current_message(
        &mut self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
        intent: ResidentMessageTokenIntent,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection>;
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CurrentProcessHeapBackend for dreamvm_gc::ProcessTermScope<'_> {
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

    fn detach_exact_current_message(
        &mut self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
        intent: ResidentMessageTokenIntent,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection> {
        let mut detach = |label, scalar| {
            let batch = self.detach_message_root_batch(lease, payload, label, io_reply_tag)?;
            Ok(ResidentStagedMessage::from_exact_current_source(
                batch, scalar, priority,
            ))
        };
        match intent {
            ResidentMessageTokenIntent::Preserve => detach(None, ResidentStagedSeqTrace::Preserve),
            ResidentMessageTokenIntent::Reset => detach(None, ResidentStagedSeqTrace::Reset),
            ResidentMessageTokenIntent::User => {
                process.with_prepared_resident_seq_trace_for_send(|token| {
                    let label = token.map(|token| token.label);
                    let scalar = token.map_or(ResidentStagedSeqTrace::Reset, |token| {
                        ResidentStagedSeqTrace::Live(ResidentSeqTraceMetadata::snapshot(token))
                    });
                    detach(label, scalar)
                })
            }
        }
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessTermContext<'scope> {
    heap: RefCell<&'scope mut dyn CurrentProcessHeapBackend>,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Purpose-bound writable append failure through the resident term lender.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
enum ResidentHibernate3ListShape {
    Ready(usize),
    Badarg,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
impl<'scope> ProcessTermContext<'scope> {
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
    pub fn with_term_ref(
        &self,
        word: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.heap.borrow_mut().with_term_ref(word, read)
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
    ) -> Result<
        Option<(
            OwnedTerm,
            usize,
            ResidentFiberReceiveMatchKind,
            Option<crate::OwnedSeqTraceToken>,
        )>,
        ResidentNativeMailboxTakeFailure,
    > {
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
    ) -> Result<
        Option<(
            OwnedTerm,
            usize,
            ResidentFiberReceiveMatchKind,
            Option<crate::OwnedSeqTraceToken>,
        )>,
        ResidentNativeMailboxTakeFailure,
    > {
        self.take_native_mailbox_matching_owned_with_mode(process, lease, refs, true)
    }

    fn take_native_mailbox_matching_owned_with_mode(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
        strict_gen_call: bool,
    ) -> Result<
        Option<(
            OwnedTerm,
            usize,
            ResidentFiberReceiveMatchKind,
            Option<crate::OwnedSeqTraceToken>,
        )>,
        ResidentNativeMailboxTakeFailure,
    > {
        take_native_mailbox_message_owned_from(
            process,
            self,
            lease,
            NativeMailboxTakeMode::Refs { refs, strict_gen_call },
        )
        .map(|matched| {
            matched.map(|(message, token, selected)| {
                let (watched_index, kind) = selected
                    .expect("one ref-selected message retains its matched ordinal");
                (
                    message,
                    watched_index,
                    kind,
                    token,
                )
            })
        })
    }

    /// Lend two execution words through one non-escaping owner borrow.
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

    fn detach_exact_current_message(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
        intent: ResidentMessageTokenIntent,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection> {
        self.heap.borrow_mut().detach_exact_current_message(
            process,
            lease,
            payload,
            io_reply_tag,
            priority,
            intent,
        )
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
trait ProcessTermLender {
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
    fn detach_exact_current_message(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
        intent: ResidentMessageTokenIntent,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection>;
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessTermLender for ProcessTermContext<'_> {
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

    fn detach_exact_current_message(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
        intent: ResidentMessageTokenIntent,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection> {
        ProcessTermContext::detach_exact_current_message(
            self,
            process,
            lease,
            payload,
            io_reply_tag,
            priority,
            intent,
        )
    }
}

/// Semantic process effects available for one executing resident call.
///
/// The private operation backend is intentionally not exposed through
/// `Deref`, conversion, or an accessor.
pub struct ResidentOps<'a> {
    backend: &'a mut dyn ResidentBackend,
    current: Option<CurrentResident<'a>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    current_heap: Option<&'a dyn ProcessTermLender>,
    // A process operation context belongs to one scheduler call. Keep that
    // property structural even if every field happens to become Send + Sync.
    _thread_bound: PhantomData<Rc<()>>,
}

/// Why one selected native mailbox message could not detach atomically.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentNativeMailboxTakeFailure {
    /// One bounded unit completed while the exact inbox candidate remains.
    Pending { work_charged: usize },
    /// Another purpose owns the process's distinct native-mailbox slot.
    SlotOccupied,
    /// The payload and optional live trace label could not become one owned
    /// cohort while the source entry remained installed.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// A live trace label required a cold receiver state allocation which
    /// could not be prepared before source removal.
    ColdState(std::collections::TryReserveError),
    /// The retained rootless candidate no longer names the mailbox front.
    StaleCandidate,
    /// The resident candidate could not be lent as a valid selected term.
    Term(RegionSetTermRefRejection),
    /// The candidate's exact ref position could not be projected.
    Projection(RegionSetTermProjectionRejection),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ResidentNativeMailboxCandidate {
    Any(ResidentReceiveCandidate),
    Refs(ResidentMailboxAwaitCandidate, usize, ResidentFiberReceiveMatchKind),
}

/// Exact process-owned slot generation for one bounded native mailbox take.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentNativeMailboxDetachRequest {
    pub(crate) generation: core::num::NonZeroU64,
}

/// Bounded payload and label detach retained while the inbox entry stays put.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentNativeMailboxDetachSession {
    detach: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    candidate: ResidentNativeMailboxCandidate,
    live_token: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentNativeMailboxDetachSession {
    /// Visit every duplicated candidate root retained across scheduler turns.
    pub fn visit_roots_mut<'roots>(&'roots mut self, visit: impl FnMut(&'roots mut ExecutionWord)) {
        self.detach.visit_roots_mut(visit);
    }

    /// Exact number of roots exposed by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.detach.root_count()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn native_mailbox_detach_failure_is_allocation_retry(
    failure: &dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
) -> bool {
    matches!(
        failure,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Scratch
            | dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                dreamvm_term::RegionSetFragmentDetachRejection::AllocationFailure
            )
            | dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Cohort(
                dreamvm_term::OwnedTermCohortRejection::Storage
            )
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retain_or_cancel_native_mailbox_detach_failure(
    process: &mut Process,
    request: ResidentNativeMailboxDetachRequest,
    failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
) -> ResidentNativeMailboxTakeFailure {
    if !native_mailbox_detach_failure_is_allocation_retry(&failure) {
        assert!(
            process.cancel_resident_native_mailbox_detach(request),
            "one fatal native-mailbox detach refusal retires its exact generation"
        );
    }
    ResidentNativeMailboxTakeFailure::Detach(failure)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn settle_native_mailbox_detach_operation<T>(
    process: &mut Process,
    request: ResidentNativeMailboxDetachRequest,
    operation: Result<
        Result<T, dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentNativeMailboxTakeFailure,
    >,
) -> Result<T, ResidentNativeMailboxTakeFailure> {
    match operation {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(failure)) => Err(retain_or_cancel_native_mailbox_detach_failure(
            process, request, failure,
        )),
        Err(failure) => Err(failure),
    }
}

/// Why one selected BEAM receive could not prepare its infallible removal.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentReceiveRemovalPreparationFailure {
    /// The active interpreter barrier no longer names the mailbox front.
    StaleCandidate,
    /// The matched message and live label could not detach as one cohort.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// Installing a live inbound token required cold state that could not be
    /// allocated while the source entry was still intact.
    ColdState(std::collections::TryReserveError),
}

/// The fixed OTP reply position matched by one selected BEAM-fiber receive.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentFiberReceiveMatchKind {
    /// A two-tuple `{Ref, Reply}` or `{[alias | Ref], Reply}`.
    Reply,
    /// A five-tuple `{'DOWN', Ref, process, Object, Reason}`.
    Down,
    /// Another tuple carrying the watched ref at the fixed OTP position.
    Other,
}

/// The scalar selection law for one selected BEAM-fiber receive pass.
///
/// `Any` selects the exact current mailbox head without inspecting its term
/// shape. `Refs` performs the fixed OTP reply and DOWN classification against
/// the supplied immutable reference set. Neither form owns a resident root.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum ResidentFiberReceiveSelection<'a> {
    /// Select the exact current mailbox head, regardless of term shape.
    Any,
    /// Select only a fixed OTP reply or DOWN carrying one watched reference.
    Refs(&'a [DreamRef]),
}

/// Why one selected BEAM-fiber candidate could not be inspected or prepared.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentFiberReceivePreparationFailure {
    /// The mailbox coordinate changed before the purpose terminal consumed it.
    Candidate(crate::ResidentReceiveCandidateRejection),
    /// The process owner rejected the lexical candidate projection.
    Term(RegionSetTermRefRejection),
    /// The candidate graph was malformed for the exact process owner.
    Projection(RegionSetTermProjectionRejection),
    /// The message and optional trace roles could not detach atomically.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// A live trace label required cold receiver state that could not be reserved.
    ColdState(std::collections::TryReserveError),
}

/// Allocation-complete fiber-specific wrapper around one receive removal.
///
/// The wrapper freezes the exact fiber wake timer observed before publication.
/// Commit consumes both the mailbox proof and this scalar timer identity
/// without another fallible admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct PreparedResidentFiberReceiveRemoval {
    removal: PreparedResidentReceiveRemoval,
    fiber_wake_timer: Option<DreamRef>,
}

/// One bounded selected BEAM-fiber candidate step.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum ResidentFiberReceivePreparation {
    /// No message remains at either selected receive cursor.
    Empty,
    /// The current message did not carry a watched ref and the cursor advanced.
    Advanced,
    /// One exact match is fully detached and ready for trace-first commit.
    Matched {
        /// Rootless, allocation-complete removal and timer authority.
        removal: PreparedResidentFiberReceiveRemoval,
        /// The exact message delivered to the fiber after commit.
        message: OwnedTerm,
        /// The sole sequential receive-event copy, when a live token requests it.
        trace: Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        /// Ordinal of the matching watched ref.
        watched_index: usize,
        /// Fixed protocol shape selected without exporting a resident word.
        kind: ResidentFiberReceiveMatchKind,
    },
}

/// Why one selected native mailbox-await candidate could not advance.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentMailboxAwaitPreparationFailure {
    /// The independent mailbox coordinate or removal generation changed.
    Candidate(crate::ResidentReceiveCandidateRejection),
    /// The process owner rejected the lexical candidate projection.
    Term(RegionSetTermRefRejection),
    /// The candidate graph was malformed for the exact process owner.
    Projection(RegionSetTermProjectionRejection),
}

/// One bounded step of the selected native mailbox-await scan.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentMailboxAwaitPreparation {
    /// Neither priority nor ordinary lane has another message.
    Empty,
    /// One unrelated message was inspected and the independent cursor advanced.
    Advanced,
    /// One watched reference matched and its message moved into the named
    /// process-owned temporary root.
    Matched {
        /// Ordinal of the matching watched reference.
        watched_index: usize,
    },
}

/// Why one selected mailbox-await message projection could not be performed.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentMailboxAwaitProjectionFailure {
    /// The requested await generation or phase no longer owns a message root.
    State,
    /// The process owner rejected the lexical message root.
    Term(RegionSetTermRefRejection),
}

/// Why one matched mailbox-await receive trace could not be prepared.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentMailboxAwaitReceiveTracePreparationFailure {
    /// The exact matched holder or inbox coordinate changed.
    Candidate(crate::ResidentReceiveCandidateRejection),
    /// The message and live trace label could not detach as one cohort.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
}

/// Why one selected classic-inet mailbox candidate could not be prepared.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInetControlMailboxPreparationFailure {
    /// The mailbox coordinate changed before the purpose terminal consumed it.
    Candidate(crate::ResidentReceiveCandidateRejection),
    /// The process owner rejected the lexical candidate projection.
    Term(RegionSetTermRefRejection),
    /// The socket-specific classifier rejected the candidate graph.
    Projection(RegionSetTermProjectionRejection),
    /// The message and optional trace roles could not detach atomically.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// A live trace label required cold receiver state before removal.
    ColdState(std::collections::TryReserveError),
}

/// Allocation-complete removal proof for one forwarded inet mailbox message.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct PreparedResidentInetControlForward {
    removal: PreparedResidentReceiveRemoval,
}

/// One bounded selected controlling-process mailbox step.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum ResidentInetControlMailboxPreparation {
    /// No message remains at either selected receive cursor.
    Empty,
    /// The current message is unrelated and the exact cursor advanced.
    Advanced,
    /// One matching message is detached and ready for receive-then-send.
    Forward {
        /// Allocation-complete exact mailbox removal proof.
        removal: PreparedResidentInetControlForward,
        /// Exact application message to forward.
        message: OwnedTerm,
        /// Sole sequential receive-event copy when the entry carried a token.
        trace: Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        /// This message is TCP's closed notification and latches no-retarget.
        saw_tcp_closed: bool,
    },
}

/// Why one selected send source could not become a complete owned transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentSendSourcePreparationFailure {
    /// Exact retained role storage could not be reserved before detachment.
    Storage,
    /// The complete repeated-root cohort could not detach from the sender.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// The detached roles violated their one-backing or exact-arity contract.
    Cohort(dreamvm_term::OwnedTermCohortRejection),
    /// The exact resident port-command tuple could not project its data role.
    Projection(RegionSetTermProjectionRejection),
    /// The already classified resident port-command tuple changed shape.
    ShapeChanged,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSendSourcePreparationFailure {
    /// Whether this refusal is allocation-only and may retry unchanged.
    #[must_use]
    #[doc(hidden)]
    pub fn is_allocation_retry(&self) -> bool {
        matches!(
            self,
            Self::Storage
                | Self::Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Scratch)
                | Self::Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                    dreamvm_term::RegionSetFragmentDetachRejection::AllocationFailure
                ))
                | Self::Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Cohort(
                    dreamvm_term::OwnedTermCohortRejection::Storage
                ))
        )
    }
}

/// One bounded step of selected send source detachment.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum ResidentSendSourceDetachProgress {
    /// One charged semantic unit completed without publication.
    Pending { work_charged: usize },
    /// The lower transaction needs one exact capacity family.
    NeedCapacity {
        work_charged: usize,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    },
    /// One Hybrid descendant needs a rooted placeholder or fill.
    NeedResidentSemanticRoot {
        work_charged: usize,
        need: dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        placeholder_prepared: bool,
    },
    /// A completed logical entry needs allocation-only retry.
    NeedEntryAllocation { work_charged: usize },
    /// Every source role is ready for final immutable publication.
    Ready { work_charged: usize },
}

/// Exact process-owned slot generation for one bounded send detach.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentSendSourceDetachRequest {
    pub(crate) generation: core::num::NonZeroU64,
}

/// One named, already-inventoried authored send target source.
///
/// The selected scheduler may construct this value only from the exact source
/// role retained by its running root inventory. The lower detach transaction
/// consumes the word together with the message roots, so an arbitrary invalid
/// send target can be reported by ordinary tracing before `badarg` without
/// retaining an untracked resident word.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ResidentSendAuthoredTargetSource {
    word: ExecutionWord,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSendAuthoredTargetSource {
    /// Bind the word selected by the scheduler's named target-argument role.
    #[must_use]
    #[doc(hidden)]
    pub fn from_inventoried_word(word: ExecutionWord) -> Self {
        Self { word }
    }
}

/// Whether one selected send attempt advances and emits sequential trace.
///
/// OTP applies this at the lower delivery boundary rather than deriving it
/// from ordinary destination liveness. An expired alias still advances and
/// emits SEND even though receiver-side validation drops the payload. A dead
/// direct PID and a missing local `{Name, Node}` stop before the lower send and
/// therefore suppress both token advancement and sequential output.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSendSeqTraceEffect {
    AdvanceAndEmit,
    SuppressBeforeDelivery,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSendSeqTraceEffect {
    fn advances(self) -> bool {
        matches!(self, Self::AdvanceAndEmit)
    }
}

/// Move-only ordinary-send source transaction retained across scheduler turns.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentSendSourceDetachSession {
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    payload: ResidentSendDetachPayload,
    prepared_token: Option<crate::process::PreparedResidentSeqTraceSend>,
    ordinary_trace_messages: Vec<OwnedTerm>,
    ordinary_trace_count: usize,
    authored_trace_target_count: usize,
    authored_trace_targets: Vec<OwnedTerm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ResidentSendDetachPayload {
    Resident,
    Owned(OwnedTerm),
    Port {
        project_command_data: bool,
        include_message_return: bool,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSendSourceDetachSession {
    /// Visit every resident root retained by the lower transaction.
    pub fn visit_roots_mut<'roots>(&'roots mut self, visit: impl FnMut(&'roots mut ExecutionWord)) {
        if let Some(detach) = &mut self.detach {
            detach.visit_roots_mut(visit);
        }
    }

    /// Exact number of roots exposed by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.detach.as_ref().map_or(
            0,
            dreamvm_gc::ProcessOwnedTermCohortDetachSession::root_count,
        )
    }
}

/// One rejected already-owned selected send source.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentOwnedSendSourcePreparationFailure {
    source: OwnedTerm,
    failure: ResidentSendSourcePreparationFailure,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentOwnedSendSourcePreparationFailure {
    /// Recover the exact unconsumed application-owned payload.
    #[must_use]
    #[doc(hidden)]
    pub fn into_parts(self) -> (OwnedTerm, ResidentSendSourcePreparationFailure) {
        (self.source, self.failure)
    }
}

/// One source-conserving selected send transaction detached under the running
/// process's complete root inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a selected send source must publish or retire"]
pub struct ResidentSendSources {
    payload: ResidentSendFinishedPayload,
    port_return_message: Option<OwnedTerm>,
    pub(crate) ordinary_trace_messages: Vec<OwnedTerm>,
    pub(crate) seq_trace_event: Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
    pub(crate) authored_trace_targets: Vec<OwnedTerm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
enum ResidentSendFinishedPayload {
    Process(ResidentOwnedSendPayload),
    Port(Option<OwnedTerm>),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSendSources {
    /// Split the exact destination roles without exposing a resident word.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        ResidentOwnedSendPayload,
        Vec<OwnedTerm>,
        Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        Vec<OwnedTerm>,
    ) {
        let Self {
            payload,
            port_return_message,
            ordinary_trace_messages,
            seq_trace_event,
            authored_trace_targets,
        } = self;
        let ResidentSendFinishedPayload::Process(payload) = payload else {
            panic!("a port-send source must use its purpose-specific terminal")
        };
        assert!(
            port_return_message.is_none(),
            "an ordinary send cannot retain a port return role"
        );
        (
            payload,
            ordinary_trace_messages,
            seq_trace_event,
            authored_trace_targets,
        )
    }

    /// Split one exact port-command cohort without exposing a resident word.
    ///
    /// The command data is the sole port-effect source. The optional whole
    /// message is present only when the lexical call returns that message.
    /// Ordinary and sequential trace roles follow in their published order.
    #[doc(hidden)]
    pub fn into_port_parts(
        self,
    ) -> (
        Option<OwnedTerm>,
        Option<OwnedTerm>,
        Vec<OwnedTerm>,
        Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
    ) {
        let Self {
            payload,
            port_return_message,
            ordinary_trace_messages,
            seq_trace_event,
            authored_trace_targets,
        } = self;
        let ResidentSendFinishedPayload::Port(command) = payload else {
            panic!("an ordinary-send source must use its ordinary terminal")
        };
        assert!(
            authored_trace_targets.is_empty(),
            "a port send carries rootless authored trace identities"
        );
        (
            command,
            port_return_message,
            ordinary_trace_messages,
            seq_trace_event,
        )
    }
}

/// Allocation-complete selected receive removal authority.
///
/// This value contains no process word, heap coordinate, or mailbox payload.
/// The active interpreter candidate remains the sole rootless selector. After
/// trace publication settles, consuming this proof makes the exact mailbox
/// removal, token transition, cursor reset, and timer disarm infallible.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct PreparedResidentReceiveRemoval {
    generation: core::num::NonZeroU64,
    prepared_rare: Option<crate::process::ProcessRareStateBox>,
    live_token: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn commit_prepared_resident_receive_payload_from(
    process: &mut Process,
    prepared: PreparedResidentReceiveRemoval,
) {
    let candidate = process
        .inbox
        .current_resident_receive_candidate(prepared.generation)
        .expect("a prepared selected receive candidate remains exact");
    let token = process.inbox.commit_resident_receive_candidate(candidate);
    let PreparedResidentReceiveRemoval {
        generation: _,
        mut prepared_rare,
        live_token,
    } = prepared;
    match token {
        ResidentInboxMsgToken::Undefined => {
            assert!(!live_token);
            assert!(prepared_rare.is_none());
        }
        ResidentInboxMsgToken::Nil => {
            assert!(!live_token);
            assert!(prepared_rare.is_none());
            process.flags.seq_trace_token = None;
        }
        ResidentInboxMsgToken::Token(token) => {
            assert!(live_token);
            let metadata = ResidentSeqTraceMetadata::snapshot(&token);
            let arriving_serial = metadata.arriving_serial();
            let rare = process.rare.get_or_insert_with(|| {
                prepared_rare
                    .take()
                    .expect("a live receive token preallocates missing rare state")
            });
            rare.seq_trace_lastcnt = arriving_serial;
            if arriving_serial > rare.seq_trace_clock {
                rare.seq_trace_clock = arriving_serial;
            }
            process.flags.seq_trace_token = Some(token);
        }
        ResidentInboxMsgToken::MonitorDown(_) => {
            unreachable!("the inbox commit unwraps monitor-DOWN metadata")
        }
    }
    assert!(
        prepared_rare.is_none(),
        "a selected receive commit consumes its cold-state preparation"
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
fn commit_selected_mailbox_await_token(
    process: &mut Process,
    token: ResidentInboxMsgToken,
    live_token: bool,
    monitor: &DreamRef,
) {
    if let Some(delivered_monitor) = token.monitor_down_ref() {
        assert_eq!(
            delivered_monitor, monitor,
            "a selected mailbox await commits only its exact monitor DOWN"
        );
    }
    let token = token.into_seq_trace_token();
    match token {
        ResidentInboxMsgToken::Undefined => assert!(!live_token),
        ResidentInboxMsgToken::Nil => {
            assert!(!live_token);
            process.flags.seq_trace_token = None;
        }
        ResidentInboxMsgToken::Token(token) => {
            assert!(live_token);
            let arriving_serial = ResidentSeqTraceMetadata::snapshot(&token).arriving_serial();
            let rare = process
                .rare
                .as_deref_mut()
                .expect("one selected mailbox await retains its cold state");
            rare.seq_trace_lastcnt = arriving_serial;
            if arriving_serial > rare.seq_trace_clock {
                rare.seq_trace_clock = arriving_serial;
            }
            process.flags.seq_trace_token = Some(token);
        }
        ResidentInboxMsgToken::MonitorDown(_) => {
            unreachable!("monitor-DOWN metadata was unwrapped")
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn commit_prepared_resident_receive_removal_from(
    process: &mut Process,
    prepared: PreparedResidentReceiveRemoval,
) -> Option<DreamRef> {
    commit_prepared_resident_receive_payload_from(process, prepared);
    process.take_armed_receive_timer()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn commit_prepared_resident_fiber_receive_removal_from(
    process: &mut Process,
    prepared: PreparedResidentFiberReceiveRemoval,
) -> Option<DreamRef> {
    let PreparedResidentFiberReceiveRemoval {
        removal,
        fiber_wake_timer,
    } = prepared;
    assert_eq!(
        process.fiber_wake_timer(),
        fiber_wake_timer.as_ref(),
        "a prepared fiber receive retains its exact wake timer"
    );
    commit_prepared_resident_receive_payload_from(process, removal);
    process.take_fiber_wake_timer()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn resident_mailbox_ref_ordinal(
    value: RegionSetTermRef<'_>,
    refs: &[DreamRef],
) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
    if let Some(index) = value
        .with_ordinary_ref(|reference| refs.iter().position(|watched| watched == reference))?
        .flatten()
    {
        return Ok(Some(index));
    }
    value
        .with_cons(|head, tail| {
            let alias = head.atom_registry_index().is_some_and(|index| {
                dreamvm_term::atom_registry::resolve(index)
                    .is_some_and(|entry| entry.atom_index().atom().as_str() == "alias")
            });
            if !alias {
                return Ok(None);
            }
            tail.with_ordinary_ref(|reference| refs.iter().position(|watched| watched == reference))
                .map(Option::flatten)
        })?
        .transpose()
        .map(Option::flatten)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn resident_fiber_receive_match(
    message: RegionSetTermRef<'_>,
    selection: ResidentFiberReceiveSelection<'_>,
) -> Result<Option<(usize, ResidentFiberReceiveMatchKind)>, RegionSetTermProjectionRejection> {
    let ResidentFiberReceiveSelection::Refs(refs) = selection else {
        return Ok(Some((0, ResidentFiberReceiveMatchKind::Other)));
    };
    let Some(arity) = message.tuple_arity()? else {
        return Ok(None);
    };
    let reference_index = match arity {
        2 => 0,
        3.. => 1,
        _ => return Ok(None),
    };
    let watched_index = message
        .with_tuple_element(reference_index, |reference| {
            resident_mailbox_ref_ordinal(reference, refs)
        })?
        .transpose()?
        .flatten();
    let Some(watched_index) = watched_index else {
        return Ok(None);
    };
    let down = arity == 5
        && message
            .with_tuple_element(0, |tag| {
                tag.atom_registry_index().is_some_and(|index| {
                    dreamvm_term::atom_registry::resolve(index)
                        .is_some_and(|entry| entry.atom_index().atom().as_str() == "DOWN")
                })
            })?
            .unwrap_or(false);
    let kind = if arity == 2 {
        ResidentFiberReceiveMatchKind::Reply
    } else if down {
        ResidentFiberReceiveMatchKind::Down
    } else {
        ResidentFiberReceiveMatchKind::Other
    };
    Ok(Some((watched_index, kind)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn resident_mailbox_await_match(
    message: RegionSetTermRef<'_>,
    refs: &[DreamRef],
) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
    let Some(arity) = message.tuple_arity()? else {
        return Ok(None);
    };
    let reference_index = match arity {
        2 => 0,
        3.. => 1,
        _ => return Ok(None),
    };
    message
        .with_tuple_element(reference_index, |reference| {
            resident_mailbox_ref_ordinal(reference, refs)
        })?
        .transpose()
        .map(Option::flatten)
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessTermContext<'_> {
    /// Inspect and prepare one selected classic-inet mailbox transfer step.
    ///
    /// Classification remains inside the process owner and advances unrelated
    /// entries without acquiring an owner. A matching entry detaches the
    /// application message and optional RECEIVE roles as one same-backing
    /// cohort, while the exact mailbox removal remains behind the returned
    /// allocation-complete proof.
    #[doc(hidden)]
    pub fn prepare_next_exact_resident_inet_control_message(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        source: &dyn dreamvm_resources::inet_control::SelectedPausedInetControlSource,
        identity_domain: &VmIdentityDomain,
    ) -> Result<ResidentInetControlMailboxPreparation, ResidentInetControlMailboxPreparationFailure>
    {
        use dreamvm_resources::inet_control::SelectedInetMailboxDisposition;

        let Some(candidate) = process
            .inbox
            .next_resident_receive_candidate()
            .map_err(ResidentInetControlMailboxPreparationFailure::Candidate)?
        else {
            return Ok(ResidentInetControlMailboxPreparation::Empty);
        };
        let generation = candidate.generation();
        let rare_is_none = process.rare.is_none();
        let prepared = process
            .inbox
            .with_resident_fiber_receive_candidate_words(&candidate, |payload, live_trace| {
                let mut disposition = None;
                self.with_term_ref(payload, &mut |message| {
                    disposition = Some(source.classify_message(&message));
                })
                .map_err(ResidentInetControlMailboxPreparationFailure::Term)?;
                let disposition = disposition
                    .expect("one successful inet candidate lend invokes its classifier")
                    .map_err(ResidentInetControlMailboxPreparationFailure::Projection)?;
                if disposition == SelectedInetMailboxDisposition::Keep {
                    return Ok(None);
                }

                let prepared_rare = if live_trace.is_some() && rare_is_none {
                    Some(
                        crate::process::ProcessRareStateBox::try_new(identity_domain.clone())
                            .map_err(ResidentInetControlMailboxPreparationFailure::ColdState)?,
                    )
                } else {
                    None
                };
                let roots = [
                    payload,
                    payload,
                    live_trace.as_ref().map_or(payload, |(label, _)| *label),
                ];
                let root_count = if live_trace.is_some() { 3 } else { 1 };
                let cohort = self
                    .detach_owned_term_cohort(lease, &roots[..root_count])
                    .map_err(ResidentInetControlMailboxPreparationFailure::Detach)?;
                let mut roles = cohort.into_terms();
                let message = roles
                    .next()
                    .expect("one inet forward retains its application message");
                let trace = live_trace.map(|(_, metadata)| {
                    let event_message = roles
                        .next()
                        .expect("one traced inet forward retains its event message");
                    let label = roles
                        .next()
                        .expect("one traced inet forward retains its live label");
                    (
                        event_message,
                        crate::OwnedSeqTraceToken::new(label, metadata),
                    )
                });
                assert!(
                    roles.next().is_none(),
                    "an inet forward consumes every declared cohort role"
                );
                Ok(Some((
                    PreparedResidentInetControlForward {
                        removal: PreparedResidentReceiveRemoval {
                            generation,
                            prepared_rare,
                            live_token: trace.is_some(),
                        },
                    },
                    message,
                    trace,
                    disposition == SelectedInetMailboxDisposition::ForwardAndLatchClosed,
                )))
            })
            .map_err(ResidentInetControlMailboxPreparationFailure::Candidate)??;
        let Some((removal, message, trace, saw_tcp_closed)) = prepared else {
            process
                .inbox
                .advance_resident_receive_candidate(&candidate)
                .map_err(ResidentInetControlMailboxPreparationFailure::Candidate)?;
            return Ok(ResidentInetControlMailboxPreparation::Advanced);
        };
        Ok(ResidentInetControlMailboxPreparation::Forward {
            removal,
            message,
            trace,
            saw_tcp_closed,
        })
    }

    /// Inspect and prepare one bounded selected BEAM-fiber receive step.
    ///
    /// The current mailbox word and optional live trace label remain inside
    /// this process-owned purpose terminal. A skipped candidate advances only
    /// after projection succeeds and acquires no detached owner. A match
    /// detaches the application message and any receive-trace roles as one
    /// cohort, while mailbox removal, token transition, and timer retirement
    /// remain deferred behind the returned allocation-complete proof.
    #[doc(hidden)]
    pub fn prepare_next_exact_resident_fiber_receive(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        selection: ResidentFiberReceiveSelection<'_>,
        identity_domain: &VmIdentityDomain,
    ) -> Result<ResidentFiberReceivePreparation, ResidentFiberReceivePreparationFailure> {
        let Some(candidate) = process
            .inbox
            .next_resident_receive_candidate()
            .map_err(ResidentFiberReceivePreparationFailure::Candidate)?
        else {
            return Ok(ResidentFiberReceivePreparation::Empty);
        };
        let generation = candidate.generation();
        let rare_is_none = process.rare.is_none();
        let fiber_wake_timer = process.fiber_wake_timer().cloned();
        let prepared = process
            .inbox
            .with_resident_fiber_receive_candidate_words(&candidate, |payload, live_trace| {
                let matched = match selection {
                    ResidentFiberReceiveSelection::Any => {
                        Some((0, ResidentFiberReceiveMatchKind::Other))
                    }
                    ResidentFiberReceiveSelection::Refs(_) => {
                        let mut matched = None;
                        self.with_term_ref(payload, &mut |message| {
                            matched = Some(resident_fiber_receive_match(message, selection));
                        })
                        .map_err(ResidentFiberReceivePreparationFailure::Term)?;
                        matched
                            .expect("one successful fiber candidate lend invokes its reader")
                            .map_err(ResidentFiberReceivePreparationFailure::Projection)?
                    }
                };
                let Some((watched_index, kind)) = matched else {
                    return Ok(None);
                };

                let prepared_rare = if live_trace.is_some() && rare_is_none {
                    Some(
                        crate::process::ProcessRareStateBox::try_new(identity_domain.clone())
                            .map_err(ResidentFiberReceivePreparationFailure::ColdState)?,
                    )
                } else {
                    None
                };
                let roots = [
                    payload,
                    payload,
                    live_trace.as_ref().map_or(payload, |(label, _)| *label),
                ];
                let root_count = if live_trace.is_some() { 3 } else { 1 };
                let cohort = self
                    .detach_owned_term_cohort(lease, &roots[..root_count])
                    .map_err(ResidentFiberReceivePreparationFailure::Detach)?;
                let mut roles = cohort.into_terms();
                let message = roles
                    .next()
                    .expect("a fiber receive retains its application message");
                let trace = live_trace.map(|(_, metadata)| {
                    let trace_message = roles
                        .next()
                        .expect("a traced fiber receive retains its event message");
                    let label = roles
                        .next()
                        .expect("a traced fiber receive retains its live label");
                    (
                        trace_message,
                        crate::OwnedSeqTraceToken::new(label, metadata),
                    )
                });
                assert!(
                    roles.next().is_none(),
                    "a fiber receive consumes every declared cohort role"
                );
                Ok(Some((
                    PreparedResidentFiberReceiveRemoval {
                        removal: PreparedResidentReceiveRemoval {
                            generation,
                            prepared_rare,
                            live_token: trace.is_some(),
                        },
                        fiber_wake_timer,
                    },
                    message,
                    trace,
                    watched_index,
                    kind,
                )))
            })
            .map_err(ResidentFiberReceivePreparationFailure::Candidate)??;
        let Some((removal, message, trace, watched_index, kind)) = prepared else {
            process
                .inbox
                .advance_resident_receive_candidate(&candidate)
                .map_err(ResidentFiberReceivePreparationFailure::Candidate)?;
            return Ok(ResidentFiberReceivePreparation::Advanced);
        };
        Ok(ResidentFiberReceivePreparation::Matched {
            removal,
            message,
            trace,
            watched_index,
            kind,
        })
    }

    /// Inspect one bounded step of an independently cursor-selected native
    /// mailbox await.
    ///
    /// A nonmatch advances only the purpose cursor. A match atomically moves
    /// the payload into the process's one named mailbox-await root and leaves
    /// a nil placeholder at the exact inbox coordinate. The trace token and
    /// its label remain in that inbox entry until terminal commit.
    #[doc(hidden)]
    pub fn prepare_next_selected_mailbox_await(
        &self,
        process: &mut Process,
        generation: core::num::NonZeroU64,
        watched: &[DreamRef],
    ) -> Result<ResidentMailboxAwaitPreparation, ResidentMailboxAwaitPreparationFailure> {
        let Some(candidate) = process
            .next_selected_mailbox_await_candidate(generation)
            .map_err(ResidentMailboxAwaitPreparationFailure::Candidate)?
        else {
            return Ok(ResidentMailboxAwaitPreparation::Empty);
        };
        let classified = process
            .inbox
            .with_resident_mailbox_await_candidate_words(&candidate, |payload, live_trace| {
                let mut matched = None;
                self.with_term_ref(payload, &mut |message| {
                    matched = Some(resident_mailbox_await_match(message, watched));
                })
                .map_err(ResidentMailboxAwaitPreparationFailure::Term)?;
                let watched_index = matched
                    .expect("one successful mailbox-await lend invokes its reader")
                    .map_err(ResidentMailboxAwaitPreparationFailure::Projection)?;
                Ok::<_, ResidentMailboxAwaitPreparationFailure>((
                    watched_index,
                    live_trace.is_some(),
                ))
            })
            .map_err(ResidentMailboxAwaitPreparationFailure::Candidate)??;
        let (Some(watched_index), live_token) = classified else {
            process
                .advance_selected_mailbox_await_candidate(generation, &candidate)
                .map_err(ResidentMailboxAwaitPreparationFailure::Candidate)?;
            return Ok(ResidentMailboxAwaitPreparation::Advanced);
        };
        process
            .claim_selected_mailbox_await_candidate(generation, candidate, live_token)
            .map_err(ResidentMailboxAwaitPreparationFailure::Candidate)?;
        Ok(ResidentMailboxAwaitPreparation::Matched { watched_index })
    }

    /// Lend the exact matched-message root through one lexical owner borrow.
    /// The callback cannot retain the resident view or any nested projection.
    #[doc(hidden)]
    pub fn with_selected_mailbox_await_message<R>(
        &self,
        process: &Process,
        generation: core::num::NonZeroU64,
        read: impl for<'term> FnOnce(RegionSetTermRef<'term>) -> R,
    ) -> Result<R, ResidentMailboxAwaitProjectionFailure> {
        let word = process
            .selected_mailbox_await_message_word(generation)
            .ok_or(ResidentMailboxAwaitProjectionFailure::State)?;
        let mut read = Some(read);
        let mut output = None;
        self.with_term_ref(word, &mut |message| {
            output =
                Some(read.take().expect(
                    "the mailbox-await lender invokes one lexical callback",
                )(message));
        })
        .map_err(ResidentMailboxAwaitProjectionFailure::Term)?;
        Ok(output.expect("one successful mailbox-await lend invokes its callback"))
    }

    /// Prepare the sole receive-trace source for one matched mailbox await.
    ///
    /// A live token detaches the process-owned message root and its private
    /// inbox label as one immutable cohort. The message stays in its named
    /// process root and the token stays behind the exact removal proof until
    /// terminal commit. Successful preparation, including the no-trace case,
    /// closes this one-shot boundary so destination retries retain the
    /// returned owners instead of reprojecting or replaying the event.
    #[doc(hidden)]
    pub fn prepare_selected_mailbox_await_receive_trace(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        generation: core::num::NonZeroU64,
    ) -> Result<
        Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        ResidentMailboxAwaitReceiveTracePreparationFailure,
    > {
        let trace = process
            .with_selected_mailbox_await_receive_trace_words(generation, |message, live_trace| {
                let Some((label, metadata)) = live_trace else {
                    return Ok(None);
                };
                let cohort = self
                    .detach_owned_term_cohort(lease, &[message, label])
                    .map_err(ResidentMailboxAwaitReceiveTracePreparationFailure::Detach)?;
                let mut roles = cohort.into_terms();
                let message = roles
                    .next()
                    .expect("a mailbox-await trace cohort retains its message");
                let label = roles
                    .next()
                    .expect("a mailbox-await trace cohort retains its live label");
                assert!(
                    roles.next().is_none(),
                    "a mailbox-await trace cohort consumes every declared role"
                );
                Ok(Some((
                    message,
                    crate::OwnedSeqTraceToken::new(label, metadata),
                )))
            })
            .map_err(ResidentMailboxAwaitReceiveTracePreparationFailure::Candidate)??;
        process
            .mark_selected_mailbox_await_receive_trace_prepared(generation)
            .map_err(ResidentMailboxAwaitReceiveTracePreparationFailure::Candidate)?;
        Ok(trace)
    }

    /// Detach every role required by one selected ordinary send exactly once.
    ///
    /// The message root is deliberately repeated for payload publication,
    /// each ordinary trace route, and the sequential trace event. A live token
    /// similarly repeats its label for payload propagation and event shaping.
    /// The GC cohort detach preserves aliases and one immutable backing across
    /// those purpose roles. The sender's sequential clock commits only after
    /// every role and retained carrier has formed successfully.
    #[doc(hidden)]
    pub fn start_exact_resident_send_source_detach(
        &self,
        process: &Process,
        lease: &SchedulerTermLease,
        message: ExecutionWord,
        ordinary_trace_count: usize,
        seq_trace_effect: ResidentSendSeqTraceEffect,
        authored_trace_target: Option<ResidentSendAuthoredTargetSource>,
    ) -> Result<ResidentSendSourceDetachSession, ResidentSendSourcePreparationFailure> {
        let include_seq_trace = seq_trace_effect.advances();
        let sequential_roles = if include_seq_trace { 3 } else { 0 };
        let authored_trace_target_count = if authored_trace_target.is_some() {
            ordinary_trace_count
        } else {
            0
        };
        let max_roles = ordinary_trace_count
            .checked_add(1)
            .and_then(|count| count.checked_add(sequential_roles))
            .and_then(|count| count.checked_add(authored_trace_target_count))
            .ok_or(ResidentSendSourcePreparationFailure::Storage)?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(max_roles)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let ordinary_trace_messages = Vec::new();
        let mut ordinary_trace_messages = ordinary_trace_messages;
        ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let mut authored_trace_targets = Vec::new();
        authored_trace_targets
            .try_reserve_exact(authored_trace_target_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let prepared_token = include_seq_trace
            .then(|| process.prepare_resident_seq_trace_for_bounded_send())
            .flatten();
        roots.push(message);
        if let Some(prepared) = &prepared_token {
            roots.push(prepared.fanout_parts().0);
        }
        roots.extend(std::iter::repeat_n(message, ordinary_trace_count));
        if let Some(prepared) = &prepared_token {
            roots.push(message);
            roots.push(prepared.fanout_parts().0);
        }
        if let Some(target) = authored_trace_target {
            roots.extend(std::iter::repeat_n(
                target.word,
                authored_trace_target_count,
            ));
        }
        let detach = self
            .start_owned_term_cohort_detach(lease, &roots)
            .map_err(ResidentSendSourcePreparationFailure::Detach)?;
        Ok(ResidentSendSourceDetachSession {
            detach: Some(detach),
            payload: ResidentSendDetachPayload::Resident,
            prepared_token,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count,
            authored_trace_targets,
        })
    }

    /// Detach every role required by one selected port send exactly once.
    ///
    /// A command's lexical message has shape `{Sender, {command, Data}}`, and
    /// only `Data` enters that port effect. Close, connect, and bad-signal
    /// operations have no command-data role. The whole lexical message is
    /// repeated for its optional send/2 return, every ordinary trace route,
    /// and the single sequential SEND event. No delivery token is attached to
    /// a port operation.
    #[doc(hidden)]
    pub fn start_exact_resident_port_send_source_detach(
        &self,
        process: &Process,
        lease: &SchedulerTermLease,
        message: ExecutionWord,
        project_command_data: bool,
        include_message_return: bool,
        ordinary_trace_count: usize,
        seq_trace_effect: ResidentSendSeqTraceEffect,
    ) -> Result<ResidentSendSourceDetachSession, ResidentSendSourcePreparationFailure> {
        let command_data = if project_command_data {
            let mut command = self.nil();
            if !self
                .project_tuple_element_into(message, 1, &mut command)
                .map_err(ResidentSendSourcePreparationFailure::Projection)?
            {
                return Err(ResidentSendSourcePreparationFailure::ShapeChanged);
            }
            let mut data = self.nil();
            if !self
                .project_tuple_element_into(command, 1, &mut data)
                .map_err(ResidentSendSourcePreparationFailure::Projection)?
            {
                return Err(ResidentSendSourcePreparationFailure::ShapeChanged);
            }
            Some(data)
        } else {
            None
        };

        let prepared_token = seq_trace_effect
            .advances()
            .then(|| process.prepare_resident_seq_trace_for_bounded_send())
            .flatten();
        let sequential_roles = if prepared_token.is_some() { 2 } else { 0 };
        let role_count = ordinary_trace_count
            .checked_add(usize::from(project_command_data))
            .and_then(|count| count.checked_add(usize::from(include_message_return)))
            .and_then(|count| count.checked_add(sequential_roles))
            .ok_or(ResidentSendSourcePreparationFailure::Storage)?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(role_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let mut ordinary_trace_messages = Vec::new();
        ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;

        if let Some(data) = command_data {
            roots.push(data);
        }
        if include_message_return {
            roots.push(message);
        }
        roots.extend(std::iter::repeat_n(message, ordinary_trace_count));
        if let Some(prepared) = &prepared_token {
            roots.push(message);
            roots.push(prepared.fanout_parts().0);
        }
        debug_assert_eq!(roots.len(), role_count);
        let detach = self
            .start_owned_term_cohort_detach(lease, &roots)
            .map_err(ResidentSendSourcePreparationFailure::Detach)?;
        Ok(ResidentSendSourceDetachSession {
            detach: Some(detach),
            payload: ResidentSendDetachPayload::Port {
                project_command_data,
                include_message_return,
            },
            prepared_token,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count: 0,
            authored_trace_targets: Vec::new(),
        })
    }

    /// Start one bounded selected send from an already-owned payload.
    ///
    /// Only the running sender's sequential-trace label remains resident. The
    /// application payload stays move-only inside the returned transaction,
    /// and its immutable clones are minted only after every resident label
    /// role is ready. A tokenless send therefore needs no lower resident
    /// detach while retaining the same one-shot publication terminal.
    #[doc(hidden)]
    pub fn start_owned_resident_send_source_detach(
        &self,
        process: &Process,
        lease: &SchedulerTermLease,
        source: OwnedTerm,
        ordinary_trace_count: usize,
        seq_trace_effect: ResidentSendSeqTraceEffect,
    ) -> Result<ResidentSendSourceDetachSession, ResidentOwnedSendSourcePreparationFailure> {
        let fail = |source, failure| ResidentOwnedSendSourcePreparationFailure { source, failure };
        let mut ordinary_trace_messages = Vec::new();
        if ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .is_err()
        {
            return Err(fail(source, ResidentSendSourcePreparationFailure::Storage));
        }
        let prepared_token = seq_trace_effect
            .advances()
            .then(|| process.prepare_resident_seq_trace_for_bounded_send())
            .flatten();
        let detach = if let Some(prepared) = &prepared_token {
            let label = prepared.fanout_parts().0;
            let roots = [label, label];
            match self.start_owned_term_cohort_detach(lease, &roots) {
                Ok(detach) => Some(detach),
                Err(failure) => {
                    return Err(fail(
                        source,
                        ResidentSendSourcePreparationFailure::Detach(failure),
                    ));
                }
            }
        } else {
            None
        };
        Ok(ResidentSendSourceDetachSession {
            detach,
            payload: ResidentSendDetachPayload::Owned(source),
            prepared_token,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count: 0,
            authored_trace_targets: Vec::new(),
        })
    }

    /// Advance at most one charged unit of a bounded ordinary-send detach.
    #[doc(hidden)]
    pub fn advance_exact_resident_send_source_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut ResidentSendSourceDetachSession,
    ) -> Result<ResidentSendSourceDetachProgress, ResidentSendSourcePreparationFailure> {
        let Some(detach) = &mut session.detach else {
            return Ok(ResidentSendSourceDetachProgress::Ready { work_charged: 0 });
        };
        self.advance_owned_term_cohort_detach(lease, detach)
            .map(|progress| match progress {
                dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged } => {
                    ResidentSendSourceDetachProgress::Pending { work_charged }
                }
                dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                    work_charged,
                    need,
                } => ResidentSendSourceDetachProgress::NeedCapacity { work_charged, need },
                dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                    placeholder_prepared,
                } => ResidentSendSourceDetachProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                    placeholder_prepared,
                },
                dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                    work_charged,
                } => ResidentSendSourceDetachProgress::NeedEntryAllocation { work_charged },
                dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                    ResidentSendSourceDetachProgress::Ready { work_charged }
                }
            })
            .map_err(ResidentSendSourcePreparationFailure::Detach)
    }

    /// Reserve one unchanged capacity Need without advancing its cursor.
    #[doc(hidden)]
    pub fn reserve_exact_resident_send_source_detach_capacity(
        &self,
        session: &mut ResidentSendSourceDetachSession,
        need: dreamvm_term::RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), ResidentSendSourcePreparationFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ResidentSendSourcePreparationFailure::Detach(
                    dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                        dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                    ),
                ))?;
        self.reserve_owned_term_cohort_detach_capacity(detach, need)
            .map_err(ResidentSendSourcePreparationFailure::Detach)
    }

    /// Add one inventoried placeholder for a rooted Hybrid semantic Need.
    #[doc(hidden)]
    pub fn prepare_exact_resident_send_source_detach_semantic_root(
        &self,
        session: &mut ResidentSendSourceDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), ResidentSendSourcePreparationFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ResidentSendSourcePreparationFailure::Detach(
                    dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                        dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                    ),
                ))?;
        self.prepare_owned_term_cohort_detach_semantic_root(detach, need)
            .map_err(ResidentSendSourcePreparationFailure::Detach)
    }

    /// Fill one already inventoried Hybrid semantic placeholder.
    #[doc(hidden)]
    pub fn fulfill_exact_resident_send_source_detach_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut ResidentSendSourceDetachSession,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), ResidentSendSourcePreparationFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ResidentSendSourcePreparationFailure::Detach(
                    dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                        dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                    ),
                ))?;
        self.fulfill_owned_term_cohort_detach_semantic_root(lease, detach, need)
            .map_err(ResidentSendSourcePreparationFailure::Detach)
    }

    /// Rebind every source-relative receipt after one complete collection.
    #[doc(hidden)]
    pub fn refresh_exact_resident_send_source_detach_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut ResidentSendSourceDetachSession,
    ) -> Result<usize, ResidentSendSourcePreparationFailure> {
        let Some(detach) = &mut session.detach else {
            return Ok(0);
        };
        self.refresh_owned_term_cohort_detach_after_collection(lease, detach)
            .map_err(ResidentSendSourcePreparationFailure::Detach)
    }

    /// Publish a ready bounded source cohort and then commit its send token.
    #[doc(hidden)]
    pub fn finish_exact_resident_send_source_detach(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        session: ResidentSendSourceDetachSession,
    ) -> Result<ResidentSendSources, ResidentSendSourcePreparationFailure> {
        let ResidentSendSourceDetachSession {
            detach,
            payload,
            prepared_token,
            mut ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count,
            mut authored_trace_targets,
        } = session;
        let token_parts = prepared_token
            .as_ref()
            .map(crate::process::PreparedResidentSeqTraceSend::fanout_parts);
        let cohort = match detach {
            Some(detach) => Some(
                self.finish_owned_term_cohort_detach(lease, detach)
                    .map_err(ResidentSendSourcePreparationFailure::Detach)?,
            ),
            None => None,
        };
        let mut roles = cohort.map(OwnedTermCohort::into_terms);
        if let ResidentSendDetachPayload::Port {
            project_command_data,
            include_message_return,
        } = &payload
        {
            let command_data = project_command_data.then(|| {
                roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("one port command retains its command-data role")
            });
            let port_return_message = (*include_message_return).then(|| {
                roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("one returning port send retains its lexical message")
            });
            for _ in 0..ordinary_trace_count {
                ordinary_trace_messages.push(
                    roles
                        .as_mut()
                        .and_then(Iterator::next)
                        .expect("one port send retains every ordinary trace role"),
                );
            }
            let seq_trace_event = token_parts.map(|(_, metadata)| {
                let message = roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("one port send retains its sequential event message");
                let label = roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("one port send retains its sequential event label");
                (message, crate::OwnedSeqTraceToken::new(label, metadata))
            });
            assert_eq!(
                authored_trace_target_count, 0,
                "a port send has no resident authored target source"
            );
            assert!(
                authored_trace_targets.is_empty(),
                "a port send has no detached authored target"
            );
            assert!(
                roles.as_mut().is_none_or(|roles| roles.next().is_none()),
                "one port send consumes every declared source role"
            );
            if let Some(prepared_token) = prepared_token {
                process.commit_resident_seq_trace_for_bounded_send(prepared_token);
            }
            return Ok(ResidentSendSources {
                payload: ResidentSendFinishedPayload::Port(command_data),
                port_return_message,
                ordinary_trace_messages,
                seq_trace_event,
                authored_trace_targets,
            });
        }
        let resident_payload = matches!(&payload, ResidentSendDetachPayload::Resident);
        let payload_message = match payload {
            ResidentSendDetachPayload::Resident => roles
                .as_mut()
                .and_then(Iterator::next)
                .expect("one resident send retains its payload role"),
            ResidentSendDetachPayload::Owned(source) => source,
            ResidentSendDetachPayload::Port { .. } => {
                unreachable!("the port-send source returned through its purpose terminal")
            }
        };
        let delivery_token = token_parts.as_ref().map(|(_, metadata)| {
            let label = roles
                .as_mut()
                .and_then(Iterator::next)
                .expect("one bounded send retains its delivery label role");
            crate::OwnedSeqTraceToken::new(label, metadata.clone())
        });
        if resident_payload {
            for _ in 0..ordinary_trace_count {
                ordinary_trace_messages.push(
                    roles
                        .as_mut()
                        .and_then(Iterator::next)
                        .expect("one resident send retains every ordinary trace role"),
                );
            }
        } else {
            ordinary_trace_messages.extend(std::iter::repeat_n(
                payload_message.clone(),
                ordinary_trace_count,
            ));
        }
        let seq_trace_event = token_parts.map(|(_, metadata)| {
            let message = if resident_payload {
                roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("one resident send retains its sequential event message")
            } else {
                payload_message.clone()
            };
            let label = roles
                .as_mut()
                .and_then(Iterator::next)
                .expect("one bounded send retains its sequential event label");
            (message, crate::OwnedSeqTraceToken::new(label, metadata))
        });
        for _ in 0..authored_trace_target_count {
            authored_trace_targets.push(
                roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("each authored send trace retains its exact target role"),
            );
        }
        assert!(
            roles.as_mut().is_none_or(|roles| roles.next().is_none()),
            "one bounded send consumes every declared source role"
        );
        if let Some(prepared_token) = prepared_token {
            process.commit_resident_seq_trace_for_bounded_send(prepared_token);
        }
        Ok(ResidentSendSources {
            payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                payload_message,
                delivery_token,
            )),
            port_return_message: None,
            ordinary_trace_messages,
            seq_trace_event,
            authored_trace_targets,
        })
    }

    /// Detach every role required by one selected ordinary send exactly once.
    ///
    /// This synchronous compatibility boundary remains available only to
    /// callers whose complete source graph is already detached without a
    /// scheduler-visible continuation.
    #[doc(hidden)]
    pub fn prepare_exact_resident_send_sources(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        message: ExecutionWord,
        ordinary_trace_count: usize,
    ) -> Result<ResidentSendSources, ResidentSendSourcePreparationFailure> {
        let max_roles = ordinary_trace_count
            .checked_add(4)
            .ok_or(ResidentSendSourcePreparationFailure::Storage)?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(max_roles)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let mut ordinary_trace_messages = Vec::new();
        ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        process.with_prepared_resident_seq_trace_for_send(|token| {
            roots.push(message);
            if let Some(token) = token {
                roots.push(token.label);
            }
            roots.extend(std::iter::repeat_n(message, ordinary_trace_count));
            if let Some(token) = token {
                roots.push(message);
                roots.push(token.label);
            }

            let cohort = self
                .detach_owned_term_cohort(lease, &roots)
                .map_err(ResidentSendSourcePreparationFailure::Detach)?;
            let mut roles = cohort.into_terms();
            let payload_message = roles
                .next()
                .expect("one selected send retains its payload role");
            let delivery_token = if let Some(token) = token {
                Some(crate::OwnedSeqTraceToken::new(
                    roles
                        .next()
                        .expect("one selected send retains its delivery label role"),
                    ResidentSeqTraceMetadata::snapshot(token),
                ))
            } else {
                None
            };
            for _ in 0..ordinary_trace_count {
                ordinary_trace_messages.push(
                    roles
                        .next()
                        .expect("one selected send retains every ordinary trace role"),
                );
            }
            let seq_trace_event = token.map(|token| {
                let message = roles
                    .next()
                    .expect("one selected send retains its sequential event message");
                let label = roles
                    .next()
                    .expect("one selected send retains its sequential event label");
                (
                    message,
                    crate::OwnedSeqTraceToken::new(
                        label,
                        ResidentSeqTraceMetadata::snapshot(token),
                    ),
                )
            });
            assert!(
                roles.next().is_none(),
                "one selected send consumes every declared source role"
            );
            Ok(ResidentSendSources {
                payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                    payload_message,
                    delivery_token,
                )),
                port_return_message: None,
                ordinary_trace_messages: std::mem::take(&mut ordinary_trace_messages),
                seq_trace_event,
                authored_trace_targets: Vec::new(),
            })
        })
    }

    /// Detach a runtime-NIF payload and its ordinary trace roles.
    ///
    /// OTP's `enif_send` path participates in ordinary process tracing but
    /// does not emit a sequential SEND event or advance the caller's
    /// sequential trace token. The complete resident cohort is still detached
    /// once so payload and trace roles preserve aliases and immutable backing.
    #[doc(hidden)]
    pub fn prepare_exact_resident_nif_send_sources(
        &self,
        lease: &SchedulerTermLease,
        message: ExecutionWord,
        ordinary_trace_count: usize,
    ) -> Result<ResidentSendSources, ResidentSendSourcePreparationFailure> {
        let root_count = ordinary_trace_count
            .checked_add(1)
            .ok_or(ResidentSendSourcePreparationFailure::Storage)?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(root_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        if roots.capacity() != root_count {
            return Err(ResidentSendSourcePreparationFailure::Storage);
        }
        let mut ordinary_trace_messages = Vec::new();
        ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        if ordinary_trace_messages.capacity() != ordinary_trace_count {
            return Err(ResidentSendSourcePreparationFailure::Storage);
        }
        roots.push(message);
        roots.extend(std::iter::repeat_n(message, ordinary_trace_count));
        let cohort = self
            .detach_owned_term_cohort(lease, &roots)
            .map_err(ResidentSendSourcePreparationFailure::Detach)?;
        let mut roles = cohort.into_terms();
        let payload = roles
            .next()
            .expect("one runtime NIF send retains its payload role");
        ordinary_trace_messages.extend(roles.by_ref());
        assert_eq!(
            ordinary_trace_messages.len(),
            ordinary_trace_count,
            "one runtime NIF send consumes every declared ordinary trace role"
        );
        Ok(ResidentSendSources {
            payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                payload, None,
            )),
            port_return_message: None,
            ordinary_trace_messages,
            seq_trace_event: None,
            authored_trace_targets: Vec::new(),
        })
    }

    /// Prepare one already-owned native payload for the shared send terminal.
    ///
    /// The application source remains the canonical selected [`OwnedTerm`].
    /// Immutable owner clones name the payload, ordinary trace, and sequential
    /// trace roles. Only the process-owned sequential label is detached under
    /// the current lease. Any rejection returns the exact caller source and
    /// leaves the sender token and clock unchanged.
    #[doc(hidden)]
    pub fn prepare_owned_resident_send_sources(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        source: OwnedTerm,
        ordinary_trace_count: usize,
    ) -> Result<ResidentSendSources, ResidentOwnedSendSourcePreparationFailure> {
        let fail = |source, failure| ResidentOwnedSendSourcePreparationFailure { source, failure };
        let mut ordinary_trace_messages = Vec::new();
        if ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .is_err()
        {
            return Err(fail(source, ResidentSendSourcePreparationFailure::Storage));
        }
        process.with_prepared_resident_seq_trace_for_send(|token| {
            let mut label_roles = Vec::new();
            if label_roles.try_reserve_exact(2).is_err() {
                return Err(fail(source, ResidentSendSourcePreparationFailure::Storage));
            }
            if let Some(token) = token {
                label_roles.push(token.label);
                label_roles.push(token.label);
            }
            let labels = if label_roles.is_empty() {
                None
            } else {
                match self.detach_owned_term_cohort(lease, &label_roles) {
                    Ok(labels) => Some(labels),
                    Err(failure) => {
                        return Err(fail(
                            source,
                            ResidentSendSourcePreparationFailure::Detach(failure),
                        ));
                    }
                }
            };

            ordinary_trace_messages
                .extend(std::iter::repeat_n(source.clone(), ordinary_trace_count));
            let (delivery_token, seq_trace_event) = match (token, labels) {
                (None, None) => (None, None),
                (Some(token), Some(labels)) => {
                    let mut labels = labels.into_terms();
                    let delivery_label = labels
                        .next()
                        .expect("one native send retains its delivery label");
                    let event_label = labels
                        .next()
                        .expect("one native send retains its sequential event label");
                    assert!(labels.next().is_none());
                    (
                        Some(crate::OwnedSeqTraceToken::new(
                            delivery_label,
                            ResidentSeqTraceMetadata::snapshot(token),
                        )),
                        Some((
                            source.clone(),
                            crate::OwnedSeqTraceToken::new(
                                event_label,
                                ResidentSeqTraceMetadata::snapshot(token),
                            ),
                        )),
                    )
                }
                _ => unreachable!("one live send token detaches exactly two label roles"),
            };
            Ok(ResidentSendSources {
                payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                    source,
                    delivery_token,
                )),
                port_return_message: None,
                ordinary_trace_messages: std::mem::take(&mut ordinary_trace_messages),
                seq_trace_event,
                authored_trace_targets: Vec::new(),
            })
        })
    }

    /// Prepare an already-owned Rustler NIF payload without sequential trace.
    ///
    /// ERTS's null-message-environment send attaches `undefined` to the
    /// delivery and does not advance or emit the caller's sequential token.
    /// Immutable owner clones supply the ordinary trace roles while retaining
    /// exact aliasing with the payload.
    #[doc(hidden)]
    pub fn prepare_owned_resident_nif_send_sources(
        &self,
        source: OwnedTerm,
        ordinary_trace_count: usize,
    ) -> Result<ResidentSendSources, ResidentOwnedSendSourcePreparationFailure> {
        let mut ordinary_trace_messages = Vec::new();
        if ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .is_err()
        {
            return Err(ResidentOwnedSendSourcePreparationFailure {
                source,
                failure: ResidentSendSourcePreparationFailure::Storage,
            });
        }
        ordinary_trace_messages.extend(std::iter::repeat_n(source.clone(), ordinary_trace_count));
        Ok(ResidentSendSources {
            payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                source, None,
            )),
            port_return_message: None,
            ordinary_trace_messages,
            seq_trace_event: None,
            authored_trace_targets: Vec::new(),
        })
    }

    /// Prepare and detach one exact receive source under one running inventory.
    ///
    /// The purpose terminal is called only by the scheduler's sealed
    /// `RunningRootInventory` projection. The opaque candidate selects the
    /// inventoried mailbox word directly; no mutable interpreter destination
    /// is consulted. Payload and label words remain inside this process-owned
    /// operation; only detached owners and the rootless removal proof return.
    #[doc(hidden)]
    pub fn prepare_exact_resident_receive_removal(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        candidate: &crate::ResidentReceiveCandidate,
        identity_domain: &VmIdentityDomain,
    ) -> Result<
        (
            PreparedResidentReceiveRemoval,
            Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        ),
        ResidentReceiveRemovalPreparationFailure,
    > {
        let generation = candidate.generation();
        let rare_is_none = process.rare.is_none();
        process
            .inbox
            .with_resident_receive_candidate_words(candidate, |payload, live_trace| {
                let prepared_rare = if live_trace.is_some() && rare_is_none {
                    Some(
                        crate::process::ProcessRareStateBox::try_new(identity_domain.clone())
                            .map_err(ResidentReceiveRemovalPreparationFailure::ColdState)?,
                    )
                } else {
                    None
                };
                let trace = match live_trace {
                    None => None,
                    Some((label, metadata)) => {
                        let cohort = self
                            .detach_owned_term_cohort(lease, &[payload, label])
                            .map_err(ResidentReceiveRemovalPreparationFailure::Detach)?;
                        let mut roles = cohort.into_terms();
                        let message = roles
                            .next()
                            .expect("a selected receive cohort retains its message");
                        let label = roles
                            .next()
                            .expect("a selected receive cohort retains its live label");
                        assert!(
                            roles.next().is_none(),
                            "a selected receive cohort consumes every declared role"
                        );
                        Some((message, crate::OwnedSeqTraceToken::new(label, metadata)))
                    }
                };
                Ok((
                    PreparedResidentReceiveRemoval {
                        generation,
                        prepared_rare,
                        live_token: trace.is_some(),
                    },
                    trace,
                ))
            })
            .map_err(|_| ResidentReceiveRemovalPreparationFailure::StaleCandidate)?
    }
}

/// Purpose-only selected term lender for one native mailbox detach.
///
/// The wrapper exposes no lexical reads, raw words, heap mutation, or storage
/// owner. Its higher-ranked callback lifetime prevents retention.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentNativeMailboxTermScope<'scope>(&'scope dyn ProcessTermLender);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentNativeMailboxTermScope<'_> {
    /// Detach the current message and optional live label as one exact cohort.
    #[doc(hidden)]
    pub fn take(
        self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        _identity_domain: &VmIdentityDomain,
    ) -> Result<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
        ResidentNativeMailboxTakeFailure,
    > {
        take_native_mailbox_message_owned_from(process, self.0, lease, NativeMailboxTakeMode::Any)
            .map(|message| message.map(|(message, token, _)| (message, token)))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum NativeMailboxTakeMode<'refs> {
    Any,
    Refs { refs: &'refs [DreamRef], strict_gen_call: bool },
}

/// One receive-trace hook resolved against an exact live resident.
///
/// Resolution belongs to the physical resident backend. Invocation belongs to
/// the already-bound [`ResidentOps`] facade so a current process retains its
/// exact heap controller through trace re-entry.
#[doc(hidden)]
pub struct PreparedReceiveTrace {
    hook: crate::table::ReceiveTraceHook,
    target: Pid,
}

impl PreparedReceiveTrace {
    #[doc(hidden)]
    #[must_use]
    pub const fn new(hook: crate::table::ReceiveTraceHook, target: Pid) -> Self {
        Self { hook, target }
    }

    #[doc(hidden)]
    pub fn invoke(self, residents: &mut ResidentOps<'_>, message: &Term) {
        (self.hook)(residents, &self.target, message);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn take_native_mailbox_message_owned_from(
    process: &mut Process,
    heap: &dyn ProcessTermLender,
    lease: &SchedulerTermLease,
    mode: NativeMailboxTakeMode<'_>,
) -> Result<
    Option<(
        OwnedTerm,
        Option<crate::OwnedSeqTraceToken>,
        Option<(usize, ResidentFiberReceiveMatchKind)>,
    )>,
    ResidentNativeMailboxTakeFailure,
> {
    let request = match process.resident_native_mailbox_detach_request() {
        Some(request) => {
            let matching_mode =
                process.with_resident_native_mailbox_detach_mut(request, |session| {
                    matches!(
                        (&session.candidate, mode),
                        (
                            ResidentNativeMailboxCandidate::Any(_),
                            NativeMailboxTakeMode::Any
                        ) | (
                            ResidentNativeMailboxCandidate::Refs(_, _, _),
                            NativeMailboxTakeMode::Refs { .. }
                        )
                    )
                })?;
            if !matching_mode {
                return Err(ResidentNativeMailboxTakeFailure::SlotOccupied);
            }
            request
        }
        None => {
            let (candidate, detach, live_token) = match mode {
                NativeMailboxTakeMode::Any => {
                    let candidate = process
                        .inbox
                        .next_resident_receive_candidate()
                        .map_err(|_| ResidentNativeMailboxTakeFailure::StaleCandidate)?;
                    let Some(candidate) = candidate else {
                        return Ok(None);
                    };
                    let (detach, live_token) = process
                        .inbox
                        .with_resident_fiber_receive_candidate_words(
                            &candidate,
                            |payload, live_trace| {
                                let live_token = live_trace.is_some();
                                let roots =
                                    [payload, live_trace.map_or(payload, |(label, _)| label)];
                                let root_count = 1 + usize::from(live_token);
                                heap.start_owned_term_cohort_detach(lease, &roots[..root_count])
                                    .map(|detach| (detach, live_token))
                                    .map_err(ResidentNativeMailboxTakeFailure::Detach)
                            },
                        )
                        .map_err(|_| ResidentNativeMailboxTakeFailure::StaleCandidate)??;
                    (
                        ResidentNativeMailboxCandidate::Any(candidate),
                        detach,
                        live_token,
                    )
                }
                NativeMailboxTakeMode::Refs { refs, strict_gen_call } => {
                    let Some(candidate) = process.next_selected_native_ref_candidate()? else {
                        return Ok(None);
                    };
                    let prepared = process
                        .inbox
                        .with_resident_mailbox_await_candidate_words(
                            &candidate,
                            |payload, live_trace| {
                                let mut matched = None;
                                heap.with_term_ref(payload, &mut |message| {
                                    matched = Some(resident_fiber_receive_match(
                                        message,
                                        ResidentFiberReceiveSelection::Refs(refs),
                                    ));
                                })
                                .map_err(ResidentNativeMailboxTakeFailure::Term)?;
                                let Some((watched_index, kind)) = matched
                                    .expect("one successful native ref lend invokes its reader")
                                    .map_err(ResidentNativeMailboxTakeFailure::Projection)?
                                else {
                                    return Ok(None);
                                };
                                if strict_gen_call
                                    && kind == ResidentFiberReceiveMatchKind::Other
                                {
                                    return Ok(None);
                                }
                                let live_token = live_trace.is_some();
                                let roots =
                                    [payload, live_trace.map_or(payload, |(label, _)| label)];
                                let root_count = 1 + usize::from(live_token);
                                heap.start_owned_term_cohort_detach(lease, &roots[..root_count])
                                    .map(|detach| Some((detach, live_token, watched_index, kind)))
                                    .map_err(ResidentNativeMailboxTakeFailure::Detach)
                            },
                        )
                        .map_err(|_| ResidentNativeMailboxTakeFailure::StaleCandidate)??;
                    let Some((detach, live_token, watched_index, kind)) = prepared else {
                        process.advance_selected_native_ref_candidate(&candidate)?;
                        return Err(ResidentNativeMailboxTakeFailure::Pending { work_charged: 1 });
                    };
                    (
                        ResidentNativeMailboxCandidate::Refs(candidate, watched_index, kind),
                        detach,
                        live_token,
                    )
                }
            };
            let request = process.prepare_resident_native_mailbox_detach_slot()?;
            let session = ResidentNativeMailboxDetachSession {
                detach,
                candidate,
                live_token,
            };
            process.install_resident_native_mailbox_detach(request, session);
            return Err(ResidentNativeMailboxTakeFailure::Pending { work_charged: 0 });
        }
    };

    let refresh = process.with_resident_native_mailbox_detach_mut(request, |session| {
        heap.refresh_owned_term_cohort_detach_after_collection(lease, &mut session.detach)
    });
    let refresh_work = settle_native_mailbox_detach_operation(process, request, refresh)?;
    let advance = process.with_resident_native_mailbox_detach_mut(request, |session| {
        heap.advance_owned_term_cohort_detach(lease, &mut session.detach)
    });
    let progress = settle_native_mailbox_detach_operation(process, request, advance)?;
    let charged = |work: usize| {
        refresh_work
            .checked_add(work)
            .expect("one native-mailbox detach charge fits usize")
    };
    match progress {
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
        | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation { work_charged } => {
            Err(ResidentNativeMailboxTakeFailure::Pending {
                work_charged: charged(work_charged),
            })
        }
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity { work_charged, need } => {
            let reserve = process.with_resident_native_mailbox_detach_mut(request, |session| {
                heap.reserve_owned_term_cohort_detach_capacity(&mut session.detach, need)
            });
            settle_native_mailbox_detach_operation(process, request, reserve)?;
            Err(ResidentNativeMailboxTakeFailure::Pending {
                work_charged: charged(work_charged),
            })
        }
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
            work_charged,
            need,
            placeholder_prepared,
        } => {
            let semantic = process.with_resident_native_mailbox_detach_mut(request, |session| {
                if placeholder_prepared {
                    heap.fulfill_owned_term_cohort_detach_semantic_root(
                        lease,
                        &mut session.detach,
                        &need,
                    )
                } else {
                    heap.prepare_owned_term_cohort_detach_semantic_root(&mut session.detach, &need)
                }
            });
            settle_native_mailbox_detach_operation(process, request, semantic)?;
            Err(ResidentNativeMailboxTakeFailure::Pending {
                work_charged: charged(work_charged),
            })
        }
        dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged: _ } => {
            let session = process.take_resident_native_mailbox_detach(request)?;
            let ResidentNativeMailboxDetachSession {
                detach,
                candidate,
                live_token,
            } = session;
            let cohort = heap
                .finish_owned_term_cohort_detach(lease, detach)
                .map_err(ResidentNativeMailboxTakeFailure::Detach)?;
            let mut roles = cohort.into_terms();
            let payload = roles
                .next()
                .expect("one native-mailbox detach retains its payload role");
            let live_label = if live_token {
                Some(
                    roles
                        .next()
                        .expect("one live native token retains its label role"),
                )
            } else {
                None
            };
            assert!(
                roles.next().is_none(),
                "one native-mailbox detach consumes every declared role"
            );
            let (token, kind) = match candidate {
                ResidentNativeMailboxCandidate::Any(candidate) => (
                    process.inbox.commit_resident_receive_candidate(candidate),
                    None,
                ),
                ResidentNativeMailboxCandidate::Refs(candidate, watched_index, kind) => {
                    let token = process
                        .inbox
                        .commit_resident_native_ref_candidate(candidate)
                        .map_err(|_| ResidentNativeMailboxTakeFailure::StaleCandidate)?;
                    process.clear_selected_native_ref_scan();
                    (token, Some((watched_index, kind)))
                }
            };
            let token = token.into_seq_trace_token();
            let trace = match token {
                ResidentInboxMsgToken::Undefined => {
                    assert!(!live_token);
                    None
                }
                ResidentInboxMsgToken::Nil => {
                    assert!(!live_token);
                    process.flags.seq_trace_token = None;
                    None
                }
                ResidentInboxMsgToken::Token(token) => {
                    assert!(live_token);
                    let metadata = ResidentSeqTraceMetadata::snapshot(&token);
                    let arriving_serial = metadata.arriving_serial();
                    let rare = process
                        .rare
                        .as_deref_mut()
                        .expect("one native-mailbox slot preallocates receiver cold state");
                    rare.seq_trace_lastcnt = arriving_serial;
                    if arriving_serial > rare.seq_trace_clock {
                        rare.seq_trace_clock = arriving_serial;
                    }
                    process.flags.seq_trace_token = Some(token);
                    Some(crate::OwnedSeqTraceToken::new(
                        live_label.expect("one live token detaches its exact label"),
                        metadata,
                    ))
                }
                ResidentInboxMsgToken::MonitorDown(_) => {
                    unreachable!("the inbox terminal unwraps monitor-DOWN metadata")
                }
            };
            Ok(Some((payload, trace, kind)))
        }
    }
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
            #[cfg(feature = "term-heap-kernel-migration")]
            current_heap: None,
            _thread_bound: PhantomData,
        };
        run(&mut residents)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[inline]
    fn addresses_current(&self, pid: &Pid) -> bool {
        let Some(current) = self.current else {
            return false;
        };
        let domain = self.backend.identity_domain();
        let Some(candidate_parts) = pid.local_parts(domain) else {
            return false;
        };
        let current_parts = current
            .pid
            .local_parts(domain)
            .expect("ResidentOps validates current-pid provenance when it binds");
        candidate_parts == current_parts
    }

    fn process_heap_observation(&self, pid: &Pid) -> Option<ProcessHeapObservation> {
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.addresses_current(pid) {
            if let Some(heap) = self.current_heap.as_deref() {
                return Some(heap.observation());
            }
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
        let mut backend = CallbackBackend { context, callbacks };
        Self::with_backend(&mut backend, current, run)
    }

    /// Run one callback-backed operation beside the exact current heap scope.
    ///
    /// This is the higher-ranked counterpart of
    /// [`Self::bind_callbacks_with_current_heap`] for off-slot services. The
    /// callback cannot retain either resident or heap authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn with_callbacks_with_current_heap<C, R>(
        context: &mut C,
        callbacks: &ResidentCallbacks<C>,
        current: CurrentResident<'_>,
        current_heap: &ProcessTermContext<'_>,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R,
    ) -> R {
        let mut backend = CallbackBackend { context, callbacks };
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
            #[cfg(feature = "term-heap-kernel-migration")]
            current_heap: None,
            _thread_bound: PhantomData,
        }
    }

    /// Bind callbacks beside the exact current process's heap controller.
    ///
    /// The controller remains borrowed from the scheduler's active slot and
    /// supplies only scalar observation and named policy updates. The resident
    /// backend continues to own nonheap process state and every peer lookup.
    #[cfg(feature = "term-heap-kernel-migration")]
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
            #[cfg(feature = "term-heap-kernel-migration")]
            current_heap: None,
            _thread_bound: PhantomData,
        }
    }

    /// Borrow the exact current pid when the scheduler installed one.
    #[must_use]
    pub fn current_pid(&self) -> Option<&Pid> {
        self.current.as_ref().map(CurrentResident::pid)
    }

    /// Reserve one exact current-process mailbox publication and mint its
    /// inert destination slots under the already-bound heap controller.
    ///
    /// The returned transaction exposes no word or slot. Its only fill
    /// terminal consumes a prepared GC installer for this same process.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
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
            .as_deref()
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[cfg(feature = "term-heap-kernel-migration")]
    fn detach_exact_current_resident_message_with_intent(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
        intent: ResidentMessageTokenIntent,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection> {
        let current = self
            .current
            .expect("resident message detachment requires one exact current process");
        let heap = self.current_heap.expect(
            "resident message detachment requires the scheduler-bound current heap controller",
        );
        visit_process_by_key_mut_owned(self.backend, current.key, |process| {
            heap.detach_exact_current_message(
                process.expect("the exact current resident remains seated during detachment"),
                lease,
                payload,
                io_reply_tag,
                priority,
                intent,
            )
        })
    }

    /// Detach one exact-current user message after atomically advancing its
    /// source sequence-trace token.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn detach_exact_current_user_message(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection> {
        self.detach_exact_current_resident_message_with_intent(
            lease,
            payload,
            io_reply_tag,
            priority,
            ResidentMessageTokenIntent::User,
        )
    }

    /// Detach one exact-current system message while preserving the receiver's
    /// installed sequence-trace token.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn detach_exact_current_preserving_message(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection> {
        self.detach_exact_current_resident_message_with_intent(
            lease,
            payload,
            io_reply_tag,
            priority,
            ResidentMessageTokenIntent::Preserve,
        )
    }

    /// Detach one exact-current tokenless message which resets the receiver's
    /// installed sequence-trace token.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn detach_exact_current_resetting_message(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        io_reply_tag: &AtomIndex,
        priority: bool,
    ) -> Result<ResidentStagedMessage, RegionSetFragmentDetachRejection> {
        self.detach_exact_current_resident_message_with_intent(
            lease,
            payload,
            io_reply_tag,
            priority,
            ResidentMessageTokenIntent::Reset,
        )
    }

    /// Reserve one exact current-process signal publication and mint its inert
    /// role slots. The scheduler must next supply the complete RootInventory
    /// cohort install; this process facade exposes no mutable slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_exact_current_resident_signal(
        &mut self,
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<PreparedResidentSignalPublication, ResidentSignalPublicationPreparationError> {
        let pid = self
            .current_pid()
            .cloned()
            .expect("resident signal preparation requires one exact current process");
        let placeholder = self
            .current_heap
            .expect("resident signal preparation requires the exact current heap controller")
            .nil();
        self.write_process(&pid, |process| {
            process
                .expect("the exact current resident remains seated during signal preparation")
                .prepare_resident_signal_publication(placeholder, recipe)
        })
    }

    /// Lend one current-process word to an exact lexical term reader.
    ///
    /// This operation is valid only on the scheduler facade bound beside the
    /// exact current heap controller. Constructed and heapless callback
    /// facades must not call it. The callback cannot retain the view or any
    /// nested child projection.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Install an ordinary process alias.
    pub fn insert_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        self.backend.insert_alias(alias, owner)
    }

    /// Install a priority process alias.
    pub fn insert_priority_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        self.backend.insert_priority_alias(alias, owner)
    }

    /// Resolve a process alias to an owned pid.
    #[must_use]
    pub fn resolve_alias(&self, alias: &DreamRef) -> Option<Pid> {
        self.backend.resolve_alias(alias)
    }

    /// Whether an alias is currently a priority alias.
    #[must_use]
    pub fn is_priority_alias(&self, alias: &DreamRef) -> bool {
        self.backend.is_priority_alias(alias)
    }

    /// Remove a process alias and return its former owner.
    pub fn remove_alias(&mut self, alias: &DreamRef) -> Option<Pid> {
        self.backend.remove_alias(alias)
    }

    /// Deliver a BEAM send through the canonical resolver.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the destination is not a valid send target
    /// or its exact local admission cannot be acquired.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_send(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
    ) -> Result<Option<Pid>, SendError> {
        self.backend
            .deliver_send(caller, to, msg, wake_target_on_success)
    }

    /// Deliver a priority-aware BEAM send through the canonical resolver.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the destination is not a valid send target
    /// or its exact local admission cannot be acquired.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_send_prio(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
        priority: bool,
    ) -> Result<Option<Pid>, SendError> {
        self.backend
            .deliver_send_prio(caller, to, msg, wake_target_on_success, priority)
    }

    /// Deliver a resident-local message without exposing the receiver.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(&mut self, target: &Pid, msg: Term) -> bool {
        self.backend.send(target, msg)
    }

    /// Deliver an already-routed message.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_routed(&mut self, target: &Pid, msg: Term) -> bool {
        self.backend.deliver_routed(target, msg)
    }

    /// Deliver an external message and publish its wake obligation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_external(&mut self, target: &Pid, msg: Term) -> bool {
        self.backend.deliver_external(target, msg)
    }

    /// Deliver the NIL-token exit message produced by a closing port.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_exit_reset(&mut self, target: &Pid, msg: Term) -> Option<Pid> {
        self.backend.deliver_exit_reset(target, msg)
    }

    /// Attempt the no-observability resident-local send fast path.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_deliver_local_pid_user_fast(
        &mut self,
        caller: &Pid,
        target: &Pid,
        msg: &Term,
    ) -> FastSend {
        self.backend
            .try_deliver_local_pid_user_fast(caller, target, msg)
    }

    /// Reserve a Rustler-compatible NIF send.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_nif_send(&mut self, caller: &Pid, target: &Pid) -> Option<PreparedNifSend> {
        self.backend.prepare_nif_send(caller, target)
    }

    /// Stage the trace half of a prepared NIF send.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stage_prepared_nif_send_trace(
        &self,
        prepared: &PreparedNifSend,
        tracer: &Pid,
        event: &Term,
    ) -> bool {
        self.backend
            .stage_prepared_nif_send_trace(prepared, tracer, event)
    }

    /// Commit a previously admitted NIF send.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn commit_nif_send(&mut self, prepared: PreparedNifSend, msg: &Term) {
        self.backend.commit_nif_send(prepared, msg);
    }

    /// Reserve a send from a process-independent native callback.
    ///
    /// OTP runs a resource destructor in a no-process NIF environment, so this
    /// admits the target exactly as [`Self::prepare_nif_send`] does but asks no
    /// caller-liveness question and stages no sender trace. Pair it with
    /// [`Self::commit_nif_send`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_nif_callback_send(&mut self, target: &Pid) -> Option<PreparedNifSend> {
        self.backend.prepare_nif_callback_send(target)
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

    /// Return the compiler capability used to validate trace match specs
    /// before a trace registry can publish them.
    #[must_use]
    pub fn trace_match_spec_validator(&self) -> Option<TraceMatchSpecValidator> {
        self.backend.trace_match_spec_validator()
    }

    /// Return the post-publication trace code barrier, if installed.
    ///
    /// A successful `trace_pattern` publication invokes this so native code
    /// regions compiled before the mutation deopt at their next guarded
    /// external-call site instead of running blind to the new pattern; see
    /// [`dreamvm_bif_traits::TraceCodeBarrier`].
    #[must_use]
    pub fn trace_code_barrier(&self) -> Option<TraceCodeBarrier> {
        self.backend.trace_code_barrier()
    }

    /// Admit an unlinked BEAM child carrying its pending execution intent.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when the VM process limit rejects the
    /// child reservation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_spawn_beam_from(
        &mut self,
        parent: &Pid,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        self.backend.try_spawn_beam_from(parent, opts, intent)
    }

    /// Admit a linked BEAM child carrying its pending execution intent.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when the VM process limit rejects the
    /// child reservation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_spawn_beam_link(
        &mut self,
        parent: &Pid,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Option<Pid>, SpawnLimitError> {
        self.backend.try_spawn_beam_link(parent, opts, intent)
    }

    /// Establish a co-resident process link.
    pub fn link(&mut self, left: &Pid, right: &Pid) -> bool {
        self.backend.link(left, right)
    }

    /// Remove a co-resident process link.
    pub fn unlink(&mut self, left: &Pid, right: &Pid) -> bool {
        self.backend.unlink(left, right)
    }

    /// Mark one process's link half as priority.
    pub fn mark_link_priority(&mut self, linker: &Pid, peer: &Pid) {
        self.backend.mark_link_priority(linker, peer);
    }

    /// Establish a co-resident process monitor.
    pub fn monitor(
        &mut self,
        observer: &Pid,
        target: &Pid,
        monitor_ref: DreamRef,
    ) -> Option<MonitorRef> {
        self.backend.monitor(observer, target, monitor_ref, None)
    }

    /// Establish a co-resident registered-name process monitor.
    pub fn monitor_with_registered_name(
        &mut self,
        observer: &Pid,
        target: &Pid,
        monitor_ref: DreamRef,
        registered_name: AtomIndex,
    ) -> Option<MonitorRef> {
        self.backend
            .monitor(observer, target, monitor_ref, Some(registered_name))
    }

    /// Mark an outgoing monitor as priority.
    pub fn mark_monitor_priority(&mut self, observer: &Pid, monitor_ref: &DreamRef) {
        self.backend.mark_monitor_priority(observer, monitor_ref);
    }

    /// Remove a co-resident process monitor.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn demonitor(
        &mut self,
        observer: &Pid,
        target: &Pid,
        monitor_ref: &MonitorRef,
        flush: bool,
    ) -> bool {
        self.backend.demonitor(observer, target, monitor_ref, flush)
    }

    /// Remove an outgoing monitor whose target has no local process pid.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn demonitor_without_pid(
        &mut self,
        observer: &Pid,
        monitor_ref: &MonitorRef,
        flush: bool,
    ) -> bool {
        self.backend
            .demonitor_without_pid(observer, monitor_ref, flush)
    }

    /// Cancel one typed outgoing monitor target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn demonitor_target(
        &mut self,
        observer: &Pid,
        target: &OutgoingMonitorTarget,
        monitor_ref: &MonitorRef,
        flush: bool,
    ) -> bool {
        match target.process_pid() {
            Some(target) => self.demonitor(observer, target, monitor_ref, flush),
            None => self.demonitor_without_pid(observer, monitor_ref, flush),
        }
    }

    /// Remove a matching DOWN from an observer's mailbox and signal queue.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn flush_down(&mut self, observer: &Pid, monitor_ref: &DreamRef) {
        self.backend.flush_down(observer, monitor_ref);
    }

    /// Deliver a synchronous registered-name DOWN.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_immediate_named_down(
        &mut self,
        observer: &Pid,
        monitor_ref: &DreamRef,
        name: &AtomIndex,
        reason: &str,
    ) {
        self.backend
            .deliver_immediate_named_down(observer, monitor_ref, name, reason);
    }

    /// Deliver a synchronous process DOWN, consuming its custom tag.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_immediate_process_down(
        &mut self,
        observer: &Pid,
        monitor_ref: &DreamRef,
        target: Term,
        reason: AtomIndex,
        default_tag: Term,
    ) {
        let tag = self
            .backend
            .take_monitor_tag_of(observer, monitor_ref)
            .map(OffHeapTerm::into_term)
            .unwrap_or(default_tag);
        self.write_process(observer, |process| {
            let Some(process) = process else {
                return;
            };
            process.push_with_token(
                Term::tuple(vec![
                    tag,
                    Term::reference(monitor_ref.clone()),
                    Term::atom(erly_symbols::Atom::known("process")),
                    target,
                    Term::atom_indexed(reason),
                ]),
                None,
            );
            if process.status == ProcessStatus::Waiting {
                process.status = ProcessStatus::Runnable;
            }
        });
    }

    /// Suspend a co-resident target on behalf of a process.
    ///
    /// The backend must project a plain `Waiting` receive to `Suspended` on the
    /// first hold. Mailbox delivery remains accepted but cannot wake the target
    /// until the last matching resume. `TrapWaiting` and `Hibernated` retain
    /// their separate continuation protocols.
    pub fn suspend_target(&mut self, suspender: &Pid, target: &Pid) -> u32 {
        self.backend.suspend_target(suspender, target)
    }

    /// Resume a co-resident target on behalf of a process.
    pub fn resume_target(&mut self, suspender: &Pid, target: &Pid) -> Option<u32> {
        self.backend.resume_target(suspender, target)
    }

    /// Record state for an outstanding distributed spawn reply.
    pub fn record_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: DreamRef,
        state: DistSpawnReplyState,
    ) -> bool {
        self.backend
            .record_dist_spawn_reply_state(requester, request_ref, state)
    }

    /// Consume state for an outstanding distributed spawn reply.
    pub fn take_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Option<DistSpawnReplyState> {
        self.backend
            .take_dist_spawn_reply_state(requester, request_ref)
    }

    /// Retain cleanup for a distributed spawn whose requester disappeared.
    pub fn record_dist_spawn_cleanup(
        &self,
        requester: Pid,
        request_ref: DreamRef,
        state: DistSpawnCleanupState,
    ) -> bool {
        self.backend
            .record_dist_spawn_cleanup(requester, request_ref, state)
    }

    /// Queue one outbound distributed-spawn request.
    pub fn queue_dist_spawn_request(&mut self, request: PendingDistSpawnRequest) {
        self.backend.queue_dist_spawn_request(request);
    }

    /// Cancel one distributed-spawn request that has not left this scheduler.
    pub fn cancel_queued_dist_spawn_request(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> bool {
        self.backend
            .cancel_queued_dist_spawn_request(requester, request_ref)
    }

    /// Clear every resident sequential-trace token.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn clear_all_seq_trace_tokens(&mut self) {
        self.backend.clear_all_seq_trace_tokens();
    }

    /// Whether staged cross-scheduler delivery is installed.
    #[must_use]
    pub fn inbox_directory_installed(&self) -> bool {
        self.backend.inbox_directory_installed()
    }

    /// Fold staged arrivals into a resident inbox.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn ingest(&mut self, pid: &Pid) {
        self.backend.ingest(pid);
    }

    /// Seal one exact resident's ingress and fold every entry admitted first.
    ///
    /// This is the first mutation in the process exit semantic. A successful
    /// result means no later sender can publish relationship or message work
    /// behind the exit snapshot.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn seal_exit_ingress(&mut self, pid: &Pid) -> bool {
        self.backend.seal_ingress_and_ingest(pid)
    }

    /// Fold staged arrivals and report whether the resident has signals.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn ingest_and_has_signals(&mut self, pid: &Pid) -> bool {
        let current_key = self
            .current
            .filter(|_| self.addresses_current(pid))
            .map(|current| current.key);
        self.backend.ingest_and_has_signals(pid, current_key)
    }

    /// Take the next process signal, preferring an untrappable priority exit.
    pub fn take_next_signal(&mut self, pid: &Pid) -> Option<(Option<usize>, Signal)> {
        self.write_process(pid, |process| {
            let process = process?;
            if let Some(signal) = process.pop_high_prio_signal() {
                Some((None, signal))
            } else {
                process
                    .take_next_queued_signal()
                    .map(|(index, signal)| (Some(index), signal))
            }
        })
    }

    /// Whether the exact current resident has a signal awaiting owner service.
    ///
    /// This selected scalar observation exposes neither the signal nor any of
    /// its resident roots. Stable producer ingress is folded by the scheduler
    /// before dispatch; an in-slot self signal uses this check to leave
    /// bytecode at the same instruction for the ProcessKernel service.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[must_use]
    pub fn exact_current_has_pending_signal(&self, pid: &Pid) -> bool {
        self.addresses_current(pid)
            && self.read_process(pid, |process| {
                process.is_some_and(Process::has_pending_signals)
            })
    }

    /// Whether the exact current selected receive cursor has an unread entry.
    ///
    /// The result is scalar and read-only. The mailbox payload, token, lane,
    /// and save position remain private to the resident owner; LoopRec is the
    /// sole operation that may install an exact candidate into a Task root.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[must_use]
    pub fn exact_current_has_unscanned_message(&self, pid: &Pid) -> bool {
        self.addresses_current(pid)
            && self.read_process(pid, |process| {
                process.is_some_and(|process| process.inbox.has_unscanned_message())
            })
    }

    /// Apply an exit signal without exposing the resident or its link trees.
    #[allow(clippy::too_many_arguments)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn classify_exit_signal(
        &mut self,
        pid: &Pid,
        from: &Pid,
        reason: ExitReason,
        link_exit: bool,
        normal_kills: bool,
        trace_token: Option<SeqTraceToken>,
        alias_priority: bool,
    ) -> ResidentExitSignalOutcome {
        let reason_term = if reason.is_kill() && link_exit {
            Term::atom(erly_symbols::Atom::known("kill"))
        } else {
            reason.term_clone(self.backend.atom_table())
        };
        let atom_table = self.backend.atom_table_handle();
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return ResidentExitSignalOutcome::Missing;
            };
            let mut link_priority = false;
            if link_exit {
                let unlinking = process
                    .rare_opt()
                    .is_some_and(|rare| rare.links_unlinking.contains_key(from));
                let had_link = process.rare_mut().links.remove(from);
                link_priority = process.rare_mut().priority_links.remove(from);
                if !had_link || unlinking {
                    if let Some(rare) = process.rare_opt_mut() {
                        rare.links_unlinking.remove(from);
                    }
                    return ResidentExitSignalOutcome::Discard;
                }
            }
            match SignalDispatch::classify_exit_signal(
                process,
                from,
                reason,
                link_exit,
                normal_kills,
                &atom_table,
                trace_token,
            ) {
                ExitDelivery::Died => ResidentExitSignalOutcome::Died(reason_term),
                ExitDelivery::Trapped { msg, token } => ResidentExitSignalOutcome::Convert {
                    message: msg,
                    token,
                    priority: link_priority || alias_priority,
                },
                ExitDelivery::Absorbed => ResidentExitSignalOutcome::Discard,
            }
        })
    }

    /// Whether an outgoing process monitor still owns this reference.
    #[must_use]
    pub fn has_outgoing_monitor(&self, pid: &Pid, monitor_ref: &DreamRef) -> bool {
        self.read_process(pid, |process| {
            process
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.monitors_out.contains_key(monitor_ref))
        })
    }

    /// Take a pending I/O reply slot after its monitor reports DOWN.
    pub fn take_io_reply_waiter(
        &mut self,
        pid: &Pid,
        monitor_ref: &DreamRef,
    ) -> Option<IoReplyCell> {
        self.write_process(pid, |process| {
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                process?.take_io_reply_waiter_for_resident_down(monitor_ref)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                process?
                    .rare_opt_mut()?
                    .io_reply_waiters
                    .remove(monitor_ref)
            }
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

    /// Resolve a reply-demonitor alias to its monitor and target.
    #[must_use]
    pub fn reply_demonitor_target(&self, pid: &Pid, alias: &DreamRef) -> Option<(DreamRef, Pid)> {
        self.read_process(pid, |process| {
            let rare = process?.rare_opt()?;
            let (monitor_ref, _) = rare.alias_monitors_out.iter().find(|(candidate, mode)| {
                *candidate == alias && matches!(mode, AliasMonitorMode::ReplyDemonitor)
            })?;
            let target = rare.monitors_out.get(monitor_ref)?.process_pid()?.clone();
            Some((monitor_ref.clone(), target))
        })
    }

    /// Peek the message at a resident's selective-receive save position.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn peek_current_message(&self, pid: &Pid) -> Option<Term> {
        self.read_process(pid, |process| process?.inbox.peek_current().cloned())
    }

    /// Install the exact current selected receive candidate into one already
    /// reserved interpreter root slot.
    ///
    /// This operation is current-resident only. It returns one opaque scalar
    /// candidate and exposes no mailbox word or trace label to the caller.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Commit one trace-settled selected receive without allocation.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Remove the current message from a native resident's mailbox.
    ///
    /// The returned term and three-state sequential-trace token come from the
    /// same inbox entry. The caller must apply the token's native receive
    /// semantics through this capability before dispatching the term.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn take_native_mailbox_message(&mut self, pid: &Pid) -> Option<(Term, crate::MsgToken)> {
        self.write_process(pid, |process| {
            let process = process?;
            let message = process.inbox.peek_current()?.clone();
            let token = process.consume_current_msg_token();
            Some((message, token))
        })
    }

    /// Detach and remove one exact current native-resident mailbox message.
    ///
    /// The payload and optional live sequential-trace label become immutable
    /// owners before the inbox entry, save pointers, root accounting, or
    /// receiver token changes. A detach rejection leaves all of those source
    /// fields unchanged. The resident label moves directly from the removed
    /// entry into the receiver's active token; only an owned copy paired with
    /// rootless scalar metadata can cross this call.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_native_mailbox_message_owned(
        &mut self,
        pid: &Pid,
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
        self.backend
            .take_native_mailbox_message_owned(pid, ResidentNativeMailboxTermScope(heap))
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

    /// Capture the mailbox state consumed only by optional alias diagnostics.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn alias_receive_snapshot(&self, pid: &Pid) -> Option<AliasReceiveSnapshot> {
        self.read_process(pid, |process| {
            let process = process?;
            let rare = process.rare_opt()?;
            if rare.alias_monitors_out.is_empty() {
                return None;
            }
            Some(AliasReceiveSnapshot {
                save_ptr: process.inbox.save_ptr(),
                current_message: process.inbox.peek_current().cloned(),
                entry_count: process.inbox.entry_count(),
                held_aliases: rare.alias_monitors_out.keys().cloned().collect(),
            })
        })
    }

    /// Consume the current message token and disarm its receive timer.
    ///
    /// The message itself was already selected by the interpreter. This
    /// operation keeps token application and timer ownership in one resident
    /// borrow so neither authority can escape the call.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn consume_current_message_state(
        &mut self,
        pid: &Pid,
    ) -> Option<(Option<SeqTraceToken>, Option<DreamRef>)> {
        self.write_process(pid, |process| {
            let process = process?;
            let token = match process.consume_current_msg_token() {
                crate::MsgToken::Undefined => None,
                crate::MsgToken::Nil => {
                    process.reset_seq_trace_token();
                    None
                }
                crate::MsgToken::Token(token) => {
                    let arrived = (*token).clone();
                    process.apply_inbound_seq_trace_token(*token);
                    Some(arrived)
                }
            };
            let armed_timer = process.take_armed_receive_timer();
            Some((token, armed_timer))
        })
    }

    /// Drain selected messages from a resident's own mailbox.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn sweep_self_mailbox<D>(&mut self, pid: &Pid, decide: D) -> (usize, usize)
    where
        D: FnMut(&Term) -> SweepAction<Pid>,
    {
        let mut decide = decide;
        self.backend.sweep_self_mailbox(pid, &mut decide)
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

    /// Whether one resident has accepted process-introspection work.
    #[must_use]
    pub fn has_pending_introspect(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| !process.pending_introspect_is_empty())
        })
    }

    /// Take accepted introspection work with the resident metadata it observes.
    pub fn take_pending_introspect(
        &mut self,
        pid: &Pid,
    ) -> Option<(Vec<crate::PendingIntrospect>, GcInfoSnapshot, u64, bool)> {
        let gc_info = self.process_heap_observation(pid)?.gc_info;
        self.write_process(pid, |process| {
            let process = process?;
            if process.pending_introspect_is_empty() {
                return None;
            }
            let reductions = process.reductions;
            let sensitive = process.flags.sensitive;
            Some((
                process.drain_pending_introspect(),
                gc_info,
                reductions,
                sensitive,
            ))
        })
    }

    /// Whether one resident has accepted process-code checks.
    #[must_use]
    pub fn has_pending_system_code_checks(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(Process::has_pending_system_code_checks)
        })
    }

    /// Take every accepted system code check for one resident.
    pub fn take_pending_system_code_checks(
        &mut self,
        pid: &Pid,
    ) -> Option<Vec<crate::PendingSystemCodeCheck>> {
        self.write_process(pid, |process| {
            Some(process?.drain_pending_system_code_checks())
        })
    }

    /// Admit one parked process-introspection request.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_pending_introspect(
        &mut self,
        pid: &Pid,
        request: crate::PendingIntrospect,
    ) -> bool {
        self.backend.push_pending_introspect(pid, request)
    }

    /// Prepare both pending holders before taking the boxed request signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn admit_next_selected_introspect(
        &mut self,
        pid: &Pid,
    ) -> SelectedIntrospectSignalAdmission {
        self.backend.admit_next_selected_introspect(pid)
    }

    /// Reserve and move one internal CPC only while its boxed signal is intact.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn admit_next_selected_internal_system_task(
        &mut self,
        pid: &Pid,
    ) -> SelectedInternalSystemTaskAdmission {
        use SelectedInternalSystemTaskAdmission as Admission;
        let classification = self.read_process(pid, |process| {
            let Some(process) = process else {
                return Admission::Exiting;
            };
            if !process.next_signal_is_selected_internal_system_task() {
                return Admission::NotFront;
            }
            if matches!(
                process.status,
                ProcessStatus::Exiting(_) | ProcessStatus::Exited
            ) {
                Admission::Exiting
            } else {
                Admission::Accepted
            }
        });
        if classification != Admission::Accepted {
            return classification;
        }
        let committed = self.write_process(pid, |process| {
            let Some(process) = process else {
                return None;
            };
            if process.try_reserve_selected_internal_system_task().is_err() {
                return Some(false);
            }
            assert!(
                process.commit_next_selected_internal_system_task(),
                "the boxed internal system task remains installed through reservation"
            );
            Some(true)
        });
        match committed {
            Some(true) => {
                self.backend.arm_pending_self_system_task();
                Admission::Accepted
            }
            Some(false) => Admission::Retry,
            None => Admission::Exiting,
        }
    }

    /// Re-publish one resident's parked async trap for the next scheduler
    /// poll.
    ///
    /// Answers whether the pid named a resident of this owner. The
    /// publication index is a scheduler-owned candidate set: a stale entry is
    /// harmless because the trap drain revalidates every candidate, but a
    /// missing entry leaves a `TrapWaiting` resident event-idle forever, so a
    /// path that returns `Poll::Pending` without an event to republish it owes
    /// this call.
    pub fn publish_pending_trap(&mut self, pid: &Pid) -> bool {
        self.backend.publish_pending_trap(pid)
    }

    /// Publish one ordered process-liveness reply through caller ingress.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn publish_process_liveness_reply(
        &mut self,
        reply: crate::PreparedResidentSignalDelivery,
        alive: bool,
    ) -> std::thread::Result<bool> {
        self.backend.publish_process_liveness_reply(reply, alive)
    }

    /// Publish one canonical internal code check and retain its caller wait.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn request_internal_system_code_check(
        &mut self,
        requester: &Pid,
        target: &Pid,
        module: AtomIndex,
    ) -> Result<dreamvm_resources::ProcessLivenessWait, ()> {
        self.backend
            .request_internal_system_code_check(requester, target, module)
    }

    /// Publish one allocation-complete batch of selected hard-purge kills.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn publish_hard_purge_kills(&mut self, residents: &[Pid]) -> Result<bool, ()> {
        self.backend.publish_hard_purge_kills(residents)
    }

    /// Deliver an introspection result to its exact requester transport.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_or_deliver_introspect_reply(
        &self,
        requester: &Pid,
        request_ref: &DreamRef,
        result: Term,
        reply: &dreamvm_resources::cross_sched::IntrospectReply,
    ) {
        self.backend
            .route_or_deliver_introspect_reply(requester, request_ref, result, reply);
    }

    /// Whether one resident owns a parked purge scan.
    #[must_use]
    pub fn has_pending_purge_scan(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.pending_purge_scan.is_some())
            })
        })
    }

    /// Whether one resident owns a parked hard-purge scan.
    #[must_use]
    pub fn has_pending_hard_purge(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                    .is_some_and(|scan| scan.is_hard)
            })
        })
    }

    /// Install a parked code-purge scan on its coordinating resident.
    pub fn install_pending_purge_scan(&mut self, pid: &Pid, scan: crate::PendingPurgeScan) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().pending_purge_scan = Some(scan);
            true
        })
    }

    /// Take a parked code-purge scan from its coordinating resident.
    pub fn take_pending_purge_scan(&mut self, pid: &Pid) -> Option<crate::PendingPurgeScan> {
        self.write_process(pid, |process| {
            process?.rare_opt_mut()?.pending_purge_scan.take()
        })
    }

    /// Deliver untrappable hard-purge exits to selected old-code holders.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn kill_old_code_holders(&mut self, residents: &[Pid]) {
        let from_atom = erly_symbols::Atom::known("nonode@nohost");
        let from_pid = Pid::external(erly_symbols::Pid::new(from_atom, 0, 0, 0));
        let kill_term = Term::atom(erly_symbols::Atom::known("kill"));

        for pid in residents {
            if pid.local_parts(self.backend.identity_domain()).is_none() {
                continue;
            }
            if self.backend.route_cross_sched(CrossSchedSignal::Exit {
                target: pid.clone(),
                from: from_pid.clone(),
                reason: OffHeapTerm::detach(&kill_term),
                link_exit: false,
                priority: false,
            }) {
                continue;
            }
            self.write_process(pid, |process| {
                if let Some(process) = process {
                    process.push_signal(crate::Signal::Exit {
                        from: from_pid.clone(),
                        reason: crate::ExitReason::Kill,
                        link_exit: false,
                        normal_kills: false,
                        trace_token: None,
                        priority: false,
                    });
                }
            });
        }
    }

    /// Resolve one process-owned native mailbox await.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn resolve_mailbox_await(&mut self, pid: &Pid) -> Option<MailboxAwaitResolution> {
        self.write_process(pid, |process| process?.resolve_mailbox_await())
    }

    /// Install one scheduler-owned native mailbox await on an exact resident.
    ///
    /// The scheduler prepares the optional detached timer-wheel entry in the
    /// same resident operation scope, then publishes this process-owned scan
    /// state before the fiber parks.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn install_mailbox_await(
        &mut self,
        pid: &Pid,
        spec: dreamvm_error::MailboxAwait,
        timeout_ref: Option<DreamRef>,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.mailbox_await = Some(Box::new(MailboxAwaitState {
                spec,
                watermark: 0,
                removals_snapshot: process.inbox.removals(),
                timed_out: false,
                timeout_ref,
            }));
            true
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.backend.queue_wakeups(&mut std::iter::once(wake));
        #[cfg(feature = "term-heap-kernel-migration")]
        drop(wake);
        true
    }

    /// Apply one exact native mailbox-await expiry and publish its wake.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn fire_await_timeout(&mut self, pid: &Pid, timer_ref: &DreamRef) -> bool {
        let wake = self.write_process(pid, |process| {
            let process = process?;
            let state = process.mailbox_await.as_mut()?;
            if state.timeout_ref.as_ref() != Some(timer_ref) {
                return None;
            }
            state.timed_out = true;
            if process.wake_eligible() {
                process.status = ProcessStatus::Runnable;
            }
            Some(process.pid.clone())
        });
        let Some(wake) = wake else {
            return false;
        };
        self.backend.queue_wakeups(&mut std::iter::once(wake));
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

    /// Remove one still-parked native mailbox await after interruption.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn interrupt_mailbox_await(&mut self, pid: &Pid) -> Option<dreamvm_error::MailboxAwait> {
        self.write_process(pid, |process| {
            let process = process?;
            let state = process.mailbox_await.take();
            process.trap_wants_mailbox = false;
            state.map(|state| state.spec)
        })
    }

    /// Return a process's owned group-leader identity.
    #[must_use]
    pub fn group_leader(&self, pid: &Pid) -> Option<Pid> {
        self.read_process(pid, |process| {
            process.and_then(|process| process.group_leader.clone())
        })
    }

    /// Replace a process's group-leader identity.
    pub fn set_group_leader(&mut self, pid: &Pid, leader: Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.group_leader = Some(leader);
            true
        })
    }

    /// Request self-GC and arm the interpreter's immediate-yield obligation.
    pub fn request_self_gc(&mut self, pid: &Pid, request: crate::GcRequest) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.request_gc(request);
            }
        });
        self.backend.arm_pending_self_gc();
    }

    /// Return one stored process-local I/O option.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn io_option(&self, pid: &Pid, key: &AtomIndex) -> Option<Term> {
        self.read_process(pid, |process| {
            process?.rare_opt()?.io_opts.get(key).cloned()
        })
    }

    /// Return an owned snapshot of a process's I/O options.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn io_options(&self, pid: &Pid) -> Vec<(AtomIndex, Term)> {
        self.read_process(pid, |process| {
            process
                .and_then(Process::rare_opt)
                .map(|rare| {
                    rare.io_opts
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// Merge validated process-local I/O options.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn set_io_options(&mut self, pid: &Pid, options: Vec<(AtomIndex, Term)>) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            let io_opts = &mut process.rare_mut().io_opts;
            io_opts.extend(options);
            true
        })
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

    /// Arm the process-owned and outbound halves of a remote I/O monitor.
    pub fn arm_remote_io_monitor(
        &mut self,
        watcher: Pid,
        target: Pid,
        monitor_ref: DreamRef,
    ) -> bool {
        self.backend.queue_dist_monitor(PendingDistMonitor {
            watcher: watcher.clone(),
            target: DistMonitorTarget::Pid(target.clone()),
            ref_: monitor_ref.clone(),
        });
        self.write_process(&watcher, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .monitors_out
                .insert(monitor_ref, OutgoingMonitorTarget::Pid(target));
            true
        })
    }

    /// Read an owned copy of a process's packed random state.
    #[must_use]
    pub fn random_state(&self, pid: &Pid) -> Option<Box<[u64]>> {
        self.read_process(pid, |process| {
            process?.rare_opt()?.rand_state.as_ref().cloned()
        })
    }

    /// Store a process's packed random state.
    pub fn set_random_state(&mut self, pid: &Pid, state: Box<[u64]>) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().rand_state = Some(state);
            true
        })
    }

    /// Queue a process-dictionary write for the interpreter boundary.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn queue_process_dictionary_write(&mut self, pid: &Pid, key: Term, value: Term) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.pending_pdict_writes_mut().push((key, value));
            true
        })
    }

    /// Read an owned copy of a process's sequential-trace token.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn seq_trace_token(&self, pid: &Pid) -> Option<SeqTraceToken> {
        self.read_process(pid, |process| process?.flags.seq_trace_token.clone())
    }

    /// Replace a process's sequential-trace token.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn set_seq_trace_token(&mut self, pid: &Pid, token: Option<SeqTraceToken>) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.seq_trace_token = token;
            true
        })
    }

    /// Replace the label of an installed or newly materialized token.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn set_seq_trace_label(&mut self, pid: &Pid, label: Term) -> Option<Term> {
        self.write_process(pid, |process| {
            let token = process?.ensure_seq_trace_token();
            Some(std::mem::replace(&mut token.label, label))
        })
    }

    /// Replace a token's serial pair and process-local counters.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn set_seq_trace_serial(
        &mut self,
        pid: &Pid,
        lastcnt: i64,
        clock: i64,
    ) -> Option<(i64, i64)> {
        self.write_process(pid, |process| {
            Some(process?.set_seq_trace_serial(lastcnt, clock))
        })
    }

    /// Replace one boolean component of an installed or new token.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn set_seq_trace_flag(
        &mut self,
        pid: &Pid,
        flag: SeqTraceFlag,
        value: bool,
    ) -> Option<bool> {
        self.write_process(pid, |process| {
            let token = process?.ensure_seq_trace_token();
            let slot = match flag {
                SeqTraceFlag::Send => &mut token.send,
                SeqTraceFlag::Receive => &mut token.recv,
                SeqTraceFlag::Print => &mut token.print,
                SeqTraceFlag::Timestamp => &mut token.timestamp,
                SeqTraceFlag::MonotonicTimestamp => &mut token.monotonic_timestamp,
                SeqTraceFlag::StrictMonotonicTimestamp => &mut token.strict_monotonic_timestamp,
            };
            Some(std::mem::replace(slot, value))
        })
    }

    /// Take a process's sequential-trace token.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn take_seq_trace_token(&mut self, pid: &Pid) -> Option<SeqTraceToken> {
        self.write_process(pid, |process| process?.flags.seq_trace_token.take())
    }

    /// Advance an installed token for send and return the updated copy.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn advance_seq_trace_for_send(&mut self, pid: &Pid) -> Option<SeqTraceToken> {
        self.write_process(pid, |process| process?.advance_seq_trace_for_send())
    }

    /// Reset a process's sequential-trace token.
    pub fn reset_seq_trace_token(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.reset_seq_trace_token();
            true
        })
    }

    /// Apply an inbound sequential-trace token to a process.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn apply_inbound_seq_trace_token(&mut self, pid: &Pid, token: SeqTraceToken) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.apply_inbound_seq_trace_token(token);
            true
        })
    }

    /// Clear all process trace state for one resident.
    pub fn clear_process_trace(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.trace_flags = 0;
            process.flags.tracer = None;
            true
        })
    }

    /// Read the effective trace flags and owned tracer identity.
    #[must_use]
    pub fn process_trace_pair(&self, pid: &Pid) -> (u32, Option<Pid>) {
        self.read_process(pid, |process| {
            process.map_or((0, None), |process| {
                (
                    process.flags.effective_trace_flags(),
                    process.flags.tracer.clone(),
                )
            })
        })
    }

    /// Read raw trace flags and the owned tracer identity.
    #[must_use]
    pub fn raw_process_trace_pair(&self, pid: &Pid) -> Option<(u32, Option<Pid>)> {
        self.read_process(pid, |process| {
            process.map(|process| (process.flags.trace_flags, process.flags.tracer.clone()))
        })
    }

    /// Read one process's raw trace flag word.
    #[must_use]
    pub fn process_trace_flags(&self, pid: &Pid) -> Option<u32> {
        self.read_process(pid, |process| {
            process.map(|process| process.flags.trace_flags)
        })
    }

    /// Whether tracing or saved-call recording requires interpreted execution.
    #[must_use]
    pub fn jit_observability(&self, pid: &Pid) -> Option<(u32, Option<usize>)> {
        self.read_process(pid, |process| {
            process.map(|process| (process.flags.trace_flags, process.flags.save_calls_depth))
        })
    }

    /// Whether one raw process-trace flag is set.
    #[must_use]
    pub fn trace_flag_is_set(&self, pid: &Pid, flag: u32) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.flags.trace_flags & flag != 0)
        })
    }

    /// Set or clear the trace-silent bit on one resident.
    pub fn set_trace_silent(&mut self, pid: &Pid, silent: bool, bit: u32) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            if silent {
                process.flags.trace_flags |= bit;
            } else {
                process.flags.trace_flags &= !bit;
            }
            true
        })
    }

    /// Apply raw trace flag bits without changing tracer identity.
    pub fn apply_trace_flag_bits(&mut self, pid: &Pid, bits: u32, enable: bool) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            if enable {
                process.flags.trace_flags |= bits;
            } else {
                process.flags.trace_flags &= !bits;
            }
            true
        })
    }

    /// Apply or clear trace flags on one resident.
    pub fn update_process_trace(
        &mut self,
        pid: &Pid,
        flags: u32,
        tracer: Pid,
        enable: bool,
    ) -> Option<(u32, Pid)> {
        self.write_process(pid, |process| {
            let process = process?;
            if enable {
                process.flags.trace_flags |= flags;
                if flags != 0 {
                    process.flags.tracer = Some(tracer.clone());
                }
            } else {
                process.flags.trace_flags &= !flags;
                if process.flags.trace_flags == 0 {
                    process.flags.tracer = None;
                }
            }
            Some((process.flags.trace_flags, tracer))
        })
    }

    /// Apply inherited trace state and its source one-shot clearing atomically.
    pub fn inherit_process_trace(
        &mut self,
        target: &Pid,
        inherited_flags: u32,
        tracer: Option<Pid>,
        source: &Pid,
        source_clear: u32,
    ) {
        self.write_process(target, |process| {
            if let Some(process) = process {
                process.flags.trace_flags |= inherited_flags;
                if process.flags.tracer.is_none() {
                    process.flags.tracer = tracer;
                }
            }
        });
        if source_clear != 0 {
            self.write_process(source, |process| {
                if let Some(process) = process {
                    process.flags.trace_flags &= !source_clear;
                    if process.flags.trace_flags == 0 {
                        process.flags.tracer = None;
                    }
                }
            });
        }
    }

    /// Return an owned snapshot of every resident pid.
    #[must_use]
    pub fn resident_pids(&self) -> Vec<Pid> {
        self.backend.resident_pids()
    }

    /// Return an owned snapshot of every VM-wide live process identity.
    ///
    /// This is the enumeration answer for anything that asks about the node
    /// rather than about one scheduler: `erlang:processes/0`, the
    /// `processes_iterator/0` batch, and VM-wide fan-out such as code purge.
    /// [`Self::resident_pids`] answers a strictly narrower question and gives
    /// a caller that meant "the node" a plausible, silently short list.
    #[must_use]
    pub fn vm_live_pids(&self) -> Vec<Pid> {
        self.backend.live_set_handle().snapshot()
    }

    /// Return the number of VM-wide live processes.
    ///
    /// The count peer of [`Self::vm_live_pids`], and what
    /// `erlang:system_info(process_count)` reports. Counted from the same
    /// publication shards, so it agrees with the snapshot's length up to
    /// concurrent lifecycle changes between the two calls.
    ///
    /// This walks every shard rather than reading a counter, so it is linear
    /// in the live process count where a per-scheduler `len()` was constant.
    /// The VM does maintain an exact node-wide count in the `+P` admission
    /// word, but that word is deliberately not a discovery surface; routing
    /// this through it is a decision for whoever owns that boundary. Callers
    /// that poll should sample, not spin.
    #[must_use]
    pub fn vm_live_count(&self) -> usize {
        self.backend.live_set_handle().len()
    }

    /// Retain a read-only semantic exit probe for an async barrier.
    #[must_use]
    pub fn resident_exit_watch(&self) -> ResidentExitWatch {
        ResidentExitWatch {
            live_set: self.backend.live_set_handle(),
        }
    }

    /// Return the number of current residents.
    #[must_use]
    pub fn resident_count(&self) -> usize {
        self.backend.resident_count()
    }

    /// Return one resident's native-only metadata, if it is a native process.
    #[must_use]
    pub fn native_resident(&self, pid: &Pid) -> Option<NativeResidentSnapshot> {
        self.read_process(pid, |process| {
            let process = process?;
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let awaiting = process.mailbox_await.is_some();
            #[cfg(feature = "term-heap-kernel-migration")]
            let awaiting = false;
            let pending = if awaiting || (process.flags.is_fiber && process.fiber_park().is_some())
            {
                "await"
            } else if process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some()
            {
                "trap"
            } else {
                "none"
            };
            Some(NativeResidentSnapshot {
                pid: process.pid.clone(),
                type_name,
                pending,
            })
        })
    }

    /// Return native-only metadata for every native resident.
    #[must_use]
    pub fn native_residents(&self) -> Vec<NativeResidentSnapshot> {
        self.backend
            .resident_pids()
            .into_iter()
            .filter_map(|pid| self.native_resident(&pid))
            .collect()
    }

    /// Return this VM's configured process admission limit.
    #[must_use]
    pub fn process_limit(&self) -> u32 {
        self.backend.process_limit()
    }

    /// Return an owned crashdump snapshot of all residents.
    #[must_use]
    pub fn process_snapshots(&self) -> Vec<crate::ProcessSnapshot> {
        let snapshots = self.backend.process_snapshots();
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut snapshots = snapshots;
        #[cfg(feature = "term-heap-kernel-migration")]
        if let (Some(current), Some(heap)) = (self.current, self.current_heap.as_deref()) {
            let current = current.pid.to_erly().to_string();
            if let Some(snapshot) = snapshots
                .iter_mut()
                .find(|snapshot| snapshot.pid == current)
            {
                snapshot.stack_heap_words = heap.observation().live_words as u64;
            }
        }
        snapshots
    }

    /// Return an owned typed summary of one resident.
    #[must_use]
    pub fn process_summary(&self, pid: &Pid) -> Option<dreamvm_bif_traits::ProcessSummary> {
        let summary = self.backend.process_summary(pid)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut summary = summary;
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.addresses_current(pid)
            && let Some(heap) = self.current_heap.as_deref()
        {
            summary.heap_words = heap.observation().live_words;
        }
        Some(summary)
    }

    /// Return aggregate process memory statistics.
    #[must_use]
    pub fn memory_stats(&self) -> dreamvm_bif_traits::MemoryStats {
        let stats = self.backend.memory_stats();
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut stats = stats;
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(heap) = self.current_heap.as_deref() {
            stats.total_heap_words = stats
                .total_heap_words
                .checked_add(heap.observation().live_words)
                .expect("resident heap-word aggregate overflow");
        }
        stats
    }

    /// Return the native child types installed for this VM.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn native_types(&self) -> Vec<String> {
        self.backend
            .native_spawner()
            .map_or_else(Vec::new, |spawner| spawner.types())
    }

    /// Issue one native child spawn from the exact current resident.
    ///
    /// # Errors
    ///
    /// Returns the exact pre-issuance native-spawn error when the current
    /// generation has closed or the VM has no native child spawner.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn request_native_spawn(
        &self,
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<erly_symbols::Atom>,
    ) -> Result<dreamvm_bif_traits::NativeSpawnFuture, dreamvm_bif_traits::NativeSpawnError> {
        let spawner = self
            .backend
            .native_spawner()
            .ok_or(dreamvm_bif_traits::NativeSpawnError::NotSupported)?;
        let current = self
            .current
            .ok_or(dreamvm_bif_traits::NativeSpawnError::SchedulerGone)?;
        let directory = self.backend.pid_directory_handle();
        let generation = directory
            .directory_generation(current.pid)
            .ok_or(dreamvm_bif_traits::NativeSpawnError::SchedulerGone)?;
        let route = match directory.resolve_route(current.pid) {
            Ok(route) => Some(route),
            Err(crate::PidMigrationError::RoutesDisabled) => None,
            Err(_) => return Err(dreamvm_bif_traits::NativeSpawnError::SchedulerGone),
        };
        let authority = NativeSpawnAuthority {
            pid: current.pid.clone(),
            key: current.key.clone(),
            generation,
            route,
            directory,
        };
        spawner.request_spawn(
            dreamvm_bif_traits::NativeSpawnOrigin::erase(authority),
            ty,
            init_args,
            name,
        )
    }

    /// Return an owned snapshot of VM spawn defaults.
    #[must_use]
    pub fn spawn_defaults(&self) -> crate::SpawnDefaults {
        self.backend.spawn_defaults()
    }

    /// Subscribe a resident to one native kernel signal source.
    pub fn subscribe_signal(&mut self, pid: Pid, signal: &str) {
        self.backend.subscribe_signal(pid, signal);
    }

    /// Arm a native relative timer.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the destination cannot be represented by
    /// the scheduler-local timer delivery path.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn arm_native_timer(
        &mut self,
        destination: &Term,
        delay_ms: u64,
        message: &Term,
        wrapped: bool,
    ) -> Result<DreamRef, SendError> {
        self.backend
            .arm_native_timer(destination, delay_ms, message.clone(), wrapped)
    }

    /// Read or cancel a native timer.
    pub fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        self.backend.access_native_timer(timer_ref, cancel)
    }

    /// Deliver a port bad-signal diagnostic to its owner.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_port_badsig(&mut self, port: &DreamPort, owner: &Pid, sender: &Pid) {
        self.backend.deliver_port_badsig(port, owner, sender);
    }

    /// Cancel an exact receive timer reference.
    pub fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        self.backend.cancel_receive_timer_ref(timer_ref);
    }

    /// Record that a trace message entered a resident inbox.
    pub fn trace_message_enqueued(&mut self, target: &Pid, message: &Term) {
        if let Some(prepared) = self.backend.prepare_receive_trace(target) {
            prepared.invoke(self, message);
        }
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

    /// Whether this scheduler has a due timer.
    #[must_use]
    pub fn has_due_timer(&self) -> bool {
        self.backend.has_due_timer()
    }

    /// Whether this scheduler has a pending trap candidate.
    #[must_use]
    pub fn has_pending_trap_candidates(&self) -> bool {
        self.backend.has_pending_trap_candidates()
    }

    /// Whether this scheduler has staged wake obligations.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn has_pending_wakeups(&self) -> bool {
        self.backend.has_pending_wakeups()
    }

    /// Whether this scheduler has exact resident owner actions to settle.
    #[must_use]
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn has_pending_resident_actions(&self) -> bool {
        self.backend.has_pending_resident_actions()
    }

    /// Lend this scheduler's exact term-domain lease for one resident
    /// operation without storing or returning it.
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Consume the immediate self-GC yield obligation.
    pub fn take_pending_self_gc(&mut self) -> bool {
        self.backend.take_pending_self_gc()
    }

    /// Consume the immediate self-system-task yield obligation.
    pub fn take_pending_self_system_task(&mut self) -> bool {
        self.backend.take_pending_self_system_task()
    }

    /// Consume the immediate self-signal-drain yield obligation.
    pub fn take_pending_self_signal_drain(&mut self) -> bool {
        self.backend.take_pending_self_signal_drain()
    }

    /// Drain table-produced wake obligations.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn take_pending_wakeups(&mut self) -> Vec<Pid> {
        self.backend.take_pending_wakeups()
    }

    /// Clear slot-local one-shot yield obligations before a resident runs.
    pub fn clear_slot_entry_one_shots(&mut self) {
        self.backend.clear_slot_entry_one_shots();
    }

    /// Arm the immediate system-task yield obligation.
    pub fn arm_pending_self_system_task(&mut self) {
        self.backend.arm_pending_self_system_task();
    }

    /// Drain deferred process-dictionary writes produced by one BIF call.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn drain_pending_pdict_writes(&mut self, pid: &Pid) -> Vec<(Term, Term)> {
        self.write_process(pid, |process| {
            process
                .map(Process::drain_pending_pdict_writes)
                .unwrap_or_default()
        })
    }

    /// Discard deferred process-dictionary writes after a failed BIF call.
    pub fn clear_pending_pdict_writes(&mut self, pid: &Pid) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.clear_pending_pdict_writes();
            }
        });
    }

    /// Capture the process-control fields needed by `process_info`.
    #[must_use]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn resident_info(&self, pid: &Pid) -> Option<ResidentInfoSnapshot> {
        let heap = self.process_heap_observation(pid)?;
        self.read_process(pid, |process| {
            let process = process?;
            let rare = process.rare_opt();
            Some(ResidentInfoSnapshot {
                sensitive: process.flags.sensitive,
                messages: process.inbox.peek_all(),
                links: rare
                    .map(|state| state.links.sorted_values())
                    .unwrap_or_default(),
                monitors: rare
                    .map(|state| state.monitors_out.values().cloned().collect())
                    .unwrap_or_default(),
                port_monitors: rare
                    .map(|state| state.port_monitors_out.values().cloned().collect())
                    .unwrap_or_default(),
                priority: process.flags.priority,
                trap_exit: process.flags.trap_exit,
                status: process.status.clone(),
                message_queue_len: process.inbox.message_len(),
                heap_size: heap.heap_size,
                total_heap_size: heap.total_heap_size,
                reductions: process.reductions,
                memory_bytes: heap.heap_bytes + process.inbox.message_len() * 8,
                minor_gcs: heap.minor_gcs,
                fullsweep_after: heap.fullsweep_after,
                min_heap_size: process.flags.min_heap_size,
                min_bin_vheap_size: heap.min_bin_vheap_size,
                max_heap_size: process.flags.max_heap_size,
                max_heap_size_kill: process.flags.max_heap_size_kill,
                max_heap_size_error_logger: process.flags.max_heap_size_error_logger,
                error_handler: process.flags.error_handler.clone(),
                initial_call: process.initial_call.clone(),
                monitored_by: rare
                    .map(|state| state.monitors_in.values().cloned().collect())
                    .unwrap_or_default(),
                save_calls_enabled: process.flags.save_calls_depth.is_some(),
                last_calls: rare
                    .map(|state| state.last_calls.iter().cloned().collect())
                    .unwrap_or_default(),
                group_leader: process.group_leader.clone(),
                trace_flags: process.flags.trace_flags,
                seq_trace_token: process.flags.seq_trace_token.clone(),
                parent: process.parent.clone(),
                async_dist: process.flags.async_dist,
                message_queue_data_off_heap: process.flags.message_queue_data_off_heap,
                gc_info: heap.gc_info,
            })
        })
    }

    /// Capture the layer-6 fields combined with live interpreter state.
    #[must_use]
    pub fn execution_snapshot(&self, pid: &Pid) -> Option<ResidentExecutionSnapshot> {
        let gc_info = self.process_heap_observation(pid)?.gc_info;
        self.read_process(pid, |process| {
            let process = process?;
            Some(ResidentExecutionSnapshot {
                reductions: process.reductions,
                gc_info,
                sensitive: process.flags.sensitive,
            })
        })
    }

    /// Return one resident's effective error-handler module.
    #[must_use]
    pub fn error_handler(&self, pid: &Pid) -> Option<AtomIndex> {
        self.read_process(pid, |process| process?.flags.error_handler.clone())
    }

    /// Record the alias lifetime mode attached to a monitor reference.
    pub fn record_alias_monitor_mode(
        &mut self,
        owner: &Pid,
        monitor_ref: DreamRef,
        mode: AliasMonitorMode,
    ) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .alias_monitors_out
                .insert(monitor_ref, mode);
            true
        })
    }

    /// Whether one resident owns an alias lifetime for a monitor ref.
    #[must_use]
    pub fn has_alias_monitor(&self, owner: &Pid, monitor_ref: &DreamRef) -> bool {
        self.read_process(owner, |process| {
            process
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.alias_monitors_out.contains_key(monitor_ref))
        })
    }

    /// Record one external call in a resident's saved-call ring.
    pub fn record_last_call(
        &mut self,
        pid: &Pid,
        module: AtomIndex,
        function: AtomIndex,
        arity: u32,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_last_call(module, function, arity);
            true
        })
    }

    /// Add one named-node monitor subscription.
    pub fn add_node_monitor(&mut self, owner: &Pid, node: erly_symbols::Atom) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().node_monitors.push(node);
            true
        })
    }

    /// Remove one named-node monitor subscription.
    pub fn remove_node_monitor(&mut self, owner: &Pid, node: &erly_symbols::Atom) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            let Some(index) = process
                .rare_opt()
                .and_then(|state| state.node_monitors.iter().position(|entry| entry == node))
            else {
                return false;
            };
            process.rare_mut().node_monitors.remove(index);
            true
        })
    }

    /// Remove matching monitor messages from one resident inbox.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn flush_monitor_messages(
        &mut self,
        owner: &Pid,
        monitor_ref: &DreamRef,
        drain_all: bool,
    ) -> bool {
        use dreamvm_mailbox::RecvResult;

        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            let is_match = |message: &Term| {
                matches!(message.view(), dreamvm_term::ReprView::Tuple(elements)
                    if elements.len() == 5
                        && matches!(elements[1].view(), dreamvm_term::ReprView::Ref(reference)
                            if reference == monitor_ref))
            };
            let mut removed = false;
            while let RecvResult::Consumed(_) =
                process.inbox.try_receive(|message| is_match(message))
            {
                removed = true;
                if !drain_all {
                    break;
                }
            }
            process.inbox.reset_save();
            removed
        })
    }

    /// Record the process-owned half of a port monitor.
    pub fn record_port_monitor(
        &mut self,
        owner: &Pid,
        monitor_ref: DreamRef,
        monitor: PortMonitorOut,
    ) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .port_monitors_out
                .insert(monitor_ref, monitor);
            true
        })
    }

    /// Return the target port of one process-owned monitor.
    #[must_use]
    pub fn port_monitor_target(&self, owner: &Pid, monitor_ref: &DreamRef) -> Option<DreamPort> {
        self.read_process(owner, |process| {
            process?
                .rare_opt()?
                .port_monitors_out
                .get(monitor_ref)
                .map(|monitor| monitor.port.clone())
        })
    }

    /// Remove the process-owned half of a port monitor.
    pub fn remove_port_monitor(&mut self, owner: &Pid, monitor_ref: &DreamRef) {
        self.write_process(owner, |process| {
            if let Some(process) = process
                && let Some(rare) = process.rare_opt_mut()
            {
                rare.port_monitors_out.remove(monitor_ref);
            }
        });
    }

    /// Set the initial-call observation for a pending child.
    pub fn set_initial_call(
        &mut self,
        pid: &Pid,
        module: AtomIndex,
        function: AtomIndex,
        arity: u32,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.initial_call = Some((module, function, arity));
            true
        })
    }

    /// Mark a pending child as a system process.
    pub fn set_system_process(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.system_process = true;
            true
        })
    }

    /// Whether a resident is classified as a system process.
    #[must_use]
    pub fn is_system_process(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.flags.system_process)
        })
    }

    /// Whether a resident traps exit signals.
    #[must_use]
    pub fn traps_exit(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.flags.trap_exit)
        })
    }

    /// Extend the table-owned wake obligation list.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn queue_wakeups(&mut self, wakeups: impl IntoIterator<Item = Pid>) {
        let mut wakeups = wakeups.into_iter();
        self.backend.queue_wakeups(&mut wakeups);
    }

    /// Queue one wake obligation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn queue_wakeup(&mut self, pid: Pid) {
        let mut wakeups = std::iter::once(pid);
        self.backend.queue_wakeups(&mut wakeups);
    }

    /// Whether a timer's encoded arming home differs from this scheduler.
    #[must_use]
    pub fn timer_is_sibling_owned(&self, arming_home: usize) -> bool {
        self.backend.timer_is_sibling_owned(arming_home)
    }

    /// Read or cancel one scheduler-local timer.
    pub fn access_local_timer(
        &mut self,
        timer_ref: &DreamRef,
        now: u64,
        cancel: bool,
    ) -> Option<u64> {
        self.backend.access_local_timer(timer_ref, now, cancel)
    }

    /// Arm one relative scheduler-local timer.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn start_timer(
        &mut self,
        now: u64,
        delay: u64,
        destination: OffHeapTerm,
        message: OffHeapTerm,
        delivery: dreamvm_timer::DeliveryKind,
    ) -> DreamRef {
        self.backend
            .start_timer(now, delay, destination, message, delivery)
    }

    /// Arm one absolute scheduler-local timer.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn start_timer_abs(
        &mut self,
        deadline: u64,
        destination: OffHeapTerm,
        message: OffHeapTerm,
        delivery: dreamvm_timer::DeliveryKind,
    ) -> DreamRef {
        self.backend
            .start_timer_abs(deadline, destination, message, delivery)
    }

    /// Route a timer access to its exact arming scheduler.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[allow(clippy::too_many_arguments)]
    pub fn route_sibling_timer_access(
        &self,
        arming_home: usize,
        timer_ref: DreamRef,
        requester: Pid,
        request_ref: DreamRef,
        cancel: bool,
        async_mode: bool,
        info: bool,
    ) -> bool {
        self.backend.route_control_to_home(
            arming_home,
            CrossSchedSignal::AccessTimer {
                arming_home,
                timer_ref,
                requester,
                req_ref: request_ref,
                cancel,
                async_mode,
                info,
            },
        )
    }

    /// Whether a resident is currently waiting.
    #[must_use]
    pub fn is_waiting(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.status == ProcessStatus::Waiting)
        })
    }

    /// Whether `suspender` currently owns a suspend count on `target`.
    #[must_use]
    pub fn is_suspended_by(&self, target: &Pid, suspender: &Pid) -> bool {
        self.read_process(target, |process| {
            process.is_some_and(|process| process.is_suspended_by(suspender))
        })
    }

    /// Deliver a reply directly to the executing resident's inbox.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_self_reply(&mut self, pid: &Pid, reply: Term) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_with_token(reply, None);
            true
        })
    }

    /// Queue one system task locally or route it to a sibling owner.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn queue_system_task(
        &mut self,
        target: &Pid,
        requester: Pid,
        request_id: Term,
        kind: crate::SystemTaskKind,
    ) -> bool {
        let transport_kind = match &kind {
            crate::SystemTaskKind::GarbageCollect { mode } => {
                dreamvm_resources::CrossSchedSystemTask::GarbageCollect {
                    major: matches!(mode, crate::GcRequest::Major),
                }
            }
            crate::SystemTaskKind::CheckProcessCode { module } => {
                dreamvm_resources::CrossSchedSystemTask::CheckProcessCode {
                    module: module.clone(),
                }
            }
        };
        if self
            .backend
            .route_cross_sched(CrossSchedSignal::SystemTask {
                target: target.clone(),
                requester: requester.clone(),
                request_id: OffHeapTerm::detach(&request_id),
                task: transport_kind,
            })
        {
            return true;
        }
        let delivered = self.write_process(target, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_signal(crate::Signal::SystemTask {
                request_id,
                requester,
                kind,
            });
            true
        });
        if delivered {
            let mut wakeups = std::iter::once(target.clone());
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            self.backend.queue_wakeups(&mut wakeups);
        }
        delivered
    }

    /// Replace `trap_exit` and return its prior value.
    pub fn set_trap_exit(&mut self, pid: &Pid, value: bool) -> Option<bool> {
        self.write_process(pid, |process| {
            Some(SignalDispatch::process_flag_trap_exit(process?, value))
        })
    }

    /// Replace scheduler priority and return its prior value.
    pub fn set_priority(&mut self, pid: &Pid, value: ProcessPriority) -> Option<ProcessPriority> {
        self.write_process(pid, |process| {
            Some(SignalDispatch::process_flag_priority(process?, value))
        })
    }

    /// Replace minimum heap size and return its prior value.
    pub fn set_min_heap_size(&mut self, pid: &Pid, value: usize) -> Option<usize> {
        self.write_process(pid, |process| {
            Some(SignalDispatch::process_flag_min_heap_size(process?, value))
        })
    }

    /// Replace `async_dist` and return its prior value.
    pub fn set_async_dist(&mut self, pid: &Pid, value: bool) -> Option<bool> {
        self.write_process(pid, |process| {
            Some(std::mem::replace(&mut process?.flags.async_dist, value))
        })
    }

    /// Replace `sensitive` and return its prior value.
    pub fn set_sensitive(&mut self, pid: &Pid, value: bool) -> Option<bool> {
        self.write_process(pid, |process| {
            Some(std::mem::replace(&mut process?.flags.sensitive, value))
        })
    }

    /// Add one topology subscription and return the prior subscription count.
    pub fn subscribe_monitor_nodes(
        &mut self,
        pid: &Pid,
        options: MonitorNodesOpts,
    ) -> Option<usize> {
        self.write_process(pid, |process| {
            Some(process?.flags.monitor_nodes_subscribe(options))
        })
    }

    /// Remove one matching topology subscription and return the prior count.
    pub fn unsubscribe_monitor_nodes(
        &mut self,
        pid: &Pid,
        options: MonitorNodesOpts,
    ) -> Option<usize> {
        self.write_process(pid, |process| {
            Some(process?.flags.monitor_nodes_unsubscribe(options))
        })
    }

    /// Return the current topology-subscription count.
    #[must_use]
    pub fn monitor_nodes_count(&self, pid: &Pid) -> Option<usize> {
        self.read_process(pid, |process| Some(process?.flags.monitor_nodes.len()))
    }

    /// Subscribe a native process to full node events and arm its classifier.
    pub fn subscribe_native_monitor_nodes(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .flags
                .monitor_nodes_subscribe(MonitorNodesOpts::NATIVE_FULL);
            process
                .flags
                .arm_kernel(dreamvm_bif_traits::KernelMask::NODES);
            true
        })
    }

    /// Arm the native kernel-signal classifier for one resident.
    pub fn arm_kernel_signals(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .flags
                .arm_kernel(dreamvm_bif_traits::KernelMask::SIGNALS);
            true
        })
    }

    /// Arm one exact native kernel classifier bit on a resident.
    pub fn arm_kernel_mask(&mut self, pid: &Pid, mask: dreamvm_bif_traits::KernelMask) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.arm_kernel(mask);
            true
        })
    }

    /// Replace the error-handler module and return its prior override.
    pub fn set_error_handler(&mut self, pid: &Pid, module: AtomIndex) -> Option<Option<AtomIndex>> {
        self.write_process(pid, |process| {
            Some(process?.flags.error_handler.replace(module))
        })
    }

    /// Replace the maximum-heap policy and return its prior policy.
    pub fn set_max_heap_size(
        &mut self,
        pid: &Pid,
        size: Option<usize>,
        kill: bool,
        error_logger: bool,
    ) -> Option<(Option<usize>, bool, bool)> {
        self.write_process(pid, |process| {
            let process = process?;
            let prior = (
                process.flags.max_heap_size,
                process.flags.max_heap_size_kill,
                process.flags.max_heap_size_error_logger,
            );
            process.flags.max_heap_size = size;
            process.flags.max_heap_size_kill = kill;
            process.flags.max_heap_size_error_logger = error_logger;
            Some(prior)
        })
    }

    /// Return the current maximum-heap policy for validation before update.
    #[must_use]
    pub fn max_heap_size(&self, pid: &Pid) -> Option<(Option<usize>, bool, bool)> {
        self.read_process(pid, |process| {
            let process = process?;
            Some((
                process.flags.max_heap_size,
                process.flags.max_heap_size_kill,
                process.flags.max_heap_size_error_logger,
            ))
        })
    }

    /// Replace the full-sweep threshold and return its prior effective value.
    pub fn set_fullsweep_after(&mut self, pid: &Pid, value: u32) -> Option<u32> {
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.addresses_current(pid) && self.current_heap.is_some() {
            let prior = self.write_process(pid, |process| {
                let process = process?;
                Some(
                    process
                        .flags
                        .fullsweep_after
                        .replace(value)
                        .unwrap_or(u16::MAX as u32),
                )
            })?;
            self.current_heap
                .expect("the current heap was checked above")
                .set_max_minor_gcs(value.min(u16::MAX as u32) as u16);
            return Some(prior);
        }
        self.backend.set_process_fullsweep_after(pid, value)
    }

    /// Replace the binary virtual-heap floor and return its prior value.
    pub fn set_min_bin_vheap_size(&mut self, pid: &Pid, value: usize) -> Option<usize> {
        let vm_floor = self.backend.spawn_defaults().min_bin_vheap_size;
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.addresses_current(pid) && self.current_heap.is_some() {
            let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, vm_floor);
            let prior = self
                .current_heap
                .expect("the current heap was checked above")
                .set_min_bin_vheap_size(rounded);
            return Some(prior);
        }
        self.backend
            .set_process_min_bin_vheap_size(pid, value, vm_floor)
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

    /// Replace saved-call depth and return its prior depth.
    pub fn set_save_calls(&mut self, pid: &Pid, depth: usize) -> Option<usize> {
        self.write_process(pid, |process| {
            let process = process?;
            let prior = process.flags.save_calls_depth.unwrap_or(0);
            if depth == 0 {
                process.flags.save_calls_depth = None;
                if let Some(rare) = process.rare_opt_mut() {
                    rare.last_calls.clear();
                }
            } else {
                process.flags.save_calls_depth = Some(depth);
                if let Some(rare) = process.rare_opt_mut() {
                    while rare.last_calls.len() > depth {
                        rare.last_calls.pop_front();
                    }
                }
            }
            Some(prior)
        })
    }

    /// Replace the VM-wide full-sweep default and return its prior value.
    pub fn set_default_fullsweep_after(&self, value: u32) -> u32 {
        self.backend.set_default_fullsweep_after(value)
    }

    /// Replace the VM-wide minimum heap default and return its prior value.
    pub fn set_default_min_heap_size(&self, value: usize) -> usize {
        self.backend.set_default_min_heap_size(value)
    }

    /// Replace the VM-wide minimum binary virtual heap default.
    pub fn set_default_min_bin_vheap_size(&self, value: usize) -> usize {
        self.backend.set_default_min_bin_vheap_size(value)
    }

    /// Replace the VM-wide stacktrace depth default.
    pub fn set_default_backtrace_depth(&self, value: usize) -> usize {
        self.backend.set_default_backtrace_depth(value)
    }

    /// Read the VM-wide minimum heap default.
    #[must_use]
    pub fn default_min_heap_size(&self) -> usize {
        self.backend.spawn_defaults().min_heap_size
    }

    /// Replace the VM-wide maximum heap policy and return its prior policy.
    pub fn set_default_max_heap(
        &self,
        size: usize,
        kill: bool,
        error_logger: bool,
        include_shared_binaries: bool,
    ) -> (usize, bool, bool, bool) {
        self.backend
            .set_default_max_heap(size, kill, error_logger, include_shared_binaries)
    }

    /// Whether the target is resident on this scheduler home.
    #[must_use]
    pub fn target_is_home_local(&self, target: &Pid) -> bool {
        self.backend.target_is_home_local(target)
    }

    /// Record the caller-owned half of a link.
    pub fn record_link_half(&mut self, owner: &Pid, peer: Pid) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            let rare = process.rare_mut();
            rare.links.insert(peer.clone());
            rare.links_unlinking.remove(&peer);
            true
        })
    }

    /// Remove the caller-owned half and any pending unlink for a peer.
    pub fn remove_link_half(&mut self, owner: &Pid, peer: &Pid) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            let rare = process.rare_mut();
            rare.links.remove(peer);
            rare.priority_links.remove(peer);
            rare.links_unlinking.remove(peer);
            true
        })
    }

    /// Whether a process owns an active link half to a peer.
    #[must_use]
    pub fn has_link(&self, owner: &Pid, peer: &Pid) -> bool {
        self.read_process(owner, |process| {
            process
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.links.contains(peer))
        })
    }

    /// Whether a process already has an unlink in flight for a peer.
    #[must_use]
    pub fn has_pending_unlink(&self, owner: &Pid, peer: &Pid) -> bool {
        self.read_process(owner, |process| {
            process
                .and_then(Process::rare_opt)
                .is_some_and(|rare| rare.links_unlinking.contains_key(peer))
        })
    }

    /// Mint the next unlink id for one process.
    pub fn next_unlink_id(&self, owner: &Pid) -> Option<u64> {
        self.read_process(owner, |process| Some(process?.next_unlink_id()))
    }

    /// Record one unlink id as in flight for a peer.
    pub fn record_pending_unlink(&mut self, owner: &Pid, peer: Pid, id: u64) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().links_unlinking.insert(peer, id);
            true
        })
    }

    /// Record a remote distribution link request.
    pub fn queue_dist_link(&mut self, pending: PendingDistLink) {
        self.backend.queue_dist_link(pending);
    }

    /// Record a remote distribution unlink request.
    pub fn queue_dist_unlink(&mut self, pending: PendingDistUnlink) {
        self.backend.queue_dist_unlink(pending);
    }

    /// Record a remote distribution exit request.
    pub fn queue_dist_exit(&mut self, pending: PendingDistExit) {
        self.backend.queue_dist_exit(pending);
    }

    /// Record one accepted inbound distribution relationship which lost exit.
    pub fn queue_dist_relationship_noproc(&mut self, pending: PendingDistRelationshipNoproc) {
        self.backend.queue_dist_relationship_noproc(pending);
    }

    /// Route a link request to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_link(&mut self, target: Pid, from: Pid) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::Link { target, from })
    }

    /// Route an unlink request to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_unlink(&mut self, target: Pid, from: Pid, id: u64) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::Unlink { target, from, id })
    }

    /// Route an exit request to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_exit(
        &mut self,
        target: Pid,
        from: Pid,
        reason: OffHeapTerm,
        link_exit: bool,
        priority: bool,
    ) -> bool {
        self.backend.route_cross_sched(CrossSchedSignal::Exit {
            target,
            from,
            reason,
            link_exit,
            priority,
        })
    }

    /// Route a monitor request to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_monitor(
        &mut self,
        target: Pid,
        from: Pid,
        monitor_ref: DreamRef,
        registered_name: Option<AtomIndex>,
    ) -> bool {
        self.backend.route_cross_sched(CrossSchedSignal::Monitor {
            target,
            from,
            mref: monitor_ref,
            registered_name,
        })
    }

    /// Route one process-introspection request to a sibling owner.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_introspect(
        &self,
        target: Pid,
        requester: Pid,
        request_ref: DreamRef,
        items: dreamvm_resources::cross_sched::IntrospectItems,
    ) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::IntrospectRequest {
                target,
                requester,
                req_ref: request_ref,
                items,
            })
    }

    /// Route one process-code check to a sibling owner.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_code_check(
        &self,
        target: Pid,
        requester: Pid,
        request_ref: DreamRef,
        module: OffHeapTerm,
    ) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::CheckProcessCode {
                target,
                requester,
                req_ref: request_ref,
                module,
            })
    }

    /// Route a demonitor request to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_demonitor(&mut self, target: Pid, monitor_ref: DreamRef) -> bool {
        self.backend.route_cross_sched(CrossSchedSignal::Demonitor {
            target,
            mref: monitor_ref,
        })
    }

    /// Route a trace-flag update to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_trace_update(
        &mut self,
        target: Pid,
        flags: u32,
        tracer: Pid,
        enable: bool,
    ) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::SetTraceFlags {
                target,
                flags,
                tracer,
                how: enable,
            })
    }

    /// Route a group-leader update to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_group_leader(&self, target: Pid, leader: Pid) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::GroupLeader {
                target,
                group_leader: leader,
            })
    }

    /// Route a suspend request to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_suspend(
        &self,
        target: Pid,
        requester: Pid,
        request_ref: DreamRef,
        unless_suspending: bool,
    ) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::SuspendProcess {
                target,
                requester,
                req_ref: request_ref,
                unless_suspending,
            })
    }

    /// Route a resume request to a sibling-owned target.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_resume(&self, target: Pid, requester: Pid, request_ref: DreamRef) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::ResumeProcess {
                target,
                requester,
                req_ref: request_ref,
            })
    }

    /// Release every suspend held by one exiting sibling on `target`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_release_suspend(&self, target: Pid, suspender: Pid) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::ReleaseSuspend { target, suspender })
    }

    /// Record that one process may hold a suspend on a sibling resident.
    pub fn record_sibling_suspend(&mut self, owner: &Pid, target: Pid) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().suspending_remote.insert(target);
            true
        })
    }

    /// Install one process-owned synchronous sibling-reply slot.
    pub fn register_sibling_reply(
        &mut self,
        owner: &Pid,
        request_ref: DreamRef,
        slot: IntrospectReplyCell,
    ) -> bool {
        self.write_process(owner, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .introspect_reply_waiters
                .insert(request_ref, slot);
            true
        })
    }

    /// Remove a sibling-reply slot after an outbound route fails.
    pub fn remove_sibling_reply(&mut self, owner: &Pid, request_ref: &DreamRef) {
        self.write_process(owner, |process| {
            if let Some(process) = process
                && let Some(rare) = process.rare_opt_mut()
            {
                rare.introspect_reply_waiters.remove(request_ref);
            }
        });
    }

    /// Enqueue an unlink signal on a resident and publish its wake obligation.
    pub fn enqueue_unlink_signal(&mut self, target: &Pid, from: Pid, id: u64) -> bool {
        let Some(wake) = self.write_process(target, |process| {
            let process = process?;
            process.push_signal(crate::Signal::Unlink { from, id });
            Some(process.status == ProcessStatus::Waiting)
        }) else {
            return false;
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if wake {
            let mut wakeups = std::iter::once(target.clone());
            self.backend.queue_wakeups(&mut wakeups);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = wake;
        true
    }

    /// Install the trapping caller's half-link and synthetic dead-peer exit.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn enqueue_dead_link_exit(&mut self, caller: &Pid, peer: Pid, reason: Term) -> bool {
        self.write_process(caller, |process| {
            let Some(process) = process else {
                return false;
            };
            let rare = process.rare_mut();
            rare.links.insert(peer.clone());
            rare.links_unlinking.remove(&peer);
            process.push_signal(crate::Signal::Exit {
                from: peer,
                reason: crate::ExitReason::Abnormal(reason),
                link_exit: true,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
            if process.status == ProcessStatus::Waiting {
                process.status = ProcessStatus::Runnable;
            }
            true
        })
    }

    /// Enqueue one direct exit signal on a resident.
    pub fn enqueue_exit_signal(
        &mut self,
        target: &Pid,
        from: Pid,
        reason: crate::ExitReason,
        normal_kills: bool,
        priority: bool,
    ) -> bool {
        if !self.backend.is_alive(target) {
            return false;
        }
        let delivered = self.write_process(target, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_signal(crate::Signal::Exit {
                from,
                #[cfg(feature = "term-heap-kernel-migration")]
                origin: crate::ResidentSignalExitOrigin::LocalSource,
                reason,
                link_exit: false,
                normal_kills,
                trace_token: None,
                priority,
            });
            true
        });
        if normal_kills && delivered {
            self.backend.arm_pending_self_signal_drain();
        }
        delivered
    }

    /// Enqueue a port's exit signal on the process still linked to it.
    ///
    /// A port exit is its own signal kind, not a process exit: the drain reads
    /// the receiver's `trap_exit` at the point of observation and either
    /// delivers `{'EXIT', Port, Reason}` or terminates the receiver, keeping
    /// signal/message arrival order intact either way. Both arms are needed --
    /// `erlang:exit(Port, Reason)` carries an arbitrary reason, so unlike the
    /// natural-EOF path it can be lethal to a non-trapping owner.
    ///
    /// `reason` arrives already rewritten: `kill` reaches this function as
    /// `killed`, per `erts/emulator/beam/io.c:3850`.
    ///
    /// `sender` is the process that raised the signal, so a process killing the
    /// port it owns drains the result before running on rather than outliving
    /// its own death -- the same self-signal rule
    /// [`Self::deliver_port_badsig`] applies.
    ///
    /// Returns whether the signal was enqueued; a dead target takes nothing.
    ///
    /// OTP: `erts_port_exit` -> `erts_deliver_port_exit`'s `link_port_exit`
    /// walk over the port's link tree (`erts/emulator/beam/io.c`).
    pub fn enqueue_port_exit_signal(
        &mut self,
        target: &Pid,
        sender: &Pid,
        from: DreamPort,
        reason: crate::ExitReason,
    ) -> bool {
        if !self.backend.is_alive(target) {
            return false;
        }
        let delivered = self.write_process(target, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_signal(crate::Signal::PortExit { from, reason });
            if process.status == ProcessStatus::Waiting {
                process.status = ProcessStatus::Runnable;
            }
            true
        });
        if delivered && target == sender {
            self.backend.arm_pending_self_signal_drain();
        }
        delivered
    }

    /// Arm the exact current resident to drain a selected self-originated port
    /// exit before another BEAM instruction executes.
    ///
    /// The stable publication terminal reports this duty only after the
    /// signal is visible. The scheduler-owned lexical port frame calls this
    /// immediately after that commit; no arbitrary pid or signal body crosses
    /// this narrow owner-local capability.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn arm_exact_current_port_self_signal_drain(&mut self) {
        assert!(
            self.current_pid().is_some(),
            "a selected port self-drain requires one exact current resident"
        );
        self.backend.arm_pending_self_signal_drain();
    }

    /// Enqueue one link-propagated exit and publish its wake obligation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn enqueue_link_exit_signal(
        &mut self,
        target: &Pid,
        from: Pid,
        reason: crate::ExitReason,
        trace_token: Option<crate::SeqTraceToken>,
    ) -> bool {
        let Some(wake) = self.write_process(target, |process| {
            let process = process?;
            process.push_signal(crate::Signal::Exit {
                from,
                reason,
                link_exit: true,
                normal_kills: false,
                trace_token,
                priority: false,
            });
            let wake = process.wake_eligible();
            if wake {
                process.status = ProcessStatus::Runnable;
            }
            Some(
                (wake || process.status == ProcessStatus::TrapWaiting).then(|| process.pid.clone()),
            )
        }) else {
            return false;
        };
        if let Some(wake) = wake {
            self.backend.queue_wakeups(&mut std::iter::once(wake));
        }
        true
    }

    /// Enqueue one monitor DOWN and publish its exact wake obligation.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn enqueue_monitor_down(
        &mut self,
        target: &Pid,
        monitor_ref: DreamRef,
        object: crate::MonitorObject,
        reason: Term,
    ) -> bool {
        let Some(wake) = self.write_process(target, |process| {
            let process = process?;
            process.settle_io_reply_on_down(&monitor_ref);
            process.push_signal(crate::Signal::Down {
                ref_id: monitor_ref,
                object,
                reason,
            });
            let wake = process.wake_eligible();
            if wake {
                process.status = ProcessStatus::Runnable;
            }
            Some(
                (wake || process.status == ProcessStatus::TrapWaiting).then(|| process.pid.clone()),
            )
        }) else {
            return false;
        };
        if let Some(wake) = wake {
            self.backend.queue_wakeups(&mut std::iter::once(wake));
        }
        true
    }

    /// Route one monitor DOWN to a sibling-owned observer.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_monitor_down(
        &mut self,
        target: Pid,
        monitor_ref: DreamRef,
        object: crate::MonitorObject,
        reason: OffHeapTerm,
    ) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::MonitorDown {
                target,
                mref: monitor_ref,
                object: object.into(),
                reason,
            })
    }

    /// Fully release an exiting resident's suspend hold on one local target.
    pub fn release_suspend_of(&mut self, suspender: &Pid, target: &Pid) -> bool {
        let Some(wake) = self.write_process(target, |process| {
            let process = process?;
            let Some(rare) = process.rare_opt_mut() else {
                return Some(None);
            };
            if rare.suspenders.remove(suspender).is_none() {
                return Some(None);
            }
            let wake = !process.has_suspend_hold() && process.status == ProcessStatus::Suspended;
            if wake {
                process.status = ProcessStatus::Runnable;
            }
            Some(wake.then(|| process.pid.clone()))
        }) else {
            return false;
        };
        if let Some(wake) = wake {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            self.backend.queue_wakeups(&mut std::iter::once(wake));
            #[cfg(feature = "term-heap-kernel-migration")]
            drop(wake);
        }
        true
    }

    /// Drop one dead target from a surviving suspender's origin half.
    pub fn remove_suspending_target(&mut self, suspender: &Pid, target: &Pid) {
        self.write_process(suspender, |process| {
            if let Some(process) = process
                && let Some(rare) = process.rare_opt_mut()
            {
                rare.suspending.remove(target);
                rare.suspending_remote.remove(target);
            }
        });
    }

    /// Return the owned target of one outgoing monitor.
    #[must_use]
    pub fn outgoing_monitor_target(
        &self,
        observer: &Pid,
        monitor_ref: &DreamRef,
    ) -> Option<OutgoingMonitorTarget> {
        self.read_process(observer, |process| {
            process?.rare_opt()?.monitors_out.get(monitor_ref).cloned()
        })
    }

    /// Record an outgoing monitor half on its observer.
    pub fn record_outgoing_monitor(
        &mut self,
        observer: &Pid,
        monitor_ref: DreamRef,
        target: OutgoingMonitorTarget,
    ) -> bool {
        self.write_process(observer, |process| {
            let Some(process) = process else {
                return false;
            };
            process.rare_mut().monitors_out.insert(monitor_ref, target);
            true
        })
    }

    /// Record one incoming process monitor.
    pub fn record_incoming_monitor(
        &mut self,
        pid: &Pid,
        monitor_ref: DreamRef,
        observer: Pid,
        registered_name: Option<AtomIndex>,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.record_incoming_monitor(monitor_ref, observer, registered_name);
            true
        })
    }

    /// Remove one incoming process monitor.
    pub fn remove_incoming_monitor(&mut self, pid: &Pid, monitor_ref: &DreamRef) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.remove_incoming_monitor(monitor_ref);
            }
        });
    }

    /// Apply the target half of an asynchronous unlink and return its identity.
    pub fn accept_unlink(&mut self, pid: &Pid, from: &Pid) -> Option<Pid> {
        self.write_process(pid, |process| {
            let process = process?;
            let self_pid = process.pid.clone();
            let initiator_unlinking_back = process
                .rare_opt()
                .is_some_and(|rare| rare.links_unlinking.contains_key(from));
            if !initiator_unlinking_back {
                let rare = process.rare_mut();
                rare.links.remove(from);
                rare.priority_links.remove(from);
            }
            Some(self_pid)
        })
    }

    /// Route an unlink acknowledgement to a sibling-owned initiator.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn route_sibling_unlink_ack(&self, target: Pid, from: Pid, id: u64) -> bool {
        self.backend
            .route_cross_sched(CrossSchedSignal::UnlinkAck { target, from, id })
    }

    /// Enqueue a local unlink acknowledgement and report whether it needs wake.
    pub fn enqueue_unlink_ack(&mut self, target: &Pid, from: Pid, id: u64) -> bool {
        self.write_process(target, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_signal(Signal::UnlinkAck { from, id });
            process.status == ProcessStatus::Waiting
        })
    }

    /// Apply a correlated unlink acknowledgement.
    pub fn accept_unlink_ack(&mut self, pid: &Pid, from: &Pid, id: u64) {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return;
            };
            let pending_id = process
                .rare_opt()
                .and_then(|rare| rare.links_unlinking.get(from).copied());
            if pending_id != Some(id) {
                return;
            }
            let rare = process.rare_mut();
            rare.links.remove(from);
            rare.links_unlinking.remove(from);
            rare.priority_links.remove(from);
        });
    }

    /// Accept one process-owned scheduler system task.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn accept_system_task(
        &mut self,
        pid: &Pid,
        requester: Pid,
        request_id: OffHeapTerm,
        kind: crate::SystemTaskKind,
    ) {
        let accepted = self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            match kind {
                crate::SystemTaskKind::GarbageCollect { mode } => {
                    process.request_gc(mode);
                    process.push_pending_system_gc(crate::PendingSystemGc {
                        requester,
                        request_id,
                    });
                }
                crate::SystemTaskKind::CheckProcessCode { module } => {
                    process.push_pending_system_code_check(crate::PendingSystemCodeCheck {
                        requester,
                        request_id,
                        module,
                    });
                }
            }
            true
        });
        if accepted {
            self.backend.arm_pending_self_system_task();
        }
    }

    /// Accept one resident-rooted scheduler system task.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn accept_system_task(
        &mut self,
        pid: &Pid,
        requester: Pid,
        request_id: crate::signal_queue::ResidentSignalRoot,
        kind: crate::SystemTaskKind,
    ) {
        let accepted = self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            match kind {
                crate::SystemTaskKind::GarbageCollect { mode } => {
                    process.request_gc(mode);
                    process.push_pending_system_gc(crate::PendingSystemGc {
                        requester,
                        request_id,
                    });
                }
                crate::SystemTaskKind::CheckProcessCode { module } => {
                    process.push_pending_system_code_check(crate::PendingSystemCodeCheck {
                        requester,
                        request_id,
                        module,
                    });
                }
            }
            true
        });
        if accepted {
            self.backend.arm_pending_self_system_task();
        }
    }

    /// Resume one bounded deferred-message build slice.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn resume_deferred_message_builder(
        &mut self,
        pid: &Pid,
        id: u64,
    ) -> Option<dreamvm_error::DeferredMessageBuildStep> {
        self.write_process(pid, |process| process?.resume_deferred_message_builder(id))
    }

    /// Charge reductions built by one taskless deferred-message slice.
    pub fn charge_reductions(&mut self, pid: &Pid, reductions: u32) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.reductions = process.reductions.saturating_add(u64::from(reductions));
            }
        });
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

    /// Finish and release one deferred-message builder.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn finish_deferred_message_builder(&mut self, pid: &Pid, id: u64) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.finish_deferred_message_builder(id);
            }
        });
    }

    /// Settle one signal slot as a converted mailbox message.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn settle_signal_message(
        &mut self,
        pid: &Pid,
        index: Option<usize>,
        message: Term,
        token: MsgToken,
        priority: bool,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            if priority {
                if let Some(index) = index {
                    process.discard_signal_slot(index);
                }
                process.push_priority_msg_token(message, token);
            } else {
                match index {
                    Some(index) => {
                        process.convert_signal_in_place_with_token(index, message, token)
                    }
                    None => process.push_msg_token(message, token),
                }
            }
            true
        })
    }

    /// Settle one signal slot as adjacent ordinary mailbox messages.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn settle_signal_messages(
        &mut self,
        pid: &Pid,
        index: usize,
        messages: Vec<Term>,
        off_heap: bool,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .inbox
                .convert_signal_in_place_many(index, messages, off_heap);
            true
        })
    }

    /// Discard one already-drained arrival slot.
    pub fn discard_signal_slot(&mut self, pid: &Pid, index: usize) {
        self.write_process(pid, |process| {
            if let Some(process) = process {
                process.discard_signal_slot(index);
            }
        });
    }

    /// Record an outbound distribution monitor.
    pub fn queue_dist_monitor(&mut self, pending: PendingDistMonitor) {
        self.backend.queue_dist_monitor(pending);
    }

    /// Record an outbound distribution demonitor.
    pub fn queue_dist_demonitor(&mut self, pending: PendingDistDemonitor) {
        self.backend.queue_dist_demonitor(pending);
    }

    /// Install a custom monitor tag.
    pub fn insert_monitor_tag(&mut self, monitor_ref: DreamRef, tag: OffHeapTerm) {
        self.backend.insert_monitor_tag(monitor_ref, tag);
    }

    /// Remove and return a custom monitor tag.
    pub fn take_monitor_tag(&mut self, monitor_ref: &DreamRef) -> Option<OffHeapTerm> {
        self.backend.take_monitor_tag(monitor_ref)
    }

    /// Remove a custom monitor tag without returning it.
    pub fn remove_monitor_tag(&mut self, monitor_ref: &DreamRef) {
        self.backend.remove_monitor_tag(monitor_ref);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Addressing counters for `callback_backend_matches_table_addressing_and_semantics`.
    //
    // These are process-global, and `cargo test` runs a crate's tests as
    // threads in ONE process (where `cargo nextest` gives each its own), so any
    // other test reaching the counting visitors lands inside this test's
    // measurement window. Only the counting callback set below touches them,
    // and only that one test installs it; every other test uses the plain
    // visitors. Do not widen `counting_table_callbacks` to a second caller.
    static PID_READS: AtomicUsize = AtomicUsize::new(0);
    static PID_WRITES: AtomicUsize = AtomicUsize::new(0);
    static KEY_READS: AtomicUsize = AtomicUsize::new(0);
    static KEY_WRITES: AtomicUsize = AtomicUsize::new(0);

    fn visit_table_process(
        table: &ProcessTable,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        visit(table.get(pid));
    }

    fn visit_table_process_mut(
        table: &mut ProcessTable,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        visit(table.get_mut(pid));
    }

    fn visit_table_process_by_key(
        table: &ProcessTable,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        visit(table.get_by_local_key(key));
    }

    fn visit_table_process_by_key_mut(
        table: &mut ProcessTable,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        visit(table.get_mut_by_local_key(key));
    }

    fn count_table_process(
        table: &ProcessTable,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        PID_READS.fetch_add(1, Ordering::Relaxed);
        visit_table_process(table, pid, visit);
    }

    fn count_table_process_mut(
        table: &mut ProcessTable,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        PID_WRITES.fetch_add(1, Ordering::Relaxed);
        visit_table_process_mut(table, pid, visit);
    }

    fn count_table_process_by_key(
        table: &ProcessTable,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        KEY_READS.fetch_add(1, Ordering::Relaxed);
        visit_table_process_by_key(table, key, visit);
    }

    fn count_table_process_by_key_mut(
        table: &mut ProcessTable,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        KEY_WRITES.fetch_add(1, Ordering::Relaxed);
        visit_table_process_by_key_mut(table, key, visit);
    }

    /// The counting callback set. Exactly one test installs it; see the
    /// counters' own comment for why a second caller would break it.
    fn counting_table_callbacks() -> ResidentCallbacks<ProcessTable> {
        let mut callbacks = table_callbacks();
        callbacks.visit_process = count_table_process;
        callbacks.visit_process_mut = count_table_process_mut;
        callbacks.visit_process_by_key = count_table_process_by_key;
        callbacks.visit_process_by_key_mut = count_table_process_by_key_mut;
        callbacks
    }

    pub(super) fn table_callbacks() -> ResidentCallbacks<ProcessTable> {
        let callbacks = ResidentCallbacks::new(
            visit_table_process,
            visit_table_process_mut,
            visit_table_process_by_key,
            visit_table_process_by_key_mut,
            ProcessTable::identity_domain,
            ProcessTable::atom_table,
            ProcessTable::arc_atom_table,
            ProcessTable::export_lookup,
            ProcessTable::trace_match_spec_validator,
            ProcessTable::trace_code_barrier,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            ProcessTable::native_spawner,
            ResidentSemanticCallbacks::for_process_table_test(),
        );
        #[cfg(feature = "test-observability")]
        let callbacks = callbacks.observing_selective_receive(
            ProcessTable::record_selective_receive_scan,
            ProcessTable::record_selective_receive_removal,
        );
        callbacks
    }

    #[test]
    fn callback_backend_matches_table_addressing_and_semantics() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let current = table.spawn(SpawnOpts::default());
        #[cfg(feature = "term-heap-kernel-migration")]
        let current = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("reserve current callback fixture")
            .publish(&mut table);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let peer = table.spawn(SpawnOpts::default());
        #[cfg(feature = "term-heap-kernel-migration")]
        let peer = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("reserve peer callback fixture")
            .publish(&mut table);
        let current_key = table.local_pid_key(&current).unwrap();
        PID_READS.store(0, Ordering::Relaxed);
        PID_WRITES.store(0, Ordering::Relaxed);
        KEY_READS.store(0, Ordering::Relaxed);
        KEY_WRITES.store(0, Ordering::Relaxed);

        let callbacks = counting_table_callbacks();
        ResidentOps::with_callbacks(
            &mut table,
            &callbacks,
            Some(CurrentResident::new(&current, &current_key)),
            |ops| {
                assert!(ops.set_group_leader(&current, peer.clone()));
                assert_eq!(ops.group_leader(&current), Some(peer.clone()));
                assert!(!ops.is_waiting(&peer));
                assert_eq!(ops.set_trap_exit(&peer, true), Some(false));
                assert_eq!(ops.process_limit(), ProcessTable::DEFAULT_MAX_PROCESSES);
            },
        );

        assert_eq!(KEY_WRITES.load(Ordering::Relaxed), 1);
        assert_eq!(
            KEY_READS.load(Ordering::Relaxed),
            2,
            "one key read validates the scope and one serves the owned read"
        );
        assert_eq!(PID_READS.load(Ordering::Relaxed), 1);
        assert_eq!(PID_WRITES.load(Ordering::Relaxed), 1);
        assert!(table.get(&peer).unwrap().flags.trap_exit);
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod legacy_tests {
    use super::tests::table_callbacks;
    use super::*;
    use dreamvm_atom_table::AtomTable;

    #[test]
    fn callback_backend_holds_waiting_target_until_last_resume() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let suspender = table.spawn(SpawnOpts::default());
        let target = table.spawn(SpawnOpts::default());
        table.get_mut(&target).unwrap().status = ProcessStatus::Waiting;
        let current_key = table.local_pid_key(&suspender).unwrap();
        let callbacks = table_callbacks();

        ResidentOps::with_callbacks(
            &mut table,
            &callbacks,
            Some(CurrentResident::new(&suspender, &current_key)),
            |ops| {
                assert_eq!(ops.suspend_target(&suspender, &target), 1);
                assert_eq!(ops.suspend_target(&suspender, &target), 2);
                assert!(ops.send(&target, Term::from(1_i64)));
                assert!(ops.send(&target, Term::from(2_i64)));
                assert_eq!(
                    ops.read_process(&target, |process| process.unwrap().status.clone()),
                    ProcessStatus::Suspended
                );
                assert_eq!(
                    ops.read_process(&target, |process| process.unwrap().inbox.peek_all()),
                    vec![Term::from(1_i64), Term::from(2_i64)]
                );
                assert!(ops.take_pending_wakeups().is_empty());

                assert_eq!(ops.resume_target(&suspender, &target), Some(1));
                assert_eq!(
                    ops.read_process(&target, |process| process.unwrap().status.clone()),
                    ProcessStatus::Suspended
                );
                assert!(ops.take_pending_wakeups().is_empty());

                assert_eq!(ops.resume_target(&suspender, &target), Some(0));
                assert_eq!(
                    ops.read_process(&target, |process| process.unwrap().status.clone()),
                    ProcessStatus::Runnable
                );
                assert_eq!(ops.take_pending_wakeups(), vec![target.clone()]);
            },
        );
    }

    #[test]
    fn callback_backend_rejects_a_mismatched_current_before_running() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let first = table.spawn(SpawnOpts::default());
        let second = table.spawn(SpawnOpts::default());
        let second_key = table.local_pid_key(&second).unwrap();
        let callbacks = table_callbacks();
        let mut ran = false;

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ResidentOps::with_callbacks(
                &mut table,
                &callbacks,
                Some(CurrentResident::new(&first, &second_key)),
                |ops| {
                    ran = true;
                    assert_eq!(ops.set_trap_exit(&first, true), Some(false));
                    assert_eq!(ops.set_trap_exit(&second, true), Some(false));
                },
            );
        }));

        assert!(result.is_err());
        assert!(!ran, "current-resident validation must precede the scope");
        assert!(!table.get(&first).unwrap().flags.trap_exit);
        assert!(!table.get(&second).unwrap().flags.trap_exit);
    }

    fn skip_process_visit(
        _table: &ProcessTable,
        _pid: &Pid,
        _visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
    }

    fn repeat_process_visit(
        table: &ProcessTable,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        let process = table.get(pid);
        visit(process);
        visit(process);
    }

    #[test]
    fn callback_backend_requires_exactly_one_visitor_completion() {
        let atoms = Arc::new(AtomTable::default());
        for invalid in [
            skip_process_visit as VisitProcess<ProcessTable>,
            repeat_process_visit,
        ] {
            let mut table = ProcessTable::new(Arc::clone(&atoms));
            let pid = table.spawn(SpawnOpts::default());
            let mut callbacks = table_callbacks();
            callbacks.visit_process = invalid;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ResidentOps::with_callbacks(&mut table, &callbacks, None, |ops| {
                    let _ = ops.is_waiting(&pid);
                });
            }));
            assert!(result.is_err());
        }
    }

    #[test]
    fn backend_dispatch_is_borrowed_stack_state_only() {
        assert_eq!(
            std::mem::size_of::<CallbackBackend<'static, 'static, ProcessTable>>(),
            std::mem::size_of::<&mut ProcessTable>()
                + std::mem::size_of::<&ResidentCallbacks<ProcessTable>>()
        );
        assert_eq!(
            std::mem::size_of::<ResidentOps<'static>>(),
            std::mem::size_of::<&mut dyn ResidentBackend>()
                + std::mem::size_of::<Option<CurrentResident<'static>>>()
        );
        assert!(!std::mem::needs_drop::<
            CallbackBackend<'static, 'static, ProcessTable>,
        >());
        assert!(!std::mem::needs_drop::<ResidentOps<'static>>());
    }

    #[test]
    fn source_erased_wire_equal_pid_cannot_select_the_current_resident() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let pid = table.spawn(SpawnOpts::default());
        table.get_mut(&pid).unwrap().status = ProcessStatus::Waiting;
        let key = table.local_pid_key(&pid).unwrap();
        let external = Pid::external(pid.to_erly());
        assert_eq!(external, pid, "the source-erased pid is wire-equal");
        table
            .get_mut(&pid)
            .unwrap()
            .push_signal(Signal::DeferredMessage { id: 17 });

        {
            let mut ops = ResidentOps::bind(&mut table, Some(CurrentResident::new(&pid, &key)));
            assert!(ops.is_waiting(&pid));
            assert!(
                !ops.is_waiting(&external),
                "wire equality cannot grant current-resident observation"
            );
            assert_eq!(
                ops.set_trap_exit(&external, true),
                None,
                "wire equality cannot grant current-resident mutation"
            );
            assert!(
                !ops.ingest_and_has_signals(&external),
                "wire equality cannot grant current-resident mailbox access"
            );
            assert!(ops.ingest_and_has_signals(&pid));
        }

        assert!(
            !table.get(&pid).unwrap().flags.trap_exit,
            "the rejected external identity cannot change resident state"
        );
    }

    #[test]
    fn bind_rejects_a_pid_and_key_for_different_residents() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let first = table.spawn(SpawnOpts::default());
        let second = table.spawn(SpawnOpts::default());
        let second_key = table.local_pid_key(&second).unwrap();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(ResidentOps::bind(
                &mut table,
                Some(CurrentResident::new(&first, &second_key)),
            ));
        }));
        assert!(result.is_err());
        assert!(table.contains(&first));
        assert!(table.contains(&second));
    }

    #[test]
    fn bind_rejects_a_current_key_from_a_sibling_table() {
        let atoms = Arc::new(AtomTable::default());
        let mut owner = ProcessTable::new(Arc::clone(&atoms));
        let mut sibling = ProcessTable::with_pid_directory_in_domain(
            owner.pid_directory_handle(),
            atoms,
            owner.identity_domain().clone(),
        );
        let pid = owner.spawn(SpawnOpts::default());
        let key = owner.local_pid_key(&pid).unwrap();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(ResidentOps::bind(
                &mut sibling,
                Some(CurrentResident::new(&pid, &key)),
            ));
        }));
        assert!(result.is_err());
        assert!(owner.contains(&pid));
        assert!(!sibling.contains(&pid));
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_term_context_tests {
    use super::*;
    use core::convert::Infallible;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::OwnedTermCohort;

    fn install_plan(
        heap: &mut dreamvm_gc::ProcessHeap,
        lease: &SchedulerTermLease,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> ExecutionWord {
        let commit = heap
            .with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(
                        lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .expect("empty hibernate fixture root map"),
                        |atom| {
                            Ok::<AtomIndex, Infallible>(dreamvm_term::atom_registry::intern_atom(
                                &atom,
                            ))
                        },
                        |_admission| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                    )
                    .expect("hibernate fixture build preparation")
                    .build()
            })
            .expect("hibernate fixture build");
        let mut output = heap.with_term_scope(|scope| scope.nil());
        commit.into_parts().0.publish_into(&mut output);
        output
    }

    #[test]
    fn exact_process_term_context_mints_only_i61_immediates() {
        let table = ProcessTable::new(Arc::new(AtomTable::default()));
        let identity_domain = table.identity_domain().clone();
        let pid = identity_domain
            .mint_pid(70, 0)
            .expect("fixture pid belongs to the process domain");
        let admission = Process::new_in_term_domain(
            identity_domain,
            pid,
            SpawnOpts::default(),
            table.term_domain_lease(),
        )
        .expect("fixture process allocation");
        let (_, mut heap) = admission.into_parts();

        heap.with_term_scope(|mut scope| {
            let context = ProcessTermContext::new(&mut scope);
            for expected in [
                dreamvm_term::fixnum::FIXNUM_MIN,
                -1,
                0,
                1,
                dreamvm_term::fixnum::FIXNUM_MAX,
            ] {
                let word = context
                    .small_word(expected)
                    .expect("every signed i61 value is immediate");
                let mut observed = None;
                context
                    .with_term_ref(word, &mut |term| observed = term.as_small())
                    .expect("the exact process owner projects its immediate");
                assert_eq!(observed, Some(expected));
            }
            assert!(matches!(
                context.small_word(dreamvm_term::fixnum::FIXNUM_MIN - 1),
                Err(dreamvm_term::ExecutionWordError::SmallOutOfRange(value))
                    if value == dreamvm_term::fixnum::FIXNUM_MIN - 1
            ));
            assert!(matches!(
                context.small_word(dreamvm_term::fixnum::FIXNUM_MAX + 1),
                Err(dreamvm_term::ExecutionWordError::SmallOutOfRange(value))
                    if value == dreamvm_term::fixnum::FIXNUM_MAX + 1
            ));
        });
    }

    #[test]
    fn hibernate_three_classification_and_projection_preserve_argument_order() {
        let atoms = Arc::new(AtomTable::default());
        let module = atoms.intern("hibernate_owner").unwrap();
        let function = atoms.intern("resume").unwrap();
        let table = ProcessTable::new(Arc::clone(&atoms));
        let identity_domain = table.identity_domain().clone();
        let pid = identity_domain.mint_pid(71, 0).unwrap();
        let admission = Process::new_in_term_domain(
            identity_domain,
            pid,
            SpawnOpts::default(),
            table.term_domain_lease(),
        )
        .expect("fixture process allocation");
        let (_, mut heap) = admission.into_parts();
        let args = install_plan(
            &mut heap,
            table.term_domain_lease(),
            dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
                assert!(roots.is_empty());
                let mut list = builder.nil()?;
                for value in [3, 2, 1] {
                    let value = builder.small(value)?;
                    list = builder.cons(value, list)?;
                }
                builder.select_result(list)
            })
            .unwrap(),
        );

        heap.with_term_scope(|mut scope| {
            let context = ProcessTermContext::new(&mut scope);
            let module_word = context.atom_word(&module).unwrap();
            let function_word = context.atom_word(&function).unwrap();
            assert!(matches!(
                context
                    .classify_hibernate3_arguments(module_word, function_word, args, 255)
                    .unwrap(),
                ResidentHibernate3ArgumentShape::Ready {
                    module: observed_module,
                    function: observed_function,
                    arity: 3,
                } if observed_module.as_str() == "hibernate_owner"
                    && observed_function.as_str() == "resume"
            ));

            let nil = context.nil();
            let mut projected = [nil; 3];
            context
                .project_hibernate3_arguments_into(args, &mut projected)
                .unwrap();
            let mut observed = Vec::new();
            for word in projected {
                context
                    .with_term_ref(word, &mut |value| observed.push(value.as_small().unwrap()))
                    .unwrap();
            }
            assert_eq!(observed, [1, 2, 3]);
        });
    }

    #[test]
    fn port_send_detach_keeps_command_return_and_trace_roles_in_one_cohort() {
        let table = ProcessTable::new(Arc::new(AtomTable::default()));
        let identity_domain = table.identity_domain().clone();
        let pid = identity_domain
            .mint_pid(72, 0)
            .expect("fixture pid belongs to the process domain");
        let admission = Process::new_in_term_domain(
            identity_domain,
            pid,
            SpawnOpts::default(),
            table.term_domain_lease(),
        )
        .expect("fixture process allocation");
        let (mut process, mut heap) = admission.into_parts();
        let message = install_plan(
            &mut heap,
            table.term_domain_lease(),
            dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
                assert!(roots.is_empty());
                let sender = builder.small(11)?;
                let command = builder.atom(erly_symbols::Atom::known("command"))?;
                let data = builder.small(73)?;
                let operation = builder.tuple(&[command, data])?;
                let message = builder.tuple(&[sender, operation])?;
                builder.select_result(message)
            })
            .expect("port fixture build plan"),
        );
        let proof = dreamvm_term::execution_word_proof();
        process.flags.seq_trace_token = Some(crate::inbox::ResidentSeqTraceToken::fixture(
            proof.small(29).expect("small label"),
            7,
            11,
        ));
        {
            let rare = process.rare_mut();
            rare.seq_trace_clock = 20;
            rare.seq_trace_lastcnt = 5;
        }

        let mut session = heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .start_exact_resident_port_send_source_detach(
                    &process,
                    table.term_domain_lease(),
                    message,
                    true,
                    true,
                    2,
                    ResidentSendSeqTraceEffect::AdvanceAndEmit,
                )
                .expect("one port command starts its bounded detach")
        });
        assert_eq!(session.root_count(), 6);
        for _ in 0..64 {
            let progress = heap.with_term_scope(|mut scope| {
                ProcessTermContext::new(&mut scope)
                    .advance_exact_resident_send_source_detach(
                        table.term_domain_lease(),
                        &mut session,
                    )
                    .expect("one port cohort advances")
            });
            match progress {
                ResidentSendSourceDetachProgress::Pending { .. }
                | ResidentSendSourceDetachProgress::NeedEntryAllocation { .. } => {}
                ResidentSendSourceDetachProgress::NeedCapacity { need, .. } => {
                    heap.with_term_scope(|mut scope| {
                        ProcessTermContext::new(&mut scope)
                            .reserve_exact_resident_send_source_detach_capacity(&mut session, need)
                            .expect("the port cohort reserves the requested capacity")
                    });
                }
                ResidentSendSourceDetachProgress::NeedResidentSemanticRoot {
                    need,
                    placeholder_prepared,
                    ..
                } => {
                    heap.with_term_scope(|mut scope| {
                        let context = ProcessTermContext::new(&mut scope);
                        if placeholder_prepared {
                            context.fulfill_exact_resident_send_source_detach_semantic_root(
                                table.term_domain_lease(),
                                &mut session,
                                &need,
                            )
                        } else {
                            context.prepare_exact_resident_send_source_detach_semantic_root(
                                &mut session,
                                &need,
                            )
                        }
                        .expect("the port cohort settles its semantic-root need")
                    });
                }
                ResidentSendSourceDetachProgress::Ready { .. } => break,
            }
        }
        let sources = heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .finish_exact_resident_send_source_detach(
                    &mut process,
                    table.term_domain_lease(),
                    session,
                )
                .expect("one ready port cohort finishes")
        });
        let (command_data, message_return, ordinary, seq) = sources.into_port_parts();
        assert_eq!(
            command_data.and_then(|data| data.as_portable_small()),
            Some(73)
        );
        assert_eq!(ordinary.len(), 2);
        let (seq_message, _seq_token) = seq.expect("the live token emits one SEND source");
        let mut message_roles = Vec::with_capacity(4);
        message_roles.push(message_return.expect("send/2 retains its exact message"));
        message_roles.extend(ordinary);
        message_roles.push(seq_message);
        assert_eq!(
            OwnedTermCohort::new(message_roles)
                .expect("all whole-message roles share one immutable backing")
                .len(),
            4
        );
        let rare = process
            .rare_opt()
            .expect("seq counters remain materialised");
        assert_eq!(rare.seq_trace_clock, 21);
        assert_eq!(rare.seq_trace_lastcnt, 5);
    }

    #[test]
    fn noncommand_port_send_detach_has_no_command_or_send3_return_role() {
        let table = ProcessTable::new(Arc::new(AtomTable::default()));
        let identity_domain = table.identity_domain().clone();
        let pid = identity_domain
            .mint_pid(73, 0)
            .expect("fixture pid belongs to the process domain");
        let admission = Process::new_in_term_domain(
            identity_domain,
            pid,
            SpawnOpts::default(),
            table.term_domain_lease(),
        )
        .expect("fixture process allocation");
        let (mut process, mut heap) = admission.into_parts();
        let message = install_plan(
            &mut heap,
            table.term_domain_lease(),
            dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
                assert!(roots.is_empty());
                let sender = builder.small(11)?;
                let close = builder.atom(erly_symbols::Atom::known("close"))?;
                let message = builder.tuple(&[sender, close])?;
                builder.select_result(message)
            })
            .expect("port close fixture build plan"),
        );
        let mut session = heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .start_exact_resident_port_send_source_detach(
                    &process,
                    table.term_domain_lease(),
                    message,
                    false,
                    false,
                    1,
                    ResidentSendSeqTraceEffect::SuppressBeforeDelivery,
                )
                .expect("one noncommand port send starts its bounded detach")
        });
        assert_eq!(
            session.root_count(),
            2,
            "one compound trace role retains its source and bounded work root"
        );
        loop {
            let progress = heap.with_term_scope(|mut scope| {
                ProcessTermContext::new(&mut scope)
                    .advance_exact_resident_send_source_detach(
                        table.term_domain_lease(),
                        &mut session,
                    )
                    .expect("one noncommand port cohort advances")
            });
            match progress {
                ResidentSendSourceDetachProgress::Pending { .. }
                | ResidentSendSourceDetachProgress::NeedEntryAllocation { .. } => {}
                ResidentSendSourceDetachProgress::Ready { .. } => break,
                ResidentSendSourceDetachProgress::NeedCapacity { .. }
                | ResidentSendSourceDetachProgress::NeedResidentSemanticRoot { .. } => {
                    panic!("the single close trace role is already allocation-complete")
                }
            }
        }
        let sources = heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .finish_exact_resident_send_source_detach(
                    &mut process,
                    table.term_domain_lease(),
                    session,
                )
                .expect("one ready noncommand port cohort finishes")
        });
        let (command_data, message_return, ordinary, seq) = sources.into_port_parts();
        assert!(command_data.is_none());
        assert!(message_return.is_none());
        assert_eq!(ordinary.len(), 1);
        assert!(seq.is_none());
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod native_mailbox_tests {
    use core::convert::Infallible;
    use core::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::inbox::{
        InboxMessageTokenPurpose, InboxSeqTraceTokenMetadata, ResidentSeqTraceToken,
    };
    use crate::process::ProcessRareStateBox;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_gc::{ProcessHeap, Rootset};
    use dreamvm_term::{PreparedTermBuildPlan, TermBuildRootMap};

    struct NeverResume;

    impl dreamvm_error::MailboxResumeRecipe for NeverResume {
        fn resume_message(
            self: Box<Self>,
            _context: &mut dreamvm_error::MailboxMessageResumeContext<'_>,
        ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
            panic!("the foundation test consumes but never invokes its recipe")
        }

        fn resume_timed_out(
            self: Box<Self>,
            _context: &mut dreamvm_error::MailboxResumeContext<'_>,
        ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
            panic!("the foundation test consumes but never invokes its recipe")
        }

        fn resume_interrupted(
            self: Box<Self>,
            _context: &mut dreamvm_error::MailboxResumeContext<'_>,
        ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
            panic!("the foundation test consumes but never invokes its recipe")
        }
    }

    struct DropCanaryRecipe(Arc<AtomicUsize>);

    impl Drop for DropCanaryRecipe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl dreamvm_error::MailboxResumeRecipe for DropCanaryRecipe {
        fn resume_message(
            self: Box<Self>,
            _context: &mut dreamvm_error::MailboxMessageResumeContext<'_>,
        ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
            panic!("an admission refusal cannot invoke its retained recipe")
        }

        fn resume_timed_out(
            self: Box<Self>,
            _context: &mut dreamvm_error::MailboxResumeContext<'_>,
        ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
            panic!("an admission refusal cannot invoke its retained recipe")
        }

        fn resume_interrupted(
            self: Box<Self>,
            _context: &mut dreamvm_error::MailboxResumeContext<'_>,
        ) -> Result<dreamvm_error::MailboxResumeDisposition, dreamvm_error::ResumeFailure> {
            panic!("an admission refusal cannot invoke its retained recipe")
        }
    }

    struct ForwardAllInetSource {
        socket: dreamvm_term::ResourceRef,
        old_owner: Pid,
    }

    impl dreamvm_resources::inet_control::SelectedPausedInetControlSource for ForwardAllInetSource {
        fn socket(&self) -> &dreamvm_term::ResourceRef {
            &self.socket
        }

        fn protocol(&self) -> dreamvm_resources::inet_control::SelectedInetControlProtocol {
            dreamvm_resources::inet_control::SelectedInetControlProtocol::Tcp
        }

        fn old_owner(&self) -> &Pid {
            &self.old_owner
        }

        fn prior_active(&self) -> dreamvm_resources::socket_delivery::ActiveMode {
            dreamvm_resources::socket_delivery::ActiveMode::Passive
        }

        fn classify_message(
            &self,
            _message: &dreamvm_term::RegionSetTermRef<'_>,
        ) -> Result<
            dreamvm_resources::inet_control::SelectedInetMailboxDisposition,
            dreamvm_term::RegionSetTermProjectionRejection,
        > {
            Ok(dreamvm_resources::inet_control::SelectedInetMailboxDisposition::Forward)
        }

        fn retarget(
            self: Box<Self>,
            _new_owner: Pid,
        ) -> dreamvm_resources::inet_control::SelectedInetControlResult {
            dreamvm_resources::inet_control::SelectedInetControlResult::Ok
        }

        fn finish_passive(
            self: Box<Self>,
            result: dreamvm_resources::inet_control::SelectedInetControlResult,
        ) -> dreamvm_resources::inet_control::SelectedInetControlResult {
            result
        }
    }

    fn fixture_process() -> (Process, ProcessHeap, ProcessTable) {
        let table = ProcessTable::new(Arc::new(AtomTable::default()));
        let identity_domain = table.identity_domain().clone();
        let pid = identity_domain.mint_pid(71, 0).expect("fixture pid");
        let admission = Process::new_in_term_domain(
            identity_domain,
            pid,
            SpawnOpts::default(),
            table.term_domain_lease(),
        )
        .expect("fixture process allocation");
        let (process, heap) = admission.into_parts();
        (process, heap, table)
    }

    #[test]
    fn selected_mailbox_await_moves_one_exact_root_and_commits_its_placeholder() {
        let (mut process, mut heap, table) = fixture_process();
        let proof = dreamvm_term::execution_word_proof();
        let label = proof.small(84).expect("fixture trace label");
        let domain = table.identity_domain();
        let reply_alias = domain.mint_ref([81, 0, 0]).expect("fixture reply alias");
        let monitor = domain.mint_ref([82, 0, 0]).expect("fixture monitor");
        let target = domain.mint_pid(72, 0).expect("fixture target");
        let timeout_ref = domain.mint_ref([83, 0, 0]).expect("fixture timer");
        let admission = process
            .prepare_selected_mailbox_await(
                reply_alias.clone(),
                monitor.clone(),
                target.clone(),
                Some(timeout_ref.clone()),
                Box::new(NeverResume),
            )
            .expect("the fresh process reserves one mailbox await");
        let generation = process.commit_selected_mailbox_await(admission);
        let reply = install_fiber_reply(
            &mut heap,
            table.term_domain_lease(),
            reply_alias.clone(),
            true,
        );
        publish_message(
            &mut process,
            reply,
            Some(label),
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                17, 19, true, true, false, false, false, false, None,
            )),
            false,
        );

        heap.with_term_scope(|mut scope| {
            let context = ProcessTermContext::new(&mut scope);
            assert_eq!(
                context
                    .prepare_next_selected_mailbox_await(
                        &mut process,
                        generation,
                        &[reply_alias.clone(), monitor.clone()],
                    )
                    .expect("the reply candidate projects"),
                ResidentMailboxAwaitPreparation::Matched { watched_index: 0 }
            );
            assert_eq!(
                process
                    .execution_root_counts()
                    .get(crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage),
                1
            );
            let arity = context
                .with_selected_mailbox_await_message(&process, generation, |message| {
                    message.tuple_arity()
                })
                .expect("the matched root remains exact")
                .expect("the matched graph projects");
            assert_eq!(arity, Some(2));
        });
        collect_process_roots(&mut process, &mut heap, table.term_domain_lease());

        let foreign = ProcessTable::new(Arc::new(AtomTable::default()));
        let receive_trace = heap.with_term_scope(|mut scope| {
            let context = ProcessTermContext::new(&mut scope);
            let arity = context
                .with_selected_mailbox_await_message(&process, generation, |message| {
                    message.tuple_arity()
                })
                .expect("the collected matched root remains exact")
                .expect("the collected matched graph projects");
            assert_eq!(arity, Some(2));
            assert!(matches!(
                context.prepare_selected_mailbox_await_receive_trace(
                    &mut process,
                    foreign.term_domain_lease(),
                    generation,
                ),
                Err(ResidentMailboxAwaitReceiveTracePreparationFailure::Detach(
                    _
                ))
            ));
            assert_eq!(
                process.selected_mailbox_await_status(),
                Some((generation, crate::SelectedMailboxAwaitPhase::Matched))
            );
            assert!(
                process
                    .take_selected_mailbox_await_recipe(
                        generation,
                        crate::SelectedMailboxAwaitResumeEvent::Message,
                    )
                    .is_none(),
                "terminal selection stays closed until receive-trace preparation succeeds"
            );
            context
                .prepare_selected_mailbox_await_receive_trace(
                    &mut process,
                    table.term_domain_lease(),
                    generation,
                )
                .expect("the exact receive trace detaches once")
        });
        assert!(receive_trace.is_some());
        heap.with_term_scope(|mut scope| {
            assert!(matches!(
                ProcessTermContext::new(&mut scope).prepare_selected_mailbox_await_receive_trace(
                    &mut process,
                    table.term_domain_lease(),
                    generation,
                ),
                Err(ResidentMailboxAwaitReceiveTracePreparationFailure::Candidate(_))
            ));
        });
        let mut roles = Vec::new();
        process.visit_execution_roots_mut(|kind, _| roles.push(kind));
        assert_eq!(
            roles
                .into_iter()
                .filter(|kind| {
                    *kind == crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage
                })
                .count(),
            1
        );
        let cleanup_snapshot = process
            .selected_mailbox_await_cleanup_snapshot(generation)
            .expect("terminal preflight observes rootless cleanup identities");
        assert_eq!(cleanup_snapshot.reply_alias, reply_alias);
        assert_eq!(cleanup_snapshot.monitor, monitor);
        assert_eq!(cleanup_snapshot.target, target);
        assert_eq!(cleanup_snapshot.timeout_ref, Some(timeout_ref.clone()));

        let recipe = process
            .take_selected_mailbox_await_recipe(
                generation,
                crate::SelectedMailboxAwaitResumeEvent::Message,
            )
            .expect("the message recipe is consumed once");
        drop(recipe);
        let (cleanup, token) = process
            .commit_selected_mailbox_await_terminal(generation)
            .expect("the selected terminal remains exact");
        let (token, live_token) = token.expect("a message terminal has one token");
        commit_selected_mailbox_await_token(&mut process, token, live_token, &cleanup.monitor);
        assert_eq!(cleanup.reply_alias, reply_alias);
        assert_eq!(cleanup.target, target);
        assert_eq!(cleanup.timeout_ref, Some(timeout_ref));
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("terminal commit applies the exact live token")
                .label,
            label
        );
        assert_eq!(
            process
                .execution_root_counts()
                .get(crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage),
            0
        );
        assert_eq!(process.inbox.pending_message_len(), 0);
    }

    #[test]
    fn selected_mailbox_await_down_after_timeout_commits_exact_monitor_and_token() {
        let (mut process, mut heap, table) = fixture_process();
        let proof = dreamvm_term::execution_word_proof();
        let label = proof.small(184).expect("fixture trace label");
        let domain = table.identity_domain();
        let reply_alias = domain.mint_ref([181, 0, 0]).expect("fixture reply alias");
        let monitor = domain.mint_ref([182, 0, 0]).expect("fixture monitor");
        let target = domain.mint_pid(82, 0).expect("fixture target");
        let timeout_ref = domain.mint_ref([183, 0, 0]).expect("fixture timer");
        let admission = process
            .prepare_selected_mailbox_await(
                reply_alias.clone(),
                monitor.clone(),
                target.clone(),
                Some(timeout_ref.clone()),
                Box::new(NeverResume),
            )
            .expect("the fresh process reserves one mailbox await");
        let generation = process.commit_selected_mailbox_await(admission);
        assert!(process.mark_selected_mailbox_await_timed_out(generation, &timeout_ref));

        let down = install_fiber_down(
            &mut heap,
            table.term_domain_lease(),
            monitor.clone(),
            target.clone(),
        );
        publish_monitor_down_message(
            &mut process,
            monitor.clone(),
            down,
            Some(label),
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                27, 29, true, true, false, false, false, false, None,
            )),
            false,
        );

        let receive_trace = heap.with_term_scope(|mut scope| {
            let context = ProcessTermContext::new(&mut scope);
            assert_eq!(
                context
                    .prepare_next_selected_mailbox_await(
                        &mut process,
                        generation,
                        &[reply_alias, monitor.clone()],
                    )
                    .expect("the DOWN candidate projects after timeout"),
                ResidentMailboxAwaitPreparation::Matched { watched_index: 1 }
            );
            assert_eq!(
                process
                    .execution_root_counts()
                    .get(crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage),
                1
            );
            context
                .prepare_selected_mailbox_await_receive_trace(
                    &mut process,
                    table.term_domain_lease(),
                    generation,
                )
                .expect("the exact DOWN trace detaches once")
        });
        assert!(receive_trace.is_some());

        let recipe = process
            .take_selected_mailbox_await_recipe(
                generation,
                crate::SelectedMailboxAwaitResumeEvent::Message,
            )
            .expect("the matched DOWN wins terminal selection");
        drop(recipe);
        let (cleanup, token) = process
            .commit_selected_mailbox_await_terminal(generation)
            .expect("the matched DOWN terminal remains exact");
        let (token, live_token) = token.expect("the DOWN terminal has one token");
        commit_selected_mailbox_await_token(&mut process, token, live_token, &cleanup.monitor);

        assert_eq!(cleanup.monitor, monitor);
        assert_eq!(cleanup.target, target);
        assert_eq!(cleanup.timeout_ref, Some(timeout_ref));
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("the DOWN commit applies the wrapped live token")
                .label,
            label
        );
        assert_eq!(
            process
                .execution_root_counts()
                .get(crate::ProcessExecutionRootKind::ResidentMailboxAwaitMessage),
            0
        );
        assert_eq!(process.inbox.pending_message_len(), 0);
        assert_eq!(process.selected_mailbox_await_status(), None);
    }

    #[test]
    fn selected_mailbox_await_timeout_and_cleanup_are_generation_exact() {
        let (mut process, _heap, table) = fixture_process();
        let domain = table.identity_domain();
        let reply_alias = domain.mint_ref([91, 0, 0]).expect("fixture reply alias");
        let monitor = domain.mint_ref([92, 0, 0]).expect("fixture monitor");
        let target = domain.mint_pid(73, 0).expect("fixture target");
        let timeout_ref = domain.mint_ref([93, 0, 0]).expect("fixture timer");
        let wrong_timer = domain.mint_ref([94, 0, 0]).expect("stale fixture timer");
        let admission = process
            .prepare_selected_mailbox_await(
                reply_alias.clone(),
                monitor.clone(),
                target.clone(),
                Some(timeout_ref.clone()),
                Box::new(NeverResume),
            )
            .expect("the fresh process reserves one mailbox await");
        let generation = process.commit_selected_mailbox_await(admission);
        assert!(!process.mark_selected_mailbox_await_timed_out(generation, &wrong_timer));
        assert!(process.mark_selected_mailbox_await_timed_out(generation, &timeout_ref));
        let recipe = process
            .take_selected_mailbox_await_recipe(
                generation,
                crate::SelectedMailboxAwaitResumeEvent::TimedOut,
            )
            .expect("the exact timeout consumes its recipe");
        drop(recipe);
        let cleanup = process
            .take_selected_mailbox_await_cleanup(generation)
            .expect("the exact rootless terminal releases cleanup identities");
        assert_eq!(cleanup.reply_alias, reply_alias);
        assert_eq!(cleanup.monitor, monitor);
        assert_eq!(cleanup.target, target);
        assert_eq!(cleanup.timeout_ref, Some(timeout_ref));
        assert_eq!(process.selected_mailbox_await_status(), None);

        let next = process
            .prepare_selected_mailbox_await(
                domain.mint_ref([95, 0, 0]).expect("next alias"),
                domain.mint_ref([96, 0, 0]).expect("next monitor"),
                domain.mint_pid(74, 0).expect("next target"),
                None,
                Box::new(NeverResume),
            )
            .expect("the retired slot admits one later generation");
        let next_generation = process.commit_selected_mailbox_await(next);
        assert!(next_generation > generation);
        assert!(!process.mark_selected_mailbox_await_timed_out(generation, &wrong_timer));
    }

    #[test]
    fn selected_mailbox_await_admission_refusal_returns_the_exact_recipe() {
        let (mut process, _heap, table) = fixture_process();
        let domain = table.identity_domain();
        let admission = process
            .prepare_selected_mailbox_await(
                domain.mint_ref([101, 0, 0]).expect("installed alias"),
                domain.mint_ref([102, 0, 0]).expect("installed monitor"),
                domain.mint_pid(75, 0).expect("installed target"),
                None,
                Box::new(NeverResume),
            )
            .expect("the first mailbox await is admitted");
        let generation = process.commit_selected_mailbox_await(admission);

        let dropped = Arc::new(AtomicUsize::new(0));
        let failure = match process.prepare_selected_mailbox_await(
            domain.mint_ref([103, 0, 0]).expect("retry alias"),
            domain.mint_ref([104, 0, 0]).expect("retry monitor"),
            domain.mint_pid(76, 0).expect("retry target"),
            None,
            Box::new(DropCanaryRecipe(Arc::clone(&dropped))),
        ) {
            Ok(_) => panic!("the occupied slot cannot admit a second mailbox await"),
            Err(failure) => failure,
        };
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
        let (reason, recipe) = failure.into_parts();
        assert!(matches!(
            reason,
            crate::SelectedMailboxAwaitAdmissionFailureReason::Busy
        ));
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
        assert_eq!(
            process.selected_mailbox_await_status(),
            Some((generation, crate::SelectedMailboxAwaitPhase::Scanning))
        );
        drop(recipe);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn selected_exact_current_mailbox_observations_are_scalar_and_pid_bound() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let current = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("current resident reservation")
            .publish(&mut table);
        let peer = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("peer resident reservation")
            .publish(&mut table);
        let current_key = table.local_pid_key(&current).expect("current resident key");
        let payload = dreamvm_term::execution_word_proof()
            .small(17)
            .expect("fixture payload");
        let process = table.get_mut(&current).expect("current resident");
        publish_message(
            process,
            payload,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        process.push_signal(Signal::Link { from: peer.clone() });

        let callbacks = super::tests::table_callbacks();
        ResidentOps::with_callbacks(
            &mut table,
            &callbacks,
            Some(CurrentResident::new(&current, &current_key)),
            |ops| {
                assert!(ops.exact_current_has_pending_signal(&current));
                assert!(ops.exact_current_has_unscanned_message(&current));
                assert!(!ops.exact_current_has_pending_signal(&peer));
                assert!(!ops.exact_current_has_unscanned_message(&peer));
            },
        );
    }

    fn install_plan(
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
    ) -> ExecutionWord {
        let commit = heap
            .with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(
                        lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .expect("empty fixture root map"),
                        |atom| {
                            Ok::<AtomIndex, Infallible>(dreamvm_term::atom_registry::intern_atom(
                                &atom,
                            ))
                        },
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .expect("fixture build preparation")
                    .build()
            })
            .expect("fixture build");
        let mut output = heap.with_term_scope(|scope| scope.nil());
        commit.into_parts().0.publish_into(&mut output);
        output
    }

    fn install_plan_with_process_roots(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
    ) -> ExecutionWord {
        let root_count = process.execution_root_counts().total();
        let root_map = TermBuildRootMap::from_complete_inventory_ordinals(
            root_count, Box::new([]),
        )
        .expect("complete fixture root map");
        let commit = heap
            .with_term_scope(|mut scope| {
                scope.prepare_term_build(
                    lease,
                    plan,
                    root_map,
                    |atom| {
                        Ok::<AtomIndex, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom))
                    },
                    |admission| {
                        let mut roots = Rootset::with_capacity(root_count);
                        let mut rejection = None;
                        let authority = process.visit_execution_roots_mut(|_, slot| {
                            if rejection.is_none() {
                                if let Err(error) = admission.admit(*slot) {
                                    rejection = Some(error);
                                } else {
                                    roots.push(slot);
                                }
                            }
                        });
                        authority.retain_selected();
                        if let Some(error) = rejection {
                            return Err(error);
                        }
                        Ok(roots)
                    },
                )
                .expect("fixture build preparation with complete process roots")
                .build()
            })
            .expect("fixture build with complete process roots");
        let mut output = heap.with_term_scope(|scope| scope.nil());
        commit.into_parts().0.publish_into(&mut output);
        output
    }

    fn install_compound(heap: &mut ProcessHeap, lease: &SchedulerTermLease) -> ExecutionWord {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.small(73)?;
            let tuple = builder.tuple(&[value])?;
            builder.select_result(tuple)
        })
        .expect("fixture build plan");
        install_plan(heap, lease, plan)
    }

    fn install_fiber_reply(
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        reference: DreamRef,
        alias_tag: bool,
    ) -> ExecutionWord {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let reference = builder.reference(reference)?;
            let tag = if alias_tag {
                let alias = builder.atom(erly_symbols::Atom::known("alias"))?;
                builder.cons(alias, reference)?
            } else {
                reference
            };
            let body = builder.small(79)?;
            let tuple = builder.tuple(&[tag, body])?;
            builder.select_result(tuple)
        })
        .expect("fiber reply plan");
        install_plan(heap, lease, plan)
    }

    fn install_fiber_reply_with_process_roots(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        reference: DreamRef,
    ) -> ExecutionWord {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let reference = builder.reference(reference)?;
            let body = builder.small(79)?;
            let tuple = builder.tuple(&[reference, body])?;
            builder.select_result(tuple)
        })
        .expect("fiber reply plan");
        install_plan_with_process_roots(process, heap, lease, plan)
    }

    fn install_non_gen_call_ref_tuple(
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        reference: DreamRef,
    ) -> ExecutionWord {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let tag = builder.atom(erly_symbols::Atom::known("other"))?;
            let reference = builder.reference(reference)?;
            let body = builder.small(37)?;
            let tuple = builder.tuple(&[tag, reference, body])?;
            builder.select_result(tuple)
        })
        .expect("non-gen-call tuple plan");
        install_plan(heap, lease, plan)
    }

    fn install_fiber_down(
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        reference: DreamRef,
        object: Pid,
    ) -> ExecutionWord {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let down = builder.atom(erly_symbols::Atom::known("DOWN"))?;
            let reference = builder.reference(reference)?;
            let process = builder.atom(erly_symbols::Atom::known("process"))?;
            let object = builder.pid(object)?;
            let reason = builder.atom(erly_symbols::Atom::known("normal"))?;
            let tuple = builder.tuple(&[down, reference, process, object, reason])?;
            builder.select_result(tuple)
        })
        .expect("fiber DOWN plan");
        install_plan(heap, lease, plan)
    }

    fn publish_message(
        process: &mut Process,
        payload: ExecutionWord,
        label: Option<ExecutionWord>,
        token: InboxMessageTokenPurpose,
        priority: bool,
    ) {
        let root_count = 1 + usize::from(label.is_some());
        let reservation = process
            .inbox
            .reserve_message_insertion(token, priority, root_count)
            .expect("fixture mailbox slot");
        let mut roots = Vec::new();
        roots.try_reserve_exact(root_count).expect("fixture roots");
        roots.push(payload);
        if let Some(label) = label {
            roots.push(label);
        }
        process
            .inbox
            .publish_reserved_messages(reservation, roots.into_boxed_slice(), None);
    }

    fn publish_monitor_down_message(
        process: &mut Process,
        monitor: DreamRef,
        payload: ExecutionWord,
        label: Option<ExecutionWord>,
        token: InboxMessageTokenPurpose,
        priority: bool,
    ) {
        let root_count = 1 + usize::from(label.is_some());
        let reservation = process
            .inbox
            .reserve_monitor_down_message_insertion(monitor, token, priority, root_count)
            .expect("fixture monitor DOWN slot");
        let mut roots = Vec::new();
        roots.try_reserve_exact(root_count).expect("fixture roots");
        roots.push(payload);
        if let Some(label) = label {
            roots.push(label);
        }
        process
            .inbox
            .publish_reserved_messages(reservation, roots.into_boxed_slice(), None);
    }

    #[test]
    fn selected_inet_forward_proof_is_public_and_commits_only_at_the_terminal() {
        let proof = dreamvm_term::execution_word_proof();
        let payload = proof.small(29).expect("fixture inet payload");
        let (mut process, mut heap, table) = fixture_process();
        publish_message(
            &mut process,
            payload,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        let before = process.inbox.resident_root_counts();
        let source = ForwardAllInetSource {
            socket: dreamvm_resources::Resource::new_unregistered(()).as_resource_ref(),
            old_owner: process.pid.clone(),
        };

        let prepared = heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope).prepare_next_exact_resident_inet_control_message(
                &mut process,
                table.term_domain_lease(),
                &source,
                table.identity_domain(),
            )
        });
        let ResidentInetControlMailboxPreparation::Forward {
            removal,
            message,
            trace,
            saw_tcp_closed,
        } = prepared.expect("fixture inet message is valid")
        else {
            panic!("fixture inet message must prepare one forward")
        };
        let removal: crate::PreparedResidentInetControlForward = removal;
        assert_eq!(process.inbox.resident_root_counts(), before);
        assert!(process.inbox.has_unscanned_message());
        assert!(trace.is_none());
        assert!(!saw_tcp_closed);
        drop(message);

        commit_prepared_resident_receive_payload_from(&mut process, removal.removal);
        assert_eq!(process.inbox.resident_root_counts(), (0, 0));
        assert!(!process.inbox.has_unscanned_message());
    }

    fn take(
        process: &mut Process,
        heap: &mut ProcessHeap,
        table: &ProcessTable,
    ) -> Result<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
        ResidentNativeMailboxTakeFailure,
    > {
        loop {
            match take_step(process, heap, table.term_domain_lease()) {
                Err(ResidentNativeMailboxTakeFailure::Pending { .. }) => {}
                terminal => return terminal,
            }
        }
    }

    fn take_with_lease(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        _identity_domain: &VmIdentityDomain,
    ) -> Result<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
        ResidentNativeMailboxTakeFailure,
    > {
        take_step(process, heap, lease)
    }

    fn take_step(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
    ) -> Result<
        Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>,
        ResidentNativeMailboxTakeFailure,
    > {
        heap.with_term_scope(|mut scope| {
            let context = ProcessTermContext::new(&mut scope);
            take_native_mailbox_message_owned_from(
                process,
                &context,
                lease,
                NativeMailboxTakeMode::Any,
            )
            .map(|message| message.map(|(message, token, _)| (message, token)))
        })
    }

    fn take_refs_step(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
    ) -> Result<
        Option<(
            OwnedTerm,
            usize,
            ResidentFiberReceiveMatchKind,
            Option<crate::OwnedSeqTraceToken>,
        )>,
        ResidentNativeMailboxTakeFailure,
    > {
        heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .take_native_mailbox_matching_owned_with_kind(process, lease, refs)
        })
    }

    fn take_gen_call_refs_step(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
    ) -> Result<
        Option<(
            OwnedTerm,
            usize,
            ResidentFiberReceiveMatchKind,
            Option<crate::OwnedSeqTraceToken>,
        )>,
        ResidentNativeMailboxTakeFailure,
    > {
        heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope)
                .take_native_gen_call_matching_owned_with_kind(process, lease, refs)
        })
    }

    fn collect_process_roots(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
    ) {
        let root_count = process.execution_root_counts().total();
        let min_heap_size = process.flags.min_heap_size;
        heap.with_term_scope(|mut scope| {
            scope
                .collect_with_region_root_inventory_and_min_heap_size(
                    lease,
                    dreamvm_term::RegionSetCollectionKind::Full,
                    min_heap_size,
                    |admission| {
                        let mut roots = Rootset::with_capacity(root_count);
                        let mut rejection = None;
                        let authority = process.visit_execution_roots_mut(|_, slot| {
                            if rejection.is_none() {
                                if let Err(error) = admission.admit(*slot) {
                                    rejection = Some(error);
                                } else {
                                    roots.push(slot);
                                }
                            }
                        });
                        authority.retain_selected();
                        if let Some(rejection) = rejection {
                            return Err(rejection);
                        }
                        Ok((roots, dreamvm_gc::ProcessRegionPostCollection::none()))
                    },
                )
                .expect("one complete process root inventory collects");
        });
    }

    fn prepare_receive(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        candidate: &ResidentReceiveCandidate,
        identity_domain: &VmIdentityDomain,
    ) -> Result<
        (
            PreparedResidentReceiveRemoval,
            Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        ),
        ResidentReceiveRemovalPreparationFailure,
    > {
        heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope).prepare_exact_resident_receive_removal(
                process,
                lease,
                candidate,
                identity_domain,
            )
        })
    }

    fn prepare_fiber_receive(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        refs: &[DreamRef],
        identity_domain: &VmIdentityDomain,
    ) -> Result<ResidentFiberReceivePreparation, ResidentFiberReceivePreparationFailure> {
        heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope).prepare_next_exact_resident_fiber_receive(
                process,
                lease,
                ResidentFiberReceiveSelection::Refs(refs),
                identity_domain,
            )
        })
    }

    fn prepare_fiber_receive_any(
        process: &mut Process,
        heap: &mut ProcessHeap,
        lease: &SchedulerTermLease,
        identity_domain: &VmIdentityDomain,
    ) -> Result<ResidentFiberReceivePreparation, ResidentFiberReceivePreparationFailure> {
        heap.with_term_scope(|mut scope| {
            ProcessTermContext::new(&mut scope).prepare_next_exact_resident_fiber_receive(
                process,
                lease,
                ResidentFiberReceiveSelection::Any,
                identity_domain,
            )
        })
    }

    #[test]
    fn selected_beam_receive_candidate_preserves_priority_and_ordinary_order() {
        let proof = dreamvm_term::execution_word_proof();
        let ordinary = proof.small(41).expect("ordinary payload");
        let priority = proof.small(42).expect("priority payload");
        let (mut process, mut heap, table) = fixture_process();
        publish_message(
            &mut process,
            ordinary,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        publish_message(
            &mut process,
            priority,
            None,
            InboxMessageTokenPurpose::Preserve,
            true,
        );
        let initial_roots = process.inbox.resident_root_counts();

        let mut target = proof.nil();
        let priority_candidate = process
            .inbox
            .install_current_resident_receive_candidate(&mut target)
            .expect("priority candidate")
            .expect("priority message");
        assert_eq!(target, priority);
        let generation = priority_candidate.generation();
        let (prepared, trace) = prepare_receive(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            &priority_candidate,
            table.identity_domain(),
        )
        .expect("priority preparation");
        assert!(trace.is_none());
        assert_eq!(process.inbox.resident_root_counts(), initial_roots);
        assert!(commit_prepared_resident_receive_removal_from(&mut process, prepared).is_none());
        assert_eq!(
            process.inbox.resident_root_counts(),
            (initial_roots.0 - 1, initial_roots.1)
        );

        let ordinary_candidate = process
            .inbox
            .install_current_resident_receive_candidate(&mut target)
            .expect("ordinary candidate")
            .expect("ordinary message");
        assert_eq!(target, ordinary);
        assert_ne!(ordinary_candidate.generation(), generation);
        let (prepared, trace) = prepare_receive(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            &ordinary_candidate,
            table.identity_domain(),
        )
        .expect("ordinary preparation");
        assert!(trace.is_none());
        assert!(commit_prepared_resident_receive_removal_from(&mut process, prepared).is_none());
        assert_eq!(process.inbox.resident_root_counts(), (0, 0));
        assert!(!process.inbox.has_unscanned_message());
    }

    #[test]
    fn selected_beam_receive_rejections_preserve_candidate_and_retry_exactly() {
        let proof = dreamvm_term::execution_word_proof();
        let label = proof.small(52).expect("trace label");
        let (mut process, mut heap, table) = fixture_process();
        let receive_timer = table.mint_ref();
        process.receive_timer = Some(receive_timer.clone());
        process.receive_timeout_ip = Some(91);
        process.receive_timed_out = None;
        let payload = install_compound(&mut heap, table.term_domain_lease());
        publish_message(
            &mut process,
            payload,
            Some(label),
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                7, 11, true, true, false, false, false, false, None,
            )),
            false,
        );
        let before = process.inbox.native_receive_snapshot_for_test();
        let before_roots = process.inbox.resident_root_counts();
        let mut target = proof.nil();
        let candidate = process
            .inbox
            .install_current_resident_receive_candidate(&mut target)
            .expect("candidate install")
            .expect("candidate message");
        target = proof.small(999).expect("overwritten receive destination");
        assert_ne!(target, payload);
        collect_process_roots(&mut process, &mut heap, table.term_domain_lease());
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), before_roots);
        ProcessRareStateBox::reject_next_allocation_for_test();
        assert!(matches!(
            prepare_receive(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                &candidate,
                table.identity_domain(),
            ),
            Err(ResidentReceiveRemovalPreparationFailure::ColdState(_))
        ));
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), before_roots);
        assert!(process.rare_opt().is_none());
        assert_eq!(process.receive_timer.as_ref(), Some(&receive_timer));
        assert_eq!(process.receive_timeout_ip, Some(91));

        let foreign = ProcessTable::new(Arc::new(AtomTable::default()));
        assert!(matches!(
            prepare_receive(
                &mut process,
                &mut heap,
                foreign.term_domain_lease(),
                &candidate,
                table.identity_domain(),
            ),
            Err(ResidentReceiveRemovalPreparationFailure::Detach(_))
        ));
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), before_roots);
        assert!(process.rare_opt().is_none());
        assert_eq!(process.receive_timer.as_ref(), Some(&receive_timer));
        assert_eq!(process.receive_timeout_ip, Some(91));

        let (prepared, trace) = prepare_receive(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            &candidate,
            table.identity_domain(),
        )
        .expect("same candidate retry");
        assert!(trace.is_some());
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(
            commit_prepared_resident_receive_removal_from(&mut process, prepared),
            Some(receive_timer)
        );
        assert!(process.receive_timer.is_none());
        assert!(process.receive_timeout_ip.is_none());
        assert!(process.receive_timed_out.is_none());
        assert!(!process.inbox.has_unscanned_message());
        assert_eq!(process.inbox.resident_root_counts(), (0, 0));
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("retry installs exact live token")
                .label,
            label
        );
    }

    #[test]
    fn selected_beam_receive_advance_invalidates_the_old_candidate_without_removal() {
        let proof = dreamvm_term::execution_word_proof();
        let first = proof.small(61).expect("first payload");
        let second = proof.small(62).expect("second payload");
        let (mut process, _heap, _table) = fixture_process();
        publish_message(
            &mut process,
            first,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        publish_message(
            &mut process,
            second,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        let before = process.inbox.native_receive_snapshot_for_test();
        let before_roots = process.inbox.resident_root_counts();
        let mut target = proof.nil();
        let first_candidate = process
            .inbox
            .install_current_resident_receive_candidate(&mut target)
            .expect("first candidate")
            .expect("first message");
        assert_eq!(target, first);
        process
            .inbox
            .advance_resident_receive_candidate(&first_candidate)
            .expect("advance first candidate");
        assert!(
            process
                .inbox
                .with_resident_receive_candidate_words(&first_candidate, |_, _| ())
                .is_err()
        );
        let second_candidate = process
            .inbox
            .install_current_resident_receive_candidate(&mut target)
            .expect("second candidate")
            .expect("second message");
        assert_eq!(target, second);
        assert_eq!(second_candidate.generation(), first_candidate.generation());
        assert_eq!(process.inbox.resident_root_counts(), before_roots);
        let after = process.inbox.native_receive_snapshot_for_test();
        assert_ne!(
            after, before,
            "candidate advance changes only scan position"
        );
    }

    #[test]
    fn selected_fiber_receive_skips_then_commits_ordinary_and_priority_matches() {
        let proof = dreamvm_term::execution_word_proof();
        for priority in [false, true] {
            let (mut process, mut heap, table) = fixture_process();
            let watched = table.mint_ref();
            let wake_timer = table.mint_ref();
            process.set_fiber_wake_timer(wake_timer.clone());
            let skipped = proof.small(77).expect("skipped fixture payload");
            let matched =
                install_fiber_reply(&mut heap, table.term_domain_lease(), watched.clone(), false);
            publish_message(
                &mut process,
                skipped,
                None,
                InboxMessageTokenPurpose::Preserve,
                priority,
            );
            publish_message(
                &mut process,
                matched,
                None,
                InboxMessageTokenPurpose::Preserve,
                priority,
            );
            let roots = process.inbox.resident_root_counts();

            assert!(matches!(
                prepare_fiber_receive(
                    &mut process,
                    &mut heap,
                    table.term_domain_lease(),
                    std::slice::from_ref(&watched),
                    table.identity_domain(),
                ),
                Ok(ResidentFiberReceivePreparation::Advanced)
            ));
            assert_eq!(process.inbox.resident_root_counts(), roots);
            assert_eq!(process.fiber_wake_timer(), Some(&wake_timer));

            let ResidentFiberReceivePreparation::Matched {
                removal,
                message,
                trace,
                watched_index,
                kind,
            } = prepare_fiber_receive(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                std::slice::from_ref(&watched),
                table.identity_domain(),
            )
            .expect("matching fiber candidate prepares")
            else {
                panic!("the second fiber candidate must match")
            };
            assert_eq!(watched_index, 0);
            assert_eq!(kind, ResidentFiberReceiveMatchKind::Reply);
            assert!(trace.is_none());
            assert_eq!(process.inbox.resident_root_counts(), roots);
            assert_eq!(process.fiber_wake_timer(), Some(&wake_timer));
            drop(message);

            assert_eq!(
                commit_prepared_resident_fiber_receive_removal_from(&mut process, removal),
                Some(wake_timer)
            );
            assert_eq!(process.inbox.resident_root_counts(), (roots.0 - 1, roots.1));
            assert!(process.fiber_wake_timer().is_none());
            assert!(process.inbox.has_unscanned_message());
        }
    }

    #[test]
    fn selected_fiber_receive_any_selects_and_removes_the_exact_head() {
        let proof = dreamvm_term::execution_word_proof();
        for priority in [false, true] {
            let (mut process, mut heap, table) = fixture_process();
            let wake_timer = table.mint_ref();
            process.set_fiber_wake_timer(wake_timer.clone());
            let head = proof.small(83).expect("head fixture payload");
            let later = proof.small(84).expect("later fixture payload");
            publish_message(
                &mut process,
                head,
                None,
                InboxMessageTokenPurpose::Preserve,
                priority,
            );
            publish_message(
                &mut process,
                later,
                None,
                InboxMessageTokenPurpose::Preserve,
                priority,
            );
            let roots = process.inbox.resident_root_counts();

            let ResidentFiberReceivePreparation::Matched {
                removal,
                message,
                trace,
                watched_index,
                kind,
            } = prepare_fiber_receive_any(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                table.identity_domain(),
            )
            .expect("receive-any head prepares")
            else {
                panic!("receive-any must select the exact current head")
            };
            assert_eq!(watched_index, 0);
            assert_eq!(kind, ResidentFiberReceiveMatchKind::Other);
            assert!(trace.is_none());
            assert_eq!(process.inbox.resident_root_counts(), roots);
            drop(message);

            assert_eq!(
                commit_prepared_resident_fiber_receive_removal_from(&mut process, removal),
                Some(wake_timer)
            );
            assert_eq!(process.inbox.resident_root_counts(), (roots.0 - 1, roots.1));
            assert!(process.fiber_wake_timer().is_none());
            assert!(process.inbox.has_unscanned_message());
        }
    }

    #[test]
    fn selected_fiber_receive_any_rejection_preserves_source_for_exact_retry() {
        let proof = dreamvm_term::execution_word_proof();
        let label = proof.small(98).expect("receive-any trace label");
        let payload = proof.small(99).expect("receive-any payload");
        let (mut process, mut heap, table) = fixture_process();
        publish_message(
            &mut process,
            payload,
            Some(label),
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                29, 31, true, true, false, false, false, false, None,
            )),
            false,
        );
        let before = process.inbox.native_receive_snapshot_for_test();
        let roots = process.inbox.resident_root_counts();

        ProcessRareStateBox::reject_next_allocation_for_test();
        assert!(matches!(
            prepare_fiber_receive_any(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                table.identity_domain(),
            ),
            Err(ResidentFiberReceivePreparationFailure::ColdState(_))
        ));
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), roots);

        let ResidentFiberReceivePreparation::Matched { removal, trace, .. } =
            prepare_fiber_receive_any(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                table.identity_domain(),
            )
            .expect("receive-any exact retry succeeds")
        else {
            panic!("receive-any retry must retain the exact head")
        };
        assert!(trace.is_some());
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), roots);
        assert!(
            commit_prepared_resident_fiber_receive_removal_from(&mut process, removal).is_none()
        );
        assert_eq!(process.inbox.resident_root_counts(), (0, 0));
    }

    #[test]
    fn selected_fiber_receive_classifies_alias_reply_and_down_by_ref_ordinal() {
        let (mut process, mut heap, table) = fixture_process();
        let first = table.mint_ref();
        let second = table.mint_ref();
        let alias_reply =
            install_fiber_reply(&mut heap, table.term_domain_lease(), second.clone(), true);
        publish_message(
            &mut process,
            alias_reply,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        let ResidentFiberReceivePreparation::Matched {
            watched_index,
            kind,
            ..
        } = prepare_fiber_receive(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            &[first.clone(), second.clone()],
            table.identity_domain(),
        )
        .expect("alias reply preparation")
        else {
            panic!("alias reply must match")
        };
        assert_eq!(watched_index, 1);
        assert_eq!(kind, ResidentFiberReceiveMatchKind::Reply);

        let (mut process, mut heap, table) = fixture_process();
        let first = table.mint_ref();
        let second = table.mint_ref();
        let object = process.pid.clone();
        let down = install_fiber_down(&mut heap, table.term_domain_lease(), second.clone(), object);
        publish_message(
            &mut process,
            down,
            None,
            InboxMessageTokenPurpose::Preserve,
            true,
        );
        let ResidentFiberReceivePreparation::Matched {
            watched_index,
            kind,
            ..
        } = prepare_fiber_receive(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            &[first, second],
            table.identity_domain(),
        )
        .expect("DOWN preparation")
        else {
            panic!("DOWN must match")
        };
        assert_eq!(watched_index, 1);
        assert_eq!(kind, ResidentFiberReceiveMatchKind::Down);
    }

    #[test]
    fn selected_fiber_receive_rejections_preserve_entry_cursor_token_timer_and_roots() {
        let proof = dreamvm_term::execution_word_proof();
        let label = proof.small(97).expect("trace label");
        let (mut process, mut heap, table) = fixture_process();
        let watched = table.mint_ref();
        let payload =
            install_fiber_reply(&mut heap, table.term_domain_lease(), watched.clone(), false);
        publish_message(
            &mut process,
            payload,
            Some(label),
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                19, 23, true, true, false, false, false, false, None,
            )),
            true,
        );
        let before = process.inbox.native_receive_snapshot_for_test();
        let roots = process.inbox.resident_root_counts();

        ProcessRareStateBox::reject_next_allocation_for_test();
        assert!(matches!(
            prepare_fiber_receive(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                std::slice::from_ref(&watched),
                table.identity_domain(),
            ),
            Err(ResidentFiberReceivePreparationFailure::ColdState(_))
        ));
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), roots);
        assert!(process.rare_opt().is_none());

        let foreign = ProcessTable::new(Arc::new(AtomTable::default()));
        assert!(matches!(
            prepare_fiber_receive(
                &mut process,
                &mut heap,
                foreign.term_domain_lease(),
                std::slice::from_ref(&watched),
                table.identity_domain(),
            ),
            Err(ResidentFiberReceivePreparationFailure::Detach(_))
        ));
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), roots);
        assert!(process.rare_opt().is_none());

        let ResidentFiberReceivePreparation::Matched { removal, trace, .. } =
            prepare_fiber_receive(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                std::slice::from_ref(&watched),
                table.identity_domain(),
            )
            .expect("exact retry succeeds")
        else {
            panic!("the exact retry must match")
        };
        assert!(trace.is_some());
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        assert_eq!(process.inbox.resident_root_counts(), roots);
        assert!(
            commit_prepared_resident_fiber_receive_removal_from(&mut process, removal).is_none()
        );
        assert_eq!(process.inbox.resident_root_counts(), (0, 0));
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("retry installs the exact live token")
                .label,
            label
        );
    }

    #[test]
    fn selected_native_receive_preserves_resets_and_installs_trace_tokens() {
        assert_eq!(
            std::mem::size_of::<Option<ProcessRareStateBox>>(),
            std::mem::size_of::<usize>(),
            "the fallible selected cold holder remains one pointer"
        );
        let proof = dreamvm_term::execution_word_proof();
        let payload = proof.small(11).expect("fixture payload");
        let old_label = proof.small(12).expect("old label");
        let live_label = proof.small(13).expect("live label");
        let (mut process, mut heap, table) = fixture_process();
        process.flags.seq_trace_token = Some(ResidentSeqTraceToken::fixture(old_label, 1, 2));

        publish_message(
            &mut process,
            payload,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        let (_, trace) = take(&mut process, &mut heap, &table)
            .expect("preserve detach")
            .expect("preserve message");
        assert!(trace.is_none());
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("preserve keeps receiver token")
                .label,
            old_label
        );

        publish_message(
            &mut process,
            payload,
            None,
            InboxMessageTokenPurpose::Reset,
            false,
        );
        let (_, trace) = take(&mut process, &mut heap, &table)
            .expect("reset detach")
            .expect("reset message");
        assert!(trace.is_none());
        assert!(process.flags.seq_trace_token.is_none());

        publish_message(
            &mut process,
            payload,
            Some(live_label),
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                5, 9, true, true, false, false, false, false, None,
            )),
            false,
        );
        let (_, trace) = take(&mut process, &mut heap, &table)
            .expect("live detach")
            .expect("live message");
        assert!(trace.is_some());
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("live receive installs receiver token")
                .label,
            live_label
        );
        let rare = process
            .rare_opt()
            .expect("live receive installs cold clocks");
        assert_eq!(rare.seq_trace_lastcnt, 9);
        assert_eq!(rare.seq_trace_clock, 9);
        assert!(!process.inbox.has_unscanned_message());
    }

    #[test]
    fn selected_native_receive_detach_is_generation_bound_and_commits_only_when_ready() {
        let (mut process, mut heap, table) = fixture_process();
        let payload = install_compound(&mut heap, table.term_domain_lease());
        let before = process.inbox.native_receive_snapshot_for_test();
        publish_message(
            &mut process,
            payload,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        let installed = process.inbox.native_receive_snapshot_for_test();
        assert_ne!(installed, before);

        assert!(matches!(
            take_step(&mut process, &mut heap, table.term_domain_lease()),
            Err(ResidentNativeMailboxTakeFailure::Pending { work_charged: 0 })
        ));
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), installed);
        let request = process
            .resident_native_mailbox_detach_request()
            .expect("one Pending result retains its exact generation");
        let stale = ResidentNativeMailboxDetachRequest {
            generation: core::num::NonZeroU64::new(request.generation.get() + 1)
                .expect("one later fixture generation is nonzero"),
        };
        assert!(!process.cancel_resident_native_mailbox_detach(stale));
        assert_eq!(
            process.resident_native_mailbox_detach_request(),
            Some(request)
        );
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), installed);

        assert!(process.cancel_resident_native_mailbox_detach(request));
        assert!(process.resident_native_mailbox_detach_request().is_none());
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), installed);

        let detached = take(&mut process, &mut heap, &table)
            .expect("one cancelled source can restart")
            .expect("one restarted source reaches Ready");
        assert!(detached.1.is_none());
        assert!(process.resident_native_mailbox_detach_request().is_none());
        assert!(!process.inbox.has_unscanned_message());
    }

    #[test]
    fn selected_native_ref_scan_leaves_unrelated_messages_in_order() {
        let (mut process, mut heap, table) = fixture_process();
        let watched = table
            .identity_domain()
            .mint_ref([91, 0, 0])
            .expect("fixture watched ref");
        let unrelated = dreamvm_term::execution_word_proof()
            .small(73)
            .expect("fixture unrelated immediate");
        let matched =
            install_fiber_reply(&mut heap, table.term_domain_lease(), watched.clone(), false);
        publish_message(
            &mut process,
            unrelated,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        publish_message(
            &mut process,
            matched,
            None,
            InboxMessageTokenPurpose::Preserve,
            false,
        );
        let before = process.inbox.native_receive_snapshot_for_test();
        let first = take_refs_step(
            &mut process,
            &mut heap,
            table.term_domain_lease(),
            std::slice::from_ref(&watched),
        );
        assert!(
            matches!(
                first,
                Err(ResidentNativeMailboxTakeFailure::Pending { work_charged: 1 })
            ),
            "the unrelated candidate advances exactly once: {first:?}"
        );
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
        let mut matched = None;
        for _ in 0..128 {
            match take_refs_step(
                &mut process,
                &mut heap,
                table.term_domain_lease(),
                std::slice::from_ref(&watched),
            ) {
                Err(ResidentNativeMailboxTakeFailure::Pending { .. }) => {}
                Ok(Some(value)) => {
                    matched = Some(value);
                    break;
                }
                other => panic!("the watched reply must commit: {other:?}"),
            }
        }
        let matched = matched.expect("the bounded ref detach reaches Ready");
        assert_eq!(matched.1, 0);
        assert_eq!(matched.2, ResidentFiberReceiveMatchKind::Reply);
        assert!(matched.3.is_none());
        assert_eq!(process.inbox.resident_root_counts(), (1, 0));
        let remaining = take(&mut process, &mut heap, &table)
            .expect("the unrelated message remains valid")
            .expect("the unrelated message remains first");
        assert!(remaining.1.is_none());
        assert_eq!(process.inbox.resident_root_counts(), (0, 0));
    }

    #[test]
    fn selected_native_gen_call_scan_keeps_other_ref_tuple_in_order() {
        let (mut process, mut heap, table) = fixture_process();
        let watched = table
            .identity_domain()
            .mint_ref([92, 0, 0])
            .expect("fixture watched ref");
        let other = install_non_gen_call_ref_tuple(
            &mut heap, table.term_domain_lease(), watched.clone(),
        );
        publish_message(&mut process, other, None, InboxMessageTokenPurpose::Preserve, false);
        let reply = install_fiber_reply_with_process_roots(
            &mut process, &mut heap, table.term_domain_lease(), watched.clone(),
        );
        publish_message(&mut process, reply, None, InboxMessageTokenPurpose::Preserve, false);
        let mut selected = None;
        for _ in 0..128 {
            match take_gen_call_refs_step(
                &mut process, &mut heap, table.term_domain_lease(),
                std::slice::from_ref(&watched),
            ) {
                Err(ResidentNativeMailboxTakeFailure::Pending { .. }) => {}
                Ok(Some(value)) => {
                    selected = Some(value);
                    break;
                }
                other => panic!("the gen-call reply must commit: {other:?}"),
            }
        }
        let selected = selected.expect("the bounded gen-call detach reaches Ready");
        assert_eq!(selected.1, 0);
        assert_eq!(selected.2, ResidentFiberReceiveMatchKind::Reply);
        assert_eq!(process.inbox.resident_root_counts(), (1, 0));
        let remaining = take(&mut process, &mut heap, &table)
            .expect("the other tuple remains valid")
            .expect("the other tuple remains first");
        assert!(remaining.1.is_none());
        assert_eq!(process.inbox.resident_root_counts(), (0, 0));
    }

    #[test]
    fn selected_native_receive_detach_survives_full_collection_before_ready() {
        let proof = dreamvm_term::execution_word_proof();
        let live_label = proof.small(82).expect("fixture live label");
        let (mut process, mut heap, table) = fixture_process();
        let payload = install_compound(&mut heap, table.term_domain_lease());
        publish_message(
            &mut process,
            payload,
            Some(live_label),
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                7, 11, true, true, false, false, false, false, None,
            )),
            true,
        );
        let before = process.inbox.native_receive_snapshot_for_test();

        assert!(matches!(
            take_step(&mut process, &mut heap, table.term_domain_lease()),
            Err(ResidentNativeMailboxTakeFailure::Pending { .. })
        ));
        let request = process
            .resident_native_mailbox_detach_request()
            .expect("one bounded detach is installed before collection");
        assert!(
            process
                .execution_root_counts()
                .get(crate::ProcessExecutionRootKind::ResidentNativeMailboxDetach)
                >= 2
        );

        collect_process_roots(&mut process, &mut heap, table.term_domain_lease());
        assert_eq!(
            process.resident_native_mailbox_detach_request(),
            Some(request)
        );
        assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);

        let (_, trace) = take(&mut process, &mut heap, &table)
            .expect("postcollection continuation remains valid")
            .expect("the exact retained source reaches Ready");
        assert!(trace.is_some());
        assert!(process.resident_native_mailbox_detach_request().is_none());
        assert_eq!(
            process
                .execution_root_counts()
                .get(crate::ProcessExecutionRootKind::ResidentNativeMailboxDetach),
            0
        );
        assert!(!process.inbox.has_unscanned_message());
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("Ready applies the exact retained live token")
                .label,
            live_label
        );
    }

    #[test]
    fn selected_native_receive_allocation_rejection_preserves_source_and_retries() {
        let proof = dreamvm_term::execution_word_proof();
        let payload = proof.small(21).expect("fixture payload");
        let live_label = proof.small(22).expect("fixture label");
        let (mut process, mut heap, table) = fixture_process();
        publish_message(
            &mut process,
            payload,
            Some(live_label),
            InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                3, 7, true, true, false, false, false, false, None,
            )),
            false,
        );
        let before_roots = process.inbox.resident_root_counts();
        assert!(process.rare_opt().is_none());
        assert!(process.flags.seq_trace_token.is_none());

        ProcessRareStateBox::reject_next_allocation_for_test();
        assert!(matches!(
            take(&mut process, &mut heap, &table),
            Err(ResidentNativeMailboxTakeFailure::ColdState(_))
        ));
        assert_eq!(process.inbox.resident_root_counts(), before_roots);
        assert!(process.inbox.has_unscanned_message());
        assert!(process.rare_opt().is_none());
        assert!(process.flags.seq_trace_token.is_none());

        let (_, trace) = take(&mut process, &mut heap, &table)
            .expect("retry detach")
            .expect("retained message");
        assert!(trace.is_some());
        assert!(!process.inbox.has_unscanned_message());
        assert_eq!(
            process
                .flags
                .seq_trace_token
                .as_ref()
                .expect("retry installs exact token")
                .label,
            live_label
        );
    }

    #[test]
    fn selected_native_receive_detach_rejection_preserves_both_message_lanes() {
        let proof = dreamvm_term::execution_word_proof();
        let live_label = proof.small(32).expect("fixture label");
        let prior_label = proof.small(33).expect("prior active label");
        for priority in [false, true] {
            let (mut process, mut heap, table) = fixture_process();
            let payload = install_compound(&mut heap, table.term_domain_lease());
            process.flags.seq_trace_token = Some(ResidentSeqTraceToken::fixture(prior_label, 1, 2));
            publish_message(
                &mut process,
                payload,
                Some(live_label),
                InboxMessageTokenPurpose::Install(InboxSeqTraceTokenMetadata::new(
                    4, 8, true, true, false, false, false, false, None,
                )),
                priority,
            );
            let before = process.inbox.native_receive_snapshot_for_test();
            let before_roots = process.inbox.resident_root_counts();
            let foreign_table = ProcessTable::new(Arc::new(AtomTable::default()));

            assert!(matches!(
                take_with_lease(
                    &mut process,
                    &mut heap,
                    foreign_table.term_domain_lease(),
                    table.identity_domain(),
                ),
                Err(ResidentNativeMailboxTakeFailure::Detach(_))
            ));
            assert_eq!(process.inbox.native_receive_snapshot_for_test(), before);
            assert_eq!(process.inbox.resident_root_counts(), before_roots);
            assert_eq!(
                process
                    .flags
                    .seq_trace_token
                    .as_ref()
                    .expect("detach failure preserves active token")
                    .label,
                prior_label
            );
            assert!(process.rare_opt().is_none());

            let (_, trace) = take(&mut process, &mut heap, &table)
                .expect("same source retries")
                .expect("retained message remains current");
            assert!(trace.is_some());
            assert!(!process.inbox.has_unscanned_message());
            assert_eq!(
                process
                    .flags
                    .seq_trace_token
                    .as_ref()
                    .expect("retry installs incoming token")
                    .label,
                live_label
            );
        }
    }

    #[test]
    fn selected_native_receive_rejects_foreign_pid_before_heap_authority() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let pid = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("current resident reservation")
            .publish(&mut table);
        let key = table.local_pid_key(&pid).expect("current resident key");
        let foreign = VmIdentityDomain::new()
            .mint_pid(pid.id(), pid.serial())
            .expect("same-number foreign pid");
        let callbacks = super::tests::table_callbacks();
        ResidentOps::with_callbacks(
            &mut table,
            &callbacks,
            Some(CurrentResident::new(&pid, &key)),
            |ops| {
                assert!(
                    ops.take_native_mailbox_message_owned(&foreign)
                        .expect("foreign identity rejection is not a storage failure")
                        .is_none()
                );
            },
        );
    }

    #[test]
    fn selected_exact_current_monitor_down_terminal_uses_only_scalar_identity() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let pid = table
            .reserve_direct_process(SpawnOpts::default())
            .expect("current resident reservation")
            .publish(&mut table);
        let key = table.local_pid_key(&pid).expect("current resident key");
        let monitor_ref = table
            .identity_domain()
            .mint_ref([91, 0, 0])
            .expect("fixture monitor ref");
        let wrong_ref = table
            .identity_domain()
            .mint_ref([92, 0, 0])
            .expect("fixture wrong ref");
        let payload = dreamvm_term::execution_word_proof()
            .small(93)
            .expect("fixture payload");
        let process = table.get_mut(&pid).expect("current resident");
        let reservation = process
            .inbox
            .reserve_monitor_down_message_insertion(
                monitor_ref.clone(),
                InboxMessageTokenPurpose::Preserve,
                false,
                1,
            )
            .expect("fixture monitor DOWN reservation");
        process.inbox.publish_reserved_messages(
            reservation,
            vec![payload].into_boxed_slice(),
            None,
        );
        let before_removals = process.inbox.removals();

        let callbacks = super::tests::table_callbacks();
        ResidentOps::with_callbacks(
            &mut table,
            &callbacks,
            Some(CurrentResident::new(&pid, &key)),
            |ops| {
                assert!(ops.has_exact_current_delivered_monitor_down(&monitor_ref));
                assert!(!ops.has_exact_current_delivered_monitor_down(&wrong_ref));
                assert!(!ops.remove_exact_current_delivered_monitor_down(&wrong_ref));
                assert!(ops.remove_exact_current_delivered_monitor_down(&monitor_ref));
                assert!(!ops.has_exact_current_delivered_monitor_down(&monitor_ref));
            },
        );

        let process = table
            .get_mut(&pid)
            .expect("current resident remains seated");
        assert_eq!(process.inbox.removals(), before_removals.wrapping_add(1));
        assert_eq!(process.inbox.resident_root_counts(), (0, 0));
    }
}
