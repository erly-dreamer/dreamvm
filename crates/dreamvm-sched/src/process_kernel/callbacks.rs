//! The resident callback seam: ResidentAccess and ResidentCallbackContext.

use crate::process_kernel::*;
use crate::resident_store::ActiveBeamResidentMetadata;
#[cfg(feature = "beam")]
use crate::resident_store::ActiveBeamResidentReadScope;

/// Stack-only L7 callback context for one exact resident lease.
///
/// Production run slices construct this from the exact withdrawn resident;
/// boundary work constructs it from the same store with no current lease.
///
/// The two halves are disjoint fields, so the borrow checker alone separates
/// the resident-independent state from the resident owner. ResidentOps holds
/// the original current process separately from the metadata. Shared callbacks
/// borrow it for an observation; mutable callbacks rejoin it to the metadata
/// for an operation that needs the Store. Borrows end before lease settlement,
/// including during unwinding.
/// Higher-ranked visitors keep every resident reference inside its call.
/// The resident half of one callback context.
///
/// A scheduler reaches its residents in exactly two situations, and the
/// difference is structural rather than incidental. Inside a run slice one
/// resident is leased out of the arena, so it is reached through the lease and
/// every other resident by withdrawal beneath it. At a slot boundary -- drain,
/// routing, introspection, shutdown -- no resident is leased at all, so every
/// resident is reached directly through the store.
///
/// Both situations have to answer the same 99 semantic callbacks: the
/// production scheduler binds `ResidentOps` with a current resident once per
/// slot and without one at its boundary sites. Keeping one enum
/// rather than two contexts is what stops those callbacks from being derived
/// twice, which is the failure the backend differential exists to catch.
///
/// Self-directed state -- the custom monitor tags and the three one-shot self
/// requests -- lives in the current resident's body and is therefore reachable
/// only from the leased arm. Those operations originate in a BIF body, so an
/// unleased context reaching one is a scheduler bug, not a runtime condition.
pub(crate) enum ResidentAccess<'store> {
    /// One resident is leased for its run slice.
    Current(ActiveBeamResidentScope<'store>),
    /// The active lease metadata while ResidentOps owns the current process.
    CurrentMetadata {
        metadata: ActiveBeamResidentMetadata<'store>,
    },
    /// No resident is leased; the store is reached directly.
    Unleased(&'store mut ResidentStore),
}

impl ResidentAccess<'_> {
    #[cfg(feature = "beam")]
    pub(crate) fn with_current_read<R>(
        &self,
        read: impl FnOnce(ActiveBeamResidentReadScope<'_>) -> R,
    ) -> Option<R> {
        match self {
            Self::Current(scope) => Some(read(scope.read())),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => None,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_current_mut<R>(
        &mut self,
        run: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        match self {
            Self::Current(scope) => Some(run(scope.process_mut())),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => None,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_current_scope<R>(
        &mut self,
        run: impl FnOnce(&mut ActiveBeamResidentScope<'_>) -> R,
    ) -> Option<R> {
        match self {
            Self::Current(scope) => Some(run(scope)),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => None,
        }
    }

    /// The exact current resident, when one is leased.
    #[cfg(feature = "beam")]
    pub(crate) fn current_process(&self) -> Option<&dreamvm_process::Process> {
        match self {
            Self::Current(lease) => Some(lease.process()),
            Self::CurrentMetadata { .. } => {
                unreachable!("a split callback must use a scoped process read")
            }
            Self::Unleased(_) => None,
        }
    }

    fn is_current_pid(&self, _pid: &DreamPid) -> bool {
        match self {
            Self::Current(lease) => lease.is_current_pid(_pid),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => false,
        }
    }

    fn visit_any_process(
        &self,
        pid: &DreamPid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident dreamvm_process::Process>),
    ) {
        match self {
            Self::Current(lease) => lease.visit_any_process(pid, visit),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.visit_any_process(pid, visit),
        }
    }

    fn visit_any_process_mut(
        &mut self,
        pid: &DreamPid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut dreamvm_process::Process>),
    ) {
        match self {
            Self::Current(lease) => lease.visit_any_process_mut(pid, visit),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.visit_any_process_mut(pid, visit),
        }
    }

    /// Mutate one noncurrent resident and name its exact membership.
    ///
    /// `current` is the leased resident's own process when one is leased. A
    /// caller only reads it on a branch it already established is current, so
    /// the unleased arm passing `None` cannot silently change an answer.
    fn with_noncurrent_process_mut<R>(
        &mut self,
        pid: &DreamPid,
        visit: impl FnOnce(
            Option<&mut dreamvm_process::Process>,
            &mut dreamvm_process::Process,
        ) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        match self {
            Self::Current(lease) => {
                lease.with_peer_process_mut(pid, |current, peer| visit(Some(current), peer))
            }
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store
                .with_resident_body_disposed(pid, |resident| visit(None, &mut resident.process)),
        }
    }

    /// Mutate one noncurrent resident body and name its exact membership.
    #[cfg(feature = "beam")]
    pub(crate) fn with_stopped_peer_terms<R>(
        &mut self,
        pid: &DreamPid,
        visit: impl for<'heap> FnOnce(
            &mut dreamvm_process::Process,
            dreamvm_gc::ProcessTermScope<'heap>,
            Option<usize>,
            bool,
        ) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        match self {
            Self::Current(lease) => lease.with_stopped_peer_terms(pid, visit),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => Ok(None),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_stopped_send_peer_terms<R>(
        &mut self,
        pid: &DreamPid,
        action: PreparedPendingResident,
        publish_charge: impl FnOnce(u32),
        visit: impl for<'heap> FnOnce(
            &mut dreamvm_process::Process,
            dreamvm_gc::ProcessTermScope<'heap>,
            Option<usize>,
            bool,
        ) -> (R, bool),
    ) -> Result<Option<(R, bool)>, ResidentSeatError> {
        match self {
            Self::Current(lease) => {
                lease.with_stopped_send_peer_terms(pid, action, publish_charge, visit)
            }
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => Ok(None),
        }
    }

    fn with_noncurrent_body_mut<R>(
        &mut self,
        pid: &DreamPid,
        visit: impl FnOnce(
            Option<CurrentResidentProjection<'_>>,
            &mut ResidentBody,
        ) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        match self {
            Self::Current(lease) => {
                lease.with_peer_body_mut(pid, |current, peer| visit(Some(current), peer))
            }
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => {
                store.with_resident_body_disposed(pid, |resident| visit(None, resident))
            }
        }
    }

    /// Mutate two noncurrent resident bodies as one unwind-safe operation.
    fn with_two_noncurrent_bodies_mut<R>(
        &mut self,
        first: &DreamPid,
        second: &DreamPid,
        visit: impl FnOnce(
            Option<CurrentResidentProjection<'_>>,
            &mut ResidentBody,
            &mut ResidentBody,
        ) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        match self {
            Self::Current(lease) => {
                lease.with_two_peer_bodies_mut(first, second, |current, first, second| {
                    visit(Some(current), first, second)
                })
            }
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => {
                store.with_two_resident_bodies_mut(first, second, |a, b| visit(None, a, b))
            }
        }
    }

    fn has_pending(&self, kind: crate::resident_store::PendingResidentKind) -> bool {
        match self {
            Self::Current(lease) => lease.has_pending(kind),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.has_pending(kind),
        }
    }

    /// Seat one already reserved runtime mailbox under this owner.
    ///
    /// The nonresident file-device bridge is the only caller, and it drives no
    /// slice, so it always reaches this through the unleased arm. A resident
    /// running its own slice does not mint device mailboxes.
    fn publish_runtime_mailbox(
        &mut self,
        state: &mut ProcessState,
        pid: &DreamPid,
        reservation: dreamvm_process::FreshPidReservation,
    ) -> bool {
        match self {
            Self::Current(_) | Self::CurrentMetadata { .. } => {
                drop(reservation);
                Self::no_unleased_owner("seating a runtime mailbox")
            }
            Self::Unleased(store) => store.publish_runtime_mailbox(state, pid, reservation),
        }
    }

    fn resident_pids(&self) -> Vec<DreamPid> {
        match self {
            Self::Current(lease) => lease.resident_pids(),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.resident_pid_list(),
        }
    }

    fn resident_count(&self) -> usize {
        match self {
            Self::Current(lease) => lease.resident_count(),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.resident_count(),
        }
    }

    pub(crate) fn visit_residents_with_heap_observation(
        &self,
        visit: impl for<'resident> FnMut(
            &'resident dreamvm_process::Process,
            Option<dreamvm_process::ProcessHeapObservation>,
        ),
    ) {
        match self {
            Self::Current(lease) => lease.visit_residents_with_heap_observation(visit),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.visit_residents_with_heap_observation(visit),
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original reserved reconcile route without allocating another owner"
    )]
    fn prepare_postlease_reconcile(
        &mut self,
        request: dreamvm_process::PreparedResidentPostleaseReconcile,
    ) -> Result<
        crate::resident_store::PreparedResidentReconcile,
        dreamvm_process::PreparedResidentPostleaseReconcile,
    > {
        match self {
            Self::Current(lease) => lease.prepare_postlease_reconcile(request),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.prepare_postlease_reconcile(request),
        }
    }

    fn queue_fiber_apply_cancel(&mut self, runner: DreamPid) {
        match self {
            Self::Current(lease) => lease.queue_fiber_apply_cancel(runner),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.queue_fiber_apply_cancel(runner),
        }
    }

    fn commit_prepared_fiber_apply_cancels(
        &mut self,
        runners: dreamvm_resources::PreparedOwnedBatch<DreamPid>,
    ) {
        match self {
            Self::Current(lease) => lease.commit_prepared_fiber_apply_cancels(runners),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.commit_prepared_fiber_apply_cancels(runners),
        }
    }

    pub(crate) fn prepare_pending_pid(
        &mut self,
        pid: &DreamPid,
        kind: crate::resident_store::PendingResidentKind,
    ) -> Result<PreparedPendingResident, ResidentSeatError> {
        match self {
            Self::Current(lease) => lease.prepare_pending_pid(pid, kind),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.prepare_pending_pid(pid, kind),
        }
    }

    pub(crate) fn commit_pending(&mut self, prepared: PreparedPendingResident) {
        match self {
            Self::Current(lease) => lease.commit_pending(prepared),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.commit_prepared_pending(prepared),
        }
    }

    fn pending_pids(&mut self, kind: crate::resident_store::PendingResidentKind) -> Vec<DreamPid> {
        match self {
            Self::Current(lease) => lease.pending_pids(kind),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(store) => store.pending_pids(kind),
        }
    }

    /// Self-directed state lives in the current resident's body.
    ///
    /// Custom monitor tags and the three one-shot self requests are produced
    /// by a BIF running in the resident that owns them, so an unleased
    /// boundary context reaching one means the operation lost its owner on the
    /// way in. That is a scheduler bug, not a runtime condition.
    fn no_leased_owner(operation: &'static str) -> ! {
        panic!("{operation} is self-directed and needs the leased resident that owns it")
    }

    /// Nonresident boundary work has no resident to run under.
    ///
    /// The file-device bridge owns no process and drives no slice, so reaching
    /// one of its operations from a leased owner means the operation acquired
    /// a resident on the way in. That is a scheduler bug, not a runtime
    /// condition.
    fn no_unleased_owner(operation: &'static str) -> ! {
        panic!("{operation} is nonresident boundary work and cannot run under a leased resident")
    }

    pub(crate) fn request_self_signal_drain(&mut self) {
        match self {
            Self::Current(lease) => lease.request_self_signal_drain(),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => Self::no_leased_owner("a self signal drain"),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_required_inbox_prefix(&self) -> bool {
        match self {
            Self::Current(lease) => lease.has_required_inbox_prefix(),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => Self::no_leased_owner("a self signal drain"),
        }
    }

    fn required_inbox_prefix_needs_service(&self) -> bool {
        match self {
            Self::Current(lease) => lease.required_inbox_prefix_needs_service(),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => false,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn required_inbox_prefix_ready(&self) -> bool {
        match self {
            Self::Current(lease) => lease.required_inbox_prefix_ready(),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => false,
        }
    }

    fn begin_current_private_signal_drain(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        pending: bool,
    ) -> bool {
        #[cfg(feature = "beam")]
        if let Self::Current(lease) = self {
            return lease.begin_current_private_signal_drain(key, pending);
        }
        let _ = (key, pending);
        Self::no_leased_owner("private receive signal service")
    }

    fn begin_current_inbox_fetch(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        kind: dreamvm_process::ResidentInboxFetchKind,
    ) -> dreamvm_process::ResidentInboxFetchStep {
        #[cfg(feature = "beam")]
        if let Self::Current(lease) = self {
            return lease.begin_current_inbox_fetch(key, kind);
        }
        let _ = (key, kind);
        Self::no_leased_owner("an instruction inbox fetch")
    }

    pub(crate) fn acknowledge_current_inbox_fetch(
        &mut self,
        kind: dreamvm_process::ResidentInboxFetchKind,
    ) -> bool {
        #[cfg(feature = "beam")]
        if let Self::Current(lease) = self {
            return lease.acknowledge_current_inbox_fetch(kind);
        }
        let _ = kind;
        false
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_self_snapshot(&mut self) -> bool {
        match self {
            Self::Current(lease) => lease.prepare_self_snapshot(),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => Self::no_leased_owner("an original self snapshot"),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn begin_inbox_fetch(
        &mut self,
        kind: dreamvm_process::ResidentInboxFetchKind,
    ) -> dreamvm_process::ResidentInboxFetchStep {
        match self {
            Self::Current(lease) => lease.begin_inbox_fetch(kind),
            Self::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            Self::Unleased(_) => Self::no_leased_owner("an instruction inbox fetch"),
        }
    }
}

pub(crate) struct ResidentCallbackContext<'context, 'store> {
    pub(crate) state: &'context mut ProcessState,
    pub(crate) residents: ResidentAccess<'store>,
    pub(crate) current_disposition: &'context Cell<CurrentLeaseDisposition>,
    /// The actual removed timer FIFO head during a selected BEAM slice.
    /// Boundary contexts cannot admit a private native continuation.
    #[cfg_attr(not(feature = "beam"), allow(dead_code))]
    pub(crate) pending_selected_timer_delivery:
        Option<&'context Option<PendingSelectedTimerDelivery>>,
}

impl ResidentCallbackContext<'_, '_> {
    /// Rejoin the split lease only for an operation that needs the Store.
    pub(crate) fn with_explicit_current<R>(
        &mut self,
        current: Option<&mut dreamvm_process::Process>,
        run: impl for<'context, 'store> FnOnce(&mut ResidentCallbackContext<'context, 'store>) -> R,
    ) -> R {
        match &mut self.residents {
            ResidentAccess::CurrentMetadata { metadata } => {
                let process =
                    current.expect("a split resident operation needs its current process");
                let mut context = ResidentCallbackContext {
                    state: self.state,
                    residents: ResidentAccess::Current(metadata.rejoin(process)),
                    current_disposition: self.current_disposition,
                    pending_selected_timer_delivery: self.pending_selected_timer_delivery,
                };
                run(&mut context)
            }
            ResidentAccess::Current(_) | ResidentAccess::Unleased(_) => {
                assert!(
                    current.is_none(),
                    "an unsplit resident operation has no explicit current process"
                );
                run(self)
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn split_current(
        &mut self,
    ) -> (
        &mut ProcessState,
        &mut dreamvm_process::Process,
        ActiveBeamResidentMetadata<'_>,
        &Cell<CurrentLeaseDisposition>,
        Option<&Option<PendingSelectedTimerDelivery>>,
    ) {
        let ResidentAccess::Current(scope) = &mut self.residents else {
            panic!("a current lender requires an active resident lease");
        };
        let (process, metadata) = scope.split_borrow();
        (
            self.state,
            process,
            metadata,
            self.current_disposition,
            self.pending_selected_timer_delivery,
        )
    }

    /// Admit the existing General Service for this exact resident.
    pub(crate) fn prepare_general_service(
        &mut self,
        target: &DreamPid,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        match &mut self.residents {
            ResidentAccess::Current(resident) => resident.prepare_general_service(target),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            ResidentAccess::Unleased(store) => store.nominate_pending_service(target, 0, 0),
        }
    }

    pub(crate) const CALLBACKS: ResidentCallbacks<Self> = Self::callbacks();

    /// Pure selected-slot readiness check while the original native heap loan
    /// remains live. This reads Store and process metadata only; heap occupancy
    /// is supplied as scalars from that loan. Other callback contexts lack the
    /// actual removed timer head and cannot admit a private continuation.
    #[cfg(feature = "beam")]
    fn native_quiet_ready(
        &self,
        current: &dreamvm_process::Process,
        key: &LocalPidKey,
        now_ms: u64,
        stack_words: usize,
        heap: dreamvm_gc::ProcessHeapObservation,
    ) -> bool {
        let Some(pending_delivery) = self.pending_selected_timer_delivery else {
            return false;
        };
        if pending_delivery.is_some()
            || self
                .state
                .timers()
                .peek_earliest_deadline()
                .is_some_and(|deadline| deadline <= now_ms)
        {
            return false;
        }
        let ResidentAccess::CurrentMetadata { metadata } = &self.residents else {
            unreachable!("native readiness needs the split current resident");
        };
        let lease = metadata.read(current);
        if !lease.native_quiet_ready(key) {
            return false;
        }
        let process = lease.process();
        if process
            .rare_opt()
            .is_some_and(|rare| rare.pending_local_monitor.is_some())
        {
            return false;
        }
        if process.flags.effective_trace_flags() != 0 {
            return false;
        }
        let fragments = process.inbox.received_fragment_words();
        let geometry = dreamvm_gc::OtpHeapGeometry::new(
            heap.young_limit,
            heap.max_heap_old_limit,
            heap.young_contiguous_len,
            stack_words,
            heap.old_len,
            fragments,
        );
        !heap.cold_allocation_pressure
            && heap.bin_vheap <= heap.bin_vheap_size
            && !geometry.should_collect_minor(0)
            && fragments <= heap.young_limit.saturating_sub(geometry.young_occupancy())
            && !process.flags.max_heap_size.is_some_and(|limit| {
                geometry.exceeds_max_heap(limit)
                    || geometry
                        .young_occupancy()
                        .saturating_add(geometry.old_used)
                        .saturating_add(geometry.fragment_words)
                        > limit
            })
    }

    fn with_term_domain_lease(
        &mut self,
        visit: &mut dyn for<'lease> FnMut(&'lease dreamvm_term::SchedulerTermLease),
    ) {
        visit(self.state.term_domain_lease());
    }

    #[cfg(feature = "beam")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn admit_selected_dist_spawn_child(
        &mut self,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
        peer_node: erly_symbols::NodeName,
        remote_parent: DreamPid,
        group_leader: DreamPid,
        request_ref: DreamRef,
        link: bool,
        monitor: bool,
        reply: dreamvm_process::SelectedDistSpawnReplyAdmission,
        trace: Option<(&SelectedInboundDistSpawnTraceRoles, &OwnedTerm)>,
        vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    ) -> Result<DreamPid, crate::resident_store::SelectedDistSpawnAdmissionFailure> {
        let (child, trace_events) = match &mut self.residents {
            ResidentAccess::Current(lease) => lease.admit_selected_dist_spawn_child(
                self.state,
                opts,
                intent,
                peer_node,
                remote_parent,
                group_leader,
                request_ref,
                link,
                monitor,
                reply,
                trace,
                vm,
            ),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            ResidentAccess::Unleased(store) => store.admit_selected_dist_spawn_child(
                self.state,
                opts,
                intent,
                peer_node,
                remote_parent,
                group_leader,
                request_ref,
                link,
                monitor,
                reply,
                trace,
                vm,
            ),
        }?;
        if let Some(events) = trace_events
            && let Err(incident) = publish_selected_relationship_trace(self, None, events)
        {
            crate::host_attachment::retire_panic_contained(incident);
            return Err(crate::resident_store::SelectedDistSpawnAdmissionFailure::Fatal);
        }
        Ok(child)
    }

    /// Assemble the resident callbacks this context answers `ResidentOps` with.
    ///
    /// The selective-receive observation callbacks are installed in a separate
    /// step because `dreamvm-process` can carry `test-observability` through a
    /// sibling dependency while this crate does not. Supplying them through
    /// the constructor would make its arity depend on which of the two is
    /// enabled, and a build that skews them would not compile.
    const fn callbacks() -> ResidentCallbacks<Self> {
        #[allow(unused_mut)]
        let mut callbacks = ResidentCallbacks::new(
            Self::visit_process,
            |context, current, pid, visit| {
                context
                    .with_explicit_current(current, |context| context.visit_process_mut(pid, visit))
            },
            |context, current| match &context.residents {
                ResidentAccess::CurrentMetadata { metadata } => metadata.matches_process(current),
                ResidentAccess::Current(_) | ResidentAccess::Unleased(_) => false,
            },
            #[cfg(feature = "beam")]
            Self::native_quiet_ready,
            #[cfg(not(feature = "beam"))]
            |_, _, _, _, _, _| false,
            |context| context.state.identity_domain(),
            |context| context.state.atom_table(),
            |context| context.state.arc_atom_table(),
            |context| context.state.export_lookup(),
            |context| context.state.trace_code_barrier(),
            ResidentSemanticCallbacks {
                with_term_domain_lease: Self::with_term_domain_lease,
                is_alive: Self::is_alive_with_current,
                is_alive_observed: Self::is_alive_observed_with_current,
                registered_name: Self::registered_name,
                whereis_name: Self::whereis_name,
                name_of_pid: Self::name_of_pid,
                registered_names: Self::registered_names,

                selected_registered_atoms: Self::selected_registered_atoms,
                resolve_alias: Self::resolve_alias,
                is_priority_alias: Self::is_priority_alias,

                record_dist_spawn_cleanup: Self::record_dist_spawn_cleanup,
                inbox_directory_installed: Self::inbox_directory_installed,

                resident_pids: Self::resident_pids,
                resident_count: Self::resident_count,
                process_limit: Self::process_limit,
                process_snapshots: Self::process_snapshots,
                process_summary: Self::process_summary,
                memory_stats: Self::memory_stats,
                live_set_handle: Self::live_set_handle,
                spawn_defaults: Self::spawn_defaults,
                process_heap_observation: Self::process_heap_observation,
                set_default_fullsweep_after: Self::set_default_fullsweep_after,
                set_default_min_heap_size: Self::set_default_min_heap_size,
                set_default_min_bin_vheap_size: Self::set_default_min_bin_vheap_size,
                set_default_backtrace_depth: Self::set_default_backtrace_depth,
                set_default_max_heap: Self::set_default_max_heap,
                target_is_home_local: Self::target_is_home_local,
                timer_is_sibling_owned: Self::timer_is_sibling_owned,
                has_due_timer: Self::has_due_timer,
                has_pending_trap_candidates: Self::has_pending_trap_candidates,

                has_pending_resident_actions: Self::has_pending_resident_actions,
                slot_entry_prefix_needs_service: Self::slot_entry_prefix_needs_service,

                register_name: |context, current, name, pid| {
                    context
                        .with_explicit_current(current, |context| context.register_name(name, pid))
                },
                set_process_fullsweep_after: |context, current, pid, value| {
                    context.with_explicit_current(current, |context| {
                        context.set_process_fullsweep_after(pid, value)
                    })
                },
                set_process_min_bin_vheap_size: |context, current, pid, value, vm_floor| {
                    context.with_explicit_current(current, |context| {
                        context.set_process_min_bin_vheap_size(pid, value, vm_floor)
                    })
                },
                register_port: Self::register_port,
                unregister_name: Self::unregister_name,
                insert_alias: Self::insert_alias,
                insert_priority_alias: Self::insert_priority_alias,
                remove_alias: Self::remove_alias,

                publish_runtime_mailbox: |context, current, pid, reservation| {
                    context.with_explicit_current(current, |context| {
                        context.publish_runtime_mailbox(pid, reservation)
                    })
                },

                link: |context, current, left, right| {
                    context.with_explicit_current(current, |context| context.link(left, right))
                },
                unlink: |context, current, left, right| {
                    context.with_explicit_current(current, |context| context.unlink(left, right))
                },
                mark_link_priority: |context, current, linker, peer| {
                    context.with_explicit_current(current, |context| {
                        context.mark_link_priority(linker, peer)
                    })
                },
                monitor: |context, current, observer, target, monitor_ref, registered_name| {
                    context.with_explicit_current(current, |context| {
                        context.monitor(observer, target, monitor_ref, registered_name)
                    })
                },
                mark_monitor_priority: |context, current, observer, monitor_ref| {
                    context.with_explicit_current(current, |context| {
                        context.mark_monitor_priority(observer, monitor_ref)
                    })
                },

                record_dist_spawn_reply_state: |context, current, requester, request_ref, state| {
                    context.with_explicit_current(current, |context| {
                        context.record_dist_spawn_reply_state(requester, request_ref, state)
                    })
                },
                take_dist_spawn_reply_state: |context, current, requester, request_ref| {
                    context.with_explicit_current(current, |context| {
                        context.take_dist_spawn_reply_state(requester, request_ref)
                    })
                },
                queue_dist_spawn_request: Self::queue_dist_spawn_request,

                admit_next_selected_introspect: |context, current, pid| {
                    context.with_explicit_current(current, |context| {
                        ResidentCallbackContext::admit_next_selected_introspect(context, pid)
                    })
                },
                publish_pending_trap: |context, current, pid| {
                    context
                        .with_explicit_current(current, |context| context.publish_pending_trap(pid))
                },

                publish_process_liveness_reply: |context, current, reply, alive| {
                    context.with_explicit_current(current, |context| {
                        context.publish_process_liveness_reply(reply, alive)
                    })
                },

                publish_group_leader_reply: |context, current, reply, changed| {
                    context.with_explicit_current(current, |context| {
                        context.publish_group_leader_reply(reply, changed)
                    })
                },
                publish_native_info_reply: |context, current, reply, snapshot| {
                    context.with_explicit_current(current, |context| {
                        context.publish_native_info_reply(reply, snapshot)
                    })
                },

                publish_selected_trace_change: |context, current, target, request| {
                    context.with_explicit_current(current, |context| {
                        context.publish_selected_trace_change(target, request)
                    })
                },
                request_internal_system_code_check:
                    |context, current, requester, target, module| {
                        context.with_explicit_current(current, |context| {
                            context.request_internal_system_code_check(requester, target, module)
                        })
                    },

                publish_hard_purge_kills: |context, current, residents| {
                    context.with_explicit_current(current, |context| {
                        context.publish_hard_purge_kills(residents)
                    })
                },
                subscribe_signal: Self::subscribe_signal,

                access_native_timer: Self::access_native_timer,

                cancel_receive_timer_ref: |context, current, timer_ref| {
                    context.with_explicit_current(current, |context| {
                        context.cancel_receive_timer_ref(timer_ref)
                    })
                },

                arm_pending_self_signal_drain: |context, current| {
                    context.with_explicit_current(current, |context| {
                        context.arm_pending_self_signal_drain()
                    })
                },
                begin_current_private_signal_drain: |context, current, key, pending| {
                    context.with_explicit_current(current, |context| {
                        context.begin_current_private_signal_drain(key, pending)
                    })
                },
                begin_current_inbox_fetch: |context, current, key, kind| {
                    context.with_explicit_current(current, |context| {
                        context.begin_current_inbox_fetch(key, kind)
                    })
                },
                acknowledge_current_inbox_fetch: |context, current, kind| {
                    context.with_explicit_current(current, |context| {
                        context.acknowledge_current_inbox_fetch(kind)
                    })
                },

                queue_dist_monitor: Self::queue_dist_monitor,
                queue_dist_demonitor: Self::queue_dist_demonitor,
                queue_dist_link: Self::queue_dist_link,
                queue_dist_unlink: Self::queue_dist_unlink,
                queue_dist_exit: Self::queue_dist_exit,
                queue_dist_relationship_noproc: Self::queue_dist_relationship_noproc,
                access_local_timer: Self::access_local_timer,
            },
        );
        #[cfg(feature = "test-observability")]
        {
            callbacks = callbacks.observing_selective_receive(
                |context, found| context.state.record_selective_receive_scan(found),
                |context| context.state.record_selective_receive_removal(),
            );
        }

        {
            callbacks = callbacks.with_native_mailbox_take(Self::take_native_mailbox_message);
        }
        callbacks
    }

    fn take_native_mailbox_message(
        context: &mut Self,
        process: &mut dreamvm_process::Process,
        pid: &DreamPid,
        heap: dreamvm_process::ResidentNativeMailboxTermScope<'_, '_>,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> dreamvm_process::ResidentNativeMailboxTakeOutcome<
        Option<(
            dreamvm_term::OwnedTerm,
            Option<dreamvm_process::OwnedSeqTraceToken>,
        )>,
    > {
        let Self {
            state,
            residents: _,
            current_disposition: _,
            pending_selected_timer_delivery: _,
        } = context;
        let identity_domain = state.identity_domain();
        let term_lease = state.term_domain_lease();
        {
            if process.pid != *pid {
                return dreamvm_process::ResidentNativeMailboxTakeOutcome {
                    work_performed: 0,
                    result: Ok(None),
                };
            }
            heap.take(
                process,
                term_lease,
                identity_domain,
                crate::process_kernel::REQUEST_SERVICE_WORK,
                retirement,
            )
        }
    }

    fn visit_process(
        &self,
        current: Option<&dreamvm_process::Process>,
        pid: &DreamPid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident dreamvm_process::Process>),
    ) {
        match &self.residents {
            ResidentAccess::CurrentMetadata { metadata } => metadata
                .read(current.expect("a current visit needs its original process"))
                .visit_any_process(pid, visit),
            ResidentAccess::Current(_) | ResidentAccess::Unleased(_) => {
                assert!(current.is_none());
                self.residents.visit_any_process(pid, visit);
            }
        }
    }

    fn visit_process_mut(
        &mut self,
        pid: &DreamPid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut dreamvm_process::Process>),
    ) {
        self.residents.visit_any_process_mut(pid, visit);
    }

    fn record_demonitor(&mut self) {
        #[cfg(feature = "test-observability")]
        self.state.record_demonitor();
    }

    fn retire_selected_monitor_tag(&mut self, observer: &DreamPid, monitor_ref: &DreamRef) {
        let tag = self.write_process(observer, |process| {
            process?
                .rare_opt_mut()?
                .selected_monitor_tags
                .remove(monitor_ref)
        });
        if let Some(tag) = tag
            && let Some(incident) = retire_selected_send_values(tag)
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    pub(crate) fn read_process<R>(
        &self,
        pid: &DreamPid,
        read: impl for<'resident> FnOnce(Option<&'resident dreamvm_process::Process>) -> R,
    ) -> R {
        self.read_process_with_current(None, pid, read)
    }

    fn read_process_with_current<R>(
        &self,
        current: Option<&dreamvm_process::Process>,
        pid: &DreamPid,
        read: impl for<'resident> FnOnce(Option<&'resident dreamvm_process::Process>) -> R,
    ) -> R {
        let mut read = Some(read);
        let mut output = None;
        self.visit_process(current, pid, &mut |process| {
            output = Some(read.take().expect("one resident read runs once")(process));
        });
        output.expect("one resident read runs once")
    }

    pub(crate) fn write_process<R>(
        &mut self,
        pid: &DreamPid,
        write: impl for<'resident> FnOnce(Option<&'resident mut dreamvm_process::Process>) -> R,
    ) -> R {
        let mut write = Some(write);
        let mut output = None;
        self.visit_process_mut(pid, &mut |process| {
            output = Some(write.take().expect("one resident write runs once")(process));
        });
        output.expect("one resident write runs once")
    }

    /// Write one resident of this owner and derive its run-lane membership
    /// from the status the write left behind.
    ///
    /// This is what `ResidentOwner::with_resident_mut` means under the store.
    /// It deliberately is NOT `ResidentStore::with_resident_mut`: the removal
    /// walks flip a peer to `Runnable` inside the visit and nominate its wake
    /// on the statement after it, and that primitive's tripwire rejects
    /// exactly such a write, correctly -- republishing prior membership around
    /// a status flip leaves a runnable resident on no lane, which is a wake
    /// that is lost rather than late.
    ///
    /// A closure the walk supplies is opaque, so the only thing to derive the
    /// membership from is the transition it produced:
    ///
    /// - not runnable -> runnable: the walk owes it a slot, so it takes the
    ///   membership the former deferred wake drain would have given it. The walk also
    ///   nominates the same resident through `queue_wakeup`; under the store
    ///   that nomination is an already-honoured request, so the pair is
    ///   idempotent rather than a double schedule.
    /// - runnable -> not runnable: it must leave every lane, or a dequeue
    ///   hands the scheduler a resident that is no longer eligible to run.
    /// - unchanged: its exact prior membership is republished.
    ///
    /// The leased resident has no lane membership to name while it is out of
    /// the arena, so its flip is recorded as the lease disposition the run
    /// loop applies at the end of the slice instead.
    pub(crate) fn write_process_by_status<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.write_process_disposed(pid, |process| {
            let before = process.status.clone();
            let value = write(process);
            (value, membership_for_status(&before, &process.status))
        })
    }

    /// Install one direct process-BIF future without consuming it on refusal.
    ///
    /// The interpreter arms the paired continuation before this publication,
    /// so a failed seat or stale resident must return the future intact. The
    /// caller can then abort the continuation before it retires the future,
    /// including when the future's destructor panics.
    #[cfg(feature = "beam")]
    pub(crate) fn install_pending_direct_process_bif_trap(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> Result<(), dreamvm_process::TrapFuture> {
        self.install_pending_trap_recovering(pid, future)
    }

    /// Install one selected trap future without consuming it on refusal.
    #[cfg(feature = "beam")]
    pub(crate) fn install_pending_trap_recovering(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> Result<(), dreamvm_process::TrapFuture> {
        let prepared = match self
            .residents
            .prepare_pending_pid(pid, crate::resident_store::PendingResidentKind::Trap)
        {
            Ok(prepared) => prepared,
            Err(_) => return Err(future),
        };
        let mut future = Some(future);
        let installed = self.write_process_by_status(pid, |process| {
            if process.pending_trap.is_some() {
                return false;
            }
            process.busy_port_wait = None;
            process.synchronous_port_call = false;
            process.pending_trap = future.take();
            process.status = ProcessStatus::TrapWaiting;
            true
        });
        if installed != Some(true) {
            return Err(future.expect("a refused direct process-BIF trap retains its exact future"));
        }
        self.residents.commit_pending(prepared);
        Ok(())
    }

    /// Consume one prepared exact address under a status-derived disposition.
    ///
    /// The semantic action already proved the resident generation and route.
    /// Committing through this surface never falls back to PID lookup or a
    /// second directory observation.
    fn write_exact_process_by_status<R>(
        &mut self,
        address: crate::resident_store::ResidentAddress,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Result<R, ResidentSeatError> {
        match &mut self.residents {
            ResidentAccess::Current(resident) if resident.is_current_address(address) => {
                resident.prevalidate_close()?;
                let (value, disposition) = apply_status_disposed(resident.process_mut(), write);
                match disposition {
                    PeerDisposition::Restore => {}
                    PeerDisposition::Parked => self
                        .current_disposition
                        .set(CurrentLeaseDisposition::Parked),
                    PeerDisposition::Queued { .. } => self
                        .current_disposition
                        .set(CurrentLeaseDisposition::Queued),
                    #[cfg(all(test, feature = "beam", feature = "test-observability"))]
                    PeerDisposition::Close => unreachable!(
                        "a selected semantic action cannot close its destination resident"
                    ),
                }
                Ok(value)
            }
            ResidentAccess::Current(resident) => resident
                .with_peer_process_address_mut(address, |_, process| {
                    apply_status_disposed(process, write)
                }),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            ResidentAccess::Unleased(store) => store
                .with_resident_address_disposed(address, |resident| {
                    apply_status_disposed(&mut resident.process, write)
                }),
        }
    }

    /// Write one resident of this owner -- current or not -- and name its
    /// exact run-lane membership.
    ///
    /// The peer surfaces reject the current resident, because a lease cannot
    /// withdraw itself. That makes `is_current_pid(a)` an incomplete guard
    /// whenever an operation names two residents: an operation between a peer
    /// and the leased resident selects the peer path and then asks the peer
    /// path for the leased resident, which is a hard error rather than an
    /// answer. Routing through here instead lets an operation name the
    /// resident it means and leave the arm to the access.
    ///
    /// The leased resident holds no lane membership while it is out of the
    /// arena, so `Queued` becomes the lease disposition its own slice applies
    /// and the two parked dispositions are already what returning it does.
    fn write_process_disposed<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> (R, PeerDisposition),
    ) -> Option<R> {
        if self.residents.is_current_pid(pid) {
            let outcome = self.write_process(pid, |process| Some(write(process?)));
            return outcome.map(|(value, disposition)| {
                if matches!(disposition, PeerDisposition::Queued { .. }) {
                    self.current_disposition
                        .set(CurrentLeaseDisposition::Queued);
                }
                value
            });
        }
        self.residents
            .with_noncurrent_process_mut(pid, |_, process| write(process))
            .expect("an owner write observes a coherent resident address")
    }

    fn is_alive_with_current(
        &self,
        current: Option<&dreamvm_process::Process>,
        pid: &DreamPid,
    ) -> bool {
        self.read_process_with_current(current, pid, |process| {
            process.is_some_and(|process| {
                matches!(
                    process.status,
                    ProcessStatus::Created
                        | ProcessStatus::Runnable
                        | ProcessStatus::Running
                        | ProcessStatus::Waiting
                        | ProcessStatus::TrapWaiting
                        | ProcessStatus::Hibernated
                        | ProcessStatus::Suspended
                )
            })
        })
    }

    pub(crate) fn is_alive_observed(&self, pid: &DreamPid) -> bool {
        self.is_alive_observed_with_current(None, pid)
    }

    fn is_alive_observed_with_current(
        &self,
        current: Option<&dreamvm_process::Process>,
        pid: &DreamPid,
    ) -> bool {
        self.read_process_with_current(current, pid, |process| match process {
            Some(process) => {
                matches!(
                    process.status,
                    ProcessStatus::Created
                        | ProcessStatus::Runnable
                        | ProcessStatus::Running
                        | ProcessStatus::Waiting
                        | ProcessStatus::TrapWaiting
                        | ProcessStatus::Hibernated
                        | ProcessStatus::Suspended
                ) && !process.has_pending_fatal_exit()
            }
            None => self.state.live_set_handle().contains(pid),
        })
    }

    fn resident_pids(&self, current: Option<&dreamvm_process::Process>) -> Vec<DreamPid> {
        match &self.residents {
            ResidentAccess::CurrentMetadata { metadata } => metadata
                .read(current.expect("current process required"))
                .resident_pids(),
            _ => self.residents.resident_pids(),
        }
    }

    fn resident_count(&self, current: Option<&dreamvm_process::Process>) -> usize {
        match &self.residents {
            ResidentAccess::CurrentMetadata { metadata } => metadata
                .read(current.expect("current process required"))
                .resident_count(),
            _ => self.residents.resident_count(),
        }
    }

    fn target_is_home_local(
        &self,
        current: Option<&dreamvm_process::Process>,
        target: &DreamPid,
    ) -> bool {
        if target.local_parts(self.state.identity_domain()).is_none() {
            return false;
        }
        if self.read_process_with_current(current, target, |process| process.is_some()) {
            return true;
        }
        self.state.cross_sched_home().is_none()
            || self.state.coordination_owner_home(target) == self.state.cross_sched_home()
    }

    fn process_summary(
        &self,
        current: Option<&dreamvm_process::Process>,
        pid: &DreamPid,
    ) -> Option<dreamvm_bif_traits::ProcessSummary> {
        let heap_words = self
            .process_heap_observation(current, pid)
            .map_or(0, |heap| heap.live_words);
        self.read_process_with_current(current, pid, |process| {
            let process = process?;
            let pending = self
                .state
                .pending_work_defaults()
                .effective(process.pending_work_limits());
            Some(dreamvm_bif_traits::ProcessSummary {
                pid: pid.to_erly(),
                registered_name: self.state.registered_name(&process.pid),
                status: match process.status {
                    ProcessStatus::Created => "created",
                    ProcessStatus::Runnable => "runnable",
                    ProcessStatus::Running => "running",
                    ProcessStatus::Waiting => "waiting",
                    ProcessStatus::TrapWaiting => "trap_waiting",
                    ProcessStatus::Hibernated => "hibernated",
                    ProcessStatus::Suspended => "suspended",
                    ProcessStatus::Exiting(_) => "exiting",
                    ProcessStatus::Exited => "exited",
                },
                message_queue_len: process.inbox.message_len(),
                pending_message_count: process.pending_message_len(),
                pending_signal_count: process.pending_signal_len(),
                pending_message_limit: pending.pending_messages().map(|limit| limit.get()),
                pending_signal_limit: pending.pending_signals().map(|limit| limit.get()),

                heap_words,
                reductions: process.reductions,
                initial_call: process
                    .initial_call
                    .as_ref()
                    .map(|(module, function, arity)| {
                        (module.atom().clone(), function.atom().clone(), *arity)
                    }),
                trap_exit: process.flags.trap_exit,
            })
        })
    }

    fn visit_residents_with_current(
        &self,
        current: Option<&dreamvm_process::Process>,
        visit: impl for<'resident> FnMut(
            &'resident dreamvm_process::Process,
            Option<dreamvm_process::ProcessHeapObservation>,
        ),
    ) {
        match &self.residents {
            ResidentAccess::CurrentMetadata { metadata } => metadata
                .read(current.expect("current process required"))
                .visit_residents_with_heap_observation(visit),
            _ => self.residents.visit_residents_with_heap_observation(visit),
        }
    }

    fn memory_stats(
        &self,
        current: Option<&dreamvm_process::Process>,
    ) -> dreamvm_bif_traits::MemoryStats {
        let mut stats = dreamvm_bif_traits::MemoryStats {
            process_count: 0,
            total_heap_words: 0,
            total_message_queue_len: 0,
        };

        self.visit_residents_with_current(current, |process, heap| {
            stats.process_count += 1;
            stats.total_heap_words += heap.map_or(0, |heap| heap.live_words);
            stats.total_message_queue_len += process.inbox.message_len();
        });
        stats
    }

    fn registered_name(&self, pid: &DreamPid) -> Option<erly_symbols::Atom> {
        self.state.registered_name(pid)
    }

    fn whereis_name(&self, name: &AtomIndex) -> Option<RegName> {
        self.state.whereis_name(name)
    }

    fn name_of_pid(&self, pid: &DreamPid) -> Option<AtomIndex> {
        self.state.name_of_pid(pid)
    }

    fn registered_names(&self) -> Vec<AtomIndex> {
        self.state.registered_names()
    }

    fn resolve_alias(&self, alias: &DreamRef) -> Option<DreamPid> {
        self.state.resolve_alias(alias)
    }

    fn is_priority_alias(&self, alias: &DreamRef) -> bool {
        self.state.is_priority_alias(alias)
    }

    fn record_dist_spawn_reply_state(
        &mut self,
        requester: &DreamPid,
        request_ref: DreamRef,
        state: dreamvm_process::DistSpawnReplyState,
    ) -> bool {
        self.write_process(requester, |process| {
            let Some(process) = process else {
                return false;
            };
            process
                .rare_mut()
                .dist_spawn_reply_state
                .insert(request_ref, state);
            true
        })
    }

    fn take_dist_spawn_reply_state(
        &mut self,
        requester: &DreamPid,
        request_ref: &DreamRef,
    ) -> Option<dreamvm_process::DistSpawnReplyState> {
        self.write_process(requester, |process| {
            process?
                .rare_opt_mut()?
                .dist_spawn_reply_state
                .remove(request_ref)
        })
    }

    fn queue_dist_spawn_request(&mut self, request: dreamvm_process::PendingDistSpawnRequest) {
        self.state.queue_dist_spawn_request(request);
    }

    pub(crate) fn admit_next_selected_introspect(
        context: &mut Self,
        pid: &DreamPid,
    ) -> dreamvm_process::SelectedSignalAdmission {
        Self::admit_next_selected_introspect_with_fence(context, pid, false)
    }

    pub(crate) fn admit_next_selected_introspect_with_fence(
        context: &mut Self,
        pid: &DreamPid,
        encode_fenced: bool,
    ) -> dreamvm_process::SelectedSignalAdmission {
        use dreamvm_process::SelectedSignalAdmission as Admission;

        let classification = context.read_process(pid, |process| {
            let Some(process) = process else {
                return Admission::Exiting;
            };
            if !process.next_signal_is_selected_introspect_request(encode_fenced) {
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
        match classification {
            Admission::NotFront => return Admission::NotFront,
            Admission::Exiting => return Admission::Exiting,
            Admission::Accepted => {}
            Admission::Retry => unreachable!("classification performs no reservation"),
        }

        let armed = context.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.prepare_selected_introspect_admission_status();
            true
        });
        if !armed {
            return Admission::Exiting;
        }

        let prepared = match context
            .residents
            .prepare_pending_pid(pid, crate::resident_store::PendingResidentKind::Introspect)
        {
            Ok(prepared) => prepared,
            Err(_) => return Admission::Retry,
        };
        let committed = context.write_process(pid, |process| {
            let process = process?;
            if process.try_reserve_selected_pending_introspect().is_err() {
                return Some(false);
            }
            assert!(
                process.commit_next_selected_introspect_request(encode_fenced),
                "the boxed request remains installed through both reservations"
            );
            Some(true)
        });
        match committed {
            Some(true) => {
                context.residents.commit_pending(prepared);
                Admission::Accepted
            }
            Some(false) => Admission::Retry,
            None => Admission::Exiting,
        }
    }

    fn publish_pending_trap(&mut self, pid: &DreamPid) -> bool {
        let prepared = match self
            .residents
            .prepare_pending_pid(pid, crate::resident_store::PendingResidentKind::Trap)
        {
            Ok(prepared) => prepared,
            Err(_) => return false,
        };
        self.residents.commit_pending(prepared);
        true
    }

    pub(crate) fn publish_process_liveness_reply(
        &mut self,
        mut reply: dreamvm_process::PreparedResidentSignalDelivery,
        alive: bool,
    ) -> std::thread::Result<bool> {
        if alive {
            reply.mark_process_liveness_alive();
        }
        dreamvm_process::commit_prepared_resident_signal_delivery(self, reply)
    }

    fn publish_group_leader_reply(
        &mut self,
        mut reply: dreamvm_process::PreparedResidentSignalDelivery,
        changed: bool,
    ) -> std::thread::Result<bool> {
        if changed {
            reply.select_suspension_tag_status(erly_symbols::Atom::known("true"));
        }
        dreamvm_process::commit_prepared_resident_signal_delivery(self, reply)
    }

    fn publish_native_info_reply(
        &mut self,
        mut reply: dreamvm_process::PreparedResidentSignalDelivery,
        snapshot: Option<dreamvm_process::NativeResidentSnapshot>,
    ) -> std::thread::Result<bool> {
        reply.select_native_info_snapshot(snapshot);
        dreamvm_process::commit_prepared_resident_signal_delivery(self, reply)
    }

    fn publish_selected_trace_change(
        &mut self,
        target: &DreamPid,
        request: &mut Option<dreamvm_process::SelectedTraceChangeRequest>,
    ) -> Result<std::thread::Result<bool>, dreamvm_error::SelectedTraceChangeOutcome> {
        use dreamvm_error::SelectedTraceChangeOutcome as Outcome;
        let route = self
            .state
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
        let published = dreamvm_process::commit_prepared_resident_signal_delivery(self, delivery);

        Ok(published)
    }

    #[cfg(feature = "beam")]
    fn request_internal_system_code_check(
        &mut self,
        requester: &DreamPid,
        target: &DreamPid,
        module: AtomIndex,
    ) -> Result<dreamvm_resources::ProcessLivenessWait, ()> {
        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let request_route = self.state.prepare_resident_delivery_route(target)?;
        let reply_route = if request_route.is_some() {
            self.state
                .prepare_transferable_resident_delivery_route(requester)?
        } else {
            self.state.prepare_resident_delivery_route(requester)?
        };
        let reply = reply_route.ok_or(())?.prepare_process_liveness_reply(ack)?;
        let request = match request_route {
            Some(route) => route.prepare_internal_system_task_request(
                SystemTaskKind::CheckProcessCode { module },
                reply,
            )?,
            None => {
                dreamvm_process::commit_prepared_resident_signal_delivery(self, reply)
                    .map_err(|_| ())?;
                return Ok(wait);
            }
        };
        dreamvm_process::commit_prepared_resident_signal_delivery(self, request).map_err(|_| ())?;
        Ok(wait)
    }

    #[cfg(not(feature = "beam"))]
    fn request_internal_system_code_check(
        &mut self,
        _requester: &DreamPid,
        _target: &DreamPid,
        _module: AtomIndex,
    ) -> Result<dreamvm_resources::ProcessLivenessWait, ()> {
        Err(())
    }

    fn publish_hard_purge_kills(&mut self, residents: &[DreamPid]) -> Result<bool, ()> {
        let from = DreamPid::external(erly_symbols::Pid::new(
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
            if resident.local_parts(self.state.identity_domain()).is_none() {
                continue;
            }
            let Some(route) = self.state.prepare_resident_delivery_route(resident)? else {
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
            if dreamvm_process::commit_prepared_resident_signal_delivery(self, delivery).is_err() {
                retirement_incident = true;
            }
        }
        Ok(retirement_incident)
    }

    fn record_dist_spawn_cleanup(
        &self,
        requester: DreamPid,
        request_ref: DreamRef,
        state: dreamvm_process::DistSpawnCleanupState,
    ) -> bool {
        self.state
            .record_dist_spawn_cleanup(requester, request_ref, state)
    }

    fn inbox_directory_installed(&self) -> bool {
        self.state.inbox_directory_installed()
    }

    fn process_limit(&self) -> u32 {
        self.state.max_processes()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn process_snapshots_with_active_heap(
        &self,
        active_live_words: Option<usize>,
    ) -> Vec<dreamvm_process::ProcessSnapshot> {
        self.process_snapshots_with_current(None, active_live_words)
    }

    pub(crate) fn process_snapshots_with_current(
        &self,
        current: Option<&dreamvm_process::Process>,
        active_live_words: Option<usize>,
    ) -> Vec<dreamvm_process::ProcessSnapshot> {
        // Keyed by the packed local coordinate rather than the PID: one
        // registry read for the whole snapshot, and no interior-mutable key.
        let domain = self.state.identity_domain();
        let names: HashMap<(u32, u32), AtomIndex> = self
            .state
            .registered_process_names()
            .into_iter()
            .filter_map(|(pid, name)| Some((pid.local_parts(domain)?, name)))
            .collect();
        let mut snapshots = Vec::new();

        self.visit_residents_with_current(current, |process, heap| {
            let live_words = heap
                .map(|heap| heap.live_words as u64)
                // Only the leased current resident lacks a store-owned
                // heap observation in this visit.
                .or_else(|| active_live_words.map(|w| w as u64))
                .unwrap_or(0);
            snapshots.push(snapshot_resident_process(
                domain, &names, process, live_words,
            ));
        });
        snapshots
    }

    fn process_snapshots(
        &self,
        current: Option<&dreamvm_process::Process>,
    ) -> Vec<dreamvm_process::ProcessSnapshot> {
        self.process_snapshots_with_current(current, None)
    }

    fn live_set_handle(&self) -> dreamvm_process::SharedLiveSet {
        self.state.live_set_handle()
    }

    fn spawn_defaults(&self) -> dreamvm_process::SpawnDefaults {
        self.state.spawn_defaults().get()
    }

    fn process_heap_observation(
        &self,
        current: Option<&dreamvm_process::Process>,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::ProcessHeapObservation> {
        match &self.residents {
            ResidentAccess::Current(resident) => resident
                .process_heap_observation(pid)
                .expect("an active resident callback observes a coherent store"),
            ResidentAccess::CurrentMetadata { metadata } => metadata
                .read(current.expect("current process required"))
                .process_heap_observation(pid)
                .expect("an active resident callback observes a coherent store"),
            ResidentAccess::Unleased(store) => store
                .process_heap_observation(pid)
                .expect("an idle resident callback observes a coherent store"),
        }
    }

    fn set_process_fullsweep_after(&mut self, pid: &DreamPid, value: u32) -> Option<u32> {
        match &mut self.residents {
            ResidentAccess::Current(resident) => resident
                .set_process_fullsweep_after(pid, value)
                .expect("an active resident callback mutates a coherent store"),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            ResidentAccess::Unleased(store) => store
                .set_process_fullsweep_after(pid, value)
                .expect("an idle resident callback mutates a coherent store"),
        }
    }

    fn set_process_min_bin_vheap_size(
        &mut self,
        pid: &DreamPid,
        value: usize,
        vm_floor: usize,
    ) -> Option<usize> {
        match &mut self.residents {
            ResidentAccess::Current(resident) => resident
                .set_process_min_bin_vheap_size(pid, value, vm_floor)
                .expect("an active resident callback mutates a coherent store"),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            ResidentAccess::Unleased(store) => store
                .set_process_min_bin_vheap_size(pid, value, vm_floor)
                .expect("an idle resident callback mutates a coherent store"),
        }
    }

    fn set_default_fullsweep_after(&self, value: u32) -> u32 {
        self.state
            .spawn_defaults()
            .with_mut(|defaults| std::mem::replace(&mut defaults.fullsweep_after, value))
    }

    fn set_default_min_heap_size(&self, value: usize) -> usize {
        self.state
            .spawn_defaults()
            .with_mut(|defaults| std::mem::replace(&mut defaults.min_heap_size, value))
    }

    fn set_default_min_bin_vheap_size(&self, value: usize) -> usize {
        self.state.replace_default_min_bin_vheap_size(value)
    }

    fn set_default_backtrace_depth(&self, value: usize) -> usize {
        self.state
            .spawn_defaults()
            .with_mut(|defaults| std::mem::replace(&mut defaults.backtrace_depth, value))
    }

    fn set_default_max_heap(
        &self,
        size: usize,
        kill: bool,
        error_logger: bool,
        include_shared_binaries: bool,
    ) -> (usize, bool, bool, bool) {
        self.state.spawn_defaults().with_mut(|defaults| {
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

    fn timer_is_sibling_owned(&self, arming_home: usize) -> bool {
        self.state
            .cross_sched_home()
            .is_some_and(|current| current != arming_home)
    }

    fn has_due_timer(&self) -> bool {
        self.state.has_due_timer()
    }

    fn has_pending_trap_candidates(&self, current: Option<&dreamvm_process::Process>) -> bool {
        self.has_pending_with_current(current, crate::resident_store::PendingResidentKind::Trap)
    }

    fn has_pending_resident_actions(&self, current: Option<&dreamvm_process::Process>) -> bool {
        self.has_pending_with_current(current, PendingResidentKind::Action)
    }

    fn has_pending_with_current(
        &self,
        current: Option<&dreamvm_process::Process>,
        kind: PendingResidentKind,
    ) -> bool {
        match &self.residents {
            ResidentAccess::CurrentMetadata { metadata } => metadata
                .read(current.expect("current process required"))
                .has_pending(kind),
            _ => self.residents.has_pending(kind),
        }
    }

    fn selected_registered_atoms(
        &self,
    ) -> Result<
        Vec<erly_symbols::Atom>,
        dreamvm_process::name_registry::SelectedNameRegistryRejection,
    > {
        self.state
            .name_registry()
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .selected_atoms()
    }

    pub(crate) fn register_name(
        &mut self,
        name: AtomIndex,
        pid: DreamPid,
    ) -> Result<(), NameRegError> {
        let mut registry = self
            .state
            .name_registry()
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.is_alive_observed(&pid) {
            return Err(NameRegError::ProcessNotAlive);
        }
        registry.register_process(name, pid)
    }

    fn register_port(
        &mut self,
        name: AtomIndex,
        port: dreamvm_term::Port,
    ) -> Result<(), NameRegError> {
        self.state.register_port(name, port)
    }

    pub(crate) fn unregister_name(&mut self, name: &AtomIndex) -> bool {
        self.state.unregister_name(name)
    }

    fn insert_alias(&mut self, alias: DreamRef, owner: DreamPid) -> bool {
        self.state.insert_alias(alias, owner)
    }

    fn insert_priority_alias(&mut self, alias: DreamRef, owner: DreamPid) -> bool {
        self.state.insert_priority_alias(alias, owner)
    }

    fn remove_alias(&mut self, alias: &DreamRef) -> Option<DreamPid> {
        self.state.remove_alias(alias)
    }

    /// Classify one delivery wake without granting native execution a BEAM
    /// run-lane disposition.
    #[cfg(feature = "beam")]
    pub(crate) fn classify_delivery_wake(
        kind: ResidentExecutionKind,
        process: &mut dreamvm_process::Process,
        wake_target: bool,
        task: Option<&crate::Task>,
        pending_gc: bool,
    ) -> (ResidentDeliveryWake, PeerDisposition) {
        if !wake_target {
            return (ResidentDeliveryWake::None, PeerDisposition::Restore);
        }
        // A Fiber's yielded effect or collection still owns its exact queued
        // Task. Another mailbox publication must not replace that run-lane
        // receipt with a body-trap wake before the effect can commit.
        if kind == ResidentExecutionKind::Beam
            && process.flags.is_fiber
            && process.status == ProcessStatus::Runnable
            && (pending_gc || task.is_some_and(crate::Task::has_pending_fiber_slot_work))
        {
            return (ResidentDeliveryWake::Owner, PeerDisposition::Restore);
        }
        // A native host has no BEAM run-lane entry while its Rust body waits.
        // Its Runnable status therefore still needs owner Service after direct
        // publication; it is not evidence of an already queued interpreter.
        let eligible = process.wake_eligible()
            || ((process.flags.is_fiber
                || matches!(
                    kind,
                    ResidentExecutionKind::Fiber | ResidentExecutionKind::RustHost
                ))
                && process.status == ProcessStatus::Runnable);
        if !eligible {
            return (ResidentDeliveryWake::None, PeerDisposition::Restore);
        }
        // A selected mailbox await retains its native call at the saved IP.
        // Owner Service scans the committed message before resuming that call;
        // ordinary BEAM dispatch must not replay the parked instruction.
        if kind == ResidentExecutionKind::Beam
            && process.status == ProcessStatus::TrapWaiting
            && process.selected_mailbox_await_status().is_some()
        {
            return (ResidentDeliveryWake::Owner, PeerDisposition::Parked);
        }
        // The BEAM-enabled fiber tier retains a small synthetic Task for the
        // bootstrap and terminal tail, so its Store execution kind is Beam.
        // Once `pending_trap` owns the real body, `is_fiber` is the authority:
        // an event republishes that trap and must never lane the synthetic
        // bytecode tail. Native-only fibers have the same owner-wake contract
        // through their explicit execution kind.
        if process.flags.is_fiber || kind == ResidentExecutionKind::Fiber {
            process.status = ProcessStatus::TrapWaiting;
            return (ResidentDeliveryWake::Owner, PeerDisposition::Parked);
        }
        match kind {
            #[cfg(feature = "beam")]
            ResidentExecutionKind::Beam => {
                process.status = ProcessStatus::Runnable;
                (
                    ResidentDeliveryWake::BeamQueued(process.flags.priority),
                    PeerDisposition::Queued { front: false },
                )
            }
            ResidentExecutionKind::Fiber => unreachable!("fiber classified above"),
            ResidentExecutionKind::RustHost | ResidentExecutionKind::Taskless => {
                (ResidentDeliveryWake::Owner, PeerDisposition::Parked)
            }
            ResidentExecutionKind::PendingSpawn => {
                (ResidentDeliveryWake::None, PeerDisposition::Restore)
            }
        }
    }

    fn publish_runtime_mailbox(
        &mut self,
        pid: &DreamPid,
        reservation: dreamvm_process::FreshPidReservation,
    ) -> bool {
        self.residents
            .publish_runtime_mailbox(self.state, pid, reservation)
    }

    pub(crate) fn link(&mut self, left: &DreamPid, right: &DreamPid) -> bool {
        if left.local_parts(self.state.identity_domain()).is_none()
            || right.local_parts(self.state.identity_domain()).is_none()
        {
            return false;
        }
        if left == right {
            return self.read_process(left, |process| process.is_some());
        }
        let current_is_left = self.residents.is_current_pid(left);
        let current_is_right = self.residents.is_current_pid(right);
        if !current_is_left && !current_is_right {
            // Neither endpoint is the leased resident. Both peers are withdrawn
            // as one unwind-safe operation, so the pair is linked exactly as the
            // table backend links two disjoint residents.
            return self
                .residents
                .with_two_noncurrent_bodies_mut(left, right, |_current, left, right| {
                    SignalDispatch::link(&mut left.process, &mut right.process);
                    true
                })
                .unwrap_or(None)
                .unwrap_or(false);
        }
        let peer = if current_is_left { right } else { left };
        self.residents
            .with_noncurrent_process_mut(peer, |current, peer| {
                let current = current
                    .expect("a branch selected by the current resident runs only under its lease");
                if current_is_left {
                    SignalDispatch::link(current, peer);
                } else {
                    SignalDispatch::link(peer, current);
                }
                (true, crate::resident_store::PeerDisposition::Restore)
            })
            .unwrap_or(None)
            .unwrap_or(false)
    }

    pub(crate) fn unlink(&mut self, left: &DreamPid, right: &DreamPid) -> bool {
        if left.local_parts(self.state.identity_domain()).is_none()
            || right.local_parts(self.state.identity_domain()).is_none()
        {
            return false;
        }
        if left == right {
            return self.read_process(left, |process| process.is_some());
        }
        let current_is_left = self.residents.is_current_pid(left);
        let current_is_right = self.residents.is_current_pid(right);
        if current_is_left {
            let result = self
                .residents
                .with_noncurrent_process_mut(right, |current, peer| {
                    let current = current.expect(
                        "a branch selected by the current resident runs only under its lease",
                    );
                    SignalDispatch::unlink(current, peer);
                    current.rare_mut().links_unlinking.remove(&peer.pid);
                    peer.rare_mut().links_unlinking.remove(&current.pid);
                    (true, crate::resident_store::PeerDisposition::Restore)
                })
                .unwrap_or(None);
            if let Some(result) = result {
                return result;
            }
            return self.write_process(left, |process| {
                let Some(process) = process else {
                    return false;
                };
                let rare = process.rare_mut();
                rare.links.remove(right);
                rare.priority_links.remove(right);
                rare.links_unlinking.remove(right);
                true
            });
        }
        if current_is_right {
            return self
                .residents
                .with_noncurrent_process_mut(left, |current, peer| {
                    let current = current.expect(
                        "a branch selected by the current resident runs only under its lease",
                    );
                    SignalDispatch::unlink(peer, current);
                    peer.rare_mut().links_unlinking.remove(&current.pid);
                    current.rare_mut().links_unlinking.remove(&peer.pid);
                    (true, crate::resident_store::PeerDisposition::Restore)
                })
                .unwrap_or(None)
                .unwrap_or(false);
        }
        // Neither endpoint is the leased resident.
        let paired = self
            .residents
            .with_two_noncurrent_bodies_mut(left, right, |_current, left, right| {
                SignalDispatch::unlink(&mut left.process, &mut right.process);
                left.process
                    .rare_mut()
                    .links_unlinking
                    .remove(&right.process.pid);
                right
                    .process
                    .rare_mut()
                    .links_unlinking
                    .remove(&left.process.pid);
                true
            })
            .unwrap_or(None);
        if let Some(paired) = paired {
            return paired;
        }
        // One endpoint is gone. The table backend clears the surviving left
        // half and answers true; an absent left answers false.
        self.residents
            .with_noncurrent_body_mut(left, |_current, left| {
                let rare = left.process.rare_mut();
                rare.links.remove(right);
                rare.priority_links.remove(right);
                rare.links_unlinking.remove(right);
                ((), crate::resident_store::PeerDisposition::Restore)
            })
            .unwrap_or(None)
            .is_some()
    }

    fn mark_link_priority(&mut self, linker: &DreamPid, peer: &DreamPid) {
        if linker.local_parts(self.state.identity_domain()).is_some()
            && peer.local_parts(self.state.identity_domain()).is_some()
        {
            self.write_process(linker, |process| {
                if let Some(process) = process {
                    process.rare_mut().priority_links.insert(peer.clone());
                }
            });
        }
    }

    pub(crate) fn monitor(
        &mut self,
        observer: &DreamPid,
        target: &DreamPid,
        monitor_ref: DreamRef,
        registered_name: Option<AtomIndex>,
    ) -> Option<MonitorRef> {
        monitor_ref.local_parts(self.state.identity_domain())?;
        let registered_identity =
            registered_name.map(|name| (name, AtomIndex::pack(self.state.local_node(), 0, 0)));
        if observer == target {
            let established = self.write_process(observer, |process| {
                let process = process?;
                let pid = process.pid.clone();
                let incoming_name = registered_identity
                    .as_ref()
                    .map(|(name, _node)| name.clone());
                let outgoing_target = match registered_identity.clone() {
                    Some((name, node)) => dreamvm_process::OutgoingMonitorTarget::Name {
                        name,
                        node,
                        resolved_local_pid: Some(pid.clone()),
                    },
                    None => dreamvm_process::OutgoingMonitorTarget::Pid(pid.clone()),
                };
                process
                    .rare_mut()
                    .monitors_out
                    .insert(monitor_ref.clone(), outgoing_target);
                process.record_incoming_monitor(monitor_ref.clone(), pid, incoming_name);
                Some(MonitorRef(monitor_ref))
            });
            // The table backend records the attempt, not the outcome.
            #[cfg(feature = "test-observability")]
            self.state.record_monitor_setup();
            return established;
        }
        let current_is_observer = self.residents.is_current_pid(observer);
        let current_is_target = self.residents.is_current_pid(target);
        if !current_is_observer && !current_is_target {
            // Neither endpoint is the leased resident: withdraw both at once,
            // exactly as the table backend takes two disjoint records.
            let established = self
                .residents
                .with_two_noncurrent_bodies_mut(observer, target, |_current, observer, target| {
                    SignalDispatch::monitor(
                        &mut observer.process,
                        &mut target.process,
                        monitor_ref,
                        registered_identity,
                    )
                })
                .unwrap_or(None);
            #[cfg(feature = "test-observability")]
            self.state.record_monitor_setup();
            return established;
        }
        let peer = if current_is_observer {
            target
        } else {
            observer
        };
        let established = self
            .residents
            .with_noncurrent_process_mut(peer, |current, peer| {
                let current = current
                    .expect("a branch selected by the current resident runs only under its lease");
                let monitor = if current_is_observer {
                    SignalDispatch::monitor(current, peer, monitor_ref, registered_identity)
                } else {
                    SignalDispatch::monitor(peer, current, monitor_ref, registered_identity)
                };
                (
                    Some(monitor),
                    crate::resident_store::PeerDisposition::Restore,
                )
            })
            .unwrap_or(None)
            .flatten();
        #[cfg(feature = "test-observability")]
        self.state.record_monitor_setup();
        established
    }

    pub(crate) fn mark_monitor_priority(&mut self, observer: &DreamPid, monitor_ref: &DreamRef) {
        if monitor_ref
            .local_parts(self.state.identity_domain())
            .is_some()
        {
            self.write_process(observer, |process| {
                if let Some(process) = process {
                    process
                        .rare_mut()
                        .priority_monitors_out
                        .insert(monitor_ref.clone());
                }
            });
        }
    }

    /// Preadmit deferred source retirement before selected monitor teardown.
    ///
    /// Every selected caller has already reserved and published the sibling or
    /// distributed demonitor before entering this allocation-free terminal.
    /// A same-home target is removed directly first. Passing no target records
    /// that the remote, sibling, or dead-target half has already settled.
    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn prepare_selected_process_demonitor_flush(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &DreamRef,
    ) -> Result<
        Option<(
            dreamvm_process::PreparedDeferredMonitorFlush,
            dreamvm_process::DeferredMonitorFlushRetirement,
        )>,
        (),
    > {
        self.write_process(observer, |process| {
            process
                .map(|process| process.prepare_deferred_monitor_flush(monitor_ref))
                .transpose()
        })
    }

    pub(crate) fn commit_selected_process_demonitor(
        &mut self,
        observer: &DreamPid,
        target: Option<&DreamPid>,
        monitor_ref: &DreamRef,
    ) -> bool {
        self.commit_process_demonitor_with(observer, target, monitor_ref, |process| {
            process.commit_selected_process_demonitor_origin(monitor_ref)
        })
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn commit_prepared_selected_process_demonitor(
        &mut self,
        observer: &DreamPid,
        target: Option<&DreamPid>,
        monitor_ref: &DreamRef,
        prepared: dreamvm_process::PreparedDeferredMonitorFlush,
        retirement: &mut dreamvm_process::DeferredMonitorFlushRetirement,
    ) -> bool {
        self.commit_process_demonitor_with(observer, target, monitor_ref, |process| {
            process.commit_prepared_process_demonitor_origin(monitor_ref, prepared, retirement)
        })
    }

    fn commit_process_demonitor_with(
        &mut self,
        observer: &DreamPid,
        target: Option<&DreamPid>,
        monitor_ref: &DreamRef,
        finish: impl FnOnce(&mut dreamvm_process::Process) -> bool,
    ) -> bool {
        if monitor_ref
            .local_parts(self.state.identity_domain())
            .is_none()
        {
            return false;
        }
        let (active, auto_alias) = self.read_process(observer, |process| {
            process
                .and_then(dreamvm_process::Process::rare_opt)
                .map(|rare| {
                    (
                        rare.monitors_out.contains_key(monitor_ref),
                        rare.alias_monitors_out.contains_key(monitor_ref),
                    )
                })
                .unwrap_or((false, false))
        });
        if active
            && let Some(target) = target
            && target != observer
        {
            self.write_process(target, |process| {
                if let Some(process) = process {
                    process.remove_incoming_monitor(monitor_ref);
                }
            });
        }
        self.write_process(observer, |process| {
            if let Some(process) = process {
                if active && target == Some(observer) {
                    process.remove_incoming_monitor(monitor_ref);
                }
                let observed = finish(process);
                debug_assert_eq!(observed, active);
            }
        });
        if active {
            // OTP bif.c::demonitor keeps explicit_unalias aliases, but
            // demonitor and reply_demonitor aliases cease to accept sends.
            if auto_alias {
                self.state.remove_alias(monitor_ref);
            }
            self.retire_selected_monitor_tag(observer, monitor_ref);
            self.record_demonitor();
        }
        active
    }

    fn subscribe_signal(&mut self, pid: DreamPid, signal: &str) {
        self.state.subscribe_signal(pid, signal);
    }

    fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        self.state.access_native_timer(timer_ref, cancel)
    }

    pub(crate) fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        let prepared = match &mut self.residents {
            ResidentAccess::Current(resident) => resident
                .process_mut()
                .commit_prepared_timer_cancellation(timer_ref),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            ResidentAccess::Unleased(_) => None,
        };
        match prepared {
            Some(Ok(Some(home))) => self.state.wake_timer_cancellation_home(home),
            Some(Ok(None)) => {}
            Some(Err(())) => {
                panic!(
                    "original timer receiver closed before its exact wheel retired; custody retained"
                );
            }
            None => {
                assert!(
                    self.state.cross_sched_home().is_none_or(|local| {
                        dreamvm_timer::arming_home_of_ref(timer_ref).unwrap_or(0) == local
                    }),
                    "a moved armed timer requires original preadmitted cancellation custody"
                );
                self.state.cancel_receive_timer_ref(timer_ref);
            }
        }
    }

    fn slot_entry_prefix_needs_service(&self, current: Option<&dreamvm_process::Process>) -> bool {
        match &self.residents {
            ResidentAccess::CurrentMetadata { metadata } => metadata
                .read(current.expect("current process required"))
                .required_inbox_prefix_needs_service(),
            _ => self.residents.required_inbox_prefix_needs_service(),
        }
    }

    fn arm_pending_self_signal_drain(&mut self) {
        self.residents.request_self_signal_drain();
    }

    fn begin_current_private_signal_drain(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        pending: bool,
    ) -> bool {
        self.residents
            .begin_current_private_signal_drain(key, pending)
    }

    fn begin_current_inbox_fetch(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        kind: dreamvm_process::ResidentInboxFetchKind,
    ) -> dreamvm_process::ResidentInboxFetchStep {
        self.residents.begin_current_inbox_fetch(key, kind)
    }

    fn acknowledge_current_inbox_fetch(
        &mut self,
        kind: dreamvm_process::ResidentInboxFetchKind,
    ) -> bool {
        self.residents.acknowledge_current_inbox_fetch(kind)
    }

    fn queue_dist_monitor(&mut self, pending: dreamvm_process::PendingDistMonitor) {
        self.state.queue_dist_monitor(pending);
    }

    fn queue_dist_demonitor(&mut self, pending: dreamvm_process::PendingDistDemonitor) {
        self.state.queue_dist_demonitor(pending);
    }

    fn queue_dist_link(&mut self, pending: dreamvm_process::PendingDistLink) {
        self.state.queue_dist_link(pending);
    }

    fn queue_dist_unlink(&mut self, pending: dreamvm_process::PendingDistUnlink) {
        self.state.queue_dist_unlink(pending);
    }

    fn queue_dist_exit(&mut self, pending: dreamvm_process::PendingDistExit) {
        self.state.queue_dist_exit(pending);
    }

    fn queue_dist_relationship_noproc(
        &mut self,
        pending: dreamvm_process::PendingDistRelationshipNoproc,
    ) {
        self.state.queue_dist_relationship_noproc(pending);
    }

    fn access_local_timer(&mut self, timer_ref: &DreamRef, now: u64, cancel: bool) -> Option<u64> {
        if cancel {
            self.state.timers_mut().cancel(timer_ref, now)
        } else {
            self.state.timers().read(timer_ref, now)
        }
    }
}

/// The store-backed half of the resident-owner seam.
///
/// Standalone `ProcessTable` and this Store-backed production context implement the same
/// resident-owner contract, and the removal walks (`exit_process` and
/// `remove_process_halted`) are written once against
/// [`ResidentOwner`](dreamvm_process::ResidentOwner) so both run the same
/// body. Nothing here is a second implementation of exit semantics: every
/// method either forwards to the same semantic callback the run slice already
/// uses, or names the store's own membership.
///
/// The context is the natural owner because the walks need both halves at
/// once. Delivery, ingest, routing and tracing reach `ProcessState` and the
/// residents together, and a value that borrowed only the resident fields
/// could not produce them at all.
impl dreamvm_process::ResidentOwner for ResidentCallbackContext<'_, '_> {
    type PreparedPostleaseReconcile = crate::resident_store::PreparedResidentReconcile;

    type PreparedOwnerLocalArrival = crate::resident_store::PreparedPendingResident;

    fn prepare_suspension_timer_release(
        &mut self,
        target: &DreamPid,
        suspender: &DreamPid,
    ) -> bool {
        if !self
            .with_resident(target, |process| {
                process.suspender_exit_releases_timers(suspender)
            })
            .unwrap_or(false)
        {
            return true;
        }
        self.prepare_general_service(target).is_ok()
    }

    fn state(&self) -> &ProcessState {
        self.state
    }

    fn state_mut(&mut self) -> &mut ProcessState {
        self.state
    }

    fn with_resident<R>(
        &self,
        pid: &DreamPid,
        visit: impl FnOnce(&dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.read_process(pid, |process| process.map(visit))
    }

    fn with_resident_mut<R>(
        &mut self,
        pid: &DreamPid,
        visit: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.write_process_by_status(pid, visit)
    }

    fn with_resident_and_state_mut<R>(
        &mut self,
        pid: &DreamPid,
        visit: impl FnOnce(&mut ProcessState, &mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        let Self {
            state, residents, ..
        } = self;
        match residents {
            ResidentAccess::Current(resident) if resident.is_current_pid(pid) => {
                Some(visit(state, resident.process_mut()))
            }
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a current operation must rejoin its resident lease")
            }
            ResidentAccess::Current(_) | ResidentAccess::Unleased(_) => None,
        }
    }

    fn queue_fiber_apply_cancel(&mut self, runner: DreamPid) {
        self.residents.queue_fiber_apply_cancel(runner);
    }

    fn commit_prepared_fiber_apply_cancels(
        &mut self,
        runners: dreamvm_resources::PreparedOwnedBatch<DreamPid>,
    ) {
        self.residents.commit_prepared_fiber_apply_cancels(runners);
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original reserved reconcile route without allocating another owner"
    )]
    fn prepare_postlease_reconcile(
        &mut self,
        request: dreamvm_process::PreparedResidentPostleaseReconcile,
    ) -> Result<Self::PreparedPostleaseReconcile, dreamvm_process::PreparedResidentPostleaseReconcile>
    {
        if let dreamvm_process::ResidentPostleaseReconcileCause::ReleaseSuspend { suspender } =
            request.cause()
        {
            let target = request.route().key().pid().clone();
            if !self.prepare_suspension_timer_release(&target, suspender) {
                return Err(request);
            }
        }
        self.residents.prepare_postlease_reconcile(request)
    }

    fn commit_postlease_reconcile(&mut self, prepared: Self::PreparedPostleaseReconcile) {
        use crate::resident_store::PreparedResidentReconcile;
        use dreamvm_process::ResidentPostleaseReconcileCause;

        match prepared {
            PreparedResidentReconcile::Semantic { address, cause } => {
                let dist_cleanup = match cause {
                    ResidentPostleaseReconcileCause::ReleaseSuspend { suspender } => {
                        self.write_exact_process_by_status(address, |process| {
                            if process
                                .rare_opt_mut()
                                .is_some_and(|rare| rare.suspenders.remove(&suspender).is_some())
                                && !process.has_suspend_hold()
                                && process.status == ProcessStatus::Suspended
                                && !process.has_suspension_timer_custody()
                            {
                                process.status = if process.pending_trap.is_some() {
                                    ProcessStatus::TrapWaiting
                                } else {
                                    ProcessStatus::Runnable
                                };
                            }
                        })
                        .expect("a prepared suspend release retains its exact resident");
                        None
                    }
                    ResidentPostleaseReconcileCause::ReleaseDistBusyHold { port } => {
                        let target = self
                            .write_exact_process_by_status(address, |process| {
                                let target = process.pid.clone();
                                let removed = process
                                    .rare_opt_mut()
                                    .is_some_and(|rare| rare.dist_busy_ports.remove(&port));
                                if removed
                                    && !process.has_suspend_hold()
                                    && process.status == ProcessStatus::Suspended
                                    && !process.has_suspension_timer_custody()
                                {
                                    process.status = if process.pending_trap.is_some() {
                                        ProcessStatus::TrapWaiting
                                    } else {
                                        ProcessStatus::Runnable
                                    };
                                }
                                target
                            })
                            .expect("a prepared distribution resume retains its exact resident");
                        Some((target, port))
                    }
                    ResidentPostleaseReconcileCause::AutoloadReady => {
                        self.write_exact_process_by_status(address, |process| {
                            if process.wake_eligible() {
                                process.status = ProcessStatus::Runnable;
                            }
                        })
                        .expect("a prepared autoload wake retains its exact resident");
                        None
                    }
                };
                if let Some((target, port)) = dist_cleanup {
                    self.state.commit_selected_dist_port_resume(&target, &port);
                }
            }
        }
    }

    fn commit_arrival_owner_claim(&mut self, claim: dreamvm_process::RoutedArrivalOwnerClaim) {
        assert_eq!(
            claim.action().route(),
            claim.route(),
            "an arrival claim retains its exact-route Action proof"
        );
        assert!(matches!(
            self.state.re_resolve_pid_route(claim.route()),
            dreamvm_process::PidRouteRelation::Current
        ));
        let prepared = self
            .residents
            .prepare_pending_pid(
                claim.route().key().pid(),
                crate::resident_store::PendingResidentKind::Action,
            )
            .expect("resident seating reserves one exact arrival Action entry");
        let installed = self
            .write_exact_process_by_status(prepared.address(), |process| {
                process.install_arrival_owner_claim(claim)
            })
            .expect("an arrival owner claim retains its exact resident");
        assert!(installed, "one ingress generation installs one owner claim");
        self.residents.commit_pending(prepared);
    }

    fn prepare_owner_local_arrival(
        &mut self,
        target: &DreamPid,
    ) -> Result<Option<crate::resident_store::PreparedPendingResident>, ()> {
        match self
            .residents
            .prepare_pending_pid(target, crate::resident_store::PendingResidentKind::Action)
        {
            Ok(prepared) => Ok(Some(prepared)),
            Err(crate::resident_store::ResidentSeatError::StaleDirectory) => Ok(None),
            Err(_) => Err(()),
        }
    }

    fn commit_prepared_owner_local_arrival(
        &mut self,
        prepared: crate::resident_store::PreparedPendingResident,
        batch: dreamvm_process::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<dreamvm_process::PreparedOwnerLocalArrivalStorage>,
    ) -> std::thread::Result<dreamvm_process::OwnerLocalArrivalCommit> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut batch = Some(batch);
            let accepted = match self.write_exact_process_by_status(prepared.address(), |process| {
                process.commit_owner_local_arrival_prepared(
                    batch.take().expect("one exact prepared local arrival"),
                    storage,
                )
            }) {
                Ok(Ok(_)) => true,
                Ok(Err(rejected)) => {
                    batch = Some(rejected);
                    false
                }
                Err(_) => false,
            };
            if accepted {
                self.residents.commit_pending(prepared);
                dreamvm_process::OwnerLocalArrivalCommit::Accepted
            } else {
                dreamvm_process::OwnerLocalArrivalCommit::Rejected(
                    batch.expect("a refused prepared arrival retains its original batch"),
                )
            }
        }))
    }

    fn commit_prepared_owner_local_arrival_with(
        &mut self,
        prepared: crate::resident_store::PreparedPendingResident,
        batch: dreamvm_process::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<dreamvm_process::PreparedOwnerLocalArrivalStorage>,
        publish: impl FnOnce() -> bool,
    ) -> std::thread::Result<dreamvm_process::OwnerLocalArrivalCommit> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut batch = Some(batch);
            let accepted = match self.write_exact_process_by_status(prepared.address(), |process| {
                process.commit_owner_local_arrival_prepared_with(
                    batch.take().expect("one exact prepared local arrival"),
                    storage,
                    publish,
                )
            }) {
                Ok(Ok(_)) => true,
                Ok(Err(rejected)) => {
                    batch = Some(rejected);
                    false
                }
                Err(_) => false,
            };
            if accepted {
                self.residents.commit_pending(prepared);
                dreamvm_process::OwnerLocalArrivalCommit::Accepted
            } else {
                dreamvm_process::OwnerLocalArrivalCommit::Rejected(
                    batch.expect("a refused prepared arrival retains its original batch"),
                )
            }
        }))
    }

    fn commit_selected_owner_local_message_with<G>(
        &mut self,
        prepared: crate::resident_store::PreparedPendingResident,
        batch: dreamvm_process::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<dreamvm_process::PreparedOwnerLocalArrivalStorage>,
        force_fragment: bool,
        publish: impl FnOnce() -> Option<G>,
        accepted: &mut Option<dreamvm_process::InboxMessageDataMode>,
    ) -> std::thread::Result<dreamvm_process::OwnerLocalArrivalCommit> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut batch = Some(batch);
            let published =
                match self.write_exact_process_by_status(prepared.address(), |process| {
                    process.commit_selected_owner_local_message_with(
                        batch.take().expect("one exact local message"),
                        storage,
                        force_fragment,
                        publish,
                        accepted,
                    )
                }) {
                    Ok(Ok(_)) => true,
                    Ok(Err(rejected)) => {
                        batch = Some(rejected);
                        false
                    }
                    Err(_) => false,
                };
            if published {
                self.residents.commit_pending(prepared);
                dreamvm_process::OwnerLocalArrivalCommit::Accepted
            } else {
                dreamvm_process::OwnerLocalArrivalCommit::Rejected(
                    batch.expect("a refused local arrival retains its batch"),
                )
            }
        }))
    }

    fn commit_owner_local_arrival(
        &mut self,
        target: &DreamPid,
        batch: dreamvm_process::PreparedOwnerLocalArrivalBatch,
    ) -> std::thread::Result<dreamvm_process::OwnerLocalArrivalCommit> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let prepared = match self
                .residents
                .prepare_pending_pid(target, crate::resident_store::PendingResidentKind::Action)
            {
                Ok(prepared) => prepared,
                Err(_) => {
                    return dreamvm_process::OwnerLocalArrivalCommit::Rejected(batch);
                }
            };
            let address = prepared.address();
            let mut batch = Some(batch);
            let accepted = match self.write_exact_process_by_status(address, |process| {
                process.commit_owner_local_arrival(
                    batch
                        .take()
                        .expect("one exact local arrival retains its prepared batch"),
                )
            }) {
                Ok(Ok(_new_claim)) => true,
                Ok(Err(rejected)) => {
                    batch = Some(rejected);
                    false
                }
                Err(_) => false,
            };
            if accepted {
                self.residents.commit_pending(prepared);
                dreamvm_process::OwnerLocalArrivalCommit::Accepted
            } else {
                dreamvm_process::OwnerLocalArrivalCommit::Rejected(
                    batch.expect("a refused local arrival returns its exact prepared batch"),
                )
            }
        }))
    }

    fn home_is_local(&self, target: &DreamPid) -> bool {
        Self::target_is_home_local(self, None, target)
    }

    fn install_pending_trap(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> bool {
        // Preflight the publication before the write, exactly as parked
        // introspection does: the address has to resolve while the resident is
        // certainly seated, so the mutation cannot be left published against a
        // slot the store then refuses.
        let Ok(prepared) = self
            .residents
            .prepare_pending_pid(pid, crate::resident_store::PendingResidentKind::Trap)
        else {
            return false;
        };
        let parked = self.write_process_by_status(pid, |process| {
            process.status = ProcessStatus::TrapWaiting;
            process.pending_trap = Some(future);
        });
        if parked.is_none() {
            return false;
        }
        self.residents.commit_pending(prepared);
        true
    }

    fn publish_spawn_intent(&mut self, pid: &DreamPid) {
        let Ok(prepared) = self
            .residents
            .prepare_pending_pid(pid, crate::resident_store::PendingResidentKind::Spawn)
        else {
            return;
        };
        self.residents.commit_pending(prepared);
    }

    fn pids_with_pending_traps(&mut self) -> Vec<DreamPid> {
        self.residents
            .pending_pids(crate::resident_store::PendingResidentKind::Trap)
    }

    fn pids_with_pending_introspect(&mut self) -> Vec<DreamPid> {
        self.residents
            .pending_pids(crate::resident_store::PendingResidentKind::Introspect)
    }

    fn pids_with_spawn_intents(&mut self) -> Vec<DreamPid> {
        self.residents
            .pending_pids(crate::resident_store::PendingResidentKind::Spawn)
    }

    fn publish_pending_trap(&mut self, pid: &DreamPid) -> bool {
        Self::publish_pending_trap(self, pid)
    }

    fn monitor_by_name(
        &mut self,
        observer: &DreamPid,
        name: &AtomIndex,
        monitor_ref: DreamRef,
    ) -> bool {
        let Some(RegName::Pid(target)) = self.state.whereis_name(name) else {
            return false;
        };
        if Self::monitor(self, observer, &target, monitor_ref, Some(name.clone())).is_none() {
            return false;
        }
        true
    }
}

