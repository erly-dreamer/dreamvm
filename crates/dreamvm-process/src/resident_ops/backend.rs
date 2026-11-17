//! The resident callback backend and the `ProcessTable` backend.

use super::*;

macro_rules! declare_resident_semantic_callbacks {
    (
        shared { $($(#[$sm:meta])* fn $s:ident($($sa:ident: $st:ty),*) -> $sr:ty;)* }
        shared_current { $($(#[$scm:meta])* fn $sc:ident($($sca:ident: $sct:ty),*) -> $scr:ty;)* }
        mutable { $($(#[$mm:meta])* fn $m:ident($($ma:ident: $mt:ty),*) -> $mr:ty;)* }
        mutable_current { $($(#[$mcm:meta])* fn $mc:ident($($mca:ident: $mct:ty),*) -> $mcr:ty;)* }
    ) => {
        /// Typed semantic callbacks supplied by a resident-store owner.
        #[doc(hidden)]
        pub struct ResidentSemanticCallbacks<C> {
            $($(#[$sm])* pub $s: fn(&C $(, $st)*) -> $sr,)*
            $($(#[$scm])* pub $sc: fn(&C, Option<&Process> $(, $sct)*) -> $scr,)*
            $($(#[$mm])* pub $m: fn(&mut C $(, $mt)*) -> $mr,)*
            $($(#[$mcm])* pub $mc: fn(&mut C, Option<&mut Process> $(, $mct)*) -> $mcr,)*
        }
        impl ResidentSemanticCallbacks<ProcessTable> {
            #[doc(hidden)]
            pub fn for_process_table_test() -> Self {
                Self {
                    $($(#[$sm])* $s: <ProcessTable as ResidentSemanticBackend>::$s,)*
                    $($(#[$scm])* $sc: <ProcessTable as ResidentSemanticBackend>::$sc,)*
                    $($(#[$mm])* $m: <ProcessTable as ResidentSemanticBackend>::$m,)*
                    $($(#[$mcm])* $mc: <ProcessTable as ResidentSemanticBackend>::$mc,)*
                }
            }
        }
        pub(super) trait ResidentSemanticBackend {
            $($(#[$sm])* fn $s(&self, $($sa: $st),*) -> $sr;)*
            $($(#[$scm])* fn $sc(&self, current: Option<&Process>, $($sca: $sct),*) -> $scr;)*
            $($(#[$mm])* fn $m(&mut self, $($ma: $mt),*) -> $mr;)*
            $($(#[$mcm])* fn $mc(&mut self, current: Option<&mut Process>, $($mca: $mct),*) -> $mcr;)*
        }
        impl<C> ResidentSemanticBackend for CallbackBackend<'_, '_, C> {
            $($(#[$sm])* fn $s(&self, $($sa: $st),*) -> $sr { (self.callbacks.semantics.$s)(self.context $(, $sa)*) })*
            $($(#[$scm])* fn $sc(&self, current: Option<&Process>, $($sca: $sct),*) -> $scr { (self.callbacks.semantics.$sc)(self.context, current $(, $sca)*) })*
            $($(#[$mm])* fn $m(&mut self, $($ma: $mt),*) -> $mr { (self.callbacks.semantics.$m)(self.context $(, $ma)*) })*
            $($(#[$mcm])* fn $mc(&mut self, current: Option<&mut Process>, $($mca: $mct),*) -> $mcr { (self.callbacks.semantics.$mc)(self.context, current $(, $mca)*) })*
        }
    };
}

declare_resident_semantic_callbacks! {
    shared {
        fn registered_name(pid: &Pid) -> Option<erly_symbols::Atom>;
        fn whereis_name(name: &AtomIndex) -> Option<RegName>;
        fn name_of_pid(pid: &Pid) -> Option<AtomIndex>;
        fn registered_names() -> Vec<AtomIndex>;
        fn selected_registered_atoms() -> Result<Vec<erly_symbols::Atom>, SelectedNameRegistryRejection>;
        fn resolve_alias(alias: &DreamRef) -> Option<Pid>;
        fn is_priority_alias(alias: &DreamRef) -> bool;

        fn record_dist_spawn_cleanup(
            requester: Pid,
            request_ref: DreamRef,
            state: DistSpawnCleanupState
        ) -> bool;
        fn inbox_directory_installed() -> bool;
        fn process_limit() -> u32;
        fn live_set_handle() -> crate::SharedLiveSet;
        fn spawn_defaults() -> crate::SpawnDefaults;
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
        fn timer_is_sibling_owned(arming_home: usize) -> bool;
        fn has_due_timer() -> bool;
    }
    shared_current {
        fn is_alive(pid: &Pid) -> bool;
        fn is_alive_observed(pid: &Pid) -> bool;

        fn resident_pids() -> Vec<Pid>;
        fn resident_count() -> usize;
        fn process_snapshots() -> Vec<crate::ProcessSnapshot>;
        fn process_summary(pid: &Pid) -> Option<dreamvm_bif_traits::ProcessSummary>;
        fn memory_stats() -> dreamvm_bif_traits::MemoryStats;
        fn process_heap_observation(pid: &Pid) -> Option<ProcessHeapObservation>;
        fn target_is_home_local(target: &Pid) -> bool;
        fn has_pending_trap_candidates() -> bool;

        fn has_pending_resident_actions() -> bool;
        fn slot_entry_prefix_needs_service() -> bool;
    }
    mutable {
        fn with_term_domain_lease(
            visit: &mut dyn for<'lease> FnMut(&'lease SchedulerTermLease)
        ) -> ();
        fn register_port(name: AtomIndex, port: DreamPort) -> Result<(), NameRegError>;
        fn unregister_name(name: &AtomIndex) -> bool;
        fn insert_alias(alias: DreamRef, owner: Pid) -> bool;
        fn insert_priority_alias(alias: DreamRef, owner: Pid) -> bool;
        fn remove_alias(alias: &DreamRef) -> Option<Pid>;
        fn queue_dist_spawn_request(request: PendingDistSpawnRequest) -> ();
        fn subscribe_signal(pid: Pid, signal: &str) -> ();

        fn access_native_timer(timer_ref: &DreamRef, cancel: bool) -> Option<u64>;

        fn queue_dist_monitor(pending: PendingDistMonitor) -> ();
        fn queue_dist_demonitor(pending: PendingDistDemonitor) -> ();
        fn queue_dist_link(pending: PendingDistLink) -> ();
        fn queue_dist_unlink(pending: PendingDistUnlink) -> ();
        fn queue_dist_exit(pending: PendingDistExit) -> ();
        fn queue_dist_relationship_noproc(pending: PendingDistRelationshipNoproc) -> ();
        fn access_local_timer(timer_ref: &DreamRef, now: u64, cancel: bool) -> Option<u64>;
    }
    mutable_current {
        fn register_name(name: AtomIndex, pid: Pid) -> Result<(), NameRegError>;
        fn set_process_fullsweep_after(pid: &Pid, value: u32) -> Option<u32>;
        fn set_process_min_bin_vheap_size(pid: &Pid, value: usize, vm_floor: usize) -> Option<usize>;

        fn publish_runtime_mailbox(pid: &Pid, reservation: FreshPidReservation) -> bool;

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

        fn record_dist_spawn_reply_state(
            requester: &Pid,
            request_ref: DreamRef,
            state: DistSpawnReplyState
        ) -> bool;
        fn take_dist_spawn_reply_state(
            requester: &Pid,
            request_ref: &DreamRef
        ) -> Option<DistSpawnReplyState>;

        fn admit_next_selected_introspect(
            pid: &Pid
        ) -> SelectedSignalAdmission;
        fn publish_pending_trap(pid: &Pid) -> bool;
        fn publish_process_liveness_reply(
            reply: crate::PreparedResidentSignalDelivery,
            alive: bool
        ) -> std::thread::Result<bool>;
        fn publish_group_leader_reply(
            reply: crate::PreparedResidentSignalDelivery,
            changed: bool
        ) -> std::thread::Result<bool>;
        fn publish_native_info_reply(
            reply: crate::PreparedResidentSignalDelivery,
            snapshot: Option<NativeResidentSnapshot>
        ) -> std::thread::Result<bool>;
        fn publish_selected_trace_change(
            target: &Pid,
            request: &mut Option<crate::SelectedTraceChangeRequest>
        ) -> Result<std::thread::Result<bool>, dreamvm_error::SelectedTraceChangeOutcome>;
        // The caller interprets this opaque admission refusal at its selected boundary.
        #[allow(clippy::result_unit_err)]
        fn request_internal_system_code_check(
            requester: &Pid,
            target: &Pid,
            module: AtomIndex
        ) -> Result<dreamvm_resources::ProcessLivenessWait, ()>;
        // The caller interprets this opaque admission refusal at its selected boundary.
        #[allow(clippy::result_unit_err)]
        fn publish_hard_purge_kills(residents: &[Pid]) -> Result<bool, ()>;

        fn cancel_receive_timer_ref(timer_ref: &DreamRef) -> ();
        fn arm_pending_self_signal_drain() -> ();
        fn begin_current_private_signal_drain(key: &LocalPidKey, pending: bool) -> bool;
        fn begin_current_inbox_fetch(key: &LocalPidKey, kind: ResidentInboxFetchKind) -> ResidentInboxFetchStep;
        fn acknowledge_current_inbox_fetch(kind: ResidentInboxFetchKind) -> bool;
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
    pub(super) visit_process: VisitProcess<C>,
    pub(super) visit_process_mut: VisitProcessMut<C>,
    pub(super) matches_current_process: fn(&C, &Process) -> bool,
    native_quiet_ready:
        fn(&C, &Process, &LocalPidKey, u64, usize, dreamvm_gc::ProcessHeapObservation) -> bool,
    identity_domain: IdentityDomain<C>,
    atom_table: AtomTable<C>,
    atom_table_handle: fn(&C) -> Arc<dreamvm_atom_table::AtomTable>,
    export_lookup: ExportLookupCallback<C>,
    trace_code_barrier: TraceCodeBarrierCallback<C>,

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
    ///
    /// Target visitors resolve explicit PID arguments and invoke their
    /// continuation once. A running owner supplies its original current
    /// process separately through [`CurrentResident`]. The lender predicate
    /// checks its identity against the active callback context at binding.
    #[doc(hidden)]
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        visit_process: VisitProcess<C>,
        visit_process_mut: VisitProcessMut<C>,
        matches_current_process: fn(&C, &Process) -> bool,
        native_quiet_ready: fn(
            &C,
            &Process,
            &LocalPidKey,
            u64,
            usize,
            dreamvm_gc::ProcessHeapObservation,
        ) -> bool,
        identity_domain: IdentityDomain<C>,
        atom_table: AtomTable<C>,
        atom_table_handle: fn(&C) -> Arc<dreamvm_atom_table::AtomTable>,
        export_lookup: ExportLookupCallback<C>,
        trace_code_barrier: TraceCodeBarrierCallback<C>,

        semantics: ResidentSemanticCallbacks<C>,
    ) -> Self {
        Self {
            visit_process,
            visit_process_mut,
            matches_current_process,
            native_quiet_ready,
            identity_domain,
            atom_table,
            atom_table_handle,
            export_lookup,
            trace_code_barrier,

            take_native_mailbox_message_owned: None,
            #[cfg(feature = "test-observability")]
            record_selective_receive_scan: |_, _| {},
            #[cfg(feature = "test-observability")]
            record_selective_receive_removal: |_| {},
            semantics,
        }
    }

    /// Install the sole selected current-resident native mailbox terminal.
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

/// Result of the original lexical OwnerLocal send transaction.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FittingOwnerLocalEffectResult {
    /// No publication occurred; preserve the original owning request.
    Miss,
    /// The original effect is committed and dispatch can continue.
    Published,
    /// Publication or containment requires the original slot terminal.
    PublishedStop,
}

/// Authored destination lent to the original slot's fitting send consumer.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum FittingOwnerLocalSendTarget<'a> {
    /// A direct process identity.
    Pid(&'a Pid),
    /// An alias whose conversion remains ordered with receiver signals.
    Alias(&'a DreamRef),
}

/// One stack-local result installer, called before a selected effect commits.
#[doc(hidden)]
pub type FittingProcessBifTerminal<'call> =
    dyn FnMut(&mut dreamvm_gc::ProcessTermScope<'_>, &SchedulerTermLease) -> bool + 'call;

/// Install a prevalidated timer result before wheel publication.
#[doc(hidden)]
pub type FittingTimerTerminal<'call> = dyn FnMut(ExecutionWord) + 'call;

/// Borrowed work for the original slot's owner-local effect consumer.
#[doc(hidden)]
pub enum FittingOwnerLocalEffect<'call> {
    /// Remove a validated tokenless receive and its exact local deadline.
    TimedReceiveRemoval {
        candidate: &'call crate::ResidentReceiveCandidate,
        result: &'call mut TokenlessReceiveRemoval,
    },
    /// Publish an ordinary PID or alias send.
    Send {
        target: FittingOwnerLocalSendTarget<'call>,
        message: ExecutionWord,
        priority: bool,
        /// Written only after the copy or shared self-send commits.
        copy_debit: &'call mut Option<u32>,
    },
    /// Settle a fitting local timer under the original wheel and heap owners.
    Timer {
        effect: &'call crate::SelectedProcessBifEffect,
        message: Option<ExecutionWord>,
        install: &'call mut FittingTimerTerminal<'call>,
    },
    /// Prepare a relationship, install its original result, then commit once.
    Relationship {
        effect: &'call crate::SelectedProcessBifEffect,
        install: &'call mut FittingProcessBifTerminal<'call>,
    },
}

/// The original selected-slot effect owner also knows whether its retained
/// HostOp head needs an ordinary boundary before native budget refill.
#[doc(hidden)]
pub trait FittingOwnerLocalEffects<C> {
    fn consume(
        &mut self,
        context: &mut C,
        current: &mut Process,
        source: &mut dreamvm_gc::ProcessTermScope<'_>,
        sender: &Pid,
        effect: FittingOwnerLocalEffect<'_>,
    ) -> FittingOwnerLocalEffectResult;

    fn native_quiet_has_pending(&self) -> bool;
}

pub(super) struct CallbackBackend<'context, 'callbacks, C> {
    pub(super) context: &'context mut C,
    pub(super) callbacks: &'callbacks ResidentCallbacks<C>,
    pub(super) fitting_effect: Option<&'context mut dyn FittingOwnerLocalEffects<C>>,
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
    pub(super) inner: CallbackBackend<'context, 'callbacks, C>,
}

impl<'context, 'callbacks, C> ResidentCallbackBackend<'context, 'callbacks, C> {
    /// Bind the original slot's send and relationship consumer beside its callbacks.
    #[doc(hidden)]
    pub fn with_fitting_effects(
        context: &'context mut C,
        callbacks: &'callbacks ResidentCallbacks<C>,
        consume: &'context mut dyn FittingOwnerLocalEffects<C>,
    ) -> Self {
        Self {
            inner: CallbackBackend {
                context,
                callbacks,
                fitting_effect: Some(consume),
            },
        }
    }

    /// Hold one context and its callback table for as long as the caller needs
    /// a facade over them.
    #[doc(hidden)]
    #[must_use]
    pub fn new(context: &'context mut C, callbacks: &'callbacks ResidentCallbacks<C>) -> Self {
        Self {
            inner: CallbackBackend {
                context,
                callbacks,
                fitting_effect: None,
            },
        }
    }
}

impl<C> ResidentBackend for CallbackBackend<'_, '_, C> {
    fn matches_current_process(&self, current: &Process) -> bool {
        (self.callbacks.matches_current_process)(self.context, current)
    }

    fn try_fitting_owner_local_effect(
        &mut self,
        current: &mut Process,
        source: &mut dreamvm_gc::ProcessTermScope<'_>,
        sender: &Pid,
        effect: FittingOwnerLocalEffect<'_>,
    ) -> FittingOwnerLocalEffectResult {
        match self.fitting_effect.as_deref_mut() {
            Some(consume) => consume.consume(self.context, current, source, sender, effect),
            None => FittingOwnerLocalEffectResult::Miss,
        }
    }

    fn visit_process(
        &self,
        current: Option<&Process>,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        (self.callbacks.visit_process)(self.context, current, pid, visit);
    }

    fn visit_process_mut(
        &mut self,
        current: Option<&mut Process>,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        (self.callbacks.visit_process_mut)(self.context, current, pid, visit);
    }

    fn native_quiet_ready(
        &self,
        current: &Process,
        key: &LocalPidKey,
        now_ms: u64,
        stack_words: usize,
        heap: dreamvm_gc::ProcessHeapObservation,
    ) -> bool {
        !self
            .fitting_effect
            .as_ref()
            .is_some_and(|effect| effect.native_quiet_has_pending())
            && (self.callbacks.native_quiet_ready)(
                self.context,
                current,
                key,
                now_ms,
                stack_words,
                heap,
            )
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

    fn trace_code_barrier(&self) -> Option<TraceCodeBarrier> {
        (self.callbacks.trace_code_barrier)(self.context)
    }

    fn take_native_mailbox_message_owned(
        &mut self,
        current: &mut Process,
        pid: &Pid,
        heap: ResidentNativeMailboxTermScope<'_, '_>,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>>
    {
        if retirement.is_some() {
            return ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Err(ResidentNativeMailboxTakeFailure::Pending),
            };
        }
        let Some(take) = self.callbacks.take_native_mailbox_message_owned else {
            return ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Ok(None),
            };
        };
        take(self.context, current, pid, heap, retirement)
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

pub(super) fn visit_process_owned<R>(
    backend: &dyn ResidentBackend,
    current: Option<&Process>,
    pid: &Pid,
    read: impl for<'resident> FnOnce(Option<&'resident Process>) -> R,
) -> R {
    let mut read = Some(read);
    let mut output = None;
    backend.visit_process(current, pid, &mut |process| {
        output = Some(read
            .take()
            .expect("a resident backend must invoke its visitor once")(
            process
        ));
    });
    output.expect("a resident backend must invoke its visitor once")
}

pub(super) fn visit_process_mut_owned<R>(
    backend: &mut dyn ResidentBackend,
    current: Option<&mut Process>,
    pid: &Pid,
    write: impl for<'resident> FnOnce(Option<&'resident mut Process>) -> R,
) -> R {
    let mut write = Some(write);
    let mut output = None;
    backend.visit_process_mut(current, pid, &mut |process| {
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
        _current: Option<&Process>,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        visit(ProcessTable::get(self, pid));
    }

    fn visit_process_mut(
        &mut self,
        _current: Option<&mut Process>,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        visit(ProcessTable::get_mut(self, pid));
    }

    fn identity_domain(&self) -> &VmIdentityDomain {
        crate::ProcessState::identity_domain(self)
    }

    fn atom_table(&self) -> &dreamvm_atom_table::AtomTable {
        crate::ProcessState::atom_table(self)
    }

    fn atom_table_handle(&self) -> Arc<dreamvm_atom_table::AtomTable> {
        crate::ProcessState::arc_atom_table(self)
    }

    fn export_lookup(&self) -> Option<&Arc<dyn ExportLookup>> {
        crate::ProcessState::export_lookup(self)
    }

    fn trace_code_barrier(&self) -> Option<TraceCodeBarrier> {
        crate::ProcessState::trace_code_barrier(self)
    }

    #[cfg(feature = "test-observability")]
    fn record_selective_receive_scan(&mut self, found: bool) {
        crate::ProcessState::record_selective_receive_scan(self, found);
    }

    #[cfg(feature = "test-observability")]
    fn record_selective_receive_removal(&mut self) {
        crate::ProcessState::record_selective_receive_removal(self);
    }
}

impl ResidentSemanticBackend for ProcessTable {
    fn with_term_domain_lease(
        &mut self,
        visit: &mut dyn for<'lease> FnMut(&'lease SchedulerTermLease),
    ) {
        visit(self.term_domain_lease());
    }

    fn is_alive(&self, _current: Option<&Process>, pid: &Pid) -> bool {
        ProcessTable::is_alive(self, pid)
    }

    fn is_alive_observed(&self, _current: Option<&Process>, pid: &Pid) -> bool {
        ProcessTable::is_alive_observed(self, pid)
    }

    fn registered_name(&self, pid: &Pid) -> Option<erly_symbols::Atom> {
        crate::ProcessState::registered_name(self, pid)
    }

    fn whereis_name(&self, name: &AtomIndex) -> Option<RegName> {
        crate::ProcessState::whereis_name(self, name)
    }

    fn name_of_pid(&self, pid: &Pid) -> Option<AtomIndex> {
        crate::ProcessState::name_of_pid(self, pid)
    }

    fn registered_names(&self) -> Vec<AtomIndex> {
        crate::ProcessState::registered_names(self)
    }

    fn selected_registered_atoms(
        &self,
    ) -> Result<Vec<erly_symbols::Atom>, SelectedNameRegistryRejection> {
        self.name_registry_handle()
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .selected_atoms()
    }

    fn resolve_alias(&self, alias: &DreamRef) -> Option<Pid> {
        crate::ProcessState::resolve_alias(self, alias)
    }

    fn is_priority_alias(&self, alias: &DreamRef) -> bool {
        // Naming `ProcessTable` here would resolve to THIS method: the inherent
        // duplicate is gone, so the qualified path finds the trait impl and
        // recurses forever. The state half owns the single body.
        crate::ProcessState::is_priority_alias(self, alias)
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
        crate::ProcessState::inbox_directory_installed(self)
    }

    fn resident_pids(&self, _current: Option<&Process>) -> Vec<Pid> {
        ProcessTable::iter_pids(self).collect()
    }

    fn resident_count(&self, _current: Option<&Process>) -> usize {
        ProcessTable::len(self)
    }

    fn process_limit(&self) -> u32 {
        crate::ProcessState::max_processes(self)
    }

    fn process_snapshots(&self, _current: Option<&Process>) -> Vec<crate::ProcessSnapshot> {
        ProcessTable::process_snapshot(self)
    }

    fn process_summary(
        &self,
        _current: Option<&Process>,
        pid: &Pid,
    ) -> Option<dreamvm_bif_traits::ProcessSummary> {
        ProcessTable::process_summary(self, pid)
    }

    fn memory_stats(&self, _current: Option<&Process>) -> dreamvm_bif_traits::MemoryStats {
        ProcessTable::memory_stats(self)
    }

    fn live_set_handle(&self) -> crate::SharedLiveSet {
        crate::ProcessState::live_set_handle(self)
    }

    fn spawn_defaults(&self) -> crate::SpawnDefaults {
        crate::ProcessState::spawn_defaults(self).get()
    }

    fn process_heap_observation(
        &self,
        _current: Option<&Process>,
        pid: &Pid,
    ) -> Option<ProcessHeapObservation> {
        ProcessTable::process_heap_observation(self, pid)
    }

    fn set_default_fullsweep_after(&self, value: u32) -> u32 {
        crate::ProcessState::spawn_defaults(self)
            .with_mut(|defaults| std::mem::replace(&mut defaults.fullsweep_after, value))
    }

    fn set_default_min_heap_size(&self, value: usize) -> usize {
        crate::ProcessState::spawn_defaults(self)
            .with_mut(|defaults| std::mem::replace(&mut defaults.min_heap_size, value))
    }

    fn set_default_min_bin_vheap_size(&self, value: usize) -> usize {
        let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, 0);
        crate::ProcessState::spawn_defaults(self)
            .with_mut(|defaults| std::mem::replace(&mut defaults.min_bin_vheap_size, rounded))
    }

    fn set_default_backtrace_depth(&self, value: usize) -> usize {
        crate::ProcessState::spawn_defaults(self)
            .with_mut(|defaults| std::mem::replace(&mut defaults.backtrace_depth, value))
    }

    fn set_default_max_heap(
        &self,
        size: usize,
        kill: bool,
        error_logger: bool,
        include_shared_binaries: bool,
    ) -> (usize, bool, bool, bool) {
        crate::ProcessState::spawn_defaults(self).with_mut(|defaults| {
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

    fn target_is_home_local(&self, _current: Option<&Process>, target: &Pid) -> bool {
        ProcessTable::home_is_local(self, target)
    }

    fn timer_is_sibling_owned(&self, arming_home: usize) -> bool {
        crate::ProcessState::cross_sched_home(self).is_some_and(|current| current != arming_home)
    }

    fn has_due_timer(&self) -> bool {
        crate::ProcessState::has_due_timer(self)
    }

    fn has_pending_trap_candidates(&self, _current: Option<&Process>) -> bool {
        ProcessTable::has_pending_trap_candidates(self)
    }

    fn register_name(
        &mut self,
        _current: Option<&mut Process>,
        name: AtomIndex,
        pid: Pid,
    ) -> Result<(), NameRegError> {
        ProcessTable::register_name(self, name, pid)
    }

    fn set_process_fullsweep_after(
        &mut self,
        _current: Option<&mut Process>,
        pid: &Pid,
        value: u32,
    ) -> Option<u32> {
        ProcessTable::set_process_fullsweep_after(self, pid, value)
    }

    fn set_process_min_bin_vheap_size(
        &mut self,
        _current: Option<&mut Process>,
        pid: &Pid,
        value: usize,
        vm_floor: usize,
    ) -> Option<usize> {
        ProcessTable::set_process_min_bin_vheap_size(self, pid, value, vm_floor)
    }

    fn register_port(&mut self, name: AtomIndex, port: DreamPort) -> Result<(), NameRegError> {
        crate::ProcessState::register_port(self, name, port)
    }

    fn unregister_name(&mut self, name: &AtomIndex) -> bool {
        crate::ProcessState::unregister_name(self, name)
    }

    fn insert_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        crate::ProcessState::insert_alias(self, alias, owner)
    }

    fn insert_priority_alias(&mut self, alias: DreamRef, owner: Pid) -> bool {
        crate::ProcessState::insert_priority_alias(self, alias, owner)
    }

    fn remove_alias(&mut self, alias: &DreamRef) -> Option<Pid> {
        crate::ProcessState::remove_alias(self, alias)
    }

    fn publish_runtime_mailbox(
        &mut self,
        _current: Option<&mut Process>,
        pid: &Pid,
        reservation: FreshPidReservation,
    ) -> bool {
        if ProcessTable::owns(self, pid) {
            drop(reservation);
            return false;
        }
        let defaults = crate::ProcessState::spawn_defaults(self).get();

        let process = Process::new_with_defaults_in_term_domain(
            ProcessTable::identity_domain(self).clone(),
            pid.clone(),
            SpawnOpts::default(),
            &defaults,
            self.term_domain_lease(),
        );

        let Ok(process) = process else {
            drop(reservation);
            return false;
        };
        ProcessTable::install_reserved_process(self, process, reservation);
        true
    }

    fn link(&mut self, _current: Option<&mut Process>, left: &Pid, right: &Pid) -> bool {
        ProcessTable::link(self, left, right)
    }

    fn unlink(&mut self, _current: Option<&mut Process>, left: &Pid, right: &Pid) -> bool {
        ProcessTable::unlink(self, left, right)
    }

    fn mark_link_priority(&mut self, _current: Option<&mut Process>, linker: &Pid, peer: &Pid) {
        ProcessTable::mark_link_priority(self, linker, peer);
    }

    fn monitor(
        &mut self,
        _current: Option<&mut Process>,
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

    fn mark_monitor_priority(
        &mut self,
        _current: Option<&mut Process>,
        observer: &Pid,
        monitor_ref: &DreamRef,
    ) {
        ProcessTable::mark_monitor_priority(self, observer, monitor_ref);
    }

    fn record_dist_spawn_reply_state(
        &mut self,
        _current: Option<&mut Process>,
        requester: &Pid,
        request_ref: DreamRef,
        state: DistSpawnReplyState,
    ) -> bool {
        ProcessTable::record_dist_spawn_reply_state(self, requester, request_ref, state)
    }

    fn take_dist_spawn_reply_state(
        &mut self,
        _current: Option<&mut Process>,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Option<DistSpawnReplyState> {
        ProcessTable::take_dist_spawn_reply_state(self, requester, request_ref)
    }

    fn queue_dist_spawn_request(&mut self, request: PendingDistSpawnRequest) {
        crate::ProcessState::queue_dist_spawn_request(self, request);
    }

    fn admit_next_selected_introspect(
        &mut self,
        _current: Option<&mut Process>,
        pid: &Pid,
    ) -> SelectedSignalAdmission {
        ProcessTable::admit_next_selected_introspect(self, pid)
    }

    fn publish_pending_trap(&mut self, _current: Option<&mut Process>, pid: &Pid) -> bool {
        if ProcessTable::get(self, pid).is_none() {
            return false;
        }
        ProcessTable::publish_pending_trap(self, pid);
        true
    }

    fn publish_process_liveness_reply(
        &mut self,
        _current: Option<&mut Process>,
        mut reply: crate::PreparedResidentSignalDelivery,
        alive: bool,
    ) -> std::thread::Result<bool> {
        if alive {
            reply.mark_process_liveness_alive();
        }
        crate::commit_prepared_resident_signal_delivery(self, reply)
    }

    fn publish_group_leader_reply(
        &mut self,
        _current: Option<&mut Process>,
        mut reply: crate::PreparedResidentSignalDelivery,
        changed: bool,
    ) -> std::thread::Result<bool> {
        if changed {
            reply.select_suspension_tag_status(erly_symbols::Atom::known("true"));
        }
        crate::commit_prepared_resident_signal_delivery(self, reply)
    }

    fn publish_native_info_reply(
        &mut self,
        _current: Option<&mut Process>,
        mut reply: crate::PreparedResidentSignalDelivery,
        snapshot: Option<NativeResidentSnapshot>,
    ) -> std::thread::Result<bool> {
        reply.select_native_info_snapshot(snapshot);
        crate::commit_prepared_resident_signal_delivery(self, reply)
    }

    fn publish_selected_trace_change(
        &mut self,
        _current: Option<&mut Process>,
        target: &Pid,
        request: &mut Option<crate::SelectedTraceChangeRequest>,
    ) -> Result<std::thread::Result<bool>, dreamvm_error::SelectedTraceChangeOutcome> {
        use dreamvm_error::SelectedTraceChangeOutcome as Outcome;
        let route = self
            .prepare_resident_delivery_route(target)
            .map_err(|_| Outcome::Allocation)?
            .ok_or(Outcome::TargetGone)?;
        let source = request
            .take()
            .expect("one trace admission retains its transfer source");
        let delivery = match route.prepare_selected_trace_change(source) {
            Ok(delivery) => delivery,
            Err(source) => {
                *request = Some(source);
                return Err(Outcome::Allocation);
            }
        };
        Ok(crate::commit_prepared_resident_signal_delivery(
            self, delivery,
        ))
    }

    fn request_internal_system_code_check(
        &mut self,
        _current: Option<&mut Process>,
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

    fn publish_hard_purge_kills(
        &mut self,
        _current: Option<&mut Process>,
        residents: &[Pid],
    ) -> Result<bool, ()> {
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

    fn subscribe_signal(&mut self, pid: Pid, signal: &str) {
        crate::ProcessState::subscribe_signal(self, pid, signal);
    }

    fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        crate::ProcessState::access_native_timer(self, timer_ref, cancel)
    }

    fn cancel_receive_timer_ref(&mut self, _current: Option<&mut Process>, timer_ref: &DreamRef) {
        crate::ProcessState::cancel_receive_timer_ref(self, timer_ref);
    }

    fn has_pending_resident_actions(&self, _current: Option<&Process>) -> bool {
        false
    }

    fn slot_entry_prefix_needs_service(&self, _current: Option<&Process>) -> bool {
        false
    }

    fn arm_pending_self_signal_drain(&mut self, _current: Option<&mut Process>) {}

    fn begin_current_private_signal_drain(
        &mut self,
        _current: Option<&mut Process>,
        key: &LocalPidKey,
        pending: bool,
    ) -> bool {
        assert!(
            self.get_by_local_key(key).is_some(),
            "private signal service names the exact resident"
        );
        pending
    }

    fn begin_current_inbox_fetch(
        &mut self,
        _current: Option<&mut Process>,
        key: &LocalPidKey,
        kind: ResidentInboxFetchKind,
    ) -> ResidentInboxFetchStep {
        let Some(process) = self.get_mut_by_local_key(key) else {
            return ResidentInboxFetchStep::Service { charge: false };
        };
        // The constructed table backend completes synchronous resident work;
        // its caller must first service any actual accepted Arrival source.
        if process.has_staged_arrival() {
            return ResidentInboxFetchStep::Service { charge: false };
        }
        let bypass = process.inbox.begin_normalized_receive_fetch()
            && process.flags.effective_trace_flags() & dreamvm_trace::flags::TRACE_RECEIVE == 0;
        process.inbox.finish_normalized_receive_fetch(bypass);
        ResidentInboxFetchStep::Complete {
            charge: kind == ResidentInboxFetchKind::Receive,
        }
    }

    fn acknowledge_current_inbox_fetch(
        &mut self,
        _current: Option<&mut Process>,
        _kind: ResidentInboxFetchKind,
    ) -> bool {
        false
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
            crate::ProcessState::timers_mut(self).cancel(timer_ref, now)
        } else {
            crate::ProcessState::timers_mut(self).read(timer_ref, now)
        }
    }
}

/// Exact process lent by the owner of the current scheduler call.
pub struct CurrentResident<'a> {
    pub(super) pid: &'a Pid,
    pub(super) key: &'a LocalPidKey,
    pub(super) process: &'a mut Process,
    pub(super) _thread_bound: PhantomData<Rc<()>>,
}
