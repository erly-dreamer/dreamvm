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
    ExecutionWord, RegionSetFragmentDetachRejection, RegionSetTermRef, RegionSetTermRefRejection,
    SchedulerTermLease,
};

use crate::ProcessHeapObservation;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::inbox::{
    PreparedResidentInboxPublication, PreparedResidentSignalPublication,
    ResidentInboxPublicationPreparationError, ResidentMessageTokenIntent, ResidentSeqTraceMetadata,
    ResidentSignalPublicationPreparationError, ResidentSignalPublicationRecipe,
    ResidentStagedMessage, ResidentStagedSeqTrace,
};
use crate::{
    AliasMonitorMode, DistMonitorTarget, DistSpawnCleanupState, DistSpawnReplyState,
    GcInfoSnapshot, IntrospectReplyCell, IoReplyCell, MonitorNodesOpts, MonitorRef, NameRegError,
    OutgoingMonitorTarget, PendingDistDemonitor, PendingDistExit, PendingDistLink,
    PendingDistMonitor, PendingDistRelationshipNoproc, PendingDistSpawnRequest, PendingDistUnlink,
    PortMonitorOut, Process, ProcessPriority, ProcessStatus, RegName, SendError, Signal,
    SignalDispatch, SpawnOpts,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::{
    ExitDelivery, ExitReason, FastSend, MailboxAwaitResolution, MailboxAwaitState, MsgToken,
    PreparedNifSend, SeqTraceToken, SpawnIntent, SpawnLimitError,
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
pub type NativeSpawnerCallback<C> =
    for<'context> fn(&'context C) -> Option<&'context Arc<dyn dreamvm_bif_traits::NativeSpawner>>;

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
        fn has_pending_wakeups() -> bool;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn route_or_deliver_introspect_reply(
            requester: &Pid,
            request_ref: &DreamRef,
            result: Term,
            reply: &dreamvm_resources::cross_sched::IntrospectReply
        ) -> ();
    }
    mutable {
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
        fn insert_monitor_tag(monitor_ref: DreamRef, tag: OffHeapTerm) -> ();
        fn take_monitor_tag(monitor_ref: &DreamRef) -> Option<OffHeapTerm>;
        fn take_monitor_tag_of(
            observer: &Pid,
            monitor_ref: &DreamRef
        ) -> Option<OffHeapTerm>;
        fn remove_monitor_tag(monitor_ref: &DreamRef) -> ();
        fn subscribe_signal(pid: Pid, signal: &str) -> ();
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
        fn take_pending_wakeups() -> Vec<Pid>;
        fn clear_slot_entry_one_shots() -> ();
        fn arm_pending_self_gc() -> ();
        fn arm_pending_self_system_task() -> ();
        fn arm_pending_self_signal_drain() -> ();
        fn queue_wakeups(wakeups: &mut dyn Iterator<Item = Pid>) -> ();
        fn queue_dist_monitor(pending: PendingDistMonitor) -> ();
        fn queue_dist_demonitor(pending: PendingDistDemonitor) -> ();
        fn queue_dist_link(pending: PendingDistLink) -> ();
        fn queue_dist_unlink(pending: PendingDistUnlink) -> ();
        fn queue_dist_exit(pending: PendingDistExit) -> ();
        fn queue_dist_relationship_noproc(pending: PendingDistRelationshipNoproc) -> ();
        fn access_local_timer(timer_ref: &DreamRef, now: u64, cancel: bool) -> Option<u64>;
        fn start_timer(
            now: u64,
            delay: u64,
            destination: OffHeapTerm,
            message: OffHeapTerm,
            delivery: dreamvm_timer::DeliveryKind
        ) -> DreamRef;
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
    native_spawner: NativeSpawnerCallback<C>,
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
        native_spawner: NativeSpawnerCallback<C>,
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
            native_spawner,
            #[cfg(feature = "test-observability")]
            record_selective_receive_scan: |_, _| {},
            #[cfg(feature = "test-observability")]
            record_selective_receive_removal: |_| {},
            semantics,
        }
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

    fn native_spawner(&self) -> Option<&Arc<dyn dreamvm_bif_traits::NativeSpawner>>;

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

    fn native_spawner(&self) -> Option<&Arc<dyn dreamvm_bif_traits::NativeSpawner>> {
        (self.callbacks.native_spawner)(self.context)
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
        let reply = self
            .prepare_resident_delivery_route(requester)?
            .ok_or(())?
            .prepare_process_liveness_reply(ack)?;
        let request = match self.prepare_resident_delivery_route(target)? {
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

    fn has_pending_wakeups(&self) -> bool {
        !self.pending_wakeups.is_empty()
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
#[doc(hidden)]
pub struct NativeSpawnAuthority {
    pid: Pid,
    key: LocalPidKey,
    generation: crate::DirectoryGeneration,
    route: Option<crate::ResolvedPidRoute>,
    directory: Arc<crate::PidDirectory>,
}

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
    fn observation(&self) -> ProcessHeapObservation;
    fn set_max_minor_gcs(&mut self, value: u16);
    fn set_min_bin_vheap_size(&mut self, value: usize);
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

    fn observation(&self) -> ProcessHeapObservation {
        ProcessHeapObservation::from_gc(self.observation())
    }

    fn set_max_minor_gcs(&mut self, value: u16) {
        self.set_max_minor_gcs(value);
    }

    fn set_min_bin_vheap_size(&mut self, value: usize) {
        self.set_min_bin_vheap_size(value);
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

    fn observation(&self) -> ProcessHeapObservation {
        self.heap.borrow().observation()
    }

    fn set_max_minor_gcs(&self, value: u16) {
        self.heap.borrow_mut().set_max_minor_gcs(value);
    }

    fn set_min_bin_vheap_size(&self, value: usize) {
        self.heap.borrow_mut().set_min_bin_vheap_size(value);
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

    /// Lend two execution words through one non-escaping owner borrow.
    pub fn with_term_ref_pair(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: &mut dyn for<'term> FnMut(RegionSetTermRef<'term>, RegionSetTermRef<'term>),
    ) -> Result<(), RegionSetTermRefRejection> {
        self.heap.borrow_mut().with_term_ref_pair(left, right, read)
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
    fn set_min_bin_vheap_size(&self, value: usize);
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

    fn set_min_bin_vheap_size(&self, value: usize) {
        ProcessTermContext::set_min_bin_vheap_size(self, value);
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
        self.backend.queue_wakeups(&mut std::iter::once(wake));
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
    pub fn has_pending_wakeups(&self) -> bool {
        self.backend.has_pending_wakeups()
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
                min_bin_vheap_size: process.flags.min_bin_vheap_size,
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
    pub fn queue_wakeups(&mut self, wakeups: impl IntoIterator<Item = Pid>) {
        let mut wakeups = wakeups.into_iter();
        self.backend.queue_wakeups(&mut wakeups);
    }

    /// Queue one wake obligation.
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
            let prior = self.write_process(pid, |process| {
                let process = process?;
                Some(std::mem::replace(
                    &mut process.flags.min_bin_vheap_size,
                    rounded,
                ))
            })?;
            self.current_heap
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
        if wake {
            let mut wakeups = std::iter::once(target.clone());
            self.backend.queue_wakeups(&mut wakeups);
        }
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
            self.backend.queue_wakeups(&mut std::iter::once(wake));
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
        ResidentCallbacks::new(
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
            ProcessTable::native_spawner,
            #[cfg(feature = "test-observability")]
            ProcessTable::record_selective_receive_scan,
            #[cfg(feature = "test-observability")]
            ProcessTable::record_selective_receive_removal,
            ResidentSemanticCallbacks::for_process_table_test(),
        )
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