#[cfg(feature = "beam")]
impl ResidentCallbackContext<'_, '_> {
    fn with_selected_relationship_process<R>(
        &self,
        read: impl FnOnce(&dreamvm_process::Process) -> R,
    ) -> R {
        self.residents
            .with_current_read(|scope| read(scope.process()))
            .expect("selected relationships retain the current resident")
    }

    fn with_selected_relationship_process_mut<R>(
        &mut self,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> R {
        self.residents
            .with_current_mut(write)
            .expect("selected relationships retain the current resident")
    }

    pub(crate) fn monitor_target_is_live(&self, target: &DreamPid) -> bool {
        self.read_process(target, |process| {
            process.map(|process| {
                !matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                )
            })
        })
        .unwrap_or_else(|| self.state.live_set_handle().contains(target))
    }

    pub(crate) fn pending_local_monitor_for(
        &self,
        target: &DreamPid,
    ) -> Option<(DreamRef, DreamPid, Option<AtomIndex>)> {
        self.residents.with_current_read(|scope| {
            let process = scope.process();
            let rare = process.rare_opt()?;
            let reference = rare.pending_local_monitor.as_ref()?;
            let origin = rare.monitors_out.get(reference)?;
            if origin.process_pid() != Some(target) {
                return None;
            }
            let name = match origin {
                OutgoingMonitorTarget::Name { name, .. } => Some(name.clone()),
                _ => None,
            };
            Some((reference.clone(), process.pid.clone(), name))
        })?
    }

    /// Retire the original parked marker after its complete publication wins.
    pub(crate) fn commit_pending_local_monitor_publication(&mut self, reference: &DreamRef) {
        self.with_selected_relationship_process_mut(|process| {
            let rare = process.rare_mut();
            assert_eq!(rare.pending_local_monitor.as_ref(), Some(reference));
            rare.pending_local_monitor = None;
        });
    }

    pub(crate) fn prepare_message_pending_monitor(
        &self,
        delivery: &mut dreamvm_process::PreparedResidentSignalDelivery,
    ) -> Result<Option<DreamRef>, ()> {
        let Some((reference, observer, name)) =
            self.pending_local_monitor_for(delivery.destination_pid())
        else {
            return Ok(None);
        };
        if !self.monitor_target_is_live(delivery.destination_pid()) {
            return Ok(None);
        }
        delivery.prepend_process_monitor(reference.clone(), observer, name)?;
        Ok(Some(reference))
    }

    pub(crate) fn commit_message_with_pending_monitor(
        &mut self,
        delivery: dreamvm_process::PreparedResidentSignalDelivery,
        reference: Option<DreamRef>,
    ) -> std::thread::Result<Result<bool, dreamvm_process::PreparedResidentSignalDelivery>> {
        if reference.is_none() {
            return dreamvm_process::commit_prepared_resident_signal_delivery(self, delivery)
                .map(Ok);
        }
        match dreamvm_process::commit_prepared_resident_delivery_recover(self, delivery)? {
            Ok(accepted) => {
                if accepted {
                    self.with_selected_relationship_process_mut(|process| {
                        let rare = process.rare_mut();
                        assert_eq!(rare.pending_local_monitor, reference);
                        rare.pending_local_monitor = None;
                    });
                }
                Ok(Ok(accepted))
            }
            // The exact invisible prefix keeps its admitted cohort through
            // refusal. Preparation is idempotent for this same identity, so a
            // retry after trace publication needs no replacement allocation.
            Err(delivery) if !self.monitor_target_is_live(delivery.destination_pid()) => {
                // A target that closed after the prefix committed cannot
                // reopen this admission. Retire the original completed source
                // through the same terminal used by an ordinary dead send.
                dreamvm_process::commit_prepared_resident_signal_delivery(self, delivery).map(Ok)
            }
            Err(delivery) => Ok(Err(delivery)),
        }
    }

    pub(crate) fn commit_selected_message_with_pending_monitor<G>(
        &mut self,
        delivery: dreamvm_process::PreparedResidentSignalDelivery,
        reference: Option<DreamRef>,
        force_fragment: bool,
        publish: impl FnOnce() -> Option<G>,
        accepted: &mut Option<dreamvm_process::InboxMessageDataMode>,
    ) -> std::thread::Result<Result<bool, dreamvm_process::PreparedResidentSignalDelivery>> {
        let result = if delivery.is_signal_delivery() {
            dreamvm_process::commit_selected_resident_alias_delivery(
                self, delivery, publish, accepted,
            )
        } else {
            dreamvm_process::commit_selected_resident_message_delivery_with(
                self,
                delivery,
                force_fragment,
                publish,
                accepted,
            )
        };
        if accepted.is_some()
            && let Some(reference) = reference
        {
            self.commit_pending_local_monitor_publication(&reference);
        }
        result
    }

    /// Couple the parked request to an admitted ordered process signal.
    /// A dead-target fallback carries its DOWN on the caller's same batch.
    pub(crate) fn commit_signal_with_pending_monitor(
        &mut self,
        mut delivery: dreamvm_process::PreparedResidentSignalDelivery,
        peer: Option<&DreamPid>,
        permit: Option<&dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        sender_commit: impl FnOnce(&mut Self),
    ) -> std::thread::Result<dreamvm_process::PreparedResidentLinkDeliveryCommit> {
        use dreamvm_process::PreparedResidentLinkDeliveryCommit as Outcome;
        let pending =
            self.pending_local_monitor_for(peer.unwrap_or_else(|| delivery.destination_pid()));
        let notification = pending
            .as_ref()
            .is_some_and(|(_, observer, _)| delivery.destination_pid() == observer);
        if let Some((reference, observer, name)) = &pending {
            let admitted = if notification {
                let object = self.with_selected_relationship_process(|process| {
                    let origin = process
                        .rare_opt()
                        .unwrap()
                        .monitors_out
                        .get(reference)
                        .unwrap();
                    match origin {
                        OutgoingMonitorTarget::Pid(target) => {
                            dreamvm_process::MonitorObject::Pid(target.clone())
                        }
                        OutgoingMonitorTarget::Name { name, node, .. } => {
                            dreamvm_process::MonitorObject::Name {
                                name: name.clone(),
                                node: node.clone(),
                            }
                        }
                        _ => unreachable!("a parked monitor targets one local process"),
                    }
                });
                delivery.prepend_process_monitor_down(reference.clone(), object)
            } else {
                delivery.prepend_process_monitor(reference.clone(), observer.clone(), name.clone())
            };
            if admitted.is_err() {
                return Ok(Outcome::Retry(delivery));
            }
        }
        let reference = pending.as_ref().map(|(reference, _, _)| reference.clone());
        let outcome = dreamvm_process::commit_prepared_rootless_signal_delivery_with(
            self,
            delivery,
            permit,
            |owner| {
                if let Some(reference) = reference {
                    owner.with_selected_relationship_process_mut(|process| {
                        let rare = process.rare_mut();
                        assert_eq!(rare.pending_local_monitor.as_ref(), Some(&reference));
                        rare.pending_local_monitor = None;
                    });
                    if notification {
                        owner.residents.request_self_signal_drain();
                    }
                }
                sender_commit(owner);
            },
        )?;
        Ok(match outcome {
            Outcome::Settled => Outcome::Settled,
            Outcome::Rejected(mut delivery) => {
                if pending.is_some() {
                    delivery.remove_process_monitor_prefix();
                }
                Outcome::Rejected(delivery)
            }
            Outcome::Retry(mut delivery) => {
                if pending.is_some() {
                    delivery.remove_process_monitor_prefix();
                }
                Outcome::Retry(delivery)
            }
            Outcome::Revoked(mut delivery) => {
                if pending.is_some() {
                    delivery.remove_process_monitor_prefix();
                }
                Outcome::Revoked(delivery)
            }
        })
    }

    /// Publish the logical turn's parked MONITOR, optionally only to one peer.
    /// The original origin remains the retry source until Action admission and
    /// publication succeed. A lease restoration does not call this terminal.
    pub(crate) fn flush_pending_local_monitor(
        &mut self,
        peer: Option<&DreamPid>,
    ) -> Result<(), ()> {
        let Some(observer) = self
            .residents
            .with_current_read(|scope| scope.process().pid.clone())
        else {
            return Ok(());
        };
        self.flush_pending_local_monitor_for(&observer, peer)
    }

    pub(crate) fn flush_pending_local_monitor_for(
        &mut self,
        observer: &DreamPid,
        peer: Option<&DreamPid>,
    ) -> Result<(), ()> {
        let Some((reference, origin)) = self.write_process(observer, |process| {
            let rare = process?.rare_opt()?;
            let reference = rare.pending_local_monitor.as_ref()?;
            Some((reference.clone(), rare.monitors_out.get(reference).cloned()))
        }) else {
            return Ok(());
        };
        let Some(origin) = origin else {
            self.write_process(observer, |process| {
                if let Some(rare) = process.and_then(|process| process.rare_opt_mut()) {
                    rare.pending_local_monitor = None;
                }
            });
            return Ok(());
        };
        let (target, name, object) = match origin {
            OutgoingMonitorTarget::Pid(target) => (
                target.clone(),
                None,
                dreamvm_process::signal_queue::MonitorObject::Pid(target),
            ),
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: Some(target),
            } => (
                target,
                Some(name.clone()),
                dreamvm_process::signal_queue::MonitorObject::Name { name, node },
            ),
            _ => unreachable!("only a resolved local process monitor can remain pending"),
        };
        if peer.is_some_and(|peer| peer != &target) {
            return Ok(());
        }
        // A retained route is not liveness: closing local bodies and their
        // ingress may outlive the process. OTP looks up the process at flush.
        let route = if self.monitor_target_is_live(&target) {
            self.state.prepare_resident_delivery_route(&target)?
        } else {
            None
        };
        let mut dead_target = route.is_none();
        let delivery = match route {
            Some(route) => route.prepare_process_monitor_with_name(
                reference.clone(),
                observer.clone(),
                name,
            )?,
            None => self
                .prepare_selected_process_monitor_down(
                    observer,
                    &reference,
                    object.clone(),
                    erly_symbols::Atom::known("noproc"),
                )
                .map_err(|_| ())?,
        };
        let delivered = match delivery.prepare_signal_commit(self)? {
            Some(publication) => publication.commit(self).map_err(|incident| {
                crate::host_attachment::retire_panic_contained(incident);
            })?,
            None => false,
        };
        if !delivered {
            if dead_target {
                return Err(());
            }
            // Terminal preparation can seal ingress before the directory
            // withdraws its live route. Rejection proves that this MONITOR
            // cannot join the peer's exit fanout, even if it still looks live.
            let down = self
                .prepare_selected_process_monitor_down(
                    observer,
                    &reference,
                    object,
                    erly_symbols::Atom::known("noproc"),
                )
                .map_err(|_| ())?;
            let publication = down.prepare_signal_commit(self)?.ok_or(())?;
            if !publication.commit(self).map_err(|incident| {
                crate::host_attachment::retire_panic_contained(incident);
            })? {
                return Err(());
            }
            dead_target = true;
        }
        self.write_process(observer, |process| {
            if let Some(rare) = process.and_then(|process| process.rare_opt_mut()) {
                assert_eq!(rare.pending_local_monitor.as_ref(), Some(&reference));
                rare.pending_local_monitor = None;
            }
        });
        if dead_target && self.residents.is_current_pid(observer) {
            // proc_queue_signal answers a replaced or explicitly flushed
            // pending MONITOR using this current sender, unlike a missing-name
            // DOWN whose NULL sender does not authorize a caller self-fetch.
            self.residents.request_self_signal_drain();
        }
        Ok(())
    }

    /// Freeze one name resolution and reserve every monitor publication before
    /// the lexical reference terminal or either relationship half is visible.
    pub(crate) fn prepare_selected_process_monitor(
        &mut self,
        reference: &DreamRef,
        target: dreamvm_process::process_bif::SelectedMonitorTarget,
        vm_registries: Option<&dreamvm_bif_erlang::VmRegistries>,
    ) -> Result<PreparedSelectedProcessMonitor, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        use dreamvm_process::process_bif::SelectedMonitorTarget as Target;
        use dreamvm_process::signal_queue::MonitorObject;
        if matches!(&target, Target::TimeOffset) {
            self.with_selected_relationship_process_mut(|process| {
                process.try_reserve_selected_process_monitor_origin()
            })
            .map_err(|_| Failure::TerminalInstall)?;
            return Ok(PreparedSelectedProcessMonitor::TimeOffset);
        }
        let observer = self.with_selected_relationship_process(|process| process.pid.clone());
        let local_node = self.state.local_node();
        let (resolved, object, origin, remote_node, _registered_name) = match target {
            Target::TimeOffset => unreachable!("persistent clock target prepared above"),
            Target::Pid(pid) => {
                let local = pid.local_parts(self.state.identity_domain()).is_some();
                let peer = (!local && pid.node_atom() != local_node).then(|| pid.node_atom());
                (
                    local.then(|| pid.clone()),
                    MonitorObject::Pid(pid.clone()),
                    OutgoingMonitorTarget::Pid(pid),
                    peer,
                    None,
                )
            }
            Target::Name { name, node } => {
                let name = AtomIndex::pack(name, 0, 0);
                let node_index = AtomIndex::pack(node.clone(), 0, 0);
                let resolved = if node == local_node {
                    match self.state.whereis_name(&name) {
                        Some(RegName::Pid(pid)) => Some(pid),
                        _ => None,
                    }
                } else {
                    None
                };
                let object = MonitorObject::Name {
                    name: name.clone(),
                    node: node_index.clone(),
                };
                let origin = OutgoingMonitorTarget::Name {
                    name: name.clone(),
                    node: node_index,
                    resolved_local_pid: resolved.clone(),
                };
                (
                    resolved,
                    object,
                    origin,
                    (node != local_node).then_some(node),
                    Some(name),
                )
            }
        };
        if resolved.as_ref() == Some(&observer) {
            // OTP bif.c::monitor takes its done arm for the caller itself.
            return Ok(PreparedSelectedProcessMonitor::SelfTarget);
        }
        self.with_selected_relationship_process_mut(|process| {
            process.try_reserve_selected_process_monitor_origin()
        })
        .map_err(|_| Failure::TerminalInstall)?;
        if let Some(node) = remote_node {
            let connectable = self.state.has_distribution_identity()
                && node.as_str() != "nonode@nohost"
                && erly_symbols::NodeName::parse(node.as_str()).is_ok();
            if !connectable {
                let down = self.prepare_selected_process_monitor_down(
                    &observer,
                    reference,
                    object,
                    erly_symbols::Atom::known("noconnection"),
                )?;
                return Ok(PreparedSelectedProcessMonitor::Immediate { origin, down });
            }
            let vm = vm_registries.ok_or(Failure::Dispatch)?;
            let connect = if vm.connected_node_entry(&node).is_none() {
                Some(
                    vm.connect_state
                        .prepare_auto_connect(
                            erly_symbols::NodeName::parse(node.as_str())
                                .expect("connectable node parsed before any publication"),
                        )
                        .map_err(|_| Failure::TerminalInstall)?,
                )
            } else {
                None
            };
            let dist_target = match &origin {
                OutgoingMonitorTarget::TimeOffset => unreachable!(
                    "clock target returns before process resolution and distribution admission"
                ),
                OutgoingMonitorTarget::Pid(pid) => {
                    dreamvm_process::DistMonitorTarget::Pid(pid.clone())
                }
                OutgoingMonitorTarget::Name { name, node, .. } => {
                    dreamvm_process::DistMonitorTarget::Name {
                        name: name.atom().clone(),
                        node: node.atom().clone(),
                    }
                }
            };
            let admission = self
                .state
                .prepare_selected_dist_monitor(dreamvm_process::PendingDistMonitor {
                    connection_epoch: None,
                    watcher: observer,
                    target: dist_target,
                    ref_: reference.clone(),
                })
                .map_err(|_| Failure::TerminalInstall)?;
            return Ok(PreparedSelectedProcessMonitor::Remote {
                origin,
                admission,
                connect,
            });
        }
        let Some(_target) = resolved else {
            let down = self.prepare_selected_process_monitor_down(
                &observer,
                reference,
                object,
                erly_symbols::Atom::known("noproc"),
            )?;
            return Ok(PreparedSelectedProcessMonitor::Immediate { origin, down });
        };
        // OTP parks a local process MONITOR before looking up its target.
        // The target can disappear before this logical turn publishes it.
        Ok(PreparedSelectedProcessMonitor::Local { origin })
    }

    fn prepare_selected_process_monitor_down(
        &mut self,
        observer: &DreamPid,
        reference: &DreamRef,
        object: dreamvm_process::signal_queue::MonitorObject,
        reason: erly_symbols::Atom,
    ) -> Result<
        dreamvm_process::PreparedResidentSignalDelivery,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        let route = self
            .state
            .prepare_resident_delivery_route(observer)
            .map_err(|_| Failure::TerminalInstall)?
            .ok_or(Failure::Dispatch)?;
        let mut roles = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1)
            .map_err(|_| Failure::TerminalInstall)?;
        roles.push(OwnedTerm::portable_atom(reason));
        let roles = dreamvm_term::OwnedTermCohort::from_preallocated(roles)
            .expect("one preallocated monitor reason forms an exact cohort");
        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
            reference.clone(),
            object,
            roles,
        )
        .expect("one monitor DOWN retains its exact reason role");
        route
            .prepare_signal_recipe_recover(recipe)
            .map_err(|_| Failure::TerminalInstall)
    }

    fn commit_selected_process_monitor_origin(
        &mut self,
        reference: DreamRef,
        origin: OutgoingMonitorTarget,
    ) {
        self.with_selected_relationship_process_mut(|process| match origin {
            OutgoingMonitorTarget::TimeOffset => {
                process.commit_selected_time_offset_monitor_origin(reference)
            }
            OutgoingMonitorTarget::Pid(target) => {
                process.commit_selected_process_monitor_origin(reference, target)
            }
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: Some(target),
            } => process.commit_selected_local_name_monitor_origin(reference, name, node, target),
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: None,
            } => process.commit_selected_process_name_monitor_origin(reference, name, node),
        });
    }

    pub(crate) fn commit_selected_process_monitor(
        &mut self,
        reference: DreamRef,
        setup: PreparedSelectedProcessMonitor,
        clock_cohort: Option<&mut dreamvm_process::clock_monitor::ClockMonitorRegistryGuard<'_>>,
    ) -> Result<(), ()> {
        match setup {
            PreparedSelectedProcessMonitor::TimeOffset => {
                let cohort =
                    clock_cohort.expect("clock monitor terminal retains its admitted cohort");
                let observer =
                    self.with_selected_relationship_process(|process| process.pid.clone());
                self.with_selected_relationship_process_mut(|process| {
                    process.commit_selected_time_offset_monitor_origin(reference.clone());
                });
                cohort.insert_prepared(dreamvm_process::clock_monitor::ClockMonitorLocator {
                    observer,
                    reference,
                });
                Ok(())
            }
            PreparedSelectedProcessMonitor::SelfTarget => Ok(()),
            PreparedSelectedProcessMonitor::Immediate { origin, down } => {
                self.commit_selected_process_monitor_origin(reference, origin);
                dreamvm_process::commit_prepared_resident_signal_delivery(self, down)
                    .map_err(|_| ())?;
                // OTP queues this DOWN with no current-process sender. It is
                // available to receive, but does not force self introspection
                // to fetch a signal that was not sent by the caller.
                Ok(())
            }
            PreparedSelectedProcessMonitor::Remote {
                origin,
                admission,
                connect,
            } => {
                self.commit_selected_process_monitor_origin(reference, origin);
                if let Some(connect) = connect {
                    connect.commit();
                }
                self.state.commit_selected_dist_monitor(admission);
                Ok(())
            }
            PreparedSelectedProcessMonitor::Local { origin } => {
                self.commit_selected_process_monitor_origin(reference.clone(), origin);
                self.with_selected_relationship_process_mut(|process| {
                    let rare = process.rare_mut();
                    assert!(rare.pending_local_monitor.is_none());
                    rare.pending_local_monitor = Some(reference);
                });
                Ok(())
            }
        }
    }

    pub(crate) fn prepare_selected_process_monitor_options(
        &mut self,
        reference: &DreamRef,
        options: dreamvm_process::process_bif::SelectedProcessMonitorOptions,
        tag: Option<OwnedTerm>,
        self_target: bool,
    ) -> Result<PreparedSelectedProcessMonitorOptions, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_process::SelectedLocalSpawnAliasMode as Mode;
        let alias_mode = match options.alias {
            Some(Mode::Demonitor) => Some(dreamvm_process::AliasMonitorMode::Demonitor),
            Some(Mode::ReplyDemonitor) => Some(dreamvm_process::AliasMonitorMode::ReplyDemonitor),
            _ => None,
        };
        self.with_selected_relationship_process_mut(|process| {
            process.try_reserve_selected_local_spawn_parent(
                false,
                false,
                false,
                options.priority && !self_target,
                tag.is_some(),
                alias_mode.is_some(),
            )
        })
        .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)?;
        let alias = if options.alias.is_some() {
            Some(
                dreamvm_process::reserve_selected_process_alias_options(
                    &self.state.alias_registry_handle(),
                    reference.clone(),
                    self.with_selected_relationship_process(|process| process.pid.clone()),
                    options.priority,
                    false,
                )
                .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)?,
            )
        } else {
            None
        };
        Ok(PreparedSelectedProcessMonitorOptions {
            priority: options.priority && !self_target,
            tag,
            alias_mode,
            alias,
        })
    }

    pub(crate) fn prepare_selected_process_demonitor(
        &mut self,
        reference: Option<DreamRef>,
        flush: bool,
    ) -> Result<PreparedSelectedProcessBifRelationship, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure;
        if reference.as_ref().is_some_and(|reference| {
            self.with_selected_relationship_process(|process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.pending_local_monitor.as_ref() == Some(reference))
            })
        }) {
            return Ok(PreparedSelectedProcessBifRelationship::Demonitor {
                reference,
                target: None,
                delivery: None,
                distribution: None,
            });
        }
        let origin = reference.as_ref().and_then(|reference| {
            self.with_selected_relationship_process(|process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.monitors_out.get(reference))
                    .cloned()
            })
        });
        if matches!(&origin, Some(OutgoingMonitorTarget::TimeOffset)) {
            return Ok(
                PreparedSelectedProcessBifRelationship::TimeOffsetDemonitor {
                    reference: reference.expect("clock origin retains its reference"),
                    flush,
                },
            );
        }
        let (target, distribution) = match origin {
            Some(OutgoingMonitorTarget::Pid(target))
                if target.local_parts(self.state.identity_domain()).is_none() =>
            {
                let observer =
                    self.with_selected_relationship_process(|process| process.pid.clone());
                let admission = self
                    .state
                    .prepare_selected_dist_demonitor(dreamvm_process::PendingDistDemonitor {
                        watcher: observer,
                        target: dreamvm_process::DistMonitorTarget::Pid(target),
                        ref_: reference
                            .as_ref()
                            .expect("an origin retains its reference")
                            .clone(),
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                (None, Some(admission))
            }
            Some(OutgoingMonitorTarget::Name { name, node, .. })
                if node.atom() != &self.state.local_node() =>
            {
                let observer =
                    self.with_selected_relationship_process(|process| process.pid.clone());
                let admission = self
                    .state
                    .prepare_selected_dist_demonitor(dreamvm_process::PendingDistDemonitor {
                        watcher: observer,
                        target: dreamvm_process::DistMonitorTarget::Name {
                            node: node.into(),
                            name: name.into(),
                        },
                        ref_: reference
                            .as_ref()
                            .expect("an origin retains its reference")
                            .clone(),
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                (None, Some(admission))
            }
            Some(OutgoingMonitorTarget::Pid(target)) => (Some(target), None),
            Some(OutgoingMonitorTarget::Name {
                resolved_local_pid, ..
            }) => (resolved_local_pid, None),
            Some(OutgoingMonitorTarget::TimeOffset) => {
                unreachable!("clock withdrawal prepared above")
            }
            None => (None, None),
        };
        let (target, delivery) = match target {
            Some(target) if dreamvm_process::ResidentOwner::home_is_local(self, &target) => {
                (Some(target), None)
            }
            Some(target) => {
                let delivery = self
                    .state
                    .prepare_resident_delivery_route(&target)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                    .map(|route| {
                        route.prepare_process_demonitor(
                            reference
                                .as_ref()
                                .expect("an origin retains its reference")
                                .clone(),
                        )
                    })
                    .transpose()
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                // An absent route means the target already exited.
                (None, delivery)
            }
            None => (None, None),
        };
        Ok(PreparedSelectedProcessBifRelationship::Demonitor {
            reference,
            target,
            delivery,
            distribution,
        })
    }

    pub(crate) fn commit_selected_process_relationship(
        &mut self,
        relationship: PreparedSelectedProcessBifRelationship,
        clock_cohort: Option<&mut dreamvm_process::clock_monitor::ClockMonitorRegistryGuard<'_>>,
    ) -> Result<(), ()> {
        match relationship {
            PreparedSelectedProcessBifRelationship::Monitor {
                reference,
                setup,
                options,
            } => {
                if matches!(&setup, PreparedSelectedProcessMonitor::Local { .. }) {
                    // The replacement origin, return and option storage are
                    // admitted. After this flush the new pending-slot install
                    // cannot refuse or leave a partially installed alias.
                    self.flush_pending_local_monitor(None)?;
                }
                let PreparedSelectedProcessMonitorOptions {
                    priority,
                    tag,
                    alias_mode,
                    alias,
                } = options;
                if let Some(alias) = alias {
                    assert!(
                        alias.commit(),
                        "a running monitor caller retains its alias seat"
                    );
                }
                if priority || tag.is_some() || alias_mode.is_some() {
                    self.with_selected_relationship_process_mut(|process| {
                        let rare = process.rare_mut();
                        if priority {
                            rare.priority_monitors_out.insert(reference.clone());
                        }
                        if let Some(tag) = tag {
                            rare.selected_monitor_tags.insert(reference.clone(), tag);
                        }
                        if let Some(mode) = alias_mode {
                            rare.alias_monitors_out.insert(reference.clone(), mode);
                        }
                    });
                }
                self.commit_selected_process_monitor(reference, setup, clock_cohort)
            }
            PreparedSelectedProcessBifRelationship::Demonitor {
                reference,
                target,
                delivery,
                distribution,
            } => {
                if let Some(distribution) = distribution {
                    self.state.commit_selected_dist_demonitor(distribution);
                }
                if let Some(delivery) = delivery {
                    let peer = delivery.destination_pid().clone();
                    match self
                        .commit_signal_with_pending_monitor(delivery, None, None, |_| {})
                        .map_err(|_| ())?
                    {
                        dreamvm_process::PreparedResidentLinkDeliveryCommit::Settled => {}
                        dreamvm_process::PreparedResidentLinkDeliveryCommit::Rejected(_) => {
                            self.flush_pending_local_monitor(Some(&peer))?
                        }
                        _ => return Err(()),
                    }
                } else if let Some(target) = &target {
                    // The direct existing target withdrawal cannot refuse.
                    self.flush_pending_local_monitor(Some(target))?;
                }
                if let Some(reference) = reference {
                    let observer =
                        self.with_selected_relationship_process(|process| process.pid.clone());
                    ResidentCallbackContext::commit_selected_process_demonitor(
                        self,
                        &observer,
                        target.as_ref(),
                        &reference,
                    );
                }
                Ok(())
            }
            _ => unreachable!("only selected process monitor relationships enter this consumer"),
        }
    }
}

pub(crate) fn snapshot_resident_process(
    domain: &dreamvm_term::VmIdentityDomain,
    names: &HashMap<(u32, u32), AtomIndex>,
    process: &dreamvm_process::Process,
    live_words: u64,
) -> dreamvm_process::ProcessSnapshot {
    let local_key = process.pid.local_parts(domain);
    let status = match process.status {
        ProcessStatus::Created => "Created",
        ProcessStatus::Runnable => "Runnable",
        ProcessStatus::Running => "Running",
        ProcessStatus::Waiting => "Waiting",
        ProcessStatus::TrapWaiting => "TrapWaiting",
        ProcessStatus::Hibernated => "Hibernated",
        ProcessStatus::Suspended => "Suspended",
        ProcessStatus::Exiting(_) => "Exiting",
        ProcessStatus::Exited => "Exited",
    };
    dreamvm_process::ProcessSnapshot {
        pid: process.pid.to_erly().to_string(),
        registered_name: local_key
            .as_ref()
            .and_then(|key| names.get(key))
            .map(|name| name.atom().as_str().to_owned()),
        state: status.to_owned(),
        message_queue_len: process.inbox.message_len() as u64,
        spawned_as: process
            .initial_call
            .as_ref()
            .map(|(module, function, arity)| {
                format!(
                    "{}:{}/{}",
                    module.atom().as_str(),
                    function.atom().as_str(),
                    arity
                )
            }),
        reductions: process.reductions,
        stack_heap_words: if local_key.is_some() { live_words } else { 0 },
    }
}
