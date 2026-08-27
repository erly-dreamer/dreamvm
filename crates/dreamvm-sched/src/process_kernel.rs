//! Process ownership shared by native-only and BEAM-capable runtimes.

use std::cell::Cell;
use std::collections::HashMap;
#[cfg(not(feature = "beam"))]
use std::future::Future;
#[cfg(not(feature = "beam"))]
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(feature = "beam"))]
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_error::MailboxAwait;
use dreamvm_fiber::{Desire, FiberFuture, Resume, TimerDeadline};
#[cfg(feature = "beam")]
use dreamvm_node_substrate::{
    BreakInfoEntry, BreakInfoKind, BreakInfoQueryAggregation, LargestProcessMemoryAggregation,
    MemoryQueryAggregation, ProcessListQueryAggregation, SystemInfoQueryAggregation,
    SystemInfoShared,
};
use dreamvm_node_substrate::{
    EvalHandle, EvalPending, HostMonitorTarget, HostOp, LiveNodeIdentity, ProcessEffectError,
    ProcessEffectOutcome, ReplyScope, SendDest, SubstrateQuery, SupervisedHostTaskOutcome,
    SupervisedHostTaskRole,
};
#[cfg(feature = "beam")]
use dreamvm_process::ProcessStateRootAuthorities;
#[cfg(test)]
use dreamvm_process::ProcessTable;
#[cfg(feature = "beam")]
use dreamvm_process::ResidentCallbackBackend;
#[cfg(feature = "beam")]
use dreamvm_process::signal_queue::SystemTaskKind;
use dreamvm_process::signal_queue::{Signal, down_message_with_object};
use dreamvm_process::{
    CurrentResident, LocalPidKey, ResidentCallbacks, ResidentOps, ResidentSemanticCallbacks,
};
use dreamvm_process::{
    ExitReason, ExitStatusReason, MailboxAwaitResolution, MailboxAwaitState, MonitorRef, MsgToken,
    NameRegError, PendingWorkDefaultsStore, PendingWorkLimits, ProcessLimit, ProcessServices,
    ProcessState, ProcessStatus, RegName, ResidentCloseClaim, ResidentMessageAdmission,
    ResidentOwner, ResidentRetirement, SignalDispatch, SpawnDefaultsStore, SpawnOpts,
};
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
use dreamvm_process::{
    PrevalidatedResidentStagedPublication, ResidentInboxPublicationInstallFailure,
    SchedulerResidentInboxPostcommitPublication,
};
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ResidentRootlessStagedFrontPreparation, StagedEntry};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::RustPanicMessage;
use dreamvm_resources::cross_sched::{
    CrossSchedSignal, MigrationOverride, MigrationOverrideReservationError,
};
use dreamvm_resources::{CrossSchedulerActivity, ResourceOwner, ResourceOwnerRegistry};
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
use dreamvm_resources::{OwnedMessageEnvelope, OwnedMessagePayload, StagedToken};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as DreamPid, Ref as DreamRef, ReprView, Term};
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ExecutionWord, OwnedBinaryBytes, OwnedTerm, SchedulerTermLease};
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
use dreamvm_term::{PreparedTermBuildPlan, RegionSetPinnedTerm, RegionSetTermBuildRejection};
#[cfg(test)]
use erly_symbols::Pid as ErlPid;
#[cfg(not(feature = "beam"))]
use futures_util::task::noop_waker_ref;

use crate::SpawnChildRequest;
use crate::host_attachment::{
    CommittedActiveHostAttachment, CommittedPendingHostAttachment, DetachedHostAttachment,
    HostAttachmentKey, HostAttachmentStore, HostTerminalSelection, PreparedActiveHostAttachment,
    PreparedHostAttachment, PreparedHostTerminalAttachment,
};
use crate::resident_store::ActiveBeamResidentScope;
#[cfg(feature = "beam")]
use crate::resident_store::PendingResidentKind;
use crate::resident_store::{
    ActiveExecution, CurrentResidentProjection, FiberAttachmentGeneration, FiberAttachmentKey,
    InitialMembership, PeerDisposition, PreparedPendingResident, ResidentBody, ResidentExecution,
    ResidentExecutionKind, ResidentSeatError, ResidentStore, ResidentTerminalAttachment, RunLease,
};
#[cfg(feature = "beam")]
use crate::resident_store::{BeamResidentStoreRootAuthority, TasklessResidentStoreRootAuthority};
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
use crate::root_inventory::RunningRootInventory;
#[cfg(feature = "beam")]
use crate::root_inventory::{RootCountPlan, RootInventory, RootScope};
#[cfg(feature = "beam")]
use crate::{LatencyPolicy, Task};

/// Capacity and per-pass drain limit for untrusted host ingress.
///
/// Trusted runtime hosts use an unbounded channel because their operation rate
/// is controlled by the scheduler. Application-facing handles use this bounded
/// lane so a producer which outruns the VM waits instead of growing memory or
/// extending one scheduler pass without limit.
pub(crate) const EXTERNAL_INGRESS_BOUND: usize = 1024;

/// Stack-only L7 callback context for one exact resident lease.
///
/// Production run slices construct this from the exact withdrawn resident;
/// boundary work constructs it from the same store with no current lease.
///
/// The two halves are disjoint fields, so the borrow checker alone separates
/// the resident-independent state from the resident owner: shared callbacks
/// receive `&Self` and reach the lease's read surface, mutating callbacks
/// receive `&mut Self` and reach its withdrawal surface. There is no interior
/// mutability and therefore no dynamic-borrow failure mode. Higher-ranked
/// visitors keep every resident reference inside its call.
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
enum ResidentAccess<'store> {
    /// One resident is leased for its run slice.
    Current(ActiveBeamResidentScope<'store>),
    /// No resident is leased; the store is reached directly.
    Unleased(&'store mut ResidentStore),
}

impl ResidentAccess<'_> {
    /// The exact current resident, when one is leased.
    fn current_process(&self) -> Option<&dreamvm_process::Process> {
        match self {
            Self::Current(lease) => Some(lease.process()),
            Self::Unleased(_) => None,
        }
    }

    fn is_current_pid(&self, _pid: &DreamPid) -> bool {
        match self {
            Self::Current(lease) => lease.is_current_pid(_pid),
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
            Self::Unleased(store) => store.visit_any_process_mut(pid, visit),
        }
    }

    fn visit_any_process_by_key(
        &self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident dreamvm_process::Process>),
    ) {
        match self {
            Self::Current(lease) => lease.visit_any_process_by_key(key, visit),
            Self::Unleased(store) => store.visit_any_process_by_key(key, visit),
        }
    }

    fn visit_any_process_by_key_mut(
        &mut self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut dreamvm_process::Process>),
    ) {
        match self {
            Self::Current(lease) => lease.visit_any_process_by_key_mut(key, visit),
            Self::Unleased(store) => store.visit_any_process_by_key_mut(key, visit),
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
            Self::Unleased(store) => store
                .with_resident_body_disposed(pid, |resident| visit(None, &mut resident.process)),
        }
    }

    /// Mutate one noncurrent resident body and name its exact membership.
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
            Self::Unleased(store) => {
                store.with_two_resident_bodies_mut(first, second, |a, b| visit(None, a, b))
            }
        }
    }

    fn has_pending(&self, kind: crate::resident_store::PendingResidentKind) -> bool {
        match self {
            Self::Current(lease) => lease.has_pending(kind),
            Self::Unleased(store) => store.has_pending(kind),
        }
    }

    /// Admit one BEAM child OF A LOCAL PARENT into this owner.
    ///
    /// A spawn from local BEAM code runs in the spawning process's own slice,
    /// so the child is seated beneath a live parent lease, and an unleased
    /// context reaching this has lost its parent on the way in.
    ///
    /// Not every BEAM child has a local parent: an inbound `SPAWN_REQUEST`
    /// names its requester on a peer node and is admitted at a boundary with
    /// no slice at all. That is a different admission with its own name,
    /// [`Self::admit_boundary_beam_child`], rather than a parentless arm of
    /// this one -- the check here is real for the case it was written for.
    #[cfg(feature = "beam")]
    fn admit_beam_child(
        &mut self,
        state: &mut ProcessState,
        parent: &DreamPid,
        opts: dreamvm_process::SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
        linked: bool,
    ) -> Result<Option<DreamPid>, dreamvm_process::SpawnLimitError> {
        match self {
            Self::Current(lease) => lease.admit_beam_child(state, parent, opts, intent, linked),
            Self::Unleased(_) => Self::no_leased_owner("admitting a BEAM child of a local parent"),
        }
    }

    /// Admit one BEAM child that has no local parent at all.
    ///
    /// Reached from a boundary drain applying an inbound `SPAWN_REQUEST`, so
    /// the unleased arm is the production one. The leased arm exists because
    /// the same drain can run while a resident holds its slice, and seating a
    /// new resident beneath a live lease is what the parent-slice admission
    /// already does.
    #[cfg(feature = "beam")]
    fn admit_boundary_beam_child(
        &mut self,
        state: &mut ProcessState,
        opts: dreamvm_process::SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        match self {
            Self::Current(lease) => lease.admit_boundary_beam_child(state, opts, intent),
            Self::Unleased(store) => store.admit_boundary_beam_child(state, opts, intent),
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
            Self::Current(_) => {
                drop(reservation);
                Self::no_unleased_owner("seating a runtime mailbox")
            }
            Self::Unleased(store) => store.publish_runtime_mailbox(state, pid, reservation),
        }
    }

    fn resident_pids(&self) -> Vec<DreamPid> {
        match self {
            Self::Current(lease) => lease.resident_pids(),
            Self::Unleased(store) => store.resident_pid_list(),
        }
    }

    fn resident_count(&self) -> usize {
        match self {
            Self::Current(lease) => lease.resident_count(),
            Self::Unleased(store) => store.resident_count(),
        }
    }

    fn resident_execution_kind(
        &self,
        pid: &DreamPid,
    ) -> Result<Option<ResidentExecutionKind>, ResidentSeatError> {
        match self {
            Self::Current(lease) => lease.resident_execution_kind(pid),
            Self::Unleased(store) => store.resident_execution_kind(pid),
        }
    }

    fn visit_residents(
        &self,
        visit: impl for<'resident> FnMut(&'resident dreamvm_process::Process),
    ) {
        match self {
            Self::Current(lease) => lease.visit_residents(visit),
            Self::Unleased(store) => store.visit_residents(visit),
        }
    }

    fn queue_wakeup(&mut self, pid: DreamPid) {
        match self {
            Self::Current(lease) => lease.queue_wakeup(pid),
            Self::Unleased(store) => store.queue_wakeup(pid),
        }
    }

    fn queue_fiber_apply_cancel(&mut self, runner: DreamPid) {
        match self {
            Self::Current(lease) => lease.queue_fiber_apply_cancel(runner),
            Self::Unleased(store) => store.queue_fiber_apply_cancel(runner),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_prepared_fiber_apply_cancels(
        &mut self,
        runners: dreamvm_resources::PreparedOwnedBatch<DreamPid>,
    ) {
        match self {
            Self::Current(lease) => lease.commit_prepared_fiber_apply_cancels(runners),
            Self::Unleased(store) => store.commit_prepared_fiber_apply_cancels(runners),
        }
    }

    fn has_pending_wakeups(&self) -> bool {
        match self {
            Self::Current(lease) => lease.has_pending_wakeups(),
            Self::Unleased(store) => store.has_pending_wakeups(),
        }
    }

    fn take_pending_wakeups(&mut self) -> Vec<DreamPid> {
        match self {
            Self::Current(lease) => lease.take_pending_wakeups(),
            Self::Unleased(store) => store.take_pending_wakeups(),
        }
    }

    fn prepare_pending_pid(
        &mut self,
        pid: &DreamPid,
        kind: crate::resident_store::PendingResidentKind,
    ) -> Result<PreparedPendingResident, ResidentSeatError> {
        match self {
            Self::Current(lease) => lease.prepare_pending_pid(pid, kind),
            Self::Unleased(store) => store.prepare_pending_pid(pid, kind),
        }
    }

    fn commit_pending(&mut self, prepared: PreparedPendingResident) {
        match self {
            Self::Current(lease) => lease.commit_pending(prepared),
            Self::Unleased(store) => store.commit_prepared_pending(prepared),
        }
    }

    fn pending_pids(&mut self, kind: crate::resident_store::PendingResidentKind) -> Vec<DreamPid> {
        match self {
            Self::Current(lease) => lease.pending_pids(kind),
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

    fn insert_monitor_tag(&mut self, _monitor_ref: DreamRef, _tag: OffHeapTerm) {
        match self {
            Self::Current(lease) => lease.insert_monitor_tag(_monitor_ref, _tag),
            Self::Unleased(_) => Self::no_leased_owner("a custom monitor tag"),
        }
    }

    fn take_monitor_tag(&mut self, _monitor_ref: &DreamRef) -> Option<OffHeapTerm> {
        match self {
            Self::Current(lease) => lease.take_monitor_tag(_monitor_ref),
            Self::Unleased(_) => Self::no_leased_owner("taking a custom monitor tag"),
        }
    }

    /// Retain a custom DOWN tag in the body of the resident that established
    /// the monitor.
    ///
    /// The mirror of [`Self::take_monitor_tag_of`], and it exists for the same
    /// reason: tags live in the observing resident's body, and a boundary
    /// drain installing one has no leased resident at all, so the self-only
    /// insert cannot serve it.
    fn insert_monitor_tag_of(
        &mut self,
        observer: &DreamPid,
        monitor_ref: DreamRef,
        tag: OffHeapTerm,
    ) {
        if self.is_current_pid(observer) {
            self.insert_monitor_tag(monitor_ref, tag);
            return;
        }
        self.with_noncurrent_body_mut(observer, |_, observer| {
            observer.monitor_tags.insert(monitor_ref, tag);
            ((), PeerDisposition::Restore)
        })
        .expect("a monitor tag insert observes a coherent resident address");
    }

    /// Take the custom DOWN tag one exact observer retained for a monitor.
    ///
    /// Tags live in the observing resident's own body, so a lookup that only
    /// consults the leased resident finds nothing whenever the observer is a
    /// peer. The standalone `ProcessTable` keeps one scheduler-global map and
    /// cannot notice the difference; the Store keeps tags in each resident,
    /// and this surface preserves the same semantic answer.
    fn take_monitor_tag_of(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &DreamRef,
    ) -> Option<OffHeapTerm> {
        if self.is_current_pid(observer) {
            return self.take_monitor_tag(monitor_ref);
        }
        self.with_noncurrent_body_mut(observer, |_, observer| {
            (
                observer.monitor_tags.remove(monitor_ref),
                PeerDisposition::Restore,
            )
        })
        .expect("a monitor tag lookup observes a coherent resident address")
        .flatten()
    }

    fn remove_monitor_tag(&mut self, _monitor_ref: &DreamRef) {
        match self {
            Self::Current(lease) => lease.remove_monitor_tag(_monitor_ref),
            Self::Unleased(_) => Self::no_leased_owner("dropping a custom monitor tag"),
        }
    }

    fn request_self_gc(&mut self) {
        match self {
            Self::Current(lease) => lease.request_self_gc(),
            Self::Unleased(_) => Self::no_leased_owner("a self garbage-collection request"),
        }
    }

    fn take_self_gc(&mut self) -> bool {
        match self {
            Self::Current(lease) => lease.take_self_gc(),
            Self::Unleased(_) => Self::no_leased_owner("a self garbage-collection request"),
        }
    }

    fn request_self_system_task(&mut self) {
        match self {
            Self::Current(lease) => lease.request_self_system_task(),
            Self::Unleased(_) => Self::no_leased_owner("a self system-task yield"),
        }
    }

    fn take_self_system_task(&mut self) -> bool {
        match self {
            Self::Current(lease) => lease.take_self_system_task(),
            Self::Unleased(_) => Self::no_leased_owner("a self system-task yield"),
        }
    }

    fn request_self_signal_drain(&mut self) {
        match self {
            Self::Current(lease) => lease.request_self_signal_drain(),
            Self::Unleased(_) => Self::no_leased_owner("a self signal drain"),
        }
    }

    fn take_self_signal_drain(&mut self) -> bool {
        match self {
            Self::Current(lease) => lease.take_self_signal_drain(),
            Self::Unleased(_) => Self::no_leased_owner("a self signal drain"),
        }
    }
}

pub(crate) struct ResidentCallbackContext<'context, 'store> {
    state: &'context mut ProcessState,
    residents: ResidentAccess<'store>,
    current_disposition: Cell<CurrentLeaseDisposition>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CurrentLeaseDisposition {
    Restore,
    Queued,
}

/// Whether one status transition made a resident newly runnable.
///
/// A resident that was already `Runnable` needs no schedule: it either holds
/// lane membership already or is the leased resident, whose disposition its
/// own slice owns.
fn became_runnable(before: &ProcessStatus, after: &ProcessStatus) -> bool {
    *after == ProcessStatus::Runnable && *before != ProcessStatus::Runnable
}

/// The run-lane membership one status transition implies.
///
/// Under the store the run lanes *are* the scheduling state, so a write that
/// changes a resident's status has to name where the resident belongs
/// afterwards. See [`ResidentCallbackContext::write_process_by_status`] for
/// why the transition is the only thing available to derive it from.
fn membership_for_status(before: &ProcessStatus, after: &ProcessStatus) -> PeerDisposition {
    if became_runnable(before, after) {
        return PeerDisposition::Queued { front: false };
    }
    if *before == ProcessStatus::Runnable && *after != ProcessStatus::Runnable {
        return PeerDisposition::Parked;
    }
    PeerDisposition::Restore
}

struct ResidentDeliveryOutcome {
    target: DreamPid,
    admission: ResidentMessageAdmission,
    wake: ResidentDeliveryWake,
    #[cfg(feature = "test-observability")]
    mailbox_state: dreamvm_process::message_observation::MailboxTargetState,
    #[cfg(feature = "test-observability")]
    copied_token_label: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResidentDeliveryWake {
    None,
    #[cfg(feature = "beam")]
    BeamQueued(dreamvm_process::ProcessPriority),
    Owner,
}

impl ResidentCallbackContext<'_, '_> {
    const CALLBACKS: ResidentCallbacks<Self> = Self::callbacks();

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
            Self::visit_process_mut,
            Self::visit_process_by_key,
            Self::visit_process_by_key_mut,
            |context| context.state.identity_domain(),
            |context| context.state.atom_table(),
            |context| context.state.arc_atom_table(),
            |context| context.state.export_lookup(),
            |context| context.state.trace_match_spec_validator(),
            |context| context.state.trace_code_barrier(),
            |context| context.state.native_spawner(),
            ResidentSemanticCallbacks {
                is_alive: Self::is_alive,
                is_alive_observed: Self::is_alive_observed,
                registered_name: Self::registered_name,
                whereis_name: Self::whereis_name,
                name_of_pid: Self::name_of_pid,
                registered_names: Self::registered_names,
                resolve_alias: Self::resolve_alias,
                is_priority_alias: Self::is_priority_alias,
                stage_prepared_nif_send_trace: Self::stage_prepared_nif_send_trace,
                record_dist_spawn_cleanup: Self::record_dist_spawn_cleanup,
                inbox_directory_installed: Self::inbox_directory_installed,
                route_cross_sched: Self::route_cross_sched,
                resident_pids: Self::resident_pids,
                resident_count: Self::resident_count,
                process_limit: Self::process_limit,
                process_snapshots: Self::process_snapshots,
                process_summary: Self::process_summary,
                memory_stats: Self::memory_stats,
                pid_directory_handle: Self::pid_directory_handle,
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
                route_control_to_home: Self::route_control_to_home,
                has_due_timer: Self::has_due_timer,
                has_pending_trap_candidates: Self::has_pending_trap_candidates,
                has_pending_wakeups: Self::has_pending_wakeups,
                route_or_deliver_introspect_reply: Self::route_or_deliver_introspect_reply,
                register_name: Self::register_name,
                set_process_fullsweep_after: Self::set_process_fullsweep_after,
                set_process_min_bin_vheap_size: Self::set_process_min_bin_vheap_size,
                register_port: Self::register_port,
                unregister_name: Self::unregister_name,
                insert_alias: Self::insert_alias,
                insert_priority_alias: Self::insert_priority_alias,
                remove_alias: Self::remove_alias,
                deliver_send: Self::deliver_send,
                deliver_send_prio: Self::deliver_send_prio,
                send: Self::send,
                deliver_routed: Self::deliver_routed,
                deliver_external: Self::deliver_external,
                deliver_exit_reset: Self::deliver_exit_reset,
                try_deliver_local_pid_user_fast: Self::try_deliver_local_pid_user_fast,
                prepare_nif_send: Self::prepare_nif_send,
                prepare_nif_callback_send: Self::prepare_nif_callback_send,
                commit_nif_send: Self::commit_nif_send,
                publish_runtime_mailbox: Self::publish_runtime_mailbox,
                try_spawn_beam_from: Self::try_spawn_beam_from,
                try_spawn_beam_link: Self::try_spawn_beam_link,
                link: Self::link,
                unlink: Self::unlink,
                mark_link_priority: Self::mark_link_priority,
                monitor: Self::monitor,
                mark_monitor_priority: Self::mark_monitor_priority,
                demonitor: Self::demonitor,
                demonitor_without_pid: Self::demonitor_without_pid,
                flush_down: Self::flush_down,
                deliver_immediate_named_down: Self::deliver_immediate_named_down,
                suspend_target: Self::suspend_target,
                resume_target: Self::resume_target,
                record_dist_spawn_reply_state: Self::record_dist_spawn_reply_state,
                take_dist_spawn_reply_state: Self::take_dist_spawn_reply_state,
                queue_dist_spawn_request: Self::queue_dist_spawn_request,
                cancel_queued_dist_spawn_request: Self::cancel_queued_dist_spawn_request,
                clear_all_seq_trace_tokens: Self::clear_all_seq_trace_tokens,
                ingest: Self::ingest,
                seal_ingress_and_ingest: Self::seal_ingress_and_ingest,
                ingest_and_has_signals: Self::ingest_and_has_signals,
                sweep_self_mailbox: Self::sweep_self_mailbox,
                push_pending_introspect: Self::push_pending_introspect,
                publish_pending_trap: Self::publish_pending_trap,
                insert_monitor_tag: Self::insert_monitor_tag,
                take_monitor_tag: Self::take_monitor_tag,
                take_monitor_tag_of: Self::take_monitor_tag_of,
                remove_monitor_tag: Self::remove_monitor_tag,
                subscribe_signal: Self::subscribe_signal,
                arm_native_timer: Self::arm_native_timer,
                access_native_timer: Self::access_native_timer,
                deliver_port_badsig: Self::deliver_port_badsig,
                cancel_receive_timer_ref: Self::cancel_receive_timer_ref,
                trace_message_enqueued: Self::trace_message_enqueued,
                take_pending_self_gc: Self::take_pending_self_gc,
                take_pending_self_system_task: Self::take_pending_self_system_task,
                take_pending_self_signal_drain: Self::take_pending_self_signal_drain,
                take_pending_wakeups: Self::take_pending_wakeups,
                clear_slot_entry_one_shots: Self::clear_slot_entry_one_shots,
                arm_pending_self_gc: Self::arm_pending_self_gc,
                arm_pending_self_system_task: Self::arm_pending_self_system_task,
                arm_pending_self_signal_drain: Self::arm_pending_self_signal_drain,
                queue_wakeups: Self::queue_wakeups,
                queue_dist_monitor: Self::queue_dist_monitor,
                queue_dist_demonitor: Self::queue_dist_demonitor,
                queue_dist_link: Self::queue_dist_link,
                queue_dist_unlink: Self::queue_dist_unlink,
                queue_dist_exit: Self::queue_dist_exit,
                queue_dist_relationship_noproc: Self::queue_dist_relationship_noproc,
                access_local_timer: Self::access_local_timer,
                start_timer: Self::start_timer,
                start_timer_abs: Self::start_timer_abs,
            },
        );
        #[cfg(feature = "test-observability")]
        {
            callbacks = callbacks.observing_selective_receive(
                |context, found| context.state.record_selective_receive_scan(found),
                |context| context.state.record_selective_receive_removal(),
            );
        }
        callbacks
    }

    fn visit_process(
        &self,
        pid: &DreamPid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident dreamvm_process::Process>),
    ) {
        self.residents.visit_any_process(pid, visit);
    }

    fn visit_process_mut(
        &mut self,
        pid: &DreamPid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut dreamvm_process::Process>),
    ) {
        self.residents.visit_any_process_mut(pid, visit);
    }

    fn visit_process_by_key(
        &self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident dreamvm_process::Process>),
    ) {
        self.residents.visit_any_process_by_key(key, visit);
    }

    fn visit_process_by_key_mut(
        &mut self,
        key: &LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut dreamvm_process::Process>),
    ) {
        self.residents.visit_any_process_by_key_mut(key, visit);
    }

    /// Feature-gated observability recorders.
    ///
    /// These exist as named no-ops when the feature is off so that a `cfg`'d
    /// recording statement never changes the shape of the control flow around
    /// it - an `if ... { record; return None }` must not collapse into a bare
    /// `?` in one build and not the other.
    #[cfg_attr(not(feature = "test-observability"), allow(unused_variables))]
    fn record_fast_dead_delivery(&mut self) {
        #[cfg(feature = "test-observability")]
        self.state.record_fast_dead_delivery();
    }

    fn record_resident_alias_delivery(&mut self, admitted: bool) {
        #[cfg(feature = "test-observability")]
        self.state.record_resident_alias_delivery(admitted);
        #[cfg(not(feature = "test-observability"))]
        let _ = admitted;
    }

    fn record_demonitor(&mut self) {
        #[cfg(feature = "test-observability")]
        self.state.record_demonitor();
    }

    fn read_process<R>(
        &self,
        pid: &DreamPid,
        read: impl for<'resident> FnOnce(Option<&'resident dreamvm_process::Process>) -> R,
    ) -> R {
        let mut read = Some(read);
        let mut output = None;
        self.visit_process(pid, &mut |process| {
            output = Some(read.take().expect("one resident read runs once")(process));
        });
        output.expect("one resident read runs once")
    }

    fn write_process<R>(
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
    fn write_process_by_status<R>(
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

    fn is_alive(&self, pid: &DreamPid) -> bool {
        self.read_process(pid, |process| {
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

    fn is_alive_observed(&self, pid: &DreamPid) -> bool {
        self.read_process(pid, |process| match process {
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
                ) && !process.inbox.pending_fatal_exit(process.flags.trap_exit)
            }
            None => self.state.live_set_handle().contains(pid),
        })
    }

    fn resident_pids(&self) -> Vec<DreamPid> {
        self.residents.resident_pids()
    }

    fn resident_count(&self) -> usize {
        self.residents.resident_count()
    }

    fn target_is_home_local(&self, target: &DreamPid) -> bool {
        if target.local_parts(self.state.identity_domain()).is_none() {
            return false;
        }
        if self.read_process(target, |process| process.is_some()) {
            return true;
        }
        self.state.cross_sched_home().is_none()
            || self.state.coordination_owner_home(target) == self.state.cross_sched_home()
    }

    fn route_cross_sched(&self, signal: CrossSchedSignal) -> bool {
        if self.read_process(signal.target(), |process| process.is_some()) {
            return false;
        }
        self.state.try_route_nonresident_cross_sched(signal)
    }

    fn process_summary(&self, pid: &DreamPid) -> Option<dreamvm_bif_traits::ProcessSummary> {
        #[cfg(feature = "term-heap-kernel-migration")]
        let heap_words = self
            .process_heap_observation(pid)
            .map_or(0, |heap| heap.live_words);
        self.read_process(pid, |process| {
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
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                heap_words: process.heap.young_len() + process.heap.old_len(),
                #[cfg(feature = "term-heap-kernel-migration")]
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

    fn memory_stats(&self) -> dreamvm_bif_traits::MemoryStats {
        let mut stats = dreamvm_bif_traits::MemoryStats {
            process_count: 0,
            total_heap_words: 0,
            total_message_queue_len: 0,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.residents.visit_residents(|process| {
            stats.process_count += 1;
            stats.total_heap_words += process.heap.young_len() + process.heap.old_len();
            stats.total_message_queue_len += process.inbox.message_len();
        });
        #[cfg(feature = "term-heap-kernel-migration")]
        self.residents
            .visit_residents_with_heap_observation(|process, heap| {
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

    fn stage_prepared_nif_send_trace(
        &self,
        prepared: &dreamvm_process::PreparedNifSend,
        tracer: &DreamPid,
        event: &Term,
    ) -> bool {
        prepared.stage_trace(tracer, event)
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

    fn cancel_queued_dist_spawn_request(
        &mut self,
        requester: &DreamPid,
        request_ref: &DreamRef,
    ) -> bool {
        self.state
            .cancel_queued_dist_spawn_request(requester, request_ref)
    }

    fn clear_all_seq_trace_tokens(&mut self) {
        for pid in self.resident_pids() {
            self.write_process(&pid, |process| {
                if let Some(process) = process {
                    process.reset_seq_trace_state();
                    process.inbox.clear_message_tokens();
                }
            });
        }
    }

    fn fold_staged(&mut self, pid: &DreamPid, staged: Vec<dreamvm_process::StagedEntry>) {
        for entry in staged {
            self.fold_staged_entry(pid, entry);
        }
    }

    fn fold_staged_entry(&mut self, pid: &DreamPid, entry: dreamvm_process::StagedEntry) {
        match entry {
            dreamvm_process::StagedEntry::Message {
                term,
                token,
                priority,
            } => {
                if let Some(outcome) =
                    self.admit_resident_message(pid, &term, token.into_token(), priority, false)
                {
                    self.finish_resident_delivery(outcome, &term);
                }
            }
            dreamvm_process::StagedEntry::Signal(signal) => {
                self.write_process(pid, |process| {
                    if let Some(process) = process {
                        process.inbox.push_signal((*signal).into_signal());
                    }
                });
            }
        }
    }

    fn ingest(&mut self, pid: &DreamPid) {
        let Some(staged) = self.write_process(pid, |process| {
            process.map(|process| process.inbox.take_staged())
        }) else {
            return;
        };
        self.fold_staged(pid, staged);
    }

    fn seal_ingress_and_ingest(&mut self, pid: &DreamPid) -> bool {
        let Some(staged) = self.write_process(pid, |process| {
            process.map(|process| process.close_inbox_and_take_staged())
        }) else {
            return false;
        };
        self.fold_staged(pid, staged);
        true
    }

    fn ingest_and_has_signals(
        &mut self,
        pid: &DreamPid,
        _current_key: Option<&LocalPidKey>,
    ) -> bool {
        self.ingest(pid);
        self.read_process(pid, |process| {
            process.is_some_and(dreamvm_process::Process::has_pending_signals)
        })
    }

    fn sweep_self_mailbox(
        &mut self,
        pid: &DreamPid,
        decide: &mut dyn FnMut(&Term) -> dreamvm_mailbox::SweepAction<DreamPid>,
    ) -> (usize, usize) {
        let Some(removed) = self.write_process(pid, |process| {
            process.map(|process| process.inbox.sweep(decide))
        }) else {
            return (0, 0);
        };
        let mut forwards = Vec::new();
        let mut removed_count = 0;
        for removal in removed {
            match removal.action {
                dreamvm_mailbox::SweepAction::Forward(target) => {
                    forwards.push((target, removal.term));
                }
                dreamvm_mailbox::SweepAction::Remove => removed_count += 1,
                dreamvm_mailbox::SweepAction::Keep => {}
            }
        }
        let mut forwarded = 0;
        for (target, message) in forwards {
            if self.send(&target, message) {
                forwarded += 1;
            }
        }
        (forwarded, removed_count)
    }

    fn push_pending_introspect(
        &mut self,
        pid: &DreamPid,
        request: dreamvm_process::PendingIntrospect,
    ) -> bool {
        let admissible = self.read_process(pid, |process| {
            process.is_some_and(|process| {
                !matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                )
            })
        });
        if !admissible {
            return false;
        }
        let prepared = self
            .residents
            .prepare_pending_pid(pid, crate::resident_store::PendingResidentKind::Introspect)
            .expect("introspection publication capacity is preflighted before mutation");
        let accepted = self.write_process(pid, |process| {
            let Some(process) = process else {
                unreachable!("exclusive store ownership preserves the preflighted resident");
            };
            assert!(!matches!(
                process.status,
                ProcessStatus::Exiting(_) | ProcessStatus::Exited
            ));
            process.pending_introspect_mut().push(request);
            true
        });
        self.residents.commit_pending(prepared);
        accepted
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

    fn insert_monitor_tag(&mut self, monitor_ref: DreamRef, tag: OffHeapTerm) {
        self.residents.insert_monitor_tag(monitor_ref, tag);
    }

    fn take_monitor_tag(&mut self, monitor_ref: &DreamRef) -> Option<OffHeapTerm> {
        self.residents.take_monitor_tag(monitor_ref)
    }

    fn take_monitor_tag_of(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &DreamRef,
    ) -> Option<OffHeapTerm> {
        self.residents.take_monitor_tag_of(observer, monitor_ref)
    }

    fn remove_monitor_tag(&mut self, monitor_ref: &DreamRef) {
        self.residents.remove_monitor_tag(monitor_ref);
    }

    fn clear_slot_entry_one_shots(&mut self) {
        let lease = &mut self.residents;
        let _ = lease.take_self_gc();
        let _ = lease.take_self_system_task();
        let _ = lease.take_self_signal_drain();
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

    fn process_snapshots(&self) -> Vec<dreamvm_process::ProcessSnapshot> {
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
        #[cfg(feature = "term-heap-kernel-migration")]
        let heap_words: HashMap<(u32, u32), u64> = {
            let mut heap_words = HashMap::new();
            self.residents
                .visit_residents_with_heap_observation(|process, heap| {
                    if let (Some(key), Some(heap)) = (process.pid.local_parts(domain), heap) {
                        heap_words.insert(key, heap.live_words as u64);
                    }
                });
            heap_words
        };
        self.residents.visit_residents(|process| {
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
            snapshots.push(dreamvm_process::ProcessSnapshot {
                pid: process.pid.to_erly().to_string(),
                registered_name: process
                    .pid
                    .local_parts(domain)
                    .and_then(|key| names.get(&key))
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
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                stack_heap_words: (process.heap.young_len() + process.heap.old_len()) as u64,
                #[cfg(feature = "term-heap-kernel-migration")]
                stack_heap_words: process
                    .pid
                    .local_parts(domain)
                    .and_then(|key| heap_words.get(&key).copied())
                    .unwrap_or(0),
            });
        });
        snapshots
    }

    fn pid_directory_handle(&self) -> Arc<dreamvm_process::PidDirectory> {
        self.state.pid_directory_handle()
    }

    fn live_set_handle(&self) -> dreamvm_process::SharedLiveSet {
        self.state.live_set_handle()
    }

    fn spawn_defaults(&self) -> dreamvm_process::SpawnDefaults {
        self.state.spawn_defaults().get()
    }

    fn process_heap_observation(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::ProcessHeapObservation> {
        match &self.residents {
            ResidentAccess::Current(resident) => resident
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

    fn route_control_to_home(&self, home: usize, signal: CrossSchedSignal) -> bool {
        self.state.route_control_to_home(home, signal)
    }

    fn has_due_timer(&self) -> bool {
        self.state.has_due_timer()
    }

    fn has_pending_trap_candidates(&self) -> bool {
        self.residents
            .has_pending(crate::resident_store::PendingResidentKind::Trap)
    }

    fn has_pending_wakeups(&self) -> bool {
        self.residents.has_pending_wakeups()
    }

    fn route_or_deliver_introspect_reply(
        &self,
        requester: &DreamPid,
        request_ref: &DreamRef,
        result: Term,
        reply: &dreamvm_resources::cross_sched::IntrospectReply,
    ) {
        if self.target_is_home_local(requester) {
            reply.deliver(result);
            return;
        }
        let signal = CrossSchedSignal::IntrospectReply {
            target: requester.clone(),
            req_ref: request_ref.clone(),
            result: OffHeapTerm::detach(&result),
        };
        if !self.route_cross_sched(signal) {
            reply.deliver(result);
        }
    }

    fn register_name(&mut self, name: AtomIndex, pid: DreamPid) -> Result<(), NameRegError> {
        let registry = self.state.name_registry_handle();
        let mut registry = registry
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

    fn unregister_name(&mut self, name: &AtomIndex) -> bool {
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
    fn classify_delivery_wake(
        kind: ResidentExecutionKind,
        process: &mut dreamvm_process::Process,
        wake_target: bool,
    ) -> (ResidentDeliveryWake, PeerDisposition) {
        if !wake_target {
            return (ResidentDeliveryWake::None, PeerDisposition::Restore);
        }
        let eligible = process.wake_eligible()
            || ((process.flags.is_fiber || kind == ResidentExecutionKind::Fiber)
                && process.status == ProcessStatus::Runnable);
        if !eligible {
            return (ResidentDeliveryWake::None, PeerDisposition::Restore);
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

    fn admit_resident_message(
        &mut self,
        target: &DreamPid,
        message: &Term,
        token: MsgToken,
        priority: bool,
        wake_target: bool,
    ) -> Option<ResidentDeliveryOutcome> {
        #[cfg(feature = "test-observability")]
        let copied_token_label = matches!(&token, MsgToken::Token(_));
        let kind = self
            .residents
            .resident_execution_kind(target)
            .expect("message delivery observes coherent resident execution")?;
        if self.residents.is_current_pid(target) {
            let outcome = self.write_process(target, |process| {
                let process = process?;
                #[cfg(feature = "test-observability")]
                let mailbox_state =
                    dreamvm_process::message_observation::MailboxTargetState::from_process(process);
                let target = process.pid.clone();
                let admission = process.admit_resident_message(message, token, priority);
                let (wake, _disposition) = Self::classify_delivery_wake(kind, process, wake_target);
                Some(ResidentDeliveryOutcome {
                    target,
                    admission,
                    wake,
                    #[cfg(feature = "test-observability")]
                    mailbox_state,
                    #[cfg(feature = "test-observability")]
                    copied_token_label,
                })
            });
            return outcome.inspect(|outcome| match outcome.wake {
                #[cfg(feature = "beam")]
                ResidentDeliveryWake::BeamQueued(_) => self
                    .current_disposition
                    .set(CurrentLeaseDisposition::Queued),
                ResidentDeliveryWake::Owner => {
                    self.residents.queue_wakeup(outcome.target.clone());
                }
                ResidentDeliveryWake::None => {}
            });
        }

        self.residents
            .with_noncurrent_process_mut(target, |_, target| {
                #[cfg(feature = "test-observability")]
                let mailbox_state =
                    dreamvm_process::message_observation::MailboxTargetState::from_process(target);
                let exact_target = target.pid.clone();
                let admission = target.admit_resident_message(message, token, priority);
                let (wake, disposition) = Self::classify_delivery_wake(kind, target, wake_target);
                (
                    ResidentDeliveryOutcome {
                        target: exact_target,
                        admission,
                        wake,
                        #[cfg(feature = "test-observability")]
                        mailbox_state,
                        #[cfg(feature = "test-observability")]
                        copied_token_label,
                    },
                    disposition,
                )
            })
            .expect("message target retains a coherent resident address")
            .inspect(|outcome| {
                if outcome.wake == ResidentDeliveryWake::Owner {
                    self.residents.queue_wakeup(outcome.target.clone());
                }
            })
    }

    fn finish_resident_delivery(
        &mut self,
        outcome: ResidentDeliveryOutcome,
        message: &Term,
    ) -> DreamPid {
        #[cfg(feature = "test-observability")]
        self.state.record_resident_delivery();
        match outcome.admission {
            ResidentMessageAdmission::Mailbox { trace_receive } => {
                #[cfg(feature = "test-observability")]
                self.state.record_resident_mailbox_admission(
                    outcome.mailbox_state,
                    outcome.copied_token_label,
                );
                if trace_receive {
                    self.trace_message_enqueued(&outcome.target, message);
                }
            }
            ResidentMessageAdmission::IoReply {
                observer,
                monitor_ref,
                target,
            } => {
                #[cfg(feature = "test-observability")]
                self.state.record_io_reply_intercept();
                let monitor_ref = MonitorRef(monitor_ref);
                match target {
                    Some(dreamvm_process::OutgoingMonitorTarget::Pid(target)) => {
                        if target.local_parts(self.state.identity_domain()).is_none() {
                            self.state.queue_dist_demonitor(
                                dreamvm_process::PendingDistDemonitor {
                                    watcher: observer.clone(),
                                    target: dreamvm_process::DistMonitorTarget::Pid(target.clone()),
                                    ref_: monitor_ref.0.clone(),
                                },
                            );
                        }
                        if self.residents.is_current_pid(&observer)
                            || self.residents.is_current_pid(&target)
                        {
                            let _ = self.demonitor(&observer, &target, &monitor_ref, true);
                        } else if observer == target {
                            #[cfg_attr(
                                not(feature = "test-observability"),
                                allow(unused_variables)
                            )]
                            let accepted = self
                                .residents
                                .with_noncurrent_body_mut(&observer, |_, observer| {
                                    let removed = observer.process.rare_opt().is_some_and(|rare| {
                                        rare.monitors_out.contains_key(&monitor_ref.0)
                                    });
                                    SignalDispatch::demonitor_observer(
                                        &mut observer.process,
                                        &monitor_ref,
                                        true,
                                    );
                                    if removed {
                                        observer.process.remove_incoming_monitor(&monitor_ref.0);
                                    }
                                    observer.monitor_tags.remove(&monitor_ref.0);
                                    (true, crate::resident_store::PeerDisposition::Restore)
                                })
                                .expect("self-monitor observer retains a coherent address")
                                .unwrap_or(false);
                            #[cfg(feature = "test-observability")]
                            if accepted {
                                self.state.record_demonitor();
                            }
                        } else {
                            #[cfg_attr(
                                not(feature = "test-observability"),
                                allow(unused_variables)
                            )]
                            let accepted = self
                                .residents
                                .with_two_noncurrent_bodies_mut(
                                    &observer,
                                    &target,
                                    |_current, observer, target| {
                                        SignalDispatch::demonitor(
                                            &mut observer.process,
                                            &mut target.process,
                                            &monitor_ref,
                                            true,
                                        );
                                        observer.monitor_tags.remove(&monitor_ref.0);
                                        true
                                    },
                                )
                                .expect("I/O-reply monitor endpoints retain coherent addresses")
                                .unwrap_or_else(|| {
                                    self.residents
                                        .with_noncurrent_body_mut(&observer, |_, observer| {
                                            SignalDispatch::demonitor_observer(
                                                &mut observer.process,
                                                &monitor_ref,
                                                true,
                                            );
                                            observer.monitor_tags.remove(&monitor_ref.0);
                                            (true, crate::resident_store::PeerDisposition::Restore)
                                        })
                                        .expect("I/O-reply observer retains a coherent address")
                                        .unwrap_or(false)
                                });
                            #[cfg(feature = "test-observability")]
                            if accepted {
                                self.state.record_demonitor();
                            }
                        }
                    }
                    Some(dreamvm_process::OutgoingMonitorTarget::Name {
                        name,
                        node,
                        resolved_local_pid,
                    }) => {
                        self.state
                            .queue_dist_demonitor(dreamvm_process::PendingDistDemonitor {
                                watcher: observer.clone(),
                                target: dreamvm_process::DistMonitorTarget::Name {
                                    node: node.atom().clone(),
                                    name: name.atom().clone(),
                                },
                                ref_: monitor_ref.0.clone(),
                            });
                        if let Some(target) = resolved_local_pid {
                            let _ = self.demonitor(&observer, &target, &monitor_ref, true);
                        } else {
                            let _ = self.demonitor_without_pid(&observer, &monitor_ref, true);
                        }
                    }
                    None => {
                        let _ = self.demonitor_without_pid(&observer, &monitor_ref, true);
                    }
                }
            }
        }
        outcome.target
    }

    /// Wake one resident after a delivery that came from outside every slice.
    ///
    /// Only a genuinely parked receiver is woken: a resident already runnable
    /// picks the message up at its next signal drain, and nominating it would
    /// hand the scheduler an entry whose wake is a no-op.
    fn wake_external_delivery(&mut self, target: &DreamPid) {
        let Some(kind) = self
            .residents
            .resident_execution_kind(target)
            .expect("external delivery observes coherent resident execution")
        else {
            return;
        };
        if self.residents.is_current_pid(target) {
            let wake = self.write_process(target, |process| {
                let process = process?;
                let target = process.pid.clone();
                let (wake, _disposition) = Self::classify_delivery_wake(kind, process, true);
                Some((target, wake))
            });
            if let Some((target, wake)) = wake {
                match wake {
                    #[cfg(feature = "beam")]
                    ResidentDeliveryWake::BeamQueued(_) => self
                        .current_disposition
                        .set(CurrentLeaseDisposition::Queued),
                    ResidentDeliveryWake::Owner => self.residents.queue_wakeup(target),
                    ResidentDeliveryWake::None => {}
                }
            }
            return;
        }
        let wake = self
            .residents
            .with_noncurrent_process_mut(target, |_, process| {
                let target = process.pid.clone();
                let (wake, disposition) = Self::classify_delivery_wake(kind, process, true);
                ((target, wake), disposition)
            })
            .expect("external delivery target retains a coherent resident address");
        if let Some((target, ResidentDeliveryWake::Owner)) = wake {
            self.residents.queue_wakeup(target);
        }
    }

    fn deliver_local_pid_routed(
        &mut self,
        target: DreamPid,
        message: &Term,
        token: MsgToken,
        wake_target: bool,
        priority: bool,
    ) -> Option<DreamPid> {
        if target.local_parts(self.state.identity_domain()).is_none() {
            self.record_fast_dead_delivery();
            return None;
        }
        if self.read_process(&target, |process| process.is_some()) {
            if self.state.inbox_directory_installed() {
                self.ingest(&target);
            }
            let outcome =
                self.admit_resident_message(&target, message, token, priority, wake_target)?;
            return Some(self.finish_resident_delivery(outcome, message));
        }
        let target_pid = target.clone();
        let signal = CrossSchedSignal::Send {
            target: target.clone(),
            msg: OffHeapTerm::detach(message),
            token: token.into_staged(&target),
            priority,
        };
        if self.state.try_route_nonresident_cross_sched(signal) {
            Some(target_pid)
        } else {
            #[cfg(feature = "test-observability")]
            self.state.record_fast_dead_delivery();
            None
        }
    }

    fn deliver_alias_routed(
        &mut self,
        owner: DreamPid,
        alias: DreamRef,
        message: Term,
        token: MsgToken,
        wake_target: bool,
        priority: bool,
    ) -> Option<DreamPid> {
        if owner.local_parts(self.state.identity_domain()).is_none() {
            self.record_resident_alias_delivery(false);
            return None;
        }
        if self.read_process(&owner, |process| process.is_some()) {
            if self.state.inbox_directory_installed() {
                self.ingest(&owner);
            }
            let kind = self
                .residents
                .resident_execution_kind(&owner)
                .expect("alias delivery observes coherent resident execution")?;
            let admitted = if self.residents.is_current_pid(&owner) {
                let admitted = self.write_process(&owner, |process| {
                    let process = process?;
                    let owner = process.pid.clone();
                    process.push_signal(Signal::AliasMsg {
                        alias,
                        msg: message,
                        token,
                        priority,
                    });
                    let (wake, _disposition) =
                        Self::classify_delivery_wake(kind, process, wake_target);
                    Some((owner, wake))
                });
                admitted.map(|(owner, wake)| {
                    match wake {
                        #[cfg(feature = "beam")]
                        ResidentDeliveryWake::BeamQueued(_) => self
                            .current_disposition
                            .set(CurrentLeaseDisposition::Queued),
                        ResidentDeliveryWake::Owner => self.residents.queue_wakeup(owner.clone()),
                        ResidentDeliveryWake::None => {}
                    }
                    owner
                })
            } else {
                self.residents
                    .with_noncurrent_process_mut(&owner, |_, process| {
                        let owner = process.pid.clone();
                        process.push_signal(Signal::AliasMsg {
                            alias,
                            msg: message,
                            token,
                            priority,
                        });
                        let (wake, disposition) =
                            Self::classify_delivery_wake(kind, process, wake_target);
                        ((owner, wake), disposition)
                    })
                    .expect("alias owner retains a coherent resident address")
                    .map(|(owner, wake)| {
                        if wake == ResidentDeliveryWake::Owner {
                            self.residents.queue_wakeup(owner.clone());
                        }
                        owner
                    })
            };
            #[cfg(feature = "test-observability")]
            self.state
                .record_resident_alias_delivery(admitted.is_some());
            return admitted;
        }
        self.state
            .try_stage_nonresident_alias(owner.clone(), alias, message, token, priority)
            .then_some(owner)
    }

    fn deliver_send(
        &mut self,
        caller: &DreamPid,
        destination: &Term,
        message: &Term,
        wake_target: bool,
    ) -> Result<Option<DreamPid>, dreamvm_process::SendError> {
        self.deliver_send_prio(caller, destination, message, wake_target, false)
    }

    fn deliver_send_prio(
        &mut self,
        caller: &DreamPid,
        destination: &Term,
        message: &Term,
        wake_target: bool,
        priority: bool,
    ) -> Result<Option<DreamPid>, dreamvm_process::SendError> {
        self.state.trace_send(caller, destination);
        let (sender, sender_token) = self
            .write_process(caller, |process| {
                process.map(|process| (process.pid.clone(), process.advance_seq_trace_for_send()))
            })
            .expect("the executing sender retains its exact resident lease");
        match destination.view() {
            ReprView::Pid(target) => {
                if target.local_parts(self.state.identity_domain()).is_some() {
                    Ok(self.deliver_local_pid_routed(
                        target.clone(),
                        message,
                        MsgToken::from_user_send(sender_token),
                        wake_target,
                        false,
                    ))
                } else {
                    self.state
                        .queue_dist_send(dreamvm_process::PendingDistSend::new(
                            dreamvm_process::DistSendTarget::Pid(target.clone()),
                            sender,
                            OffHeapTerm::detach(message),
                            sender_token,
                        ));
                    Ok(None)
                }
            }
            ReprView::Atom(name) => {
                let Some(RegName::Pid(target)) = self.state.whereis_name(name) else {
                    return Ok(None);
                };
                Ok(self.deliver_local_pid_routed(
                    target,
                    message,
                    MsgToken::from_user_send(sender_token),
                    wake_target,
                    false,
                ))
            }
            ReprView::Tuple(fields) if fields.len() == 2 => {
                let (ReprView::Atom(name), ReprView::Atom(node)) =
                    (fields[0].view(), fields[1].view())
                else {
                    return Err(dreamvm_process::SendError::BadTarget);
                };
                if self.state.is_local_node(node.atom()) {
                    let Some(RegName::Pid(target)) = self.state.whereis_name(name) else {
                        return Ok(None);
                    };
                    Ok(self.deliver_local_pid_routed(
                        target,
                        message,
                        MsgToken::from_user_send(sender_token),
                        wake_target,
                        false,
                    ))
                } else {
                    self.state
                        .queue_dist_send(dreamvm_process::PendingDistSend::new(
                            dreamvm_process::DistSendTarget::RegName {
                                name: self.state.intern_for_dist(name),
                                node: self.state.intern_for_dist(node),
                            },
                            sender,
                            OffHeapTerm::detach(message),
                            sender_token,
                        ));
                    Ok(None)
                }
            }
            ReprView::Ref(alias) => {
                if alias.local_parts(self.state.identity_domain()).is_none() {
                    self.state
                        .queue_dist_send(dreamvm_process::PendingDistSend::new(
                            dreamvm_process::DistSendTarget::AliasRef {
                                alias: alias.clone(),
                                priority,
                            },
                            sender,
                            OffHeapTerm::detach(message),
                            sender_token,
                        ));
                    return Ok(None);
                }
                if let Some(owner) = self.state.resolve_alias(alias) {
                    let priority = priority && self.state.is_priority_alias(alias);
                    return Ok(self.deliver_alias_routed(
                        owner,
                        alias.clone(),
                        message.clone(),
                        MsgToken::from_user_send(sender_token),
                        wake_target,
                        priority,
                    ));
                }
                if let Some(channel) = self.state.take_channel_alias(alias) {
                    channel.send(OffHeapTerm::detach(message).into_term());
                }
                Ok(None)
            }
            _ => Err(dreamvm_process::SendError::BadTarget),
        }
    }

    fn send(&mut self, target: &DreamPid, message: Term) -> bool {
        let Some(outcome) =
            self.admit_resident_message(target, &message, MsgToken::Undefined, false, false)
        else {
            #[cfg(feature = "test-observability")]
            self.state.record_fast_dead_delivery();
            return false;
        };
        self.finish_resident_delivery(outcome, &message);
        true
    }

    fn deliver_external(&mut self, target: &DreamPid, message: Term) -> bool {
        let Some(outcome) =
            self.admit_resident_message(target, &message, MsgToken::Undefined, false, true)
        else {
            return false;
        };
        self.finish_resident_delivery(outcome, &message);
        true
    }

    fn deliver_routed(&mut self, target: &DreamPid, message: Term) -> bool {
        self.deliver_local_pid_routed(target.clone(), &message, MsgToken::Undefined, true, false)
            .is_some()
    }

    fn deliver_exit_reset(&mut self, target: &DreamPid, message: Term) -> Option<DreamPid> {
        let outcome = self.admit_resident_message(target, &message, MsgToken::Nil, false, false)?;
        Some(self.finish_resident_delivery(outcome, &message))
    }

    fn try_deliver_local_pid_user_fast(
        &mut self,
        caller: &DreamPid,
        target: &DreamPid,
        message: &Term,
    ) -> dreamvm_process::FastSend {
        // The fast lane is gated on the CALLER BEING RESIDENT, not on it being
        // the current resident. The standalone
        // `ProcessTable::try_deliver_local_pid_user_fast` asks only
        // `get(caller).is_none()`, so requiring the lease's own pid
        // here would fall back on every send this owner makes on behalf of a
        // resident it is not currently running - which is every send made at a
        // slot boundary, where no resident is leased at all.
        let caller_blocks_fast_send = self.read_process(caller, |process| match process {
            None => true,
            Some(process) => process.flags.seq_trace_token.is_some(),
        });
        if self.state.inbox_directory_installed()
            || self.state.has_cross_sched_outbox()
            || caller_blocks_fast_send
        {
            return dreamvm_process::FastSend::Fallback;
        }
        if target.local_parts(self.state.identity_domain()).is_none() {
            return dreamvm_process::FastSend::Fallback;
        }
        let needs_fallback = self.read_process(target, |process| {
            process.is_some_and(|process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| !rare.io_reply_waiters.is_empty())
            })
        });
        if needs_fallback {
            return dreamvm_process::FastSend::Fallback;
        }
        let Some(outcome) = self.admit_resident_message(
            target,
            message,
            MsgToken::from_user_send(None),
            false,
            true,
        ) else {
            #[cfg(feature = "test-observability")]
            self.state.record_fast_dead_delivery();
            return dreamvm_process::FastSend::DeadDrop;
        };
        let wake = outcome.wake;
        let target = self.finish_resident_delivery(outcome, message);
        match wake {
            #[cfg(feature = "beam")]
            ResidentDeliveryWake::BeamQueued(priority) => {
                dreamvm_process::FastSend::DeliveredPreflipped(target, priority)
            }
            ResidentDeliveryWake::None | ResidentDeliveryWake::Owner => {
                dreamvm_process::FastSend::DeliveredPlain(target)
            }
        }
    }

    fn prepare_nif_send(
        &mut self,
        caller: &DreamPid,
        target: &DreamPid,
    ) -> Option<dreamvm_process::PreparedNifSend> {
        if target.local_parts(self.state.identity_domain()).is_none()
            || !self.read_process(caller, |process| {
                process.is_some_and(|process| {
                    !matches!(
                        process.status,
                        ProcessStatus::Exiting(_) | ProcessStatus::Exited
                    )
                })
            })
        {
            return None;
        }
        if let Some(target) = self.read_process(target, |process| {
            process.and_then(|process| {
                (!matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                ))
                .then(|| process.pid.clone())
            })
        }) {
            if self.state.inbox_directory_installed() {
                self.ingest(&target);
            }
            return Some(dreamvm_process::PreparedNifSend::resident(target));
        }
        self.state.prepare_nonresident_nif_send(target)
    }

    fn prepare_nif_callback_send(
        &mut self,
        target: &DreamPid,
    ) -> Option<dreamvm_process::PreparedNifSend> {
        target.local_parts(self.state.identity_domain())?;
        if let Some(target) = self.read_process(target, |process| {
            process.and_then(|process| {
                (!matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                ))
                .then(|| process.pid.clone())
            })
        }) {
            if self.state.inbox_directory_installed() {
                self.ingest(&target);
            }
            return Some(dreamvm_process::PreparedNifSend::resident(target));
        }
        self.state.prepare_nonresident_nif_send(target)
    }

    fn publish_runtime_mailbox(
        &mut self,
        pid: &DreamPid,
        reservation: dreamvm_process::FreshPidReservation,
    ) -> bool {
        self.residents
            .publish_runtime_mailbox(self.state, pid, reservation)
    }

    fn commit_nif_send(&mut self, prepared: dreamvm_process::PreparedNifSend, message: &Term) {
        if let Some(target) = prepared.resident_target().cloned() {
            let outcome = self
                .admit_resident_message(&target, message, MsgToken::Undefined, false, true)
                .expect("a prepared resident NIF target cannot disappear under its owner lease");
            self.finish_resident_delivery(outcome, message);
            return;
        }
        self.state.commit_nonresident_nif_send(prepared, message);
    }

    fn try_spawn_beam_from(
        &mut self,
        parent: &DreamPid,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        #[cfg(feature = "beam")]
        {
            self.residents
                .admit_beam_child(self.state, parent, opts, intent, false)?
                .ok_or(dreamvm_process::SpawnLimitError)
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = (parent, opts, intent);
            Err(dreamvm_process::SpawnLimitError)
        }
    }

    fn try_spawn_beam_link(
        &mut self,
        parent: &DreamPid,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
    ) -> Result<Option<DreamPid>, dreamvm_process::SpawnLimitError> {
        #[cfg(feature = "beam")]
        {
            self.residents
                .admit_beam_child(self.state, parent, opts, intent, true)
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = (parent, opts, intent);
            Err(dreamvm_process::SpawnLimitError)
        }
    }

    fn link(&mut self, left: &DreamPid, right: &DreamPid) -> bool {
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
                .expect("link endpoints retain coherent resident addresses")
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
            .expect("link endpoints retain coherent resident addresses")
            .unwrap_or(false)
    }

    fn unlink(&mut self, left: &DreamPid, right: &DreamPid) -> bool {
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
                .expect("unlink endpoints retain coherent resident addresses");
            if let Some(result) = result {
                return result;
            }
            let peer = right.clone();
            return self.write_process(left, |process| {
                let Some(process) = process else {
                    return false;
                };
                let rare = process.rare_mut();
                rare.links.remove(&peer);
                rare.priority_links.remove(&peer);
                rare.links_unlinking.remove(&peer);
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
                .expect("unlink endpoints retain coherent resident addresses")
                .unwrap_or(false);
        }
        // Neither endpoint is the leased resident.
        let paired = self
            .residents
            .with_two_noncurrent_bodies_mut(left, right, |_current, left, right| {
                let left_pid = left.process.pid.clone();
                let right_pid = right.process.pid.clone();
                SignalDispatch::unlink(&mut left.process, &mut right.process);
                left.process.rare_mut().links_unlinking.remove(&right_pid);
                right.process.rare_mut().links_unlinking.remove(&left_pid);
                true
            })
            .expect("unlink endpoints retain coherent resident addresses");
        if let Some(paired) = paired {
            return paired;
        }
        // One endpoint is gone. The table backend clears the surviving left
        // half and answers true; an absent left answers false.
        let peer = right.clone();
        self.residents
            .with_noncurrent_body_mut(left, |_current, left| {
                let rare = left.process.rare_mut();
                rare.links.remove(&peer);
                rare.priority_links.remove(&peer);
                rare.links_unlinking.remove(&peer);
                ((), crate::resident_store::PeerDisposition::Restore)
            })
            .expect("unlink endpoints retain coherent resident addresses")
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

    fn monitor(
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
                .expect("monitor endpoints retain coherent resident addresses");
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
            .expect("monitor endpoints retain coherent resident addresses")
            .flatten();
        #[cfg(feature = "test-observability")]
        self.state.record_monitor_setup();
        established
    }

    fn mark_monitor_priority(&mut self, observer: &DreamPid, monitor_ref: &DreamRef) {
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

    fn demonitor(
        &mut self,
        observer: &DreamPid,
        target: &DreamPid,
        monitor_ref: &MonitorRef,
        flush: bool,
    ) -> bool {
        if monitor_ref
            .0
            .local_parts(self.state.identity_domain())
            .is_none()
        {
            return false;
        }
        if flush {
            self.ingest(observer);
        }
        let current_is_observer = self.residents.is_current_pid(observer);
        let current_is_target = self.residents.is_current_pid(target);
        if observer == target {
            let (accepted, tag_on_current) = if current_is_observer {
                (
                    self.write_process(observer, |process| {
                        let Some(process) = process else {
                            return false;
                        };
                        let removed = process
                            .rare_opt()
                            .is_some_and(|rare| rare.monitors_out.contains_key(&monitor_ref.0));
                        SignalDispatch::demonitor_observer(process, monitor_ref, flush);
                        if removed {
                            process.remove_incoming_monitor(&monitor_ref.0);
                        }
                        true
                    }),
                    true,
                )
            } else {
                (
                    self.residents
                        .with_noncurrent_body_mut(observer, |_current, observer| {
                            let removed = observer
                                .process
                                .rare_opt()
                                .is_some_and(|rare| rare.monitors_out.contains_key(&monitor_ref.0));
                            SignalDispatch::demonitor_observer(
                                &mut observer.process,
                                monitor_ref,
                                flush,
                            );
                            if removed {
                                observer.process.remove_incoming_monitor(&monitor_ref.0);
                            }
                            observer.monitor_tags.remove(&monitor_ref.0);
                            (true, crate::resident_store::PeerDisposition::Restore)
                        })
                        .expect("self-monitor observer retains a coherent resident address")
                        .unwrap_or(false),
                    false,
                )
            };
            if accepted {
                if tag_on_current {
                    self.residents.remove_monitor_tag(&monitor_ref.0);
                }
                self.record_demonitor();
            }
            return accepted;
        }
        if !current_is_observer && !current_is_target {
            // Neither endpoint is the leased resident. Retire both halves at
            // once, and fall back to the observer half alone when the target
            // has already gone - the same two answers the table backend gives.
            let paired = self
                .residents
                .with_two_noncurrent_bodies_mut(observer, target, |_current, observer, target| {
                    SignalDispatch::demonitor(
                        &mut observer.process,
                        &mut target.process,
                        monitor_ref,
                        flush,
                    );
                    observer.monitor_tags.remove(&monitor_ref.0);
                    true
                })
                .expect("demonitor endpoints retain coherent resident addresses");
            let accepted = match paired {
                Some(accepted) => accepted,
                None => self
                    .residents
                    .with_noncurrent_body_mut(observer, |_current, observer| {
                        SignalDispatch::demonitor_observer(
                            &mut observer.process,
                            monitor_ref,
                            flush,
                        );
                        observer.monitor_tags.remove(&monitor_ref.0);
                        ((), crate::resident_store::PeerDisposition::Restore)
                    })
                    .expect("demonitor endpoints retain coherent resident addresses")
                    .is_some(),
            };
            if accepted {
                self.record_demonitor();
            }
            return accepted;
        }
        let (accepted, tag_on_current) = if current_is_observer {
            let peer = self
                .residents
                .with_noncurrent_process_mut(target, |observer, target| {
                    let observer = observer.expect(
                        "a branch selected by the current resident runs only under its lease",
                    );
                    SignalDispatch::demonitor(observer, target, monitor_ref, flush);
                    (true, crate::resident_store::PeerDisposition::Restore)
                })
                .expect("demonitor endpoints retain coherent resident addresses");
            (
                peer.unwrap_or_else(|| {
                    self.write_process(observer, |process| {
                        let Some(process) = process else {
                            return false;
                        };
                        SignalDispatch::demonitor_observer(process, monitor_ref, flush);
                        true
                    })
                }),
                true,
            )
        } else {
            let accepted = self
                .residents
                .with_noncurrent_body_mut(observer, |target, observer| {
                    let target = target.expect(
                        "a branch selected by the current resident runs only under its lease",
                    );
                    SignalDispatch::demonitor(
                        &mut observer.process,
                        target.process,
                        monitor_ref,
                        flush,
                    );
                    observer.monitor_tags.remove(&monitor_ref.0);
                    (true, crate::resident_store::PeerDisposition::Restore)
                })
                .expect("demonitor endpoints retain coherent resident addresses")
                .unwrap_or(false);
            (accepted, false)
        };
        if accepted {
            if tag_on_current {
                self.residents.remove_monitor_tag(&monitor_ref.0);
            }
            self.record_demonitor();
        }
        accepted
    }

    fn demonitor_without_pid(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &MonitorRef,
        flush: bool,
    ) -> bool {
        if monitor_ref
            .0
            .local_parts(self.state.identity_domain())
            .is_none()
        {
            return false;
        }
        if flush {
            self.ingest(observer);
        }
        let (accepted, tag_on_current) = if self.residents.is_current_pid(observer) {
            (
                self.write_process(observer, |process| {
                    let Some(process) = process else {
                        return false;
                    };
                    SignalDispatch::demonitor_observer(process, monitor_ref, flush);
                    true
                }),
                true,
            )
        } else {
            let accepted = self
                .residents
                .with_noncurrent_body_mut(observer, |_, observer| {
                    SignalDispatch::demonitor_observer(&mut observer.process, monitor_ref, flush);
                    observer.monitor_tags.remove(&monitor_ref.0);
                    (true, crate::resident_store::PeerDisposition::Restore)
                })
                .expect("demonitor observer retains a coherent resident address")
                .unwrap_or(false);
            (accepted, false)
        };
        if accepted {
            if tag_on_current {
                self.residents.remove_monitor_tag(&monitor_ref.0);
            }
            self.record_demonitor();
        }
        accepted
    }

    fn flush_down(&mut self, observer: &DreamPid, monitor_ref: &DreamRef) {
        if monitor_ref
            .local_parts(self.state.identity_domain())
            .is_none()
        {
            return;
        }
        self.ingest(observer);
        self.write_process(observer, |process| {
            if let Some(process) = process {
                SignalDispatch::flush_down(process, monitor_ref);
            }
        });
    }

    fn deliver_immediate_named_down(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &DreamRef,
        name: &AtomIndex,
        reason: &str,
    ) {
        let reason = erly_symbols::Atom::from_utf8(reason.as_bytes())
            .expect("monitor DOWN reason must be a valid atom");
        let reason = Term::atom_indexed(AtomIndex::pack(reason, 0, 0));
        let object =
            dreamvm_process::signal_queue::name_node_object(name, &self.state.local_node());
        let down = match self.take_monitor_tag_of(observer, monitor_ref) {
            Some(tag) => dreamvm_process::signal_queue::down_message_with_object_tagged(
                monitor_ref,
                tag.into_term(),
                object,
                reason,
                self.state.atom_table(),
            ),
            None => down_message_with_object(monitor_ref, object, reason, self.state.atom_table()),
        };
        let Some(outcome) =
            self.admit_resident_message(observer, &down, MsgToken::Undefined, false, true)
        else {
            return;
        };
        self.finish_resident_delivery(outcome, &down);
    }

    fn suspend_target(&mut self, suspender: &DreamPid, target: &DreamPid) -> u32 {
        // Self-suspend never reaches a backend: every BIF caller answers
        // `badarg` first, matching `erts_internal_suspend_process_2`.
        if suspender == target {
            return 0;
        }
        if !self.residents.is_current_pid(suspender) {
            // The suspender is not the leased resident. The target's park and
            // the origin's bookkeeping are two separate writes, because only
            // the target changes membership - the same non-atomic order the
            // table backend applies. Either one may still name the leased
            // resident: a process is suspended by a peer, so the target is the
            // one running its slice as often as not.
            let suspender_pid = suspender.clone();
            let total = self.write_process_disposed(target, |target| {
                let total = target.add_suspender(suspender_pid.clone());
                let mut disposition = crate::resident_store::PeerDisposition::Restore;
                if total == 1
                    && matches!(
                        target.status,
                        ProcessStatus::Created
                            | ProcessStatus::Runnable
                            | ProcessStatus::Running
                            | ProcessStatus::Waiting
                    )
                {
                    target.status = ProcessStatus::Suspended;
                    disposition = crate::resident_store::PeerDisposition::Parked;
                }
                (total, disposition)
            });
            let Some(total) = total else {
                return 0;
            };
            let suspended = target.clone();
            let _ = self.write_process_disposed(suspender, |origin| {
                origin.rare_mut().suspending.insert(suspended.clone());
                ((), crate::resident_store::PeerDisposition::Restore)
            });
            return total;
        }
        self.residents
            .with_noncurrent_process_mut(target, |origin, target| {
                let origin = origin
                    .expect("a branch selected by the current resident runs only under its lease");
                let total = target.add_suspender(origin.pid.clone());
                let mut disposition = crate::resident_store::PeerDisposition::Restore;
                if total == 1
                    && matches!(
                        target.status,
                        ProcessStatus::Created
                            | ProcessStatus::Runnable
                            | ProcessStatus::Running
                            | ProcessStatus::Waiting
                    )
                {
                    target.status = ProcessStatus::Suspended;
                    disposition = crate::resident_store::PeerDisposition::Parked;
                }
                origin.rare_mut().suspending.insert(target.pid.clone());
                (total, disposition)
            })
            .expect("suspend endpoints retain coherent resident addresses")
            .unwrap_or(0)
    }

    fn resume_target(&mut self, suspender: &DreamPid, target: &DreamPid) -> Option<u32> {
        if suspender == target {
            return None;
        }
        if !self.residents.is_current_pid(suspender) {
            let suspender = suspender.clone();
            let outcome = self
                .write_process_disposed(target, |target| {
                    let Some(total) = target.remove_suspender(&suspender) else {
                        return (None, crate::resident_store::PeerDisposition::Restore);
                    };
                    let before = target.status.clone();
                    let fully_clear = total == 0 && !target.has_suspend_hold();
                    if fully_clear && target.status == ProcessStatus::Suspended {
                        target.status = ProcessStatus::Runnable;
                    }
                    let disposition = membership_for_status(&before, &target.status);
                    (
                        Some((
                            total,
                            fully_clear,
                            target.pid.clone(),
                            target.is_suspended_by(&suspender),
                        )),
                        disposition,
                    )
                })
                .flatten();
            let (total, fully_clear, target, still_suspending) = outcome?;
            if !still_suspending {
                let target = target.clone();
                let _ = self.write_process_disposed(&suspender, |origin| {
                    if let Some(rare) = origin.rare_opt_mut() {
                        rare.suspending.remove(&target);
                    }
                    ((), crate::resident_store::PeerDisposition::Restore)
                });
            }
            if fully_clear {
                self.residents.queue_wakeup(target);
            }
            return Some(total);
        }
        let outcome = self
            .residents
            .with_noncurrent_process_mut(target, |origin, target| {
                let origin = origin
                    .expect("a branch selected by the current resident runs only under its lease");
                let Some(total) = target.remove_suspender(&origin.pid) else {
                    return (None, crate::resident_store::PeerDisposition::Restore);
                };
                let before = target.status.clone();
                let fully_clear = total == 0 && !target.has_suspend_hold();
                if fully_clear && target.status == ProcessStatus::Suspended {
                    target.status = ProcessStatus::Runnable;
                }
                if !target.is_suspended_by(&origin.pid)
                    && let Some(rare) = origin.rare_opt_mut()
                {
                    rare.suspending.remove(&target.pid);
                }
                (
                    Some((total, fully_clear, target.pid.clone())),
                    membership_for_status(&before, &target.status),
                )
            })
            .expect("resume endpoints retain coherent resident addresses")
            .flatten();
        let (total, fully_clear, target) = outcome?;
        if fully_clear {
            self.residents.queue_wakeup(target);
        }
        Some(total)
    }

    fn subscribe_signal(&mut self, pid: DreamPid, signal: &str) {
        self.state.subscribe_signal(pid, signal);
    }

    fn arm_native_timer(
        &mut self,
        destination: &Term,
        delay_ms: u64,
        message: Term,
        wrapped: bool,
    ) -> Result<DreamRef, dreamvm_process::SendError> {
        self.state
            .arm_native_timer(destination, delay_ms, message, wrapped)
    }

    fn access_native_timer(&mut self, timer_ref: &DreamRef, cancel: bool) -> Option<u64> {
        self.state.access_native_timer(timer_ref, cancel)
    }

    fn deliver_port_badsig(
        &mut self,
        port: &dreamvm_term::Port,
        owner: &DreamPid,
        sender: &DreamPid,
    ) {
        let badsig = erly_symbols::Atom::from_utf8(b"badsig").expect("badsig atom");
        let reason = ExitReason::Abnormal(Term::atom_indexed(AtomIndex::pack(badsig, 0, 0)));
        let wake = self.write_process(owner, |process| {
            let process = process?;
            process.push_signal(Signal::PortExit {
                from: port.clone(),
                reason,
            });
            Some(process.pid.clone())
        });
        if let Some(wake) = wake {
            self.residents.queue_wakeup(wake);
            if owner == sender {
                self.residents.request_self_signal_drain();
            }
        }
    }

    fn trace_message_enqueued(&mut self, target: &DreamPid, message: &Term) {
        let Some(hook) = self.state.receive_trace_hook() else {
            return;
        };
        let Some(target) = self.read_process(target, |process| process.map(|p| p.pid.clone()))
        else {
            return;
        };
        // The re-entered hook keeps whatever current resident this context
        // has. A boundary context has none, which is the same current the
        // table backend passes its own trace hook.
        let current = self
            .residents
            .current_process()
            .map(|process| process.pid.clone());
        let key = current.as_ref().map(|current| {
            LocalPidKey::validated(self.state.identity_domain(), current)
                .expect("a leased resident has local VM provenance")
        });
        let current = current
            .as_ref()
            .zip(key.as_ref())
            .map(|(pid, key)| CurrentResident::new(pid, key));
        ResidentOps::with_callbacks(self, &Self::CALLBACKS, current, |residents| {
            hook(residents, &target, message)
        });
    }

    fn cancel_receive_timer_ref(&mut self, timer_ref: &DreamRef) {
        self.state.cancel_receive_timer_ref(timer_ref);
    }

    fn take_pending_self_gc(&mut self) -> bool {
        self.residents.take_self_gc()
    }

    fn take_pending_self_system_task(&mut self) -> bool {
        self.residents.take_self_system_task()
    }

    fn take_pending_self_signal_drain(&mut self) -> bool {
        self.residents.take_self_signal_drain()
    }

    fn take_pending_wakeups(&mut self) -> Vec<DreamPid> {
        self.residents.take_pending_wakeups()
    }

    fn arm_pending_self_gc(&mut self) {
        self.residents.request_self_gc();
    }

    fn arm_pending_self_system_task(&mut self) {
        self.residents.request_self_system_task();
    }

    fn arm_pending_self_signal_drain(&mut self) {
        self.residents.request_self_signal_drain();
    }

    fn queue_wakeups(&mut self, wakeups: &mut dyn Iterator<Item = DreamPid>) {
        for pid in wakeups {
            self.residents.queue_wakeup(pid);
        }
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

    fn start_timer(
        &mut self,
        now: u64,
        delay: u64,
        destination: OffHeapTerm,
        message: OffHeapTerm,
        delivery: dreamvm_timer::DeliveryKind,
    ) -> DreamRef {
        self.state
            .timers_mut()
            .start(now, delay, destination, message, delivery)
    }

    fn start_timer_abs(
        &mut self,
        deadline: u64,
        destination: OffHeapTerm,
        message: OffHeapTerm,
        delivery: dreamvm_timer::DeliveryKind,
    ) -> DreamRef {
        self.state
            .timers_mut()
            .start_abs(deadline, destination, message, delivery)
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

    fn queue_wakeup(&mut self, pid: DreamPid) {
        self.residents.queue_wakeup(pid);
    }

    fn queue_fiber_apply_cancel(&mut self, runner: DreamPid) {
        self.residents.queue_fiber_apply_cancel(runner);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_prepared_fiber_apply_cancels(
        &mut self,
        runners: dreamvm_resources::PreparedOwnedBatch<DreamPid>,
    ) {
        self.residents.commit_prepared_fiber_apply_cancels(runners);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn stage_resident_signal_recipe(
        &mut self,
        target: &DreamPid,
        recipe: dreamvm_process::ResidentSignalPublicationRecipe,
    ) -> bool {
        if let Some(producer) = self.read_process(target, |process| {
            process.map(|process| process.inbox.producer())
        }) {
            if !producer.stage_resident_signal_recipe(recipe) {
                return false;
            }
            self.residents.queue_wakeup(target.clone());
            return true;
        }
        self.state.stage_nonresident_signal_recipe(target, recipe)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn stage_resident_identity_signal(
        &mut self,
        target: &DreamPid,
        signal: dreamvm_process::Signal,
    ) -> bool {
        if let Some(producer) = self.read_process(target, |process| {
            process.map(|process| process.inbox.producer())
        }) {
            if !producer.stage_relationship_signal(signal) {
                return false;
            }
            self.residents.queue_wakeup(target.clone());
            return true;
        }
        self.state.stage_nonresident_identity_signal(target, signal)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_prepared_local_wakeup(
        &mut self,
        wake: dreamvm_resources::PreparedOwnedBatch<DreamPid>,
    ) {
        self.residents.commit_prepared_wakeup(wake);
    }

    fn take_monitor_tag(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &DreamRef,
    ) -> Option<OffHeapTerm> {
        self.residents.take_monitor_tag_of(observer, monitor_ref)
    }

    fn home_is_local(&self, target: &DreamPid) -> bool {
        Self::target_is_home_local(self, target)
    }

    fn try_route_cross_sched(&self, signal: CrossSchedSignal) -> bool {
        Self::route_cross_sched(self, signal)
    }

    fn deliver_send(
        &mut self,
        caller: &DreamPid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
    ) -> Result<Option<DreamPid>, dreamvm_process::SendError> {
        Self::deliver_send(self, caller, to, msg, wake_target_on_success)
    }

    fn ingest(&mut self, pid: &DreamPid) {
        Self::ingest(self, pid);
    }

    fn close_inbox_and_ingest(&mut self, pid: &DreamPid) -> bool {
        Self::seal_ingress_and_ingest(self, pid)
    }

    fn trace_message_enqueued(&mut self, target: &DreamPid, msg: &Term) {
        Self::trace_message_enqueued(self, target, msg);
    }

    fn route_or_deliver_introspect_reply(
        &self,
        requester: &DreamPid,
        req_ref: &DreamRef,
        result: Term,
        cell: &dreamvm_resources::cross_sched::IntrospectReply,
    ) {
        Self::route_or_deliver_introspect_reply(self, requester, req_ref, result, cell);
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

    fn route_local_delivery(
        &mut self,
        target: DreamPid,
        message: &Term,
        token: MsgToken,
        wake_target: bool,
        priority: bool,
    ) -> Option<DreamPid> {
        self.deliver_local_pid_routed(target, message, token, wake_target, priority)
    }

    fn publish_pending_trap(&mut self, pid: &DreamPid) -> bool {
        Self::publish_pending_trap(self, pid)
    }

    fn admit_boundary_beam_child(
        &mut self,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        #[cfg(feature = "beam")]
        {
            let Self {
                state, residents, ..
            } = self;
            residents.admit_boundary_beam_child(state, opts, intent)
        }
        #[cfg(not(feature = "beam"))]
        {
            // A native-only kernel runs no BEAM code and terminates no
            // distribution, so no inbound spawn request can reach it.
            let _ = (opts, intent);
            Err(dreamvm_process::SpawnLimitError)
        }
    }

    fn insert_monitor_tag_of(
        &mut self,
        observer: &DreamPid,
        monitor_ref: DreamRef,
        tag: OffHeapTerm,
    ) {
        self.residents
            .insert_monitor_tag_of(observer, monitor_ref, tag);
    }

    fn deliver_external(&mut self, target: &DreamPid, msg: Term) -> bool {
        Self::deliver_external(self, target, msg)
    }

    fn send_msg_token_prio(
        &mut self,
        target: &DreamPid,
        msg: &Term,
        token: MsgToken,
        priority: bool,
    ) -> bool {
        let Some(outcome) = self.admit_resident_message(target, msg, token, priority, false) else {
            return false;
        };
        self.finish_resident_delivery(outcome, msg);
        true
    }

    fn deliver_external_user(
        &mut self,
        target: &DreamPid,
        msg: Term,
        wire_token: Option<Term>,
    ) -> bool {
        let decoded = wire_token
            .as_ref()
            .and_then(dreamvm_process::SeqTraceToken::try_from_dist_term);
        if !Self::send_msg_token_prio(self, target, &msg, MsgToken::from_user_send(decoded), false)
        {
            return false;
        }
        self.wake_external_delivery(target);
        true
    }

    fn deliver_external_alias(
        &mut self,
        alias: &DreamRef,
        msg: Term,
        wire_token: Option<Term>,
        priority: bool,
    ) -> bool {
        if alias.local_parts(self.state.identity_domain()).is_none() {
            return false;
        }
        if let Some(owner) = self.state.resolve_alias(alias) {
            let is_prio = priority && self.state.is_priority_alias(alias);
            let decoded = wire_token
                .as_ref()
                .and_then(dreamvm_process::SeqTraceToken::try_from_dist_term);
            return self
                .deliver_alias_routed(
                    owner,
                    alias.clone(),
                    msg,
                    MsgToken::from_user_send(decoded),
                    true,
                    is_prio,
                )
                .is_some();
        }
        if let Some(sender) = self.state.take_channel_alias(alias) {
            sender.send(msg);
            return true;
        }
        false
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

/// Recommended stack size for a thread which drives the process kernel.
pub const NATIVE_SCHEDULER_STACK_SIZE: usize = 2 * 1024 * 1024;

/// Work observed during one native process-kernel drive pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunResult {
    /// No immediately runnable work remained.
    Drained,
    /// At least one ingress operation, timer, host, or fiber made progress.
    Progress,
}

/// Complete private configuration for one scheduler-owned root Rust host.
///
/// The optional registration is an already-interned VM atom. Runtime adapters
/// which historically register asynchronously leave it absent; the root
/// gen-server path supplies it so collision selection precedes initialization.
#[doc(hidden)]
pub struct RootRustHostConfig {
    opts: SpawnOpts,
    trap_exit: bool,
    native_type: &'static str,
    registration: Option<AtomIndex>,
}

impl RootRustHostConfig {
    /// Configure an unnamed native host with the exact spawn options.
    #[must_use]
    pub const fn new(opts: SpawnOpts, native_type: &'static str) -> Self {
        Self {
            opts,
            trap_exit: false,
            native_type,
            registration: None,
        }
    }

    /// Set the private candidate's exit-signal policy before publication.
    #[must_use]
    pub const fn trap_exit(mut self, enabled: bool) -> Self {
        self.trap_exit = enabled;
        self
    }

    /// Register an already-interned name immediately after resident and host
    /// publication, with synchronous rollback on collision.
    #[must_use]
    pub fn registered(mut self, name: AtomIndex) -> Self {
        self.registration = Some(name);
        self
    }
}

/// A root Rust host could not complete private admission.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RootRustHostAdmissionError {
    /// VM-wide process admission or resident publication capacity was exhausted.
    #[error("process admission capacity was reached")]
    ProcessLimit,
    /// The scheduler-local active host drive set could not retain one seat.
    #[error("the root Rust host attachment capacity was reached")]
    AttachmentCapacity,
    /// The optional name could not be registered after host publication.
    #[error("the root Rust host name could not be registered: {reason:?}")]
    Name {
        /// Stable registry rejection class.
        reason: NameRegError,
        /// Exact conflicting process or port captured under the registry lock.
        existing: Option<RegName>,
    },
}

/// A static-home publication could not retain its final directory slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativePlacementCapacity;

/// Scheduler-owned operations for the nonresident file-device driver.
///
/// This context deliberately exposes no process-table handle and no resident
/// execution-owner operation. The file-device bridge may publish the mailbox
/// for an already reserved device PID, classify whether that mailbox remains
/// resident, and consume its messages with native receive semantics.
///
/// It names an owner rather than a table. The bridge needs both halves --
/// spawn defaults and VM identity are resident-independent state, while
/// seating a mailbox and consuming its messages is resident work -- and its
/// owner's [`ResidentOps`] binding is the one value that carries the pair. The
/// binding is made once by the driving kernel, because the service is
/// nonresident: it owns no process and drives no slice, so it never has a
/// current resident.
#[cfg(feature = "beam")]
#[doc(hidden)]
pub struct FileDeviceServiceContext<'a, 'scope> {
    residents: &'a mut ResidentOps<'scope>,
}

#[cfg(feature = "beam")]
impl FileDeviceServiceContext<'_, '_> {
    /// Publish one reserved file-device mailbox before its host returns the PID.
    ///
    /// Returns `false` only when the supposedly fresh PID is already resident.
    /// The rejected reservation is consumed without changing the existing
    /// resident.
    ///
    /// The process record is built by the owner, not here: the spawn defaults
    /// and identity domain it needs live in the owner's resident-independent
    /// half, which this context deliberately cannot reach around.
    pub fn publish_reserved_mailbox(
        &mut self,
        pid: &DreamPid,
        reservation: dreamvm_process::FreshPidReservation,
    ) -> bool {
        self.residents.publish_runtime_mailbox(pid, reservation)
    }

    /// Classify whether this scheduler still owns the device mailbox.
    pub fn mailbox_is_resident(&self, pid: &DreamPid) -> bool {
        self.residents.resident_pid(pid).is_some()
    }

    /// Consume one device message with the native receive trace semantics.
    pub fn take_mailbox_message(&mut self, pid: &DreamPid) -> Option<Term> {
        dreamvm_rust_process::take_native_message_with_residents(self.residents, pid)
    }
}

/// One scheduler-owned, nonresident driver for file-device mailboxes.
///
/// Unlike [`dreamvm_rust_process::DriveRustProcess`], this driver has no PID,
/// resident execution attachment, process-exit callback, or process-table
/// access. It owns only the bridge channels and tracked device identities. The
/// scheduler drops it after its lifecycle source closes.
#[cfg(feature = "beam")]
#[doc(hidden)]
pub trait FileDeviceServiceDriver: Send {
    /// Stable diagnostic key for drive-ledger attribution.
    fn type_name(&self) -> &'static str;

    /// Publish pending births and drain live device mailboxes once.
    fn drive(&mut self, context: &mut FileDeviceServiceContext<'_, '_>) -> u32;

    /// Whether the lifecycle source closed and the driver can be dropped.
    fn is_closed(&self) -> bool;
}

struct NativeFiber {
    future: FiberFuture,
    resume: Resume,
    park: NativeFiberPark,
    #[cfg(test)]
    terminal_drop_probe: Option<NativeFiberTerminalDropProbe>,
}

#[cfg(test)]
struct NativeFiberTerminalDropProbe;

#[cfg(test)]
struct NativeFiberTerminalDropObservation {
    home: std::thread::ThreadId,
    exited: Arc<AtomicBool>,
    observed: Arc<AtomicBool>,
    panic: Option<&'static str>,
}

#[cfg(test)]
thread_local! {
    static NATIVE_FIBER_TERMINAL_DROP: std::cell::RefCell<
        Option<NativeFiberTerminalDropObservation>
    > = const { std::cell::RefCell::new(None) };
    static FORCE_PENDING_NATIVE_ACTIVATION_MISMATCH: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct PendingNativeActivationMismatchGuard;

#[cfg(test)]
impl Drop for PendingNativeActivationMismatchGuard {
    fn drop(&mut self) {
        FORCE_PENDING_NATIVE_ACTIVATION_MISMATCH.set(false);
    }
}

#[cfg(test)]
pub(crate) fn force_pending_native_activation_mismatch() -> PendingNativeActivationMismatchGuard {
    FORCE_PENDING_NATIVE_ACTIVATION_MISMATCH.set(true);
    PendingNativeActivationMismatchGuard
}

#[cfg(test)]
fn take_pending_native_activation_mismatch() -> bool {
    FORCE_PENDING_NATIVE_ACTIVATION_MISMATCH.replace(false)
}

#[cfg(test)]
impl Drop for NativeFiberTerminalDropProbe {
    fn drop(&mut self) {
        let observation = NATIVE_FIBER_TERMINAL_DROP.with(|slot| {
            slot.borrow_mut()
                .take()
                .expect("a terminal fiber drop probe retains its observation")
        });
        assert_eq!(
            std::thread::current().id(),
            observation.home,
            "a native fiber is destroyed only on its owner thread"
        );
        assert!(
            observation.exited.load(Ordering::Acquire),
            "the resident reaches Exited before its fiber is destroyed"
        );
        observation.observed.store(true, Ordering::Release);
        if let Some(label) = observation.panic {
            panic!("{label}");
        }
    }
}

#[cfg(test)]
impl NativeFiber {
    fn install_terminal_drop_probe(
        &mut self,
        exited: Arc<AtomicBool>,
        observed: Arc<AtomicBool>,
        panic: Option<&'static str>,
    ) {
        NATIVE_FIBER_TERMINAL_DROP.with(|slot| {
            assert!(
                slot.replace(Some(NativeFiberTerminalDropObservation {
                    home: std::thread::current().id(),
                    exited,
                    observed,
                    panic,
                }))
                .is_none(),
                "one owner thread arms at most one terminal fiber drop probe"
            );
        });
        assert!(
            self.terminal_drop_probe
                .replace(NativeFiberTerminalDropProbe)
                .is_none(),
            "one native fiber carries at most one terminal drop probe"
        );
    }
}

#[cfg(feature = "beam")]
impl NativeFiber {
    /// Compile-time tripwire for native-fiber execution storage.
    ///
    /// `resume` exposes its ordinary term slots, while the coroutine is opaque
    /// and therefore blocks taskless collection whenever this owner is
    /// resident. No zero-root authority is minted from this record.
    fn assert_gc_field_contract(&mut self) {
        let Self {
            future: _future,
            resume,
            park: _park,
            #[cfg(test)]
                terminal_drop_probe: _terminal_drop_probe,
        } = self;
        resume.visit_term_roots_mut(|_slot| {});
        let _: fn(&NativeFiberPark) = NativeFiberPark::assert_gc_field_contract;
    }
}

struct NativeFiberEntry {
    pid: DreamPid,
    /// Directory generation the resident held when this fiber was installed.
    directory: dreamvm_process::DirectoryGeneration,
    /// Independent attachment generation, so a wire-equal PID replacement
    /// cannot be authorized by a delayed key.
    attachment: FiberAttachmentGeneration,
    fiber: NativeFiber,
}

#[cfg(feature = "beam")]
impl NativeFiberEntry {
    fn assert_gc_field_contract(&mut self) {
        let Self {
            pid: _pid,
            directory: _directory,
            attachment: _attachment,
            fiber,
        } = self;
        fiber.assert_gc_field_contract();
    }
}

/// One capacity-complete fiber prepared before its resident is published.
///
/// The guard owns the payload while the admission is still fallible; dropping
/// it destroys the fiber under containment, so a rolled-back admission never
/// leaks a coroutine.
pub(crate) struct PreparedNativeFiber {
    pid: DreamPid,
    directory: dreamvm_process::DirectoryGeneration,
    key: FiberAttachmentKey,
    fiber: Option<NativeFiber>,
}

impl PreparedNativeFiber {
    pub(crate) const fn key(&self) -> FiberAttachmentKey {
        self.key
    }
}

impl Drop for PreparedNativeFiber {
    fn drop(&mut self) {
        if let Some(fiber) = self.fiber.take() {
            drop_native_fiber_contained(fiber);
        }
    }
}

/// One installed fiber that stays private until PID publication.
///
/// Drop takes the exact entry back out and destroys the payload, so the
/// rollback order is resident, then attachment, then `+P`.
struct CommittedNativeFiber<'store> {
    registry: Option<&'store mut NativeFiberRegistry>,
    pid: DreamPid,
    directory: dreamvm_process::DirectoryGeneration,
    key: FiberAttachmentKey,
}

impl CommittedNativeFiber<'_> {
    fn commit(mut self) -> FiberAttachmentKey {
        self.registry = None;
        self.key
    }
}

impl Drop for CommittedNativeFiber<'_> {
    fn drop(&mut self) {
        let Some(registry) = self.registry.take() else {
            return;
        };
        let fiber = registry
            .take_exact(&self.pid, self.directory, self.key)
            .expect("an armed private fiber remains installed");
        drop_native_fiber_contained(fiber);
    }
}

/// External execution payload prepared before one resident publication.
///
/// Publication installs this payload under an armed rollback guard before the
/// resident becomes visible. `None` is reserved for execution whose complete
/// payload is already owned by `ResidentBody`, such as a pending BEAM fiber.
pub(crate) enum PreparedResidentAttachment {
    #[cfg(feature = "beam")]
    None,
    PendingRustHost(PreparedHostAttachment),
    ActiveRustHost(PreparedActiveHostAttachment),
    NativeFiber(Box<PreparedNativeFiber>),
}

impl PreparedResidentAttachment {
    fn matches_execution(&self, execution: &ResidentExecution) -> bool {
        match (self, execution) {
            (
                Self::PendingRustHost(prepared),
                ResidentExecution::PendingSpawn(crate::resident_store::PendingPlan::RustHost {
                    attachment,
                    ..
                }),
            ) => prepared.key() == *attachment,
            (
                Self::ActiveRustHost(prepared),
                ResidentExecution::Active(ActiveExecution::RustHost(attachment)),
            ) => prepared.key() == *attachment,
            (
                Self::NativeFiber(prepared),
                ResidentExecution::PendingSpawn(crate::resident_store::PendingPlan::Fiber {
                    attachment,
                    ..
                })
                | ResidentExecution::Active(ActiveExecution::Fiber(attachment)),
            ) => prepared.key() == *attachment,
            #[cfg(feature = "beam")]
            (
                Self::None,
                ResidentExecution::PendingSpawn(crate::resident_store::PendingPlan::BeamFiber {
                    ..
                }),
            ) => true,
            _ => false,
        }
    }

    fn install<'kernel>(
        self,
        hosts: &'kernel mut HostAttachmentStore,
        #[cfg_attr(feature = "beam", allow(unused_variables))]
        fibers: &'kernel mut NativeFiberRegistry,
    ) -> CommittedResidentAttachment<'kernel> {
        match self {
            #[cfg(feature = "beam")]
            Self::None => CommittedResidentAttachment::None,
            Self::PendingRustHost(prepared) => CommittedResidentAttachment::PendingRustHost(
                hosts.install_private_pending(prepared),
            ),
            Self::ActiveRustHost(prepared) => {
                CommittedResidentAttachment::ActiveRustHost(hosts.install_private_active(prepared))
            }
            Self::NativeFiber(prepared) => {
                CommittedResidentAttachment::NativeFiber(fibers.install_private(*prepared))
            }
        }
    }
}

/// Armed external half of one private resident publication.
///
/// This guard is declared before the resident rollback guard. An unwind thus
/// removes the resident first, then this exact attachment, before the PID
/// publication returns its process-limit reservation.
enum CommittedResidentAttachment<'kernel> {
    #[cfg(feature = "beam")]
    None,
    PendingRustHost(CommittedPendingHostAttachment<'kernel>),
    ActiveRustHost(CommittedActiveHostAttachment<'kernel>),
    NativeFiber(CommittedNativeFiber<'kernel>),
}

impl CommittedResidentAttachment<'_> {
    fn commit(self) {
        match self {
            #[cfg(feature = "beam")]
            Self::None => {}
            Self::PendingRustHost(attachment) => {
                let _ = attachment.commit();
            }
            Self::ActiveRustHost(attachment) => {
                let _ = attachment.commit();
            }
            Self::NativeFiber(attachment) => {
                let _ = attachment.commit();
            }
        }
    }
}

/// Destroy one fiber payload without letting its destructor panic escape.
fn drop_native_fiber_contained(fiber: NativeFiber) {
    let already_panicking = std::thread::panicking();
    let dropped = drop_native_fiber_result(fiber);
    if !already_panicking && let Err(payload) = dropped {
        std::panic::resume_unwind(payload);
    }
}

fn drop_native_fiber_result(fiber: NativeFiber) -> std::thread::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(fiber)))
}

/// VM-scoped fiber registry keyed only after local provenance validation.
struct NativeFiberRegistry {
    identity_domain: dreamvm_term::VmIdentityDomain,
    entries: HashMap<(u32, u32), NativeFiberEntry>,
    next_attachment: FiberAttachmentGeneration,
}

#[cfg(feature = "beam")]
impl NativeFiberRegistry {
    /// Compile-time tripwire for the registry owner shape.
    fn assert_gc_field_contract(&mut self) {
        let Self {
            identity_domain: _identity_domain,
            entries: _entries,
            next_attachment: _next_attachment,
        } = self;
        let _: fn(&mut NativeFiberEntry) = NativeFiberEntry::assert_gc_field_contract;
    }
}

impl NativeFiberRegistry {
    fn new(identity_domain: dreamvm_term::VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            entries: HashMap::new(),
            next_attachment: FiberAttachmentGeneration::INITIAL,
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn key(&self, pid: &DreamPid) -> Option<(u32, u32)> {
        pid.local_parts(&self.identity_domain)
    }

    /// Allocate the next independent attachment generation, or answer `None`
    /// once the counter is exhausted. An exhausted counter does not advance.
    fn try_allocate_attachment(&mut self) -> Option<FiberAttachmentGeneration> {
        let attachment = self.next_attachment;
        self.next_attachment = attachment.checked_next()?;
        Some(attachment)
    }

    /// Install a direct test fixture while retaining attachment generations.
    #[cfg(test)]
    fn insert(
        &mut self,
        pid: DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        fiber: NativeFiber,
    ) -> Option<NativeFiber> {
        let resident = self
            .key(&pid)
            .expect("a native fiber belongs to this process kernel's VM");
        let attachment = self
            .try_allocate_attachment()
            .expect("one VM cannot exhaust 2^64 fiber attachments");
        self.entries
            .insert(
                resident,
                NativeFiberEntry {
                    pid,
                    directory,
                    attachment,
                    fiber,
                },
            )
            .map(|entry| entry.fiber)
    }

    /// The exact key naming the fiber currently installed for `pid`.
    #[cfg(test)]
    fn exact_key(&self, pid: &DreamPid) -> Option<FiberAttachmentKey> {
        let entry = self.entries.get(&self.key(pid)?)?;
        FiberAttachmentKey::validated(
            &self.identity_domain,
            pid,
            entry.directory,
            entry.attachment,
        )
    }

    /// Whether `key` still names the fiber installed for the current resident.
    ///
    /// `directory` comes from the live resident lease rather than from `key`,
    /// so this joins all three authorities instead of merely proving that the
    /// registry entry agrees with a stale attachment token.
    fn exact_terminal_matches(
        &self,
        pid: &DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        key: FiberAttachmentKey,
    ) -> bool {
        key.matches(&self.identity_domain, pid, directory)
            && self.key(pid).is_some_and(|resident| {
                self.entries.get(&resident).is_some_and(|entry| {
                    entry.pid == *pid
                        && entry.directory == directory
                        && entry.attachment == key.attachment_generation()
                })
            })
    }

    /// Whether any fiber phase remains installed for this exact full PID.
    fn has_terminal_entry(&self, pid: &DreamPid) -> bool {
        self.key(pid).is_some_and(|resident| {
            self.entries
                .get(&resident)
                .is_some_and(|entry| entry.pid == *pid)
        })
    }

    /// Reserve capacity and one attachment generation for a fiber that is not
    /// installed yet.
    fn prepare(
        &mut self,
        pid: DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        fiber: NativeFiber,
    ) -> Result<PreparedNativeFiber, crate::resident_store::ResidentSeatError> {
        use crate::resident_store::ResidentSeatError;
        let resident = self.key(&pid).ok_or(ResidentSeatError::ForeignPid)?;
        if self.entries.contains_key(&resident) {
            return Err(ResidentSeatError::Duplicate);
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| ResidentSeatError::Allocation)?;
        let attachment = self
            .try_allocate_attachment()
            .ok_or(ResidentSeatError::AttachmentGenerationExhausted)?;
        let key = FiberAttachmentKey::validated(&self.identity_domain, &pid, directory, attachment)
            .ok_or(ResidentSeatError::ProcessIdentity)?;
        Ok(PreparedNativeFiber {
            pid,
            directory,
            key,
            fiber: Some(fiber),
        })
    }

    /// Install a prepared fiber behind an armed private rollback guard.
    fn install_private(&mut self, mut prepared: PreparedNativeFiber) -> CommittedNativeFiber<'_> {
        let resident = self
            .key(&prepared.pid)
            .expect("a prepared native fiber belongs to this VM");
        assert!(
            !self.entries.contains_key(&resident),
            "a prepared native fiber cannot replace a live attachment"
        );
        self.entries.insert(
            resident,
            NativeFiberEntry {
                pid: prepared.pid.clone(),
                directory: prepared.directory,
                attachment: prepared.key.attachment_generation(),
                fiber: prepared
                    .fiber
                    .take()
                    .expect("one prepared native fiber owns its payload"),
            },
        );
        CommittedNativeFiber {
            registry: Some(self),
            pid: prepared.pid.clone(),
            directory: prepared.directory,
            key: prepared.key,
        }
    }

    /// Detach the fiber payload named exactly by `key`.
    ///
    /// The composite resident close calls this after its directory close
    /// claim. A stale directory or attachment generation answers `None`
    /// rather than surrendering a live successor's payload.
    #[allow(dead_code)]
    fn take_exact(
        &mut self,
        pid: &DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        key: FiberAttachmentKey,
    ) -> Option<NativeFiber> {
        if !self.exact_terminal_matches(pid, directory, key) {
            return None;
        }
        let resident = self.key(pid)?;
        self.entries.remove(&resident).map(|entry| entry.fiber)
    }

    fn get_mut(&mut self, pid: &DreamPid) -> Option<&mut NativeFiber> {
        let key = self.key(pid)?;
        self.entries.get_mut(&key).map(|entry| &mut entry.fiber)
    }

    fn keys(&self) -> impl Iterator<Item = &DreamPid> {
        self.entries.values().map(|entry| &entry.pid)
    }

    #[cfg(feature = "beam")]
    fn contains(&self, pid: &DreamPid) -> bool {
        self.key(pid)
            .is_some_and(|key| self.entries.contains_key(&key))
    }
}

/// External payload proven to match one exact resident terminal.
///
/// This enum is move-only because its host arm carries the store-minted proof
/// which authorizes one later detach. Production exit, halt, and owner-thread
/// shutdown all consume this proof through the common resident close tail.
enum PreparedTerminalAttachment {
    None,
    RustHost(PreparedHostTerminalAttachment),
    Fiber(FiberAttachmentKey),
}

/// One copy-free, allocation-free resident terminal prevalidation result.
struct PreparedResidentTerminal {
    pid: DreamPid,
    directory: dreamvm_process::DirectoryGeneration,
    attachment: PreparedTerminalAttachment,
    startup_selected: bool,
    #[cfg(feature = "term-heap-kernel-migration")]
    force_immediate: bool,
    #[cfg(feature = "term-heap-kernel-migration")]
    holder_drop_panic: Option<crate::host_attachment::HostPanic>,
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    active_completion: Option<crate::run_loop::PendingActiveBeamCompletion>,
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    active_reason_replacement: Option<OwnedTerm>,
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    active_status_replacement: Option<ExitStatusReason>,
}

enum ResidentExitMode<'ticket> {
    Ordinary,
    StartupClose {
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        ticket: &'ticket Arc<crate::spawn_child::StartupCloseTicket>,
    },
}

/// Heap-independent reason selected by one active BEAM terminal.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
pub(crate) enum ActiveSelectedExitReason {
    Normal,
    Abnormal(OwnedTerm),
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl ActiveSelectedExitReason {
    pub(crate) fn from_owned(reason: OwnedTerm) -> Self {
        if reason
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "normal")
        {
            Self::Normal
        } else {
            Self::Abnormal(reason)
        }
    }
}

impl ResidentExitMode<'_> {
    fn force_immediate(&self) -> bool {
        matches!(self, Self::StartupClose { .. })
    }
}

/// Typed reason a composite terminal cannot start while the lease is armed.
#[derive(Debug)]
pub(crate) enum ResidentTerminalPrepareError {
    Resident(#[allow(dead_code)] ResidentSeatError),
    StartupCleanupMismatch,
    MissingHostAttachment,
    MissingFiberAttachment,
    UnexpectedHostAttachment,
    UnexpectedFiberAttachment,
    HostTerminalAlreadyDeferred,
    HostTerminalNotDeferred,
    HostTerminalNotRustHost,
    HostTerminalChanged,
    StartupTerminalChanged,
    #[cfg(feature = "term-heap-kernel-migration")]
    StartupOwnedReasonRequired,
}

/// Result of the callback and startup-selection half of a terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResidentTerminalSelection {
    Continue,
    Deferred,
}

/// Rootless selected watcher classification before any deferred claim moves.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Eq, PartialEq)]
enum SelectedSupervisedHostStop {
    /// A live callback owner stopped by panicking.
    LivePanicked { message: RustPanicMessage },
    /// A live callback owner disappeared without a panic payload.
    LiveCancelled,
    /// An auxiliary task cannot displace the retained terminal producer.
    AuxiliaryDeferred,
    /// The retained producer completed without changing its prepared reason.
    CompleteRetained,
    /// The retained producer panic must replace every mutable prepared owner.
    ReplaceDeferred { message: RustPanicMessage },
}

/// Why one running process value could not become heap-independent.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
pub(crate) enum RunningOwnedTermDetachFailure {
    RootInventory,
    Detach(dreamvm_gc::ProcessOwnedTermDetachFailure),
}

/// Why one root-free terminal plan could not become a heap-independent value.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
pub(crate) enum RunningOwnedTermBuildFailure {
    BuildPlan,
    RootMap,
    RootInventory,
    Preparation,
    Build,
    Detach(dreamvm_gc::ProcessOwnedTermDetachFailure),
}

/// Sequential-trace action selected before one running message detaches.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunningMessageTokenAction {
    /// Internal delivery retains the receiver's active token unchanged.
    Preserve,
    /// User send resets a tokenless receiver or installs the sender snapshot.
    UserSend,
}

/// Heap-independent message cohort detached at one instruction boundary.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
pub(crate) struct RunningDetachedMessage {
    pub(crate) roots: dreamvm_gc::ProcessDetachedMessageRootBatch,
    pub(crate) token: dreamvm_process::InboxMessageTokenPurpose,
}

/// Why one running message cohort could not become heap-independent.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
pub(crate) enum RunningMessageDetachFailure {
    Detach(dreamvm_term::RegionSetFragmentDetachRejection),
}

/// Why a selected destination-owned message could not become visible.
///
/// Every failure occurs before the inbox publication terminal. A reservation
/// is cancelled while it is still current, and the destination process keeps
/// its exact Store membership.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
pub(crate) enum ResidentMailboxPublicationFailure {
    Resident(ResidentSeatError),
    NativeOwner(TasklessGcBlock),
    UnsupportedExecution(ResidentExecutionKind),
    OutputAllocation,
    Reservation,
    RootInventory,
    ImportPreparation,
    HeapInstall,
    UnsupportedToken,
}

/// Owner-side result of one selected mailbox publication.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
pub(crate) struct ResidentMailboxPublicationOutcome {
    pub(crate) target: DreamPid,
    pub(crate) retirement_incident: bool,
}

/// Owner-side result of consuming one selected stable-producer front.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentStagedDrainOutcome {
    /// The exact resident no longer exists.
    Missing,
    /// No admitted entries remained after the owner-side drain.
    Drained {
        /// At least one committed source retired a contained external owner.
        retirement_incident: bool,
    },
    /// A rooted native front remains parked without a retry wake.
    Parked,
    /// The process has not activated its execution and retains the full front.
    PendingSpawn,
    /// A one-way source or destination failure retired the exact process.
    Retired,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
enum ResidentStagedDrainTransaction {
    Drained { retirement_incident: bool },
    Parked,
    Fatal(ResidentRootlessStagedFatalContainment),
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
struct ResidentStagedProducerClosed;
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
struct ResidentStagedSourceRetired;

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
struct ResidentRootlessStagedFatalContainment {
    _producer_closed: ResidentStagedProducerClosed,
    _source_retired: ResidentStagedSourceRetired,
    reason: ExitReason,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn contain_failed_resident_staged_front(
    retired: Vec<StagedEntry>,
) -> ResidentRootlessStagedFatalContainment {
    drop(retired);
    ResidentRootlessStagedFatalContainment {
        _producer_closed: ResidentStagedProducerClosed,
        _source_retired: ResidentStagedSourceRetired,
        reason: ExitReason::SystemLimit,
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
enum SelectedMailboxPayload {
    Owned(OwnedTerm),
    Build(PreparedTermBuildPlan),
}

/// Move-only completion of one installed selected stable-producer front.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
struct InstalledRunningResidentInboxPublication<'roots> {
    postcommit: SchedulerResidentInboxPostcommitPublication,
    retained_zero_roots: crate::root_inventory::RetainedZeroRoots<'roots>,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl InstalledRunningResidentInboxPublication<'_> {
    /// Bind the carrier to its withdrawn resident and publish exactly once.
    fn publish(self, process: &mut dreamvm_process::Process) -> bool {
        let Self {
            postcommit,
            retained_zero_roots,
        } = self;
        let retirement_incident = process
            .prepare_scheduler_resident_inbox_postcommit(postcommit)
            .publish();
        drop(retained_zero_roots);
        retirement_incident
    }
}

/// Install and publish one prepared stable-producer front under exact roots.
///
/// The prepared variant owns all message, recipe, and identity-specific
/// validation. Holder code supplies only its complete inventory. The retained
/// process authority binds and publishes the installed carrier before any
/// zero-root proof can be dropped.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn install_and_publish_running_resident_inbox<'roots>(
    publication: PrevalidatedResidentStagedPublication,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    atom_table: &AtomTable,
    inventory: RunningRootInventory<'roots>,
) -> Result<
    InstalledRunningResidentInboxPublication<'roots>,
    ResidentInboxPublicationInstallFailure<crate::root_inventory::RootInventoryAdmissionError>,
> {
    let mut retained_zero_roots = None;
    let postcommit = match publication {
        PrevalidatedResidentStagedPublication::Message(publication) => publication
            .install_for_scheduler_terminal(heap_scope, term_lease, |admission| {
                let inventory = inventory.admit(admission)?;
                let (roots, zero_roots) = inventory.into_process_region_install_parts();
                retained_zero_roots = Some(zero_roots);
                Ok(roots)
            })?,
        PrevalidatedResidentStagedPublication::Signal(publication) => publication
            .install_for_scheduler_terminal(heap_scope, term_lease, atom_table, |admission| {
                let inventory = inventory.admit(admission)?;
                let (roots, zero_roots) = inventory.into_process_region_install_parts();
                retained_zero_roots = Some(zero_roots);
                Ok(roots)
            })?,
        PrevalidatedResidentStagedPublication::Identity(publication) => publication
            .install_for_scheduler_terminal(heap_scope, term_lease, atom_table, |admission| {
                let inventory = inventory.admit(admission)?;
                let (roots, zero_roots) = inventory.into_process_region_install_parts();
                retained_zero_roots = Some(zero_roots);
                Ok(roots)
            })?,
    };
    let retained_zero_roots = retained_zero_roots
        .expect("a resident inbox install admitted its complete destination inventory");
    Ok(InstalledRunningResidentInboxPublication {
        postcommit,
        retained_zero_roots,
    })
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn recover_running_resident_inbox_front(
    failure: ResidentInboxPublicationInstallFailure<
        crate::root_inventory::RootInventoryAdmissionError,
    >,
) -> Result<StagedEntry, ()> {
    match failure {
        ResidentInboxPublicationInstallFailure::RetryMessage { message, .. } => {
            Ok(StagedEntry::ResidentMessage(message))
        }
        ResidentInboxPublicationInstallFailure::RetrySignal { recipe, .. } => {
            Ok(StagedEntry::Signal(Box::new(
                dreamvm_process::StagedSignal::from_resident_recipe_for_scheduler(recipe),
            )))
        }
        ResidentInboxPublicationInstallFailure::MessagePreparation
        | ResidentInboxPublicationInstallFailure::SignalPreparation
        | ResidentInboxPublicationInstallFailure::Install(_) => Err(()),
    }
}

/// Import one immutable message owner under an already reserved destination.
///
/// `scope` is the complete destination inventory for the resident lifecycle.
/// The output word remains private until the caller consumes its opaque inbox
/// reservation after this function returns.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn install_selected_owned_mailbox_message<'roots>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    inventory: RunningRootInventory<'roots>,
    atom_table: &AtomTable,
    message: OwnedTerm,
    output: &mut [ExecutionWord],
) -> Result<bool, ResidentMailboxPublicationFailure> {
    use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as PreparationFailure;

    let mut retained_zero_roots = None;
    let prepared = heap_scope.prepare_same_vm_owned_term_import_batch_install(
        term_lease,
        vec![message],
        |atom| atom_table.intern(atom.as_str()),
        output,
        |admission| {
            let inventory = inventory.admit(admission)?;
            let (roots, zero_roots) = inventory.into_process_region_install_parts();
            retained_zero_roots = Some(zero_roots);
            Ok(roots)
        },
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(PreparationFailure::Inventory(_)) => {
            return Err(ResidentMailboxPublicationFailure::RootInventory);
        }
        Err(
            PreparationFailure::TermDomain(_)
            | PreparationFailure::OwnedTerm(_)
            | PreparationFailure::OutputArity { .. }
            | PreparationFailure::RootScratchAllocationFailure,
        ) => return Err(ResidentMailboxPublicationFailure::ImportPreparation),
    };
    let retained_zero_roots = retained_zero_roots
        .expect("a prepared mailbox import admitted its complete destination inventory");
    let commit = prepared
        .install_import_batch()
        .map_err(|_| ResidentMailboxPublicationFailure::HeapInstall)?;
    drop(retained_zero_roots);
    Ok(commit.retirement_incident)
}

/// Build one native message recipe under the destination's complete roots.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn install_selected_built_mailbox_message<'roots>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    inventory: RunningRootInventory<'roots>,
    atom_table: &AtomTable,
    plan: PreparedTermBuildPlan,
    output: &mut [ExecutionWord],
) -> Result<bool, ResidentMailboxPublicationFailure> {
    use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

    let root_map =
        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
            .map_err(|_| ResidentMailboxPublicationFailure::RootInventory)?;
    let mut retained_zero_roots = None;
    let prepared = heap_scope.prepare_term_build(
        term_lease,
        plan,
        root_map,
        |atom| atom_table.intern(atom.as_str()),
        |admission| {
            let inventory = inventory.admit(admission)?;
            let (roots, zero_roots) = inventory.into_process_region_install_parts();
            retained_zero_roots = Some(zero_roots);
            Ok::<_, dreamvm_term::RegionRootValidationRejection>(roots)
        },
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(PreparationFailure::Inventory(_)) => {
            return Err(ResidentMailboxPublicationFailure::RootInventory);
        }
        Err(PreparationFailure::Plan(_)) => {
            return Err(ResidentMailboxPublicationFailure::ImportPreparation);
        }
        Err(
            PreparationFailure::TermDomain(_) | PreparationFailure::RootScratchAllocationFailure,
        ) => return Err(ResidentMailboxPublicationFailure::HeapInstall),
    };
    let retained_zero_roots = retained_zero_roots
        .expect("a prepared native-message build admitted its destination inventory");
    let commit = prepared
        .build()
        .map_err(|_| ResidentMailboxPublicationFailure::HeapInstall)?;
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    built.publish_into(&mut output[0]);
    drop(retained_zero_roots);
    Ok(retirement_incident)
}

/// Result of selecting one off-slot resident terminal before external cleanup.
pub(crate) enum ResidentTerminalStart {
    Missing,
    Deferred,
    Ready(SelectedResidentTerminal),
    #[cfg(feature = "term-heap-kernel-migration")]
    Prepared(PreparedSelectedResidentTerminal),
}

/// Exact selected terminal retained across the scheduler's ordered cleanup.
///
/// The token exposes no resident, directory, or attachment capability. It can
/// only be consumed back into this kernel's common relationship walk and
/// contained close tail.
pub(crate) struct SelectedResidentTerminal {
    prepared: PreparedResidentTerminal,
    reason: ExitReason,
    halted: bool,
    #[cfg(feature = "term-heap-kernel-migration")]
    retry: Option<PreparedPendingResident>,
}

/// Purpose-complete attachment half of one selected owner-exit retry.
///
/// Preparation retains its exact resident-root reason in `Process`. A
/// deferred terminal override instead retains the fully prepared close and a
/// rootless watcher DTO here, so it adds no process root and cannot alias the
/// ordinary preparation holder.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingSelectedResidentTerminal {
    Prepare {
        prepared: PreparedResidentTerminal,
        halted: bool,
        containment: bool,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    DeferredOverride {
        prepared: PreparedSelectedResidentTerminal,
        payload: DeferredOwnerExitOverride,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    LivePanic {
        prepared: PreparedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    /// A prepared close retained only so an unwind can finish containment.
    PreparedContainment {
        prepared: PreparedSelectedResidentTerminal,
        retry_not_before_ms: u64,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
enum LivePanicOwnerExitPayload {
    Rootless(RustPanicMessage),
    Owned { reason: Option<OwnedTerm> },
}

/// Exact owner of one deferred terminal-producer panic replacement.
///
/// Each variant identifies the only surviving source at that retry boundary.
/// The bounded rootless DTO is cloneable without allocation, so the direct
/// scheduler-term builder can retain it in place until the immutable owner is
/// ready. `Owned` adds no process root and retains that immutable source until
/// fanout replacement succeeds.
#[cfg(feature = "term-heap-kernel-migration")]
enum DeferredOwnerExitOverride {
    Rootless { message: RustPanicMessage },
    Owned { reason: Option<OwnedTerm> },
}

/// One bounded result from the shared pending owner-exit FIFO.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingSelectedOwnerExitDrive {
    Prepared(PreparedSelectedResidentTerminal),
    /// A structurally invalid prepared transaction must still retire its exact
    /// relationship peers, resident, and directory claim once.
    Contained(PreparedSelectedResidentTerminal),
    /// A live host accepted the exact panic terminal asynchronously.
    Deferred,
    Reparked {
        retry_not_before_ms: u64,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
enum DeferredOwnerExitOverrideFailure {
    Retry,
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_live_panic_reason(
    term_lease: &SchedulerTermLease,
    message: RustPanicMessage,
) -> Result<
    OwnedTerm,
    (
        LivePanicOwnerExitPayload,
        SelectedOwnerExitPrepareDisposition,
    ),
> {
    use dreamvm_term::{
        FragmentBuildRejection, OwnedTermPublicationRejection, RustPanicReasonBuildRejection,
        SharedRootPublicationRejection,
    };

    let bytes = match message.try_snapshot_bytes() {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err((
                LivePanicOwnerExitPayload::Rootless(message),
                SelectedOwnerExitPrepareDisposition::Retry,
            ));
        }
    };
    match term_lease.build_rust_panic_reason(OwnedBinaryBytes::from_vec(bytes)) {
        Ok(reason) => Ok(reason),
        Err(error) => {
            let disposition = match error {
                RustPanicReasonBuildRejection::Allocation
                | RustPanicReasonBuildRejection::Fragment(
                    FragmentBuildRejection::ManifestStorage,
                )
                | RustPanicReasonBuildRejection::Publication(
                    OwnedTermPublicationRejection::Roots(SharedRootPublicationRejection::Storage),
                ) => SelectedOwnerExitPrepareDisposition::Retry,
                RustPanicReasonBuildRejection::Capacity
                | RustPanicReasonBuildRejection::Word(_)
                | RustPanicReasonBuildRejection::Structural(_)
                | RustPanicReasonBuildRejection::Fragment(_)
                | RustPanicReasonBuildRejection::RootResolution
                | RustPanicReasonBuildRejection::Publication(_) => {
                    SelectedOwnerExitPrepareDisposition::Invariant
                }
            };
            Err((LivePanicOwnerExitPayload::Rootless(message), disposition))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_owner_exit_retry_delay_ms(attempt: u8) -> u64 {
    1u64 << u32::from(attempt.min(10))
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingSelectedResidentTerminal {
    pub(crate) const fn retry_not_before_ms(&self) -> u64 {
        match self {
            Self::Prepare {
                retry_not_before_ms,
                ..
            }
            | Self::DeferredOverride {
                retry_not_before_ms,
                ..
            }
            | Self::LivePanic {
                retry_not_before_ms,
                ..
            }
            | Self::PreparedContainment {
                retry_not_before_ms,
                ..
            } => *retry_not_before_ms,
        }
    }
}

/// Armed lexical claim on one parked selected owner-exit retry.
///
/// Drop restores the exact reason, attachment, and reserved index entry before
/// returning the resident to parked membership. No move-only terminal half can
/// disappear if a retry driver unwinds between withdrawal and reconstruction.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use = "a pending owner-exit claim must commit or restore on drop"]
pub(crate) struct PendingSelectedOwnerExitClaim<'store> {
    lease: Option<crate::resident_store::RunLease<'store>>,
    pending: Option<PendingSelectedResidentTerminal>,
    reason: Option<ExitReason>,
    work: Option<ClaimedSelectedOwnerExitWork>,
    retry: Option<PreparedPendingResident>,
    post_close: Option<SelectedOwnerExitPostClose>,
    post_prepared: Option<PreparedSelectedResidentTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedOwnerExitPostClose {
    owner_exit: dreamvm_process::PreparedSelectedOwnerExit,
    was_application_controller: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ClaimedSelectedOwnerExitWork {
    Prepare {
        selected: Option<SelectedResidentTerminal>,
        containment: bool,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    DeferredOverride {
        prepared: PreparedSelectedResidentTerminal,
        payload: DeferredOwnerExitOverride,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    LivePanic {
        selected: Option<SelectedResidentTerminal>,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    PreparedContainment {
        prepared: Option<PreparedSelectedResidentTerminal>,
        retry_not_before_ms: u64,
    },
}

/// Armed claim on one fully prepared owner exit parked by a deferred host.
///
/// The prepared close already owns the exact directory claim and every
/// detached reason cohort. Drop restores it to the same resident before the
/// withdrawn lease returns to parked membership, so a completion-path unwind
/// cannot discard a frozen terminal transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use = "a deferred owner-exit claim must commit or restore on drop"]
pub(crate) struct DeferredSelectedOwnerExitClaim<'store> {
    lease: Option<crate::resident_store::RunLease<'store>>,
    prepared: Option<PreparedSelectedResidentTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl DeferredSelectedOwnerExitClaim<'_> {
    fn into_parts(
        mut self,
    ) -> (
        crate::resident_store::RunLease<'_>,
        PreparedSelectedResidentTerminal,
    ) {
        let lease = self
            .lease
            .take()
            .expect("an armed deferred owner-exit claim retains its lease");
        let prepared = self
            .prepared
            .take()
            .expect("an armed deferred owner-exit claim retains its transaction");
        (lease, prepared)
    }

    /// Move a terminal-producer panic into the shared owner-exit retry FIFO.
    ///
    /// The index entry is pre-reserved before the deferred claim begins. After
    /// both halves are available, installing the rootless DTO and committing
    /// the index are infallible; unwind before this call leaves Drop armed to
    /// restore the original deferred transaction.
    fn park_override(
        mut self,
        retry: PreparedPendingResident,
        message: RustPanicMessage,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        assert!(
            self.lease
                .as_ref()
                .expect("an armed deferred override retains its lease")
                .body()
                .pending_owner_exit
                .is_none(),
            "one resident parks at most one owner-exit retry purpose"
        );
        assert!(
            !self
                .lease
                .as_ref()
                .expect("an armed deferred override retains its lease")
                .body()
                .process
                .has_pending_owner_exit_reason(),
            "a deferred override retains no process-rooted reason"
        );
        let mut lease = self
            .lease
            .take()
            .expect("an armed deferred override retains its lease");
        let prepared = self
            .prepared
            .take()
            .expect("an armed deferred override retains its prepared close");
        let pid = prepared.pid().clone();
        lease.body_mut().pending_owner_exit =
            Some(PendingSelectedResidentTerminal::DeferredOverride {
                prepared,
                payload: DeferredOwnerExitOverride::Rootless { message },
                attempt,
                retry_not_before_ms,
            });
        lease.commit_pending(retry);
        lease.finish_parked();
        pid
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for DeferredSelectedOwnerExitClaim<'_> {
    fn drop(&mut self) {
        if self.lease.is_some() {
            assert!(
                self.lease
                    .as_ref()
                    .expect("an armed deferred claim retains its lease")
                    .body()
                    .deferred_owner_exit
                    .is_none(),
                "one resident parks at most one deferred owner exit"
            );
        }
        let Some(mut lease) = self.lease.take() else {
            return;
        };
        if let Some(prepared) = self.prepared.take() {
            lease.body_mut().deferred_owner_exit = Some(prepared);
        }
        lease.finish_parked();
    }
}

/// Park one fully prepared close after its live host selected deferral.
#[cfg(feature = "term-heap-kernel-migration")]
fn park_deferred_selected_owner_exit_on_lease(
    mut lease: RunLease<'_>,
    prepared: PreparedSelectedResidentTerminal,
) {
    assert!(
        lease.body().deferred_owner_exit.is_none(),
        "one resident parks at most one deferred owner exit"
    );
    lease.body_mut().deferred_owner_exit = Some(prepared);
    lease.finish_parked();
}

/// Park one already-selected active terminal while its outer run lease is
/// still withdrawn.
#[cfg(feature = "term-heap-kernel-migration")]
fn park_selected_owner_exit_on_lease(
    mut lease: RunLease<'_>,
    selected: SelectedResidentTerminal,
    containment: bool,
    attempt: u8,
    retry_not_before_ms: u64,
) {
    assert!(
        lease.body().pending_owner_exit.is_none(),
        "one resident parks at most one owner-exit attachment"
    );
    assert!(
        !lease.body().process.has_pending_owner_exit_reason(),
        "one resident parks at most one selected owner-exit reason"
    );
    assert_eq!(
        lease.address().directory_generation(),
        selected.prepared.directory,
        "the outer active lease retains the selected directory generation"
    );
    assert!(
        !selected.halted,
        "the halt terminal never enters owner-exit retry"
    );
    assert!(
        selected.retry.is_some(),
        "an active selected exit pre-reserves its retry index"
    );
    let SelectedResidentTerminal {
        prepared,
        reason,
        halted,
        retry,
    } = selected;
    let retry = retry.expect("the prevalidated active exit retains its retry index");
    lease
        .body_mut()
        .process
        .restore_claimed_owner_exit_reason(reason);
    lease.body_mut().pending_owner_exit = Some(PendingSelectedResidentTerminal::Prepare {
        prepared,
        halted,
        containment,
        attempt,
        retry_not_before_ms,
    });
    lease.commit_pending(retry);
    lease.finish_parked();
}

/// Prepare selected owner-exit fanout while the caller's exact lease remains
/// withdrawn. The active BEAM path has already sealed and folded its stable
/// prefix under the running task inventory before entering this function.
#[cfg(feature = "term-heap-kernel-migration")]
fn prepare_selected_owner_exit_close_on_lease(
    state: &mut ProcessState,
    lease: &mut RunLease<'_>,
    pid: &DreamPid,
    directory: dreamvm_process::DirectoryGeneration,
    halted: bool,
    reason: &ExitReason,
    supplemental: dreamvm_process::SelectedOwnerExitSupplementalRoles,
    preselection_replacement: &mut Option<OwnedTerm>,
    preselection_status: Option<ExitStatusReason>,
    post_close: &mut Option<SelectedOwnerExitPostClose>,
) -> Result<(), ArmedSelectedResidentTerminalPrepareFailure> {
    assert!(!halted, "owner-exit preparation does not replace halt");
    let was_application_controller = state
        .registered_name(pid)
        .is_some_and(|name| name.as_str() == "application_controller");
    assert_eq!(
        lease.address().directory_generation(),
        directory,
        "a selected active terminal retains its directory generation"
    );
    assert!(
        post_close.is_none(),
        "one selected preparation arms one process close"
    );
    let owner_exit = lease.with_exact_resident(|resident, mut heap_scope| {
        let mut context = ResidentCallbackContext {
            state,
            residents: ResidentAccess::Current(resident),
            current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
        };
        dreamvm_process::prepare_selected_owner_exit(
            &mut context,
            pid,
            reason,
            directory,
            supplemental,
            preselection_replacement,
            preselection_status,
            |term_lease, request| {
                let (roots, destination_arities) = request.into_parts();
                heap_scope.detach_owned_term_fanout(term_lease, &roots, &destination_arities)
            },
            |owner_exit| {
                *post_close = Some(SelectedOwnerExitPostClose {
                    owner_exit,
                    was_application_controller,
                });
            },
        )
    });
    match owner_exit {
        Ok(true) => Ok(()),
        Ok(false) => unreachable!("an exact selected terminal remains resident"),
        Err(error) => {
            let replacement_retryable = error.replacement_retryable();
            let lower = error.into_parts();
            Err(ArmedSelectedResidentTerminalPrepareFailure {
                lower,
                forced_disposition: replacement_retryable.map(|retryable| {
                    if retryable {
                        SelectedOwnerExitPrepareDisposition::Retry
                    } else {
                        SelectedOwnerExitPrepareDisposition::Invariant
                    }
                }),
            })
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assemble_selected_owner_exit_post_close(
    selected: &mut Option<SelectedResidentTerminal>,
    post_close: &mut Option<SelectedOwnerExitPostClose>,
    post_prepared: &mut Option<PreparedSelectedResidentTerminal>,
) {
    assert!(
        post_prepared.is_none(),
        "one close arms one scheduler terminal"
    );
    assert!(
        selected.is_some(),
        "a close retains its selected source half"
    );
    assert!(
        post_close.is_some(),
        "a selected source retains its process close half"
    );
    let SelectedResidentTerminal {
        prepared,
        reason,
        halted: _,
        retry,
    } = selected
        .take()
        .expect("the selected source was prevalidated");
    let SelectedOwnerExitPostClose {
        owner_exit,
        was_application_controller,
    } = post_close
        .take()
        .expect("the process close was prevalidated");
    *post_prepared = Some(PreparedSelectedResidentTerminal {
        prepared,
        owner_exit,
        was_application_controller,
        containment: false,
    });
    drop(reason);
    drop(retry);
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingSelectedOwnerExitClaim<'_> {
    fn repark_selected(&mut self, attempt: u8, retry_not_before_ms: u64) {
        let work = self
            .work
            .as_mut()
            .expect("an armed selected retry retains its pending purpose");
        match work {
            ClaimedSelectedOwnerExitWork::Prepare {
                attempt: pending_attempt,
                retry_not_before_ms: pending_deadline,
                ..
            }
            | ClaimedSelectedOwnerExitWork::LivePanic {
                attempt: pending_attempt,
                retry_not_before_ms: pending_deadline,
                ..
            } => {
                *pending_attempt = attempt;
                *pending_deadline = retry_not_before_ms;
            }
            ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
            | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                unreachable!("only selected preparation uses selected retry parking")
            }
        }
    }

    fn commit_prepared(mut self) -> PreparedSelectedResidentTerminal {
        assert!(matches!(
            self.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::PreparedContainment {
                prepared: Some(_),
                ..
            })
        ));
        assert!(self.retry.is_some());
        assert!(self.lease.is_some());
        let work = self
            .work
            .take()
            .expect("an armed prepared retry retains its close transaction");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = work else {
            unreachable!("only prepared work commits a prepared close")
        };
        let prepared = prepared.expect("prepared work retains its close transaction");
        drop(
            self.retry
                .take()
                .expect("prepared work retains its reserved retry index"),
        );
        self.lease
            .take()
            .expect("prepared work retains its withdrawn resident")
            .finish_parked();
        prepared
    }

    fn commit_deferred(mut self) {
        assert!(matches!(
            self.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::PreparedContainment {
                prepared: Some(_),
                ..
            })
        ));
        assert!(self.retry.is_some());
        assert!(
            self.lease
                .as_ref()
                .expect("deferred work retains its withdrawn resident")
                .body()
                .deferred_owner_exit
                .is_none(),
            "one resident parks at most one deferred owner exit"
        );
        let work = self
            .work
            .take()
            .expect("an armed deferred selection retains its close transaction");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = work else {
            unreachable!("only prepared work can select host deferral")
        };
        let prepared = prepared.expect("deferred work retains its close transaction");
        let mut lease = self
            .lease
            .take()
            .expect("deferred work retains its withdrawn resident");
        lease.body_mut().deferred_owner_exit = Some(prepared);
        drop(
            self.retry
                .take()
                .expect("deferred work retains its reserved retry index"),
        );
        lease.finish_parked();
    }

    fn repark_override(mut self, attempt: u8, retry_not_before_ms: u64) {
        let work = self
            .work
            .as_mut()
            .expect("an armed override retry retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            attempt: pending_attempt,
            retry_not_before_ms: pending_deadline,
            ..
        } = work
        else {
            unreachable!("only a deferred override uses override retry parking")
        };
        *pending_attempt = attempt;
        *pending_deadline = retry_not_before_ms;
    }

    fn commit_override(mut self) -> (PreparedSelectedResidentTerminal, u8) {
        assert!(matches!(
            self.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::DeferredOverride {
                payload: DeferredOwnerExitOverride::Owned { reason: None },
                ..
            })
        ));
        assert!(self.retry.is_some());
        assert!(self.lease.is_some());
        let work = self
            .work
            .take()
            .expect("an armed override retry retains its prepared transaction");
        let retry = self
            .retry
            .take()
            .expect("an armed override retry retains index capacity");
        let lease = self
            .lease
            .take()
            .expect("an armed override retry retains its withdrawn resident");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            prepared,
            payload,
            attempt,
            retry_not_before_ms: _,
        } = work
        else {
            unreachable!("only a deferred override commits a prepared transaction")
        };
        debug_assert!(matches!(
            payload,
            DeferredOwnerExitOverride::Owned { reason: None }
        ));
        drop(retry);
        lease.finish_parked();
        (prepared, attempt)
    }

    fn commit_override_containment(mut self) -> PreparedSelectedResidentTerminal {
        assert!(matches!(
            self.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::DeferredOverride { .. })
        ));
        assert!(self.retry.is_some());
        assert!(self.lease.is_some());
        let work = self
            .work
            .take()
            .expect("an armed override containment retains its transaction");
        let retry = self
            .retry
            .take()
            .expect("an armed override containment retains index capacity");
        let lease = self
            .lease
            .take()
            .expect("an armed override containment retains its resident");
        let ClaimedSelectedOwnerExitWork::DeferredOverride { prepared, .. } = work else {
            unreachable!("only a deferred override reaches this containment")
        };
        drop(retry);
        lease.finish_parked();
        prepared
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PendingSelectedOwnerExitClaim<'_> {
    fn drop(&mut self) {
        let Some(mut lease) = self.lease.take() else {
            return;
        };
        if self.post_prepared.is_none()
            && let Some(SelectedOwnerExitPostClose {
                owner_exit,
                was_application_controller,
            }) = self.post_close.take()
        {
            let selected = match self.work.as_mut() {
                Some(ClaimedSelectedOwnerExitWork::Prepare { selected, .. })
                | Some(ClaimedSelectedOwnerExitWork::LivePanic { selected, .. }) => selected.take(),
                Some(
                    ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
                    | ClaimedSelectedOwnerExitWork::PreparedContainment { .. },
                )
                | None => None,
            }
            .expect("a handed-off process close retains its selected scheduler half");
            let SelectedResidentTerminal {
                prepared,
                reason,
                halted: _,
                retry: selected_retry,
            } = selected;
            debug_assert!(selected_retry.is_none());
            let mut prepared = PreparedSelectedResidentTerminal {
                prepared,
                owner_exit,
                was_application_controller,
                containment: true,
            };
            prepared.mark_contained_after_claim();
            lease.body_mut().pending_owner_exit =
                Some(PendingSelectedResidentTerminal::PreparedContainment {
                    prepared,
                    retry_not_before_ms: 0,
                });
            if let Some(retry) = self.retry.take() {
                lease.commit_pending(retry);
            }
            drop(self.work.take());
            drop(reason);
            drop(selected_retry);
            drop(self.pending.take());
            drop(self.reason.take());
            lease.finish_parked();
            return;
        }
        if let Some(mut prepared) = self.post_prepared.take() {
            prepared.mark_contained_after_claim();
            lease.body_mut().pending_owner_exit =
                Some(PendingSelectedResidentTerminal::PreparedContainment {
                    prepared,
                    retry_not_before_ms: 0,
                });
            if let Some(retry) = self.retry.take() {
                lease.commit_pending(retry);
            }
            drop(self.work.take());
            drop(self.pending.take());
            drop(self.reason.take());
            lease.finish_parked();
            return;
        }
        let restored = if let Some(work) = self.work.take() {
            Some(match work {
                ClaimedSelectedOwnerExitWork::Prepare {
                    selected,
                    containment,
                    attempt,
                    retry_not_before_ms,
                } => {
                    let SelectedResidentTerminal {
                        prepared,
                        reason,
                        halted,
                        retry: selected_retry,
                    } = selected.expect("an armed prepare retry retains its selected terminal");
                    debug_assert!(selected_retry.is_none());
                    self.reason = Some(reason);
                    PendingSelectedResidentTerminal::Prepare {
                        prepared,
                        halted,
                        containment,
                        attempt,
                        retry_not_before_ms,
                    }
                }
                ClaimedSelectedOwnerExitWork::DeferredOverride {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                } => PendingSelectedResidentTerminal::DeferredOverride {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                },
                ClaimedSelectedOwnerExitWork::LivePanic {
                    selected,
                    payload,
                    attempt,
                    retry_not_before_ms,
                } => {
                    let SelectedResidentTerminal {
                        prepared,
                        reason,
                        halted,
                        retry: selected_retry,
                    } = selected.expect("an armed live panic retains its selected terminal");
                    assert!(!halted, "a live watcher panic is not a halt terminal");
                    debug_assert!(selected_retry.is_none());
                    self.reason = Some(reason);
                    PendingSelectedResidentTerminal::LivePanic {
                        prepared,
                        payload,
                        attempt,
                        retry_not_before_ms,
                    }
                }
                ClaimedSelectedOwnerExitWork::PreparedContainment {
                    prepared,
                    retry_not_before_ms,
                } => PendingSelectedResidentTerminal::PreparedContainment {
                    prepared: prepared.expect("an unwind containment retains its prepared close"),
                    retry_not_before_ms,
                },
            })
        } else {
            self.pending.take()
        };
        if let Some(reason) = self.reason.take() {
            lease
                .body_mut()
                .process
                .restore_claimed_owner_exit_reason(reason);
        }
        if let Some(pending) = restored {
            lease.body_mut().pending_owner_exit = Some(pending);
        }
        if let Some(retry) = self.retry.take() {
            lease.commit_pending(retry);
        }
        lease.finish_parked();
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn claim_due_pending_owner_exit_from_store(
    residents: &mut ResidentStore,
    now_ms: u64,
) -> Option<PendingSelectedOwnerExitClaim<'_>> {
    residents
        .claim_current_thread()
        .expect("owner-exit retries are claimed on their Store home");
    let candidates = residents.pending_len(PendingResidentKind::OwnerExit);
    for _ in 0..candidates {
        let (_, deadline) = residents
            .pending_owner_exit_front()
            .expect("a counted owner-exit retry retains its indexed front");
        if deadline > now_ms {
            residents.rotate_pending_owner_exit_front();
            continue;
        }
        let (lease, retry) = residents
            .claim_pending_owner_exit_front()
            .expect("a validated owner-exit front remains claimable")
            .expect("a counted owner-exit retry retains its resident");
        let mut claim = PendingSelectedOwnerExitClaim {
            lease: Some(lease),
            pending: None,
            reason: None,
            work: None,
            retry: Some(retry),
            post_close: None,
            post_prepared: None,
        };
        let needs_reason = matches!(
            claim
                .lease
                .as_ref()
                .expect("an armed retry retains its resident")
                .body()
                .pending_owner_exit
                .as_ref(),
            Some(
                PendingSelectedResidentTerminal::Prepare { .. }
                    | PendingSelectedResidentTerminal::LivePanic { .. }
            )
        );
        assert_eq!(
            claim
                .lease
                .as_ref()
                .expect("an armed retry retains its resident")
                .body()
                .process
                .has_pending_owner_exit_reason(),
            needs_reason,
            "one indexed owner-exit purpose retains the exact process root contract"
        );
        assert!(
            claim
                .lease
                .as_ref()
                .expect("an armed retry retains its resident")
                .body()
                .pending_owner_exit
                .is_some(),
            "an indexed owner-exit retry retains its attachment"
        );
        claim.pending = claim
            .lease
            .as_mut()
            .expect("an armed retry retains its resident")
            .body_mut()
            .pending_owner_exit
            .take();
        if needs_reason {
            claim.reason = Some(
                claim
                    .lease
                    .as_mut()
                    .expect("an armed retry retains its resident")
                    .body_mut()
                    .process
                    .take_pending_owner_exit_reason(),
            );
        }
        let transition = match (claim.pending.take(), claim.reason.take()) {
            (
                Some(PendingSelectedResidentTerminal::Prepare {
                    prepared,
                    halted,
                    containment,
                    attempt,
                    retry_not_before_ms,
                }),
                Some(reason),
            ) => Ok(ClaimedSelectedOwnerExitWork::Prepare {
                selected: Some(SelectedResidentTerminal {
                    prepared,
                    reason,
                    halted,
                    retry: None,
                }),
                containment,
                attempt,
                retry_not_before_ms,
            }),
            (
                Some(PendingSelectedResidentTerminal::DeferredOverride {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                }),
                None,
            ) => Ok(ClaimedSelectedOwnerExitWork::DeferredOverride {
                prepared,
                payload,
                attempt,
                retry_not_before_ms,
            }),
            (
                Some(PendingSelectedResidentTerminal::LivePanic {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                }),
                Some(reason),
            ) => Ok(ClaimedSelectedOwnerExitWork::LivePanic {
                selected: Some(SelectedResidentTerminal {
                    prepared,
                    reason,
                    halted: false,
                    retry: None,
                }),
                payload,
                attempt,
                retry_not_before_ms,
            }),
            (
                Some(PendingSelectedResidentTerminal::PreparedContainment {
                    prepared,
                    retry_not_before_ms,
                }),
                None,
            ) => Ok(ClaimedSelectedOwnerExitWork::PreparedContainment {
                prepared: Some(prepared),
                retry_not_before_ms,
            }),
            (pending, reason) => Err((pending, reason)),
        };
        match transition {
            Ok(work) => claim.work = Some(work),
            Err((pending, reason)) => {
                claim.pending = pending;
                claim.reason = reason;
                panic!("an indexed owner-exit retry changed purpose during withdrawal");
            }
        }
        return Some(claim);
    }
    None
}

#[cfg(feature = "term-heap-kernel-migration")]
fn due_pending_owner_exit_pid(residents: &mut ResidentStore, now_ms: u64) -> Option<DreamPid> {
    let candidates = residents.pending_len(PendingResidentKind::OwnerExit);
    for _ in 0..candidates {
        let (pid, deadline) = residents
            .pending_owner_exit_front()
            .expect("a counted owner-exit retry retains its indexed front");
        if deadline <= now_ms {
            return Some(pid);
        }
        residents.rotate_pending_owner_exit_front();
    }
    None
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
enum ClaimedSelectedOwnerExitAdvance {
    Prepared,
    Deferred,
    Rejected(SelectedOwnerExitPrepareDisposition),
    Contained,
}

/// Advance selected fanout while the pending claim remains armed.
///
/// The claim owns the move-only source until fanout succeeds. It then changes
/// purpose to prepared containment before invoking startup or host selection,
/// so unwind on either side of the directory close claim leaves one restorable
/// persistent state rather than an empty retry index.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn advance_claimed_selected_owner_exit(
    state: &mut ProcessState,
    host_attachments: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    claim: &mut PendingSelectedOwnerExitClaim<'_>,
    containment: bool,
) -> ClaimedSelectedOwnerExitAdvance {
    let containment = containment
        || matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::Prepare {
                containment: true,
                ..
            })
        );
    {
        let (lease, work, post_close) = (&mut claim.lease, &mut claim.work, &mut claim.post_close);
        let lease = lease
            .as_mut()
            .expect("an armed selected claim retains its withdrawn resident");
        let work = work
            .as_mut()
            .expect("an armed selected claim retains its pending purpose");
        let prepared = match work {
            ClaimedSelectedOwnerExitWork::Prepare { selected, .. } => {
                let SelectedResidentTerminal {
                    prepared,
                    reason,
                    halted,
                    retry: _,
                } = selected
                    .as_mut()
                    .expect("active preparation retains its selected terminal");
                let pid = prepared.pid.clone();
                let directory = prepared.directory;
                let status = prepared.active_status_replacement.clone();
                let supplemental = dreamvm_process::SelectedOwnerExitSupplementalRoles::new(
                    lease.body().startup_cleanup.is_some(),
                    matches!(
                        &prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                    matches!(
                        &prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                );
                prepare_selected_owner_exit_close_on_lease(
                    state,
                    lease,
                    &pid,
                    directory,
                    *halted,
                    reason,
                    supplemental,
                    &mut prepared.active_reason_replacement,
                    status,
                    post_close,
                )
            }
            ClaimedSelectedOwnerExitWork::LivePanic { selected, .. } if containment => {
                let selected = selected
                    .as_mut()
                    .expect("live panic containment retains its selected seed");
                selected.prepared.force_immediate = true;
                let mut no_replacement = None;
                let supplemental = dreamvm_process::SelectedOwnerExitSupplementalRoles::new(
                    lease.body().startup_cleanup.is_some(),
                    matches!(
                        &selected.prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                    matches!(
                        &selected.prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                );
                prepare_selected_owner_exit_close_on_lease(
                    state,
                    lease,
                    &selected.prepared.pid,
                    selected.prepared.directory,
                    selected.halted,
                    &selected.reason,
                    supplemental,
                    &mut no_replacement,
                    None,
                    post_close,
                )
            }
            ClaimedSelectedOwnerExitWork::LivePanic {
                selected,
                payload: LivePanicOwnerExitPayload::Owned { reason },
                ..
            } => {
                let selected = selected
                    .as_ref()
                    .expect("live panic fanout retains its selected seed");
                let supplemental = dreamvm_process::SelectedOwnerExitSupplementalRoles::new(
                    lease.body().startup_cleanup.is_some(),
                    matches!(
                        &selected.prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                    matches!(
                        &selected.prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                );
                prepare_selected_owner_exit_close_on_lease(
                    state,
                    lease,
                    &selected.prepared.pid,
                    selected.prepared.directory,
                    selected.halted,
                    &selected.reason,
                    supplemental,
                    reason,
                    Some(ExitStatusReason { is_normal: false }),
                    post_close,
                )
            }
            ClaimedSelectedOwnerExitWork::LivePanic {
                payload: LivePanicOwnerExitPayload::Rootless(_),
                ..
            } => unreachable!("live panic fanout follows direct owned reason build"),
            ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
            | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                unreachable!("selected fanout receives its exact pending purpose")
            }
        };
        match prepared {
            Ok(()) => {}
            Err(failure) => {
                return ClaimedSelectedOwnerExitAdvance::Rejected(failure.disposition());
            }
        }
    }
    {
        let work = claim
            .work
            .as_mut()
            .expect("a close-claimed retry retains its selected source");
        let selected = match work {
            ClaimedSelectedOwnerExitWork::Prepare { selected, .. }
            | ClaimedSelectedOwnerExitWork::LivePanic { selected, .. } => selected,
            ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
            | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                unreachable!("only a selected source reaches close assembly")
            }
        };
        assemble_selected_owner_exit_post_close(
            selected,
            &mut claim.post_close,
            &mut claim.post_prepared,
        );
    }
    let prior = claim
        .work
        .replace(ClaimedSelectedOwnerExitWork::PreparedContainment {
            prepared: claim.post_prepared.take(),
            retry_not_before_ms: 0,
        });
    drop(prior);

    {
        let lease = claim
            .lease
            .as_mut()
            .expect("lifecycle commit retains its withdrawn resident");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = claim
            .work
            .as_mut()
            .expect("lifecycle commit retains prepared containment")
        else {
            unreachable!("close assembly installs prepared containment")
        };
        let prepared = prepared
            .as_mut()
            .expect("prepared containment retains its process close");
        lease.with_exact_resident(|resident, _| {
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
            };
            dreamvm_process::commit_prepared_selected_owner_exit_lifecycle(
                &mut context,
                &mut prepared.owner_exit,
            );
        });
    }

    let selection = {
        let lease = claim
            .lease
            .as_mut()
            .expect("prepared claim retains its withdrawn resident");
        let work = claim
            .work
            .as_mut()
            .expect("prepared claim retains its containment state");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = work else {
            unreachable!("prepared fanout installs its containment state")
        };
        prepared
            .as_mut()
            .expect("prepared containment retains its transaction")
            .select_supplemental_roles(lease, host_attachments)
    };
    let selection = match selection {
        Ok(selection) => selection,
        Err(_) => {
            let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = claim
                .work
                .as_mut()
                .expect("failed supplemental selection retains prepared containment")
            else {
                unreachable!("supplemental selection retains prepared work")
            };
            prepared
                .as_mut()
                .expect("failed supplemental selection retains its close")
                .mark_contained_after_claim();
            return ClaimedSelectedOwnerExitAdvance::Contained;
        }
    };
    if selection == ResidentTerminalSelection::Deferred {
        return ClaimedSelectedOwnerExitAdvance::Deferred;
    }

    let holder_result = {
        let lease = claim
            .lease
            .as_mut()
            .expect("prepared claim retains its withdrawn resident");
        let work = claim
            .work
            .as_mut()
            .expect("prepared claim retains its containment state");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = work else {
            unreachable!("holder settlement follows prepared fanout")
        };
        let prepared = prepared
            .as_mut()
            .expect("holder settlement retains its prepared close");
        if matches!(
            prepared.prepared.attachment,
            PreparedTerminalAttachment::RustHost(_)
        ) && prepared
            .prepared
            .refresh_selected_host_phase(host_attachments)
            .is_err()
        {
            Err(())
        } else {
            prepared
                .prepared
                .reproject_selected_holder(lease, host_attachments, fibers)
                .map_err(|_| ())
        }
    };
    if holder_result.is_err() {
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = claim
            .work
            .as_mut()
            .expect("failed holder settlement retains prepared containment")
        else {
            unreachable!("holder settlement retains prepared work")
        };
        prepared
            .as_mut()
            .expect("failed holder settlement retains its close")
            .mark_contained_after_claim();
        return ClaimedSelectedOwnerExitAdvance::Contained;
    }
    if containment {
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = claim
            .work
            .as_mut()
            .expect("containment retains prepared work")
        else {
            unreachable!("containment follows prepared fanout")
        };
        prepared
            .as_mut()
            .expect("containment retains its prepared close")
            .mark_contained();
        ClaimedSelectedOwnerExitAdvance::Contained
    } else {
        ClaimedSelectedOwnerExitAdvance::Prepared
    }
}

/// Advance one deferred terminal-producer panic without surrendering its
/// armed retry carrier.
///
/// The payload moves through rootless, resident-rooted, and immutable-owned
/// stages. Every fallible boundary precedes the next ownership transition, so
/// dropping `claim` always restores one complete retry state.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
fn advance_deferred_owner_exit_override(
    state: &ProcessState,
    host_attachments: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    claim: &mut PendingSelectedOwnerExitClaim<'_>,
) -> Result<(), DeferredOwnerExitOverrideFailure> {
    let pid = {
        let work = claim
            .work
            .as_ref()
            .expect("an armed deferred override retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride { prepared, .. } = work else {
            unreachable!("the deferred override driver receives its exact purpose")
        };
        prepared.pid().clone()
    };

    // The callback already settled before this retry was parked. Refresh and
    // destroy its exact tombstone first, then rewrite the still-withdrawn body
    // to Taskless. Later retries observe `None` and repeat no callback or drop.
    {
        let (lease, work) = (&mut claim.lease, &mut claim.work);
        let lease = lease
            .as_mut()
            .expect("an armed deferred override retains its withdrawn resident");
        let work = work
            .as_mut()
            .expect("an armed deferred override retains its prepared close");
        let ClaimedSelectedOwnerExitWork::DeferredOverride { prepared, .. } = work else {
            unreachable!("the deferred override driver receives its exact purpose")
        };
        if matches!(
            prepared.prepared.attachment,
            PreparedTerminalAttachment::RustHost(_)
        ) {
            prepared
                .prepared
                .refresh_selected_host_phase(host_attachments)
                .map_err(|_| DeferredOwnerExitOverrideFailure::Invariant)?;
        }
        prepared
            .prepared
            .reproject_selected_holder(lease, host_attachments, fibers)
            .map_err(|_| DeferredOwnerExitOverrideFailure::Invariant)?;
    }
    debug_assert!(!host_attachments.contains(&pid));
    debug_assert!(!fibers.contains(&pid));

    let is_rootless = matches!(
        claim.work.as_ref(),
        Some(ClaimedSelectedOwnerExitWork::DeferredOverride {
            payload: DeferredOwnerExitOverride::Rootless { .. },
            ..
        })
    );
    if is_rootless {
        let message = {
            let work = claim
                .work
                .as_ref()
                .expect("an armed deferred override retains its DTO");
            let ClaimedSelectedOwnerExitWork::DeferredOverride {
                payload: DeferredOwnerExitOverride::Rootless { message },
                ..
            } = work
            else {
                unreachable!("the rootless stage retains its bounded DTO")
            };
            message.clone()
        };
        let reason = match build_live_panic_reason(state.term_domain_lease(), message) {
            Ok(reason) => reason,
            Err((_payload, SelectedOwnerExitPrepareDisposition::Retry)) => {
                return Err(DeferredOwnerExitOverrideFailure::Retry);
            }
            Err((_payload, _)) => {
                return Err(DeferredOwnerExitOverrideFailure::Invariant);
            }
        };
        let work = claim
            .work
            .as_mut()
            .expect("the built override retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride { payload, .. } = work else {
            unreachable!("the deferred override driver retains its exact purpose")
        };
        *payload = DeferredOwnerExitOverride::Owned {
            reason: Some(reason),
        };
    }

    let replacement = {
        let work = claim
            .work
            .as_mut()
            .expect("the owned override retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            prepared,
            payload: DeferredOwnerExitOverride::Owned { reason },
            ..
        } = work
        else {
            unreachable!("the replacement stage retains one owned reason")
        };
        let replacement = reason
            .take()
            .expect("an uncommitted replacement retains its owned reason");
        prepared.owner_exit.replace_deferred_reason(replacement)
    };
    if let Err(failure) = replacement {
        let retryable = failure.is_retryable_storage();
        let replacement = failure.into_replacement();
        let work = claim
            .work
            .as_mut()
            .expect("a rejected replacement retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            payload: DeferredOwnerExitOverride::Owned { reason },
            ..
        } = work
        else {
            unreachable!("a rejected replacement restores its owned stage")
        };
        *reason = Some(replacement);
        return Err(if retryable {
            DeferredOwnerExitOverrideFailure::Retry
        } else {
            DeferredOwnerExitOverrideFailure::Invariant
        });
    }
    claim
        .lease
        .as_mut()
        .expect("the replaced deferred reason retains its resident")
        .process_mut()
        .transition_to_exiting(ExitStatusReason { is_normal: false });
    Ok(())
}

/// Selected owner-exit carriers prepared before external cleanup.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PreparedSelectedResidentTerminal {
    prepared: PreparedResidentTerminal,
    owner_exit: dreamvm_process::PreparedSelectedOwnerExit,
    was_application_controller: bool,
    containment: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedSelectedResidentTerminal {
    pub(crate) fn reason(&self) -> &OwnedTerm {
        self.owner_exit.external_reason()
    }

    pub(crate) fn take_reason(&mut self) -> OwnedTerm {
        self.owner_exit.take_external_reason()
    }

    pub(crate) fn take_active_completion(
        &mut self,
    ) -> Option<crate::run_loop::PendingActiveBeamCompletion> {
        self.prepared.active_completion.take()
    }

    pub(crate) fn active_completion_preserves_transient_route(&self) -> bool {
        self.prepared
            .active_completion
            .as_ref()
            .is_some_and(|completion| completion.preserves_transient_route())
    }

    pub(crate) fn port_monitors_out(&self) -> &[(DreamRef, dreamvm_process::PortMonitorOut)] {
        self.owner_exit.port_monitors_out()
    }

    pub(crate) fn was_application_controller(&self) -> bool {
        self.was_application_controller
    }

    pub(crate) fn requires_containment(&self) -> bool {
        self.containment
    }

    /// Retain the first incident observed before the kernel close tail.
    ///
    /// Holder destruction precedes scheduler-owned cleanup. Folding the later
    /// cleanup result into the prepared token lets the kernel finish off-VM
    /// notification and physical close before replaying the chronological
    /// first panic.
    pub(crate) fn retain_preclose_panic(&mut self, result: std::thread::Result<()>) {
        if self.prepared.holder_drop_panic.is_none() {
            self.prepared.holder_drop_panic = result.err();
        }
    }

    fn mark_contained(&mut self) {
        self.containment = true;
    }

    /// Retain the directory claim after a post-claim holder invariant.
    ///
    /// The contained close tail cancels any startup runtime directly and
    /// detaches a still-live host without another callback. Every supplemental
    /// role that was not consumed remains inside `owner_exit` and is discarded
    /// before the complete prepared relationship retirement is published.
    fn mark_contained_after_claim(&mut self) {
        self.prepared.startup_selected = true;
        self.containment = true;
    }

    /// Commit the holder-side roles prepared in the same owner-exit fanout.
    ///
    /// Startup consumes its role before user host code. A deferred host leaves
    /// this complete transaction armed for parking; an immediate host keeps
    /// the same transaction for ordinary external cleanup and physical close.
    fn select_supplemental_roles(
        &mut self,
        lease: &mut RunLease<'_>,
        hosts: &mut HostAttachmentStore,
    ) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
        if let Some(reason) = self.owner_exit.take_startup_close_reason() {
            if !lease.select_owned_startup_terminal(reason) {
                return Err(ResidentTerminalPrepareError::StartupTerminalChanged);
            }
        } else if lease.body().startup_cleanup.is_some() {
            return Err(ResidentTerminalPrepareError::StartupOwnedReasonRequired);
        }
        self.prepared.startup_selected = true;

        let PreparedTerminalAttachment::RustHost(host) = &self.prepared.attachment else {
            return Ok(ResidentTerminalSelection::Continue);
        };
        if !host.is_live() {
            return Ok(ResidentTerminalSelection::Continue);
        }
        let callback_reason = self
            .owner_exit
            .take_rust_host_callback_reason()
            .ok_or(ResidentTerminalPrepareError::HostTerminalChanged)?;
        let attachment_reason = self
            .owner_exit
            .take_rust_host_attachment_reason()
            .ok_or(ResidentTerminalPrepareError::HostTerminalChanged)?;
        hosts
            .select_terminal_exit_owned(
                host,
                callback_reason,
                attachment_reason,
                self.prepared.force_immediate,
                || {
                    debug_assert_eq!(lease.process().status, ProcessStatus::Exiting);
                },
            )
            .map(|selection| match selection {
                HostTerminalSelection::Immediate => ResidentTerminalSelection::Continue,
                HostTerminalSelection::Deferred => ResidentTerminalSelection::Deferred,
            })
            .map_err(|()| ResidentTerminalPrepareError::HostTerminalChanged)
    }
}

/// Recoverable selected owner-exit preparation rejection.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedResidentTerminalPrepareFailure {
    terminal: SelectedResidentTerminal,
    lower: Option<dreamvm_gc::ProcessOwnedTermFanoutDetachFailure>,
    forced_disposition: Option<SelectedOwnerExitPrepareDisposition>,
    preselection_replacement: Option<OwnedTerm>,
}

/// Failure metadata produced while an outer guard still owns the terminal.
#[cfg(feature = "term-heap-kernel-migration")]
struct ArmedSelectedResidentTerminalPrepareFailure {
    lower: Option<dreamvm_gc::ProcessOwnedTermFanoutDetachFailure>,
    forced_disposition: Option<SelectedOwnerExitPrepareDisposition>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ArmedSelectedResidentTerminalPrepareFailure {
    fn attach(
        self,
        terminal: SelectedResidentTerminal,
        preselection_replacement: Option<OwnedTerm>,
    ) -> SelectedResidentTerminalPrepareFailure {
        SelectedResidentTerminalPrepareFailure {
            terminal,
            lower: self.lower,
            forced_disposition: self.forced_disposition,
            preselection_replacement,
        }
    }

    fn disposition(&self) -> SelectedOwnerExitPrepareDisposition {
        selected_owner_exit_prepare_disposition(self.lower.as_ref(), self.forced_disposition)
    }
}

/// Scheduler action for one selected owner-exit preparation rejection.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedOwnerExitPrepareDisposition {
    /// Allocation-backed storage may become available on a later timer turn.
    Retry,
    /// A representation bound requires one rootless `system_limit` escalation.
    Capacity,
    /// Owner, cardinality, or structural validation failed.
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedResidentTerminalPrepareFailure {
    pub(crate) fn into_terminal(self) -> SelectedResidentTerminal {
        assert!(
            self.preselection_replacement.is_none(),
            "ordinary preparation cannot discard a preselection replacement"
        );
        self.terminal
    }

    fn into_terminal_and_preselection_replacement(
        self,
    ) -> (SelectedResidentTerminal, Option<OwnedTerm>) {
        (self.terminal, self.preselection_replacement)
    }

    pub(crate) fn lower(&self) -> Option<&dreamvm_gc::ProcessOwnedTermFanoutDetachFailure> {
        self.lower.as_ref()
    }

    pub(crate) fn disposition(&self) -> SelectedOwnerExitPrepareDisposition {
        selected_owner_exit_prepare_disposition(self.lower(), self.forced_disposition)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_owner_exit_prepare_disposition(
    lower: Option<&dreamvm_gc::ProcessOwnedTermFanoutDetachFailure>,
    forced_disposition: Option<SelectedOwnerExitPrepareDisposition>,
) -> SelectedOwnerExitPrepareDisposition {
    use dreamvm_gc::{
        ProcessOwnedTermCohortDetachFailure as CohortDetach,
        ProcessOwnedTermFanoutDetachFailure as FanoutDetach,
    };
    use dreamvm_term::{
        OwnedTermCohortRejection as Cohort, OwnedTermPublicationRejection as Publication,
        RegionSetFragmentDetachRejection as Fragment,
        SharedRootPublicationRejection as SharedRoots,
    };

    if let Some(disposition) = forced_disposition {
        return disposition;
    }
    let Some(lower) = lower else {
        return SelectedOwnerExitPrepareDisposition::Retry;
    };
    match lower {
        FanoutDetach::Scratch => SelectedOwnerExitPrepareDisposition::Retry,
        FanoutDetach::Detach(CohortDetach::Scratch)
        | FanoutDetach::Detach(CohortDetach::Fragment(Fragment::AllocationFailure))
        | FanoutDetach::Detach(CohortDetach::Publication(Publication::Roots(
            SharedRoots::Storage,
        )))
        | FanoutDetach::Detach(CohortDetach::Cohort(Cohort::Storage))
        | FanoutDetach::Cohort {
            rejection: Cohort::Storage,
            ..
        } => SelectedOwnerExitPrepareDisposition::Retry,
        FanoutDetach::Detach(CohortDetach::Fragment(Fragment::Capacity)) => {
            SelectedOwnerExitPrepareDisposition::Capacity
        }
        FanoutDetach::EmptySources
        | FanoutDetach::EmptyDestinations
        | FanoutDetach::DestinationArity { .. }
        | FanoutDetach::Detach(_)
        | FanoutDetach::Cohort { .. } => SelectedOwnerExitPrepareDisposition::Invariant,
    }
}

impl SelectedResidentTerminal {
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pid(&self) -> &DreamPid {
        &self.prepared.pid
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn replace_reason(&mut self, reason: ExitReason) {
        self.reason = reason;
        #[cfg(feature = "beam")]
        {
            self.prepared.active_reason_replacement = None;
            self.prepared.active_status_replacement = None;
        }
    }

    /// Borrow the exact reason selected for external cleanup and relationship
    /// publication before this token is consumed by the close tail.
    #[cfg(feature = "beam")]
    pub(crate) fn reason(&self) -> &ExitReason {
        &self.reason
    }
}

/// Exact external payload detached only after `CloseTransaction` exists.
///
/// The native fiber stays inline deliberately: allocating a box after the
/// one-way directory claim would add a fallible terminal step.
#[allow(clippy::large_enum_variant)]
enum DetachedTerminalAttachment {
    None,
    RustHost(DetachedHostAttachment),
    Fiber(NativeFiber),
}

impl DetachedTerminalAttachment {
    fn drop_contained(self) -> std::thread::Result<()> {
        match self {
            Self::None => Ok(()),
            Self::RustHost(host) => host.drop_contained(),
            Self::Fiber(fiber) => drop_native_fiber_result(fiber),
        }
    }
}

/// Validate the complete resident, startup, and external attachment join.
///
/// Every mismatch is answered while the lease is still armed. In particular,
/// an attachment-free resident requires both external registries to be empty,
/// and either attachment kind rejects an entry in the opposite registry.
fn prepare_resident_terminal(
    lease: &RunLease<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
) -> Result<PreparedResidentTerminal, ResidentTerminalPrepareError> {
    lease
        .prevalidate_close()
        .map_err(ResidentTerminalPrepareError::Resident)?;
    if !lease.startup_cleanup_matches() {
        return Err(ResidentTerminalPrepareError::StartupCleanupMismatch);
    }
    let pid = lease.process().pid.clone();
    let directory = lease.address().directory_generation();
    let host_present = hosts.has_terminal_entry(&pid);
    let fiber_present = fibers.has_terminal_entry(&pid);
    let attachment = match lease.terminal_attachment() {
        ResidentTerminalAttachment::None => {
            if host_present {
                return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
            }
            if fiber_present {
                return Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment);
            }
            PreparedTerminalAttachment::None
        }
        ResidentTerminalAttachment::RustHost(key) => {
            if fiber_present {
                return Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment);
            }
            let prepared = hosts
                .prepare_terminal_attachment(&pid, directory, key)
                .ok_or(ResidentTerminalPrepareError::MissingHostAttachment)?;
            PreparedTerminalAttachment::RustHost(prepared)
        }
        ResidentTerminalAttachment::Fiber(key) => {
            if host_present {
                return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
            }
            if !fibers.exact_terminal_matches(&pid, directory, key) {
                return Err(ResidentTerminalPrepareError::MissingFiberAttachment);
            }
            PreparedTerminalAttachment::Fiber(key)
        }
    };
    Ok(PreparedResidentTerminal {
        pid,
        directory,
        attachment,
        startup_selected: false,
        #[cfg(feature = "term-heap-kernel-migration")]
        force_immediate: false,
        #[cfg(feature = "term-heap-kernel-migration")]
        holder_drop_panic: None,
        #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
        active_completion: None,
        #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
        active_reason_replacement: None,
        #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
        active_status_replacement: None,
    })
}

#[cfg(feature = "beam")]
fn prepare_active_resident_terminal(
    resident: &ActiveBeamResidentScope<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
) -> Result<PreparedResidentTerminal, ResidentTerminalPrepareError> {
    resident
        .prevalidate_close()
        .map_err(ResidentTerminalPrepareError::Resident)?;
    if !resident.startup_cleanup_matches() {
        return Err(ResidentTerminalPrepareError::StartupCleanupMismatch);
    }
    let pid = resident.process().pid.clone();
    let directory = resident.directory_generation();
    let host_present = hosts.has_terminal_entry(&pid);
    let fiber_present = fibers.has_terminal_entry(&pid);
    let attachment = match resident.terminal_attachment() {
        ResidentTerminalAttachment::None => {
            if host_present {
                return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
            }
            if fiber_present {
                return Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment);
            }
            PreparedTerminalAttachment::None
        }
        ResidentTerminalAttachment::RustHost(key) => {
            if fiber_present {
                return Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment);
            }
            let prepared = hosts
                .prepare_terminal_attachment(&pid, directory, key)
                .ok_or(ResidentTerminalPrepareError::MissingHostAttachment)?;
            PreparedTerminalAttachment::RustHost(prepared)
        }
        ResidentTerminalAttachment::Fiber(key) => {
            if host_present {
                return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
            }
            if !fibers.exact_terminal_matches(&pid, directory, key) {
                return Err(ResidentTerminalPrepareError::MissingFiberAttachment);
            }
            PreparedTerminalAttachment::Fiber(key)
        }
    };
    Ok(PreparedResidentTerminal {
        pid,
        directory,
        attachment,
        startup_selected: false,
        #[cfg(feature = "term-heap-kernel-migration")]
        force_immediate: false,
        #[cfg(feature = "term-heap-kernel-migration")]
        holder_drop_panic: None,
        #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
        active_completion: None,
        #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
        active_reason_replacement: None,
        #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
        active_status_replacement: None,
    })
}

impl PreparedResidentTerminal {
    /// Classify one selected watcher outcome without claiming resident state.
    ///
    /// In particular, a deferred terminal-producer panic remains an owned
    /// rootless payload here. The later replacement transaction must prove its
    /// retry carrier before it may claim the parked prepared owner exit.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn classify_selected_supervised_host_stop(
        &self,
        role: SupervisedHostTaskRole,
        outcome: SupervisedHostTaskOutcome,
    ) -> Result<SelectedSupervisedHostStop, ResidentTerminalPrepareError> {
        let PreparedTerminalAttachment::RustHost(host) = &self.attachment else {
            return Err(ResidentTerminalPrepareError::HostTerminalNotRustHost);
        };
        if host.is_live() {
            return Ok(match outcome {
                SupervisedHostTaskOutcome::Panicked { message } => {
                    SelectedSupervisedHostStop::LivePanicked { message }
                }
                SupervisedHostTaskOutcome::Cancelled => SelectedSupervisedHostStop::LiveCancelled,
            });
        }
        if role == SupervisedHostTaskRole::Auxiliary {
            return Ok(SelectedSupervisedHostStop::AuxiliaryDeferred);
        }
        Ok(match outcome {
            SupervisedHostTaskOutcome::Panicked { message } => {
                SelectedSupervisedHostStop::ReplaceDeferred { message }
            }
            SupervisedHostTaskOutcome::Cancelled => SelectedSupervisedHostStop::CompleteRetained,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn refresh_selected_host_phase(
        &mut self,
        hosts: &HostAttachmentStore,
    ) -> Result<(), ResidentTerminalPrepareError> {
        let PreparedTerminalAttachment::RustHost(host) = &self.attachment else {
            return Err(ResidentTerminalPrepareError::HostTerminalNotRustHost);
        };
        let refreshed = hosts
            .refresh_prepared_terminal_attachment(host)
            .ok_or(ResidentTerminalPrepareError::HostTerminalChanged)?;
        self.attachment = PreparedTerminalAttachment::RustHost(refreshed);
        Ok(())
    }

    /// End the selected terminal's opaque execution-holder lifetime before
    /// owner-exit preparation asks for a complete taskless root inventory.
    ///
    /// The separately prepared host or fiber attachment is removed from its
    /// exact registry before the execution union is rewritten. A pending BEAM
    /// or fiber plan lives in the execution union itself, so every destructor
    /// is caught here and resumed only after physical resident close.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn reproject_selected_holder(
        &mut self,
        lease: &mut RunLease<'_>,
        hosts: &mut HostAttachmentStore,
        fibers: &mut NativeFiberRegistry,
    ) -> Result<(), ResidentTerminalPrepareError> {
        let expected = match &self.attachment {
            PreparedTerminalAttachment::None => ResidentTerminalAttachment::None,
            PreparedTerminalAttachment::RustHost(_) => lease.terminal_attachment(),
            PreparedTerminalAttachment::Fiber(key) => ResidentTerminalAttachment::Fiber(*key),
        };
        lease
            .prevalidate_selected_terminal_holder(expected)
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let attachment_drop = match &self.attachment {
            PreparedTerminalAttachment::None => None,
            PreparedTerminalAttachment::RustHost(host) => {
                let pending_spawn = lease.execution_kind() == ResidentExecutionKind::PendingSpawn;
                if !host.is_terminal_pending() && !host.is_deferred() && !pending_spawn {
                    return Err(ResidentTerminalPrepareError::HostTerminalChanged);
                }
                None
            }
            PreparedTerminalAttachment::Fiber(key) => Some(
                fibers
                    .take_exact(&self.pid, self.directory, *key)
                    .ok_or(ResidentTerminalPrepareError::MissingFiberAttachment)?,
            ),
        };
        let attachment = std::mem::replace(&mut self.attachment, PreparedTerminalAttachment::None);
        let host = match attachment {
            PreparedTerminalAttachment::RustHost(host) => Some(hosts.take_prepared_terminal(host)),
            PreparedTerminalAttachment::None | PreparedTerminalAttachment::Fiber(_) => None,
        };
        let prior = lease.commit_selected_terminal_holder_reprojection(expected);
        let attachment_drop = match (host, attachment_drop) {
            (Some(host), None) => host.drop_contained(),
            (None, Some(fiber)) => drop_native_fiber_result(fiber),
            (None, None) => Ok(()),
            (Some(_), Some(_)) => unreachable!("one resident has one execution holder"),
        };
        if self.holder_drop_panic.is_none() {
            self.holder_drop_panic = attachment_drop.err();
        }
        if let Some(prior) = prior {
            let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(prior)));
            if self.holder_drop_panic.is_none() {
                self.holder_drop_panic = dropped.err();
            }
        }
        Ok(())
    }

    /// Select one ordinary exit before the common relationship walk claims the
    /// directory close. The host callback observes `Exiting`; a deferred host
    /// leaves the lease armed for an ordinary parked disposition.
    fn select_exit(
        &mut self,
        lease: &mut RunLease<'_>,
        hosts: &mut HostAttachmentStore,
        reason: ExitReason,
        force_immediate: bool,
        atom_table: &AtomTable,
    ) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
        debug_assert_eq!(lease.process().pid, self.pid);
        let status = ExitStatusReason {
            is_normal: reason.is_normal(),
        };
        let selection = match &self.attachment {
            PreparedTerminalAttachment::RustHost(host) if host.is_live() => hosts
                .select_terminal_exit(
                    host,
                    reason.term_clone(atom_table),
                    reason.is_kill() || force_immediate,
                    || lease.process_mut().transition_to_exiting(status),
                )
                .map_err(|()| ResidentTerminalPrepareError::HostTerminalChanged)?,
            PreparedTerminalAttachment::RustHost(host) if host.is_deferred() => {
                if !reason.is_kill() && !force_immediate {
                    return Err(ResidentTerminalPrepareError::HostTerminalAlreadyDeferred);
                }
                lease.process_mut().transition_to_exiting(status);
                HostTerminalSelection::Immediate
            }
            PreparedTerminalAttachment::RustHost(host) => {
                debug_assert!(host.is_terminal_pending());
                lease.process_mut().transition_to_exiting(status);
                HostTerminalSelection::Immediate
            }
            PreparedTerminalAttachment::None | PreparedTerminalAttachment::Fiber(_) => {
                lease.process_mut().transition_to_exiting(status);
                HostTerminalSelection::Immediate
            }
        };
        if selection == HostTerminalSelection::Deferred {
            return Ok(ResidentTerminalSelection::Deferred);
        }
        self.select_startup(lease, reason)?;
        Ok(ResidentTerminalSelection::Continue)
    }

    /// Select a non-host selected terminal without duplicating its reason.
    ///
    /// Native fibers and taskless residents have no callback which can defer.
    /// Their startup runtime must already have won readiness; a non-ready
    /// startup and a live Rust host require the supplemental owned-reason
    /// fanout and are rejected before either status or terminal state changes.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn select_exit_selected(
        &mut self,
        lease: &mut RunLease<'_>,
        reason: ExitReason,
    ) -> Result<ExitReason, ResidentTerminalPrepareError> {
        if matches!(self.attachment, PreparedTerminalAttachment::RustHost(_)) {
            return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
        }
        if !lease.select_ready_startup_terminal() {
            return Err(ResidentTerminalPrepareError::StartupOwnedReasonRequired);
        }
        lease.process_mut().transition_to_exiting(ExitStatusReason {
            is_normal: reason.is_normal(),
        });
        self.startup_selected = true;
        Ok(reason)
    }

    /// Resume a previously deferred host terminal without calling it again.
    fn select_deferred_completion(
        &mut self,
        lease: &mut RunLease<'_>,
        hosts: &HostAttachmentStore,
    ) -> Result<ExitReason, ResidentTerminalPrepareError> {
        let PreparedTerminalAttachment::RustHost(host) = &self.attachment else {
            return Err(ResidentTerminalPrepareError::HostTerminalNotDeferred);
        };
        let reason = hosts
            .prepared_deferred_reason(host)
            .ok_or(ResidentTerminalPrepareError::HostTerminalNotDeferred)?;
        let reason = ExitReason::from_exit_term(reason);
        self.select_startup(lease, reason.clone())?;
        Ok(reason)
    }

    /// Select completion of a callback-owned or previously deferred terminal.
    fn select_completion(
        &mut self,
        lease: &mut RunLease<'_>,
        event_reason: ExitReason,
    ) -> Result<ExitReason, ResidentTerminalPrepareError> {
        let PreparedTerminalAttachment::RustHost(host) = &self.attachment else {
            return Err(ResidentTerminalPrepareError::HostTerminalNotDeferred);
        };
        if host.is_deferred() {
            return Err(ResidentTerminalPrepareError::HostTerminalNotDeferred);
        }
        if !host.is_terminal_pending() {
            return Err(ResidentTerminalPrepareError::HostTerminalNotDeferred);
        }
        lease.process_mut().transition_to_exiting(ExitStatusReason {
            is_normal: event_reason.is_normal(),
        });
        self.select_startup(lease, event_reason.clone())?;
        Ok(event_reason)
    }

    /// Select terminal handling for a supervised host task which stopped
    /// without publishing its ordinary completion fence.
    ///
    /// A live host still owns its ordinary terminal callback: the stopped task
    /// may be an auxiliary deferred reply rather than the primary driver. The
    /// callback may therefore defer exactly once. Cancellation uses `normal`
    /// for a live host and the exact retained begin reason for an already
    /// deferred or terminal-pending host. Once non-live, only the terminal
    /// producer may close: its panic overrides the retained reason, while an
    /// auxiliary outcome leaves the existing terminal producer in control.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn select_supervised_host_task_stopped(
        &mut self,
        lease: &mut RunLease<'_>,
        hosts: &mut HostAttachmentStore,
        role: SupervisedHostTaskRole,
        outcome: SupervisedHostTaskOutcome,
        atom_table: &AtomTable,
    ) -> Result<(ExitReason, ResidentTerminalSelection), ResidentTerminalPrepareError> {
        let PreparedTerminalAttachment::RustHost(host) = &self.attachment else {
            return Err(ResidentTerminalPrepareError::HostTerminalNotRustHost);
        };
        if host.is_live() {
            let reason = match outcome {
                SupervisedHostTaskOutcome::Panicked { reason } => {
                    ExitReason::from_exit_term(reason.into_term())
                }
                SupervisedHostTaskOutcome::Cancelled => ExitReason::Normal,
            };
            let selection = self.select_exit(lease, hosts, reason.clone(), false, atom_table)?;
            return Ok((reason, selection));
        }
        let retained_reason = hosts
            .prepared_terminal_reason(host)
            .map(ExitReason::from_exit_term)
            .ok_or(ResidentTerminalPrepareError::HostTerminalChanged)?;
        if role == SupervisedHostTaskRole::Auxiliary {
            return Ok((retained_reason, ResidentTerminalSelection::Deferred));
        }
        let reason = match outcome {
            SupervisedHostTaskOutcome::Panicked { reason } => {
                ExitReason::from_exit_term(reason.into_term())
            }
            SupervisedHostTaskOutcome::Cancelled => retained_reason,
        };
        lease.process_mut().transition_to_exiting(ExitStatusReason {
            is_normal: reason.is_normal(),
        });
        self.select_startup(lease, reason.clone())?;
        Ok((reason, ResidentTerminalSelection::Continue))
    }

    /// Select startup cleanup for VM halt without running a host callback.
    fn select_halt(
        &mut self,
        lease: &mut RunLease<'_>,
    ) -> Result<(), ResidentTerminalPrepareError> {
        self.select_startup(lease, ExitReason::Normal)
    }

    fn select_startup(
        &mut self,
        lease: &mut RunLease<'_>,
        reason: ExitReason,
    ) -> Result<(), ResidentTerminalPrepareError> {
        if self.startup_selected {
            return Ok(());
        }
        if !lease.select_startup_terminal(reason) {
            return Err(ResidentTerminalPrepareError::StartupTerminalChanged);
        }
        self.startup_selected = true;
        Ok(())
    }

    #[cfg(feature = "beam")]
    fn select_active_exit(
        &mut self,
        resident: &mut ActiveBeamResidentScope<'_>,
        hosts: &mut HostAttachmentStore,
        reason: ExitReason,
        atom_table: &AtomTable,
    ) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
        debug_assert_eq!(resident.process().pid, self.pid);
        let status = ExitStatusReason {
            is_normal: reason.is_normal(),
        };
        let selection = match &self.attachment {
            PreparedTerminalAttachment::RustHost(host) if host.is_live() => hosts
                .select_terminal_exit(
                    host,
                    reason.term_clone(atom_table),
                    reason.is_kill(),
                    || resident.process_mut().transition_to_exiting(status),
                )
                .map_err(|()| ResidentTerminalPrepareError::HostTerminalChanged)?,
            PreparedTerminalAttachment::RustHost(host) if host.is_deferred() => {
                if !reason.is_kill() {
                    return Err(ResidentTerminalPrepareError::HostTerminalAlreadyDeferred);
                }
                resident.process_mut().transition_to_exiting(status);
                HostTerminalSelection::Immediate
            }
            PreparedTerminalAttachment::RustHost(host) => {
                debug_assert!(host.is_terminal_pending());
                resident.process_mut().transition_to_exiting(status);
                HostTerminalSelection::Immediate
            }
            PreparedTerminalAttachment::None | PreparedTerminalAttachment::Fiber(_) => {
                resident.process_mut().transition_to_exiting(status);
                HostTerminalSelection::Immediate
            }
        };
        if selection == HostTerminalSelection::Deferred {
            return Ok(ResidentTerminalSelection::Deferred);
        }
        self.select_active_startup(resident, reason)?;
        Ok(ResidentTerminalSelection::Continue)
    }

    /// Select an active BEAM exit without cloning or projecting its reason.
    ///
    /// A running BEAM holder cannot also be a Rust host or native fiber. Its
    /// startup runtime has already won readiness, so that terminal consumes no
    /// reason. The non-ready startup and live-host roles are prepared by the
    /// supplemental owned fanout path rather than being fabricated here.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn select_active_exit_selected(
        &mut self,
        resident: &mut ActiveBeamResidentScope<'_>,
        reason: ExitReason,
        status: ExitStatusReason,
    ) -> Result<ExitReason, ResidentTerminalPrepareError> {
        debug_assert_eq!(resident.process().pid, self.pid);
        if !matches!(self.attachment, PreparedTerminalAttachment::None) {
            return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
        }
        if !resident.select_ready_startup_terminal() {
            return Err(ResidentTerminalPrepareError::StartupOwnedReasonRequired);
        }
        resident.process_mut().transition_to_exiting(status);
        self.startup_selected = true;
        Ok(reason)
    }

    #[cfg(feature = "beam")]
    fn select_active_halt(
        &mut self,
        resident: &mut ActiveBeamResidentScope<'_>,
    ) -> Result<(), ResidentTerminalPrepareError> {
        self.select_active_startup(resident, ExitReason::Normal)
    }

    #[cfg(feature = "beam")]
    fn select_active_startup(
        &mut self,
        resident: &mut ActiveBeamResidentScope<'_>,
        reason: ExitReason,
    ) -> Result<(), ResidentTerminalPrepareError> {
        if self.startup_selected {
            return Ok(());
        }
        if !resident.select_startup_terminal(reason) {
            return Err(ResidentTerminalPrepareError::StartupTerminalChanged);
        }
        self.startup_selected = true;
        Ok(())
    }
}

/// Finish one prepared terminal using only the claim returned by the common
/// `ResidentOwner` exit or halt walk.
///
/// This function never originates directory authority and never repeats the
/// relationship algorithm. Once the claim exists, every attachment, startup,
/// and resident-body failure is contained until `Dead`, `+P` release, and the
/// startup completion ticket are settled. The chronologically first panic is
/// returned for the caller to resume last.
fn finish_prepared_resident_terminal(
    lease: RunLease<'_>,
    prepared: PreparedResidentTerminal,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    retirement: ResidentRetirement,
) -> std::thread::Result<()> {
    let (pid, claim) = retirement.into_parts();
    assert_eq!(
        pid, prepared.pid,
        "the common walk retired the prepared resident"
    );
    finish_prepared_resident_terminal_with_claim(lease, prepared, hosts, fibers, claim)
}

fn finish_prepared_resident_terminal_with_claim(
    lease: RunLease<'_>,
    prepared: PreparedResidentTerminal,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    claim: ResidentCloseClaim,
) -> std::thread::Result<()> {
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut prepared = prepared;
    assert!(
        prepared.startup_selected,
        "startup cleanup is selected before the common walk claims close"
    );
    let mut close = lease.begin_close_with_claim(claim);
    let mut startup_cleanup = close.take_startup_cleanup();
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut first = prepared.holder_drop_panic.take();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let mut first = None;

    let detached =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match prepared.attachment {
            PreparedTerminalAttachment::None => DetachedTerminalAttachment::None,
            PreparedTerminalAttachment::RustHost(host) => {
                DetachedTerminalAttachment::RustHost(hosts.take_prepared_terminal(host))
            }
            PreparedTerminalAttachment::Fiber(key) => {
                let fiber = fibers
                    .take_exact(&prepared.pid, prepared.directory, key)
                    .expect("a prepared fiber terminal remains exact until detach");
                DetachedTerminalAttachment::Fiber(fiber)
            }
        }));
    match detached {
        Ok(detached) => retain_first_panic(detached.drop_contained(), &mut first),
        Err(payload) => retain_first_panic(Err(payload), &mut first),
    }
    if let Some(cleanup) = startup_cleanup.as_mut() {
        retain_first_panic(cleanup.drop_runtime_contained(), &mut first);
    }
    retain_first_panic(close.finish_contained(), &mut first);
    if let Some(cleanup) = startup_cleanup {
        cleanup.complete();
    }
    first.map_or(Ok(()), Err)
}

/// Test-only close harness for the contained tail.
///
/// Production code must receive its claim from the unchanged common
/// `ResidentOwner` walk. This helper deliberately bypasses that walk only so
/// unit tests can fault the private contained-close machinery in isolation.
#[cfg(test)]
fn finish_prepared_resident_terminal_with_test_claim(
    lease: RunLease<'_>,
    prepared: PreparedResidentTerminal,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    directory: &Arc<dreamvm_process::PidDirectory>,
    vm_halt: bool,
) -> std::thread::Result<()> {
    let claim = if vm_halt {
        directory.claim_resident_close_for_vm_halt(&prepared.pid, prepared.directory)
    } else {
        directory.claim_resident_close(&prepared.pid, prepared.directory)
    }
    .expect("the test-only close harness retains its exact directory claim");
    finish_prepared_resident_terminal_with_claim(lease, prepared, hosts, fibers, claim)
}

fn retain_first_panic(
    result: std::thread::Result<()>,
    first: &mut Option<Box<dyn std::any::Any + Send>>,
) {
    if first.is_none() {
        *first = result.err();
    }
}

struct HostOpRouter {
    home: usize,
    senders: Vec<std::sync::mpsc::Sender<HostOp>>,
    notifies: Vec<Arc<tokio::sync::Notify>>,
    home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    activity: Arc<CrossSchedulerActivity>,
    quiescence_wakes: Vec<Arc<AtomicBool>>,
}

enum NativeFiberPark {
    Ready,
    #[cfg(not(feature = "beam"))]
    StartupWaiting,
    #[cfg(not(feature = "beam"))]
    StartupReleased,
    Sleep(u64),
    RecvAny(Option<u64>),
    RecvRefs,
    GenCall {
        reply_ref: DreamRef,
        server: DreamPid,
    },
    MultiCall {
        servers: Vec<DreamPid>,
        pending: Vec<(usize, DreamRef, DreamPid)>,
        replies: Vec<(usize, OffHeapTerm)>,
        server_down: Vec<(usize, OffHeapTerm)>,
        unroutable: Vec<usize>,
        timed_out: Vec<usize>,
        deadline: Option<u64>,
    },
}

#[cfg(not(feature = "beam"))]
enum NativeFiberPoll {
    Deferred,
    Pending(Desire),
    Closed,
}

#[cfg(feature = "beam")]
impl NativeFiberPark {
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Ready
            | Self::Sleep(_)
            | Self::RecvAny(_)
            | Self::RecvRefs
            | Self::GenCall {
                reply_ref: _,
                server: _,
            } => {}
            Self::MultiCall {
                servers: _,
                pending: _,
                replies,
                server_down,
                unroutable: _,
                timed_out: _,
                deadline: _,
            } => {
                let _: &Vec<(usize, OffHeapTerm)> = replies;
                let _: &Vec<(usize, OffHeapTerm)> = server_down;
            }
        }
    }
}

/// Lifetime-bound proof that no opaque native execution owner is resident.
///
/// The shared registry borrows prevent either registry from changing between
/// the absence check and inventory consumption. ProcessState and the exact
/// leased resident remain disjoint mutable borrows so collection can still
/// rewrite process-owned roots.
#[cfg(feature = "beam")]
struct NativeOwnerAbsence<'owner> {
    host_attachments: &'owner HostAttachmentStore,
    fibers: &'owner NativeFiberRegistry,
}

#[cfg(feature = "beam")]
impl NativeOwnerAbsence<'_> {
    fn retain(&self) {
        let Self {
            host_attachments,
            fibers,
        } = self;
        let _: &HostAttachmentStore = host_attachments;
        let _: &NativeFiberRegistry = fibers;
    }

    fn reborrow(&self) -> NativeOwnerAbsence<'_> {
        NativeOwnerAbsence {
            host_attachments: self.host_attachments,
            fibers: self.fibers,
        }
    }
}

/// Proof that a taskless process has no opaque native execution owner.
///
/// The process kernel alone can mint this after checking both native owner
/// registries. A resident Rust host or stackful fiber blocks collection: safe
/// Rust cannot inspect arbitrary user state or a suspended coroutine stack,
/// and neither public type proves that all possible captures are detached.
#[cfg(feature = "beam")]
pub(crate) struct TasklessNativeOwnerAuthority<'owner> {
    absence: NativeOwnerAbsence<'owner>,
}

#[cfg(feature = "beam")]
impl TasklessNativeOwnerAuthority<'_> {
    pub(crate) fn retain(&self) {
        self.absence.retain();
    }
}

/// Proof that a scheduler task is the process's only execution owner.
///
/// [`TaskGcRootParts`](crate::task::TaskGcRootParts) proves that the scheduler
/// owns an interpreter task. This complementary authority is minted only by
/// the process kernel after it checks that neither native-owner registry has
/// the same pid. Together they make task/native-owner exclusivity explicit at
/// the running and hibernation GC boundaries.
#[cfg(feature = "beam")]
pub(crate) struct TaskNativeOwnerAuthority<'owner> {
    absence: NativeOwnerAbsence<'owner>,
}

#[cfg(feature = "beam")]
impl<'owner> TaskNativeOwnerAuthority<'owner> {
    pub(crate) fn retain(&self) {
        self.absence.retain();
    }
}

#[cfg(feature = "beam")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TasklessGcBlock {
    RustHost,
    NativeFiber,
    NotBeam,
    NotTaskless,
}

#[cfg(feature = "beam")]
pub(crate) struct BeamResidentRootAuthorities<'scope> {
    pub(crate) state: ProcessStateRootAuthorities,
    pub(crate) store: BeamResidentStoreRootAuthority<'scope>,
}

#[cfg(feature = "beam")]
pub(crate) struct TasklessResidentRootAuthorities<'scope> {
    pub(crate) state: ProcessStateRootAuthorities,
    pub(crate) store: TasklessResidentStoreRootAuthority<'scope>,
}

/// Task and resident authority for one exact Store-dequeued BEAM slot.
///
/// Consuming the scope keeps the task loan disjoint from the callback-backed
/// resident half while neither can escape the fresh production lease scope.
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamKernelScope<'scope> {
    task: &'scope mut crate::Task<crate::LatencyPolicy>,
    #[cfg(feature = "term-heap-kernel-migration")]
    heap_scope: dreamvm_gc::ProcessTermScope<'scope>,
    resident: ActiveBeamKernelResidentScope<'scope>,
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelScope<'scope> {
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn into_parts(
        self,
    ) -> (
        &'scope mut crate::Task<crate::LatencyPolicy>,
        dreamvm_gc::ProcessTermScope<'scope>,
        ActiveBeamKernelResidentScope<'scope>,
    ) {
        let Self {
            task,
            heap_scope,
            resident,
        } = self;
        (task, heap_scope, resident)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn into_parts(
        self,
    ) -> (
        &'scope mut crate::Task<crate::LatencyPolicy>,
        ActiveBeamKernelResidentScope<'scope>,
    ) {
        let Self { task, resident } = self;
        (task, resident)
    }
}

/// Callback-backed resident half of one exact BEAM production lease.
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamKernelResidentScope<'scope> {
    context: ResidentCallbackContext<'scope, 'scope>,
    store_roots: BeamResidentStoreRootAuthority<'scope>,
    services: &'scope ProcessServices,
    hosts: &'scope mut HostAttachmentStore,
    fibers: &'scope mut NativeFiberRegistry,
    resource_owners: &'scope ResourceOwnerRegistry,
    terminal: &'scope mut Option<PreparedBeamTerminal>,
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    /// Resume one selected CPU continuation while its process remains
    /// withdrawn under this exact active resident lease.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resume_running_yielding_bif(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<RunningYieldingSlice, dreamvm_error::YieldingResumeFailure> {
        let mut continuation = task.interp.take_resident_yielding_continuation()?;
        let (step, terminal) = {
            let mut destination = RunningYieldingResumeDestination {
                resident: self,
                task,
                heap_scope,
            };
            let mut context = dreamvm_error::YieldingResumeContext::new(&mut destination);
            let step = continuation.resume(&mut context);
            (step, context.into_terminal())
        };
        match (step, terminal) {
            (
                Ok(dreamvm_error::YieldingBifStep::Yielded { reductions }),
                dreamvm_error::YieldingResumeTerminal::Active,
            ) => {
                task.interp.charge_resident_yielding_reductions(reductions);
                task.interp
                    .restore_resident_yielding_continuation(continuation)?;
                Ok(RunningYieldingSlice::Yielded)
            }
            (
                Ok(dreamvm_error::YieldingBifStep::Complete { reductions }),
                dreamvm_error::YieldingResumeTerminal::Returned
                | dreamvm_error::YieldingResumeTerminal::Raised,
            ) => {
                task.interp.charge_resident_yielding_reductions(reductions);
                task.interp.retire_resident_yielding_bif();
                Ok(RunningYieldingSlice::Complete)
            }
            (Err(error), dreamvm_error::YieldingResumeTerminal::Active)
            | (Err(error), dreamvm_error::YieldingResumeTerminal::Failed) => {
                task.interp.retire_resident_yielding_bif();
                Err(error)
            }
            _ => {
                task.interp.retire_resident_yielding_bif();
                Err(dreamvm_error::YieldingResumeFailure::BackendInvariant)
            }
        }
    }

    pub(crate) fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        self.context.state.identity_domain()
    }

    pub(crate) fn process(&self) -> &dreamvm_process::Process {
        self.context
            .residents
            .current_process()
            .expect("an active BEAM scope owns its current process")
    }

    pub(crate) fn process_mut(&mut self) -> &mut dreamvm_process::Process {
        match &mut self.context.residents {
            ResidentAccess::Current(resident) => resident.process_mut(),
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    pub(crate) fn resident_execution_kind(
        &self,
        pid: &DreamPid,
    ) -> Result<Option<ResidentExecutionKind>, ResidentSeatError> {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.resident_execution_kind(pid),
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    pub(crate) fn services(&self) -> &ProcessServices {
        self.services
    }

    pub(crate) fn effective_pending_work_limit(
        &self,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        let defaults = self.context.state.pending_work_defaults().get();
        let default = match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => defaults.pending_messages(),
            dreamvm_process::PendingWorkKind::PendingSignals => defaults.pending_signals(),
        };
        let limits = self
            .context
            .state
            .pending_work_defaults()
            .effective(self.process().pending_work_limits());
        match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => limits.pending_messages(),
            dreamvm_process::PendingWorkKind::PendingSignals => limits.pending_signals(),
        }
        .or(default)
    }

    pub(crate) fn with_process<R>(
        &self,
        pid: &DreamPid,
        read: impl FnOnce(&dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.context.read_process(pid, |process| process.map(read))
    }

    pub(crate) fn with_process_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.context
            .write_process(pid, |process| process.map(write))
    }

    pub(crate) fn with_rescheduled_process_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.context.write_process_by_status(pid, write)
    }

    pub(crate) fn arm_receive_timer(&mut self, pid: &DreamPid, deadline: u64, resume_ip: usize) {
        ResidentOwner::arm_receive_timer(&mut self.context, pid, deadline, resume_ip);
    }

    pub(crate) fn arm_await_timeout(&mut self, pid: &DreamPid, deadline: u64) -> Option<DreamRef> {
        ResidentOwner::arm_await_timeout(&mut self.context, pid, deadline)
    }

    pub(crate) fn install_pending_trap(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> bool {
        ResidentOwner::install_pending_trap(&mut self.context, pid, future)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_resident_ops<R>(
        &mut self,
        run: impl for<'call> FnOnce(&mut ResidentOps<'call>) -> R,
    ) -> R {
        let pid = self.process().pid.clone();
        let key = LocalPidKey::validated(self.context.state.identity_domain(), &pid)
            .expect("an active BEAM resident retains exact local identity");
        ResidentOps::with_callbacks(
            &mut self.context,
            &ResidentCallbackContext::CALLBACKS,
            Some(CurrentResident::new(&pid, &key)),
            run,
        )
    }

    /// Bind current-resident semantics beside this lease's exact heap scope.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn with_resident_ops<R>(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        run: impl for<'call> FnOnce(&mut ResidentOps<'call>) -> R,
    ) -> R {
        let pid = self.process().pid.clone();
        let key = LocalPidKey::validated(self.context.state.identity_domain(), &pid)
            .expect("an active BEAM resident retains exact local identity");
        ResidentOps::with_callbacks_with_current_heap(
            &mut self.context,
            &ResidentCallbackContext::CALLBACKS,
            CurrentResident::new(&pid, &key),
            heap_scope,
            run,
        )
    }

    /// Lend the interpreter one callback backend for this exact lease.
    ///
    /// The backend is a local implementation detail of the BEAM slot driver.
    /// Returning it by value lets the caller bind `ResidentOps` beside the
    /// driver's disjoint IO borrows without a nested higher-ranked callback
    /// extending those IO borrows beyond dispatch.
    pub(crate) fn resident_callback_backend<'borrow>(
        &'borrow mut self,
    ) -> ResidentCallbackBackend<'borrow, 'borrow, ResidentCallbackContext<'scope, 'scope>> {
        ResidentCallbackBackend::new(
            &mut self.context,
            &ResidentCallbackContext::<'scope, 'scope>::CALLBACKS,
        )
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_running_root_inventory<R>(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        x_extent: usize,
        y_extent: usize,
        plan: RootCountPlan,
        run: impl for<'roots> FnOnce(
            &'roots mut dreamvm_gc::ProcessHeap,
            &mut RootInventory<'roots>,
        ) -> R,
    ) -> Result<R, TasklessGcBlock> {
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            resource_owners: _,
            terminal: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM root inventory owns its current resident")
        };
        let pid = resident.process().pid.clone();
        if fibers.contains(&pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if hosts.contains(&pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        let native_owner = TaskNativeOwnerAuthority {
            absence: NativeOwnerAbsence {
                host_attachments: hosts,
                fibers,
            },
        };
        let authorities = BeamResidentRootAuthorities {
            state: context.state.gc_root_authorities(),
            store: store_roots.reborrow(),
        };
        let mut task = task.split_gc_roots();
        let root_plan = plan;
        let (heap, scope) = RootScope::split_running(
            resident.process_mut(),
            &mut task,
            native_owner,
            x_extent,
            y_extent,
            authorities,
        );
        let mut inventory = RootInventory::collect(scope, root_plan)
            .expect("an exact running root plan matches its inventory");
        Ok(run(heap, &mut inventory))
    }

    /// Lend one complete selected running holder scope to a heap transaction.
    ///
    /// The callback receives only the scheduler lease and an unadmitted scope.
    /// Its heap transaction must consume the scope through
    /// [`RunningRootInventory::admit`], which couples every category placement
    /// to the heap's narrow owner-bound validator.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn with_running_root_inventory<R>(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        x_extent: usize,
        y_extent: usize,
        plan: RootCountPlan,
        run: impl for<'roots> FnOnce(
            &dreamvm_term::SchedulerTermLease,
            RunningRootInventory<'roots>,
        ) -> R,
    ) -> Result<R, TasklessGcBlock> {
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            resource_owners: _,
            terminal: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM root inventory owns its current resident")
        };
        let pid = resident.process().pid.clone();
        if fibers.contains(&pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if hosts.contains(&pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        let native_owner = TaskNativeOwnerAuthority {
            absence: NativeOwnerAbsence {
                host_attachments: hosts,
                fibers,
            },
        };
        let lease = context.state.term_domain_lease();
        let authorities = BeamResidentRootAuthorities {
            state: context.state.gc_root_authorities(),
            store: store_roots.reborrow(),
        };
        let mut task = task.split_gc_roots();
        let scope = RootScope::split_running(
            resident.process_mut(),
            &mut task,
            native_owner,
            x_extent,
            y_extent,
            authorities,
        );
        Ok(run(lease, RunningRootInventory::new(scope, plan)))
    }

    /// Fold the sealed stable-producer prefix while the active task still
    /// contributes its exact running roots.
    ///
    /// A recoverable install rejection restores the guarded front. The outer
    /// selected terminal is then parked and retries through the ordinary
    /// task-owning BEAM holder. Permanent source failure retires the sealed
    /// suffix and asks the caller to replace the terminal with `system_limit`.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn drain_current_selected_staging(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> bool {
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            resource_owners: _,
            terminal: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM prefix fold owns its current resident")
        };
        let pid = resident.process().pid.clone();
        assert!(!hosts.contains(&pid));
        assert!(!fibers.contains(&pid));
        let producer = resident.process().inbox.producer();
        let mut drain = producer.begin_guarded_resident_drain();
        loop {
            let Some(front) = drain.claim_front() else {
                return false;
            };
            let mut transaction = match resident
                .process_mut()
                .prepare_running_resident_inbox(heap_scope.nil(), front)
            {
                dreamvm_process::ResidentStagedFrontPreparation::Prepared(transaction) => {
                    transaction
                }
                dreamvm_process::ResidentStagedFrontPreparation::Fatal(front) => {
                    let retired = front.seal_admission_and_retire();
                    drop(drain);
                    let _ = contain_failed_resident_staged_front(retired);
                    return true;
                }
            };
            let publication = transaction.take_publication();
            let x_extent = task.interp.x_regs.len();
            let y_extent = task.interp.y_stack.len();
            let plan = RootCountPlan::running(resident.process(), &task.interp, x_extent, y_extent);
            let authorities = BeamResidentRootAuthorities {
                state: context.state.gc_root_authorities(),
                store: store_roots.reborrow(),
            };
            let mut task_roots = task.split_gc_roots();
            let scope = RootScope::split_running(
                resident.process_mut(),
                &mut task_roots,
                TaskNativeOwnerAuthority {
                    absence: NativeOwnerAbsence {
                        host_attachments: hosts,
                        fibers,
                    },
                },
                x_extent,
                y_extent,
                authorities,
            );
            let inventory = RunningRootInventory::new(scope, plan);
            match install_and_publish_running_resident_inbox(
                publication,
                heap_scope,
                context.state.term_domain_lease(),
                context.state.atom_table(),
                inventory,
            ) {
                Ok(installed) => {
                    let incident = installed.publish(resident.process_mut());
                    if incident {
                        tracing::error!(
                            target: "dreamvm_sched::owner_exit",
                            "active owner-exit prefix committed after contained retirement panic"
                        );
                    }
                    transaction.commit();
                }
                Err(failure) => match recover_running_resident_inbox_front(failure) {
                    Ok(entry) => {
                        transaction.restore_retry(entry);
                        return false;
                    }
                    Err(()) => {
                        let retired = transaction.seal_admission_after_source_transit();
                        drop(drain);
                        let _ = contain_failed_resident_staged_front(retired);
                        return true;
                    }
                },
            }
        }
    }

    /// Detach one running process value under its complete root inventory.
    ///
    /// The returned owner contains no process word or heap coordinate. The
    /// source remains rooted and valid until the caller commits a terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn detach_running_owned_term(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        value: dreamvm_term::ExecutionWord,
    ) -> Result<dreamvm_term::OwnedTerm, RunningOwnedTermDetachFailure> {
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
        self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let detached = heap_scope
                    .detach_owned_term(term_lease, value)
                    .map_err(RunningOwnedTermDetachFailure::Detach);
                drop(inventory);
                detached
            },
        )
        .map_err(|_| RunningOwnedTermDetachFailure::RootInventory)?
    }

    /// Detach one running payload and its optional live trace label together.
    ///
    /// Detachment is read-only. A user-send trace clock advances only after
    /// the complete payload and label cohort is heap-independent, so a failed
    /// detach cannot double-charge the same-IP retry. The returned token
    /// purpose carries scalar metadata only; the detached cohort retains the
    /// exact label role and any payload-label aliasing.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn detach_running_message(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        payload: dreamvm_term::ExecutionWord,
        io_reply_tag: &AtomIndex,
        action: RunningMessageTokenAction,
    ) -> Result<RunningDetachedMessage, RunningMessageDetachFailure> {
        let live_label = match action {
            RunningMessageTokenAction::Preserve => None,
            RunningMessageTokenAction::UserSend => self
                .process()
                .flags
                .seq_trace_token
                .as_ref()
                .map(|token| token.label),
        };
        let roots = heap_scope
            .detach_message_root_batch(
                self.context.state.term_domain_lease(),
                payload,
                live_label,
                io_reply_tag,
            )
            .map_err(RunningMessageDetachFailure::Detach)?;
        let token = match action {
            RunningMessageTokenAction::Preserve => {
                dreamvm_process::InboxMessageTokenPurpose::Preserve
            }
            RunningMessageTokenAction::UserSend => {
                match self.process_mut().advance_seq_trace_for_send() {
                    Some(token) => {
                        debug_assert_eq!(Some(token.label), live_label);
                        dreamvm_process::InboxMessageTokenPurpose::Install(
                            dreamvm_process::InboxSeqTraceTokenMetadata::new(
                                token.serial_prev,
                                token.serial_curr,
                                token.send,
                                token.recv,
                                token.print,
                                token.timestamp,
                                token.monotonic_timestamp,
                                token.strict_monotonic_timestamp,
                                token.sender,
                            ),
                        )
                    }
                    None => {
                        debug_assert!(live_label.is_none());
                        dreamvm_process::InboxMessageTokenPurpose::Reset
                    }
                }
            }
        };
        Ok(RunningDetachedMessage { roots, token })
    }

    /// Build one scalar-only scheduler terminal and detach it before any
    /// process-exit publication.
    ///
    /// The semantic plan has no process-value inputs. Its heap commit still
    /// admits the complete running root inventory, and the resulting private
    /// word is detached under the same term-domain lease before it can escape
    /// this method.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn build_running_owned_terminal(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<dreamvm_term::OwnedTerm, RunningOwnedTermBuildFailure> {
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
        let root_map = root_plan
            .terminal_term_build_root_map()
            .map_err(|_| RunningOwnedTermBuildFailure::RootMap)?;
        let atom_table = self.context.state.arc_atom_table();
        self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let prepared = heap_scope
                    .prepare_term_build(
                        term_lease,
                        plan,
                        root_map,
                        |atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory
                                .admit(admission)
                                .map_err(|_| RunningOwnedTermBuildFailure::RootInventory)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, RunningOwnedTermBuildFailure>(roots)
                        },
                    )
                    .map_err(|_| RunningOwnedTermBuildFailure::Preparation)?;
                let retained_zero_roots =
                    retained_zero_roots.ok_or(RunningOwnedTermBuildFailure::RootInventory)?;
                let commit = prepared
                    .build()
                    .map_err(|_| RunningOwnedTermBuildFailure::Build)?;
                let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                let mut output = heap_scope.nil();
                built.publish_into(&mut output);
                let detached = heap_scope
                    .detach_owned_term(term_lease, output)
                    .map_err(RunningOwnedTermBuildFailure::Detach)?;
                drop(retained_zero_roots);
                Ok(detached)
            },
        )
        .map_err(|_| RunningOwnedTermBuildFailure::RootInventory)?
    }

    /// Materialize one module operand while retaining the withdrawn run lease.
    ///
    /// Every portable value uses the activated-module batch transaction with
    /// the complete running root inventory, then publishes through the
    /// interpreter's one-shot private cohort partition. The terminal only
    /// marks the holder ready. The same-IP Move consumer performs the reserved
    /// write, advances once, and retires the holder without scheduler fairness.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_running_operand_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::OperandMaterializationRequest,
    ) -> Result<(), dreamvm_interp::OperandMaterializationFailure> {
        use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as PreparationFailure;
        use dreamvm_interp::OperandMaterializationFailure;

        let transaction = (|| {
            let prepared_target = task.interp.prepare_resident_operand_target(&request)?;
            let mut literals = Vec::new();
            literals
                .try_reserve_exact(1)
                .map_err(|_| OperandMaterializationFailure::RootInventory)?;
            literals.push(request.activated_value());

            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan =
                RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
            self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                        term_lease,
                        literals,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err(PreparationFailure::Inventory(_)) => {
                            return Err(OperandMaterializationFailure::RootInventory);
                        }
                        Err(PreparationFailure::Literal(_)) => {
                            return Err(OperandMaterializationFailure::ActivatedLiteralUnavailable);
                        }
                        Err(
                            PreparationFailure::TermDomain(_)
                            | PreparationFailure::RootScratchAllocationFailure,
                        ) => return Err(OperandMaterializationFailure::HeapInstall),
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("a prepared operand transaction admitted its root inventory");
                    let commit = prepared
                        .install()
                        .map_err(|_| OperandMaterializationFailure::HeapInstall)?;
                    let (built, _report, _retirement_incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    Ok::<_, OperandMaterializationFailure>(built)
                },
            )
            .map_err(|_| OperandMaterializationFailure::RootInventory)??;
            Ok::<_, OperandMaterializationFailure>((prepared_target, built))
        })();

        match transaction {
            Ok((prepared_target, built)) => {
                drop(request);
                task.interp
                    .resident_operand_result_partition(prepared_target)
                    .publish(built);
                Ok(())
            }
            Err(failure) => match task.interp.abort_resident_operand(request) {
                Ok(()) => Err(failure),
                Err(abort_failure) => Err(abort_failure),
            },
        }
    }

    /// Install and compare one exact resident `select_val` cohort.
    ///
    /// Qualification has already retained the activated execution generation.
    /// This terminal batch-installs the optional literal source and every case
    /// under the complete running inventory. It then performs the scalar
    /// comparison under the sole process term scope and marks only the scalar
    /// branch target ready for same-IP replay.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_running_select_val_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut request: dreamvm_interp::SelectValMaterializationRequest,
    ) -> Result<(), dreamvm_interp::SelectValMaterializationFailure> {
        use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as PreparationFailure;
        use dreamvm_interp::SelectValMaterializationFailure;

        let transaction = (|| {
            let prepared_target = task.interp.prepare_resident_select_val_target(&request)?;
            let literals = request.take_activated_values();

            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan =
                RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
            let built = self
                .with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                            term_lease,
                            literals,
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(PreparationFailure::Inventory(_)) => {
                                return Err(SelectValMaterializationFailure::RootInventory);
                            }
                            Err(PreparationFailure::Literal(_)) => {
                                return Err(
                                    SelectValMaterializationFailure::ActivatedLiteralUnavailable,
                                );
                            }
                            Err(
                                PreparationFailure::TermDomain(_)
                                | PreparationFailure::RootScratchAllocationFailure,
                            ) => return Err(SelectValMaterializationFailure::HeapInstall),
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("a select_val transaction admitted its root inventory");
                        let commit = prepared
                            .install()
                            .map_err(|_| SelectValMaterializationFailure::HeapInstall)?;
                        let (built, _report, _retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        Ok::<_, SelectValMaterializationFailure>(built)
                    },
                )
                .map_err(|_| SelectValMaterializationFailure::RootInventory)??;
            Ok::<_, SelectValMaterializationFailure>((prepared_target, built))
        })();

        match transaction {
            Ok((prepared_target, built)) => {
                task.interp
                    .resident_select_val_result_partition(&prepared_target)
                    .publish(built);
                match task
                    .interp
                    .complete_resident_select_val(heap_scope, prepared_target)
                {
                    Ok(()) => {
                        drop(request);
                        Ok(())
                    }
                    Err(failure) => match task.interp.abort_resident_select_val(request) {
                        Ok(()) => Err(failure),
                        Err(abort_failure) => Err(abort_failure),
                    },
                }
            }
            Err(failure) => match task.interp.abort_resident_select_val(request) {
                Ok(()) => Err(failure),
                Err(abort_failure) => Err(abort_failure),
            },
        }
    }

    /// Build one fresh native record or its OTP semantic exception atomically.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_running_put_record_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        mut request: dreamvm_interp::PutRecordMaterializationRequest,
    ) -> Result<(), dreamvm_interp::PutRecordMaterializationFailure> {
        use dreamvm_gc::ProcessRegionModuleLiteralTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::PutRecordMaterializationFailure;

        let transaction = (|| {
            let prepared_target = task.interp.prepare_resident_put_record_target(&request)?;
            let input_count = request.existing_input_count();
            let literals = request.take_activated_values();
            let plan = request.take_plan();
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan =
                RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
            let root_map = root_plan
                .put_record_input_term_build_root_map(input_count)
                .map_err(|_| PutRecordMaterializationFailure::RootInventory)?;
            let atom_table = self.context.state.arc_atom_table();
            let built = self
                .with_running_root_inventory(
                    task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let prepared = heap_scope.prepare_same_vm_native_record_term_build(
                            term_lease,
                            literals,
                            plan,
                            root_map,
                            |atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(PreparationFailure::Inventory(_)) => {
                                return Err(PutRecordMaterializationFailure::RootInventory);
                            }
                            Err(
                                PreparationFailure::Build(_)
                                | PreparationFailure::TermDomain(_)
                                | PreparationFailure::RootScratchAllocationFailure,
                            ) => return Err(PutRecordMaterializationFailure::HeapInstall),
                        };
                        let retained_zero_roots = retained_zero_roots
                            .expect("a put_record build admitted its complete inventory");
                        let commit = prepared
                            .install()
                            .map_err(|_| PutRecordMaterializationFailure::HeapInstall)?;
                        let (built, _report, _objects, _words, _retirement_incident) =
                            commit.into_parts();
                        drop(retained_zero_roots);
                        Ok::<_, PutRecordMaterializationFailure>(built)
                    },
                )
                .map_err(|_| PutRecordMaterializationFailure::RootInventory)??;
            Ok::<_, PutRecordMaterializationFailure>((prepared_target, built))
        })();

        match transaction {
            Ok((prepared_target, built)) => {
                let exception = request.constructs_exception();
                task.interp
                    .resident_put_record_result_partition(prepared_target)
                    .publish(built);
                if exception {
                    task.interp.finish_resident_put_record_exception(request)
                } else {
                    drop(request);
                    Ok(())
                }
            }
            Err(failure) => match task.interp.abort_resident_put_record(request) {
                Ok(()) => Err(failure),
                Err(abort_failure) => Err(abort_failure),
            },
        }
    }

    /// Build one complete `module_info/1,2` answer in a single heap commit.
    ///
    /// Imported Attr and CInf roots never become separately published process
    /// values. The fused lower imports zero, one, or two exact-generation
    /// literal roles and constructs the enclosing answer while the complete
    /// running inventory is withdrawn.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_running_module_info_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ModuleInfoMaterializationRequest,
    ) -> Result<(), dreamvm_interp::ModuleInfoMaterializationFailure> {
        use dreamvm_gc::ProcessRegionModuleLiteralTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ModuleInfoMaterializationFailure;

        let (request, literals, plan) = request.into_term_build_parts();
        let atom_table = self.context.state.arc_atom_table();
        let transaction = (|| {
            let prepared_target = task.interp.prepare_resident_module_info_target(&request)?;
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan =
                RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
            self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = heap_scope.prepare_same_vm_module_literal_term_build(
                        term_lease,
                        literals,
                        plan,
                        |atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err(PreparationFailure::Inventory(_)) => {
                            return Err(ModuleInfoMaterializationFailure::RootInventory);
                        }
                        Err(
                            PreparationFailure::Build(_)
                            | PreparationFailure::TermDomain(_)
                            | PreparationFailure::RootScratchAllocationFailure,
                        ) => return Err(ModuleInfoMaterializationFailure::HeapInstall),
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("a prepared module-info transaction admitted its inventory");
                    let commit = prepared
                        .install()
                        .map_err(|_| ModuleInfoMaterializationFailure::HeapInstall)?;
                    let (built, _report, _objects, _words, _retirement_incident) =
                        commit.into_parts();
                    drop(retained_zero_roots);
                    Ok::<_, ModuleInfoMaterializationFailure>(built)
                },
            )
            .map_err(|_| ModuleInfoMaterializationFailure::RootInventory)??;
            Ok::<_, ModuleInfoMaterializationFailure>((prepared_target, built))
        })();

        match transaction {
            Ok((prepared_target, built)) => {
                drop(request);
                task.interp
                    .resident_module_info_result_partition(prepared_target)
                    .publish(built);
                Ok(())
            }
            Err(failure) => match task.interp.abort_resident_module_info(request) {
                Ok(()) => Err(failure),
                Err(abort_failure) => Err(abort_failure),
            },
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn build_running_resident_stateless_term(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentStatelessBifFailure;

        let atom_table = self.context.state.arc_atom_table();
        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
        self.with_running_root_inventory(
            task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let prepared = heap_scope.prepare_term_build_with_pins(
                    term_lease,
                    plan,
                    pins,
                    |atom| atom_table.intern(atom.as_str()),
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero_roots) = inventory.into_process_region_install_parts();
                        retained_zero_roots = Some(zero_roots);
                        Ok(roots)
                    },
                );
                let prepared = match prepared {
                    Ok(prepared) => prepared,
                    Err(PreparationFailure::Inventory(_)) => {
                        return Err(ResidentStatelessBifFailure::RootInventory);
                    }
                    Err(
                        PreparationFailure::TermDomain(_)
                        | PreparationFailure::Pins(_)
                        | PreparationFailure::Plan(_)
                        | PreparationFailure::RootScratchAllocationFailure,
                    ) => return Err(ResidentStatelessBifFailure::TerminalInstall),
                };
                let retained_zero_roots = retained_zero_roots
                    .expect("a stateless BIF term build admitted its complete inventory");
                let commit = prepared
                    .build()
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                Ok::<_, ResidentStatelessBifFailure>(built)
            },
        )
        .map_err(|_| ResidentStatelessBifFailure::RootInventory)?
    }

    /// Materialize, invoke, and settle one selected stateless BIF while its
    /// process remains withdrawn from the scheduler store.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_running_resident_stateless_bif(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        process_table: &dreamvm_bif_erlang::ProcessBifTable,
        mut request: dreamvm_interp::ResidentStatelessBifRequest,
    ) -> Result<(), dreamvm_interp::ResidentStatelessBifFailure> {
        use dreamvm_error::{RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentExceptionInstallMetadata};
        use dreamvm_gc::ProcessRegionModuleLiteralBatchInstallPreparationFailure as LiteralPreparationFailure;
        use dreamvm_interp::{
            ResidentStatelessBifFailure, ResidentStatelessBifInvocation,
            ResidentStatelessBifStagedTerminal,
        };

        let transaction = (|| {
            let target = task.interp.prepare_resident_stateless_bif(&request)?;
            let literal_slots = request.literal_slots().to_vec();
            let literals = request.take_activated_values();
            if !literals.is_empty() {
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                let root_plan =
                    RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
                let built = self
                    .with_running_root_inventory(
                        task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            let mut retained_zero_roots = None;
                            let prepared = heap_scope.prepare_same_vm_module_literal_batch_install(
                                term_lease,
                                literals,
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let (roots, zero_roots) =
                                        inventory.into_process_region_install_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok(roots)
                                },
                            );
                            let prepared = match prepared {
                                Ok(prepared) => prepared,
                                Err(LiteralPreparationFailure::Inventory(_)) => {
                                    return Err(ResidentStatelessBifFailure::RootInventory);
                                }
                                Err(
                                    LiteralPreparationFailure::Literal(_)
                                    | LiteralPreparationFailure::TermDomain(_)
                                    | LiteralPreparationFailure::RootScratchAllocationFailure,
                                ) => return Err(ResidentStatelessBifFailure::LiteralInstall),
                            };
                            let retained_zero_roots = retained_zero_roots.expect(
                                "a stateless BIF literal install admitted its complete inventory",
                            );
                            let commit = prepared
                                .install()
                                .map_err(|_| ResidentStatelessBifFailure::LiteralInstall)?;
                            let (built, _report, _retirement_incident) = commit.into_parts();
                            drop(retained_zero_roots);
                            Ok::<_, ResidentStatelessBifFailure>(built)
                        },
                    )
                    .map_err(|_| ResidentStatelessBifFailure::RootInventory)??;
                task.interp.publish_resident_stateless_bif_literals(
                    target,
                    &literal_slots,
                    built,
                )?;
            }

            let invocation = match request.target() {
                dreamvm_interp::ResidentBifTarget::Stateless(_) => task
                    .interp
                    .invoke_resident_stateless_bif(target, heap_scope, table)?,
                dreamvm_interp::ResidentBifTarget::Process(_) => {
                    let caller = self.process().pid.clone();
                    let key = LocalPidKey::validated(self.context.state.identity_domain(), &caller)
                        .expect("an active BEAM resident retains exact local identity");
                    let mut backend = self.resident_callback_backend();
                    let residents = ResidentOps::bind_callbacks(
                        &mut backend,
                        Some(CurrentResident::new(&caller, &key)),
                    );
                    let mut process =
                        dreamvm_process::ProcessBifContext::from_resident_ops(residents);
                    task.interp.invoke_resident_process_bif(
                        target,
                        heap_scope,
                        process_table,
                        &caller,
                        &mut process,
                    )?
                }
            };
            match invocation {
                ResidentStatelessBifInvocation::Trap(future) => task
                    .interp
                    .finish_resident_stateless_bif_trap(target, future),
                ResidentStatelessBifInvocation::Yielding(start) => task
                    .interp
                    .finish_resident_stateless_bif_yielding(target, start),
                ResidentStatelessBifInvocation::Synchronous {
                    terminal,
                    mut retained_pins,
                } => match terminal {
                    ResidentStatelessBifStagedTerminal::ReturnArgument(index) => task
                        .interp
                        .finish_resident_stateless_bif_return_argument(target, index),
                    ResidentStatelessBifStagedTerminal::ReturnTerm(pin) => {
                        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                            let value = builder.existing(
                                roots
                                    .get(0)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            builder.select_result(value)
                        })
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let built = self.build_running_resident_stateless_term(
                            task,
                            heap_scope,
                            plan,
                            vec![pin],
                        )?;
                        task.interp
                            .finish_resident_stateless_bif_return_build(target, built)
                    }
                    ResidentStatelessBifStagedTerminal::ReturnBuild {
                        arguments,
                        pins,
                        plan,
                    } => {
                        let mut selected = Vec::new();
                        selected
                            .try_reserve_exact(arguments.len().saturating_add(pins.len()))
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        for index in arguments {
                            selected.push(
                                task.interp.pin_resident_stateless_bif_argument(
                                    target, heap_scope, index,
                                )?,
                            );
                        }
                        for ordinal in pins {
                            selected.push(
                                retained_pins
                                    .get_mut(ordinal)
                                    .and_then(Option::take)
                                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?,
                            );
                        }
                        let built = self.build_running_resident_stateless_term(
                            task, heap_scope, plan, selected,
                        )?;
                        task.interp
                            .finish_resident_stateless_bif_return_build(target, built)
                    }
                    ResidentStatelessBifStagedTerminal::Exception { spec, value } => {
                        if request.has_failure_branch() {
                            return task
                                .interp
                                .finish_resident_stateless_bif_guard_failure(target);
                        }
                        let (entry_module, entry_function, entry_arity) = match request.target() {
                            dreamvm_interp::ResidentBifTarget::Stateless(bif) => {
                                let entry = table
                                    .entry_view(bif)
                                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                                (entry.module, entry.function, entry.arity)
                            }
                            dreamvm_interp::ResidentBifTarget::Process(index) => {
                                let entry = process_table
                                    .entry_view(index.slot())
                                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                                (entry.module, entry.function, entry.arity)
                            }
                        };
                        let reason = match spec {
                            dreamvm_bif_traits::selected::ExceptionSpec::Badarg => ("badarg", 3),
                            dreamvm_bif_traits::selected::ExceptionSpec::Badarith => {
                                ("badarith", 4)
                            }
                            dreamvm_bif_traits::selected::ExceptionSpec::FunctionClause => {
                                ("function_clause", 6)
                            }
                            dreamvm_bif_traits::selected::ExceptionSpec::SystemLimit => {
                                ("system_limit", 15)
                            }
                            dreamvm_bif_traits::selected::ExceptionSpec::RustPanic => {
                                ("rust_panic", 0)
                            }
                            dreamvm_bif_traits::selected::ExceptionSpec::CaseClause => {
                                ("case_clause", 7)
                            }
                        };
                        let mut selected = Vec::new();
                        selected
                            .try_reserve_exact(entry_arity as usize + usize::from(value.is_some()))
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        for index in 0..entry_arity as usize {
                            selected.push(
                                task.interp.pin_resident_stateless_bif_argument(
                                    target, heap_scope, index,
                                )?,
                            );
                        }
                        let case_role = value.map(|pin| {
                            let role = selected.len();
                            selected.push(pin);
                            role
                        });
                        let module = erly_symbols::Atom::from_utf8(entry_module.as_bytes())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let function = erly_symbols::Atom::from_utf8(entry_function.as_bytes())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let arity = entry_arity as usize;
                        let plan =
                            PreparedTermBuildPlan::build(selected.len(), move |builder, roots| {
                                let existing =
                                    |builder: &mut dreamvm_term::TermBuilder<'_>, ordinal| {
                                        builder.existing(
                                            roots.get(ordinal).ok_or(
                                                RegionSetTermBuildRejection::InvalidBuiltTerm,
                                            )?,
                                        )
                                    };
                                let mut args = builder.nil()?;
                                for ordinal in (0..arity).rev() {
                                    let argument = existing(builder, ordinal)?;
                                    args = builder.cons(argument, args)?;
                                }
                                let tag = builder.atom(erly_symbols::Atom::known(reason.0))?;
                                let reason = match case_role {
                                    Some(role) => {
                                        let value = existing(builder, role)?;
                                        builder.tuple(&[tag, value])?
                                    }
                                    None => tag,
                                };
                                let module = builder.atom(module.clone())?;
                                let function = builder.atom(function.clone())?;
                                let key = builder.atom(erly_symbols::Atom::known("module"))?;
                                let error_module =
                                    builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
                                let error_info = builder.singleton_map(key, error_module)?;
                                let roles =
                                    builder.tuple(&[reason, module, function, args, error_info])?;
                                builder.select_result(roles)
                            })
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let built = self.build_running_resident_stateless_term(
                            task, heap_scope, plan, selected,
                        )?;
                        let owner_nil = heap_scope.nil();
                        let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
                        let mut roles = [owner_nil; 5];
                        heap_scope
                            .unpack_built_tuple_into(built, &mut roles)
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        installed[..5].copy_from_slice(&roles);
                        let metadata =
                            ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(
                                reason.1,
                            );
                        let exception = metadata.finish_installed(installed, owner_nil);
                        task.interp
                            .finish_resident_stateless_bif_exception(target, exception)
                    }
                },
            }
        })();

        match transaction {
            Ok(()) => Ok(()),
            Err(failure) => match task.interp.abort_resident_stateless_bif(request) {
                Ok(()) => Err(failure),
                Err(abort_failure) => Err(abort_failure),
            },
        }
    }

    /// Install one complete resident exception in a single heap transaction.
    ///
    /// The request names an exact X-register prefix in the immutable running
    /// root plan. Preparation validates that prefix against the complete root
    /// inventory, the term build commits once, and fixed stack scratch
    /// partitions the private result tuple into semantic exception roles. No
    /// partially projected role becomes visible to the interpreter.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_running_resident_exception_materialization(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentExceptionMaterializationRequest,
    ) -> Result<(), dreamvm_interp::ResidentExceptionMaterializationFailure> {
        use dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY;
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentExceptionMaterializationFailure;

        let (request, root_count, plan, metadata) = request.into_term_build_parts();
        let atom_table = self.context.state.arc_atom_table();
        let transaction = (|| {
            task.interp
                .prepare_resident_exception_materialization(&request)?;
            if metadata.term_count() > RESIDENT_EXCEPTION_TERM_CAPACITY {
                return Err(ResidentExceptionMaterializationFailure::RoleProjection);
            }
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan =
                RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
            let root_map = root_plan
                .x_register_prefix_term_build_root_map(root_count)
                .map_err(|_| ResidentExceptionMaterializationFailure::RootInventory)?;
            self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = heap_scope.prepare_term_build(
                        term_lease,
                        plan,
                        root_map,
                        |atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err(PreparationFailure::Inventory(_)) => {
                            return Err(ResidentExceptionMaterializationFailure::RootInventory);
                        }
                        Err(PreparationFailure::Plan(_)) => {
                            return Err(ResidentExceptionMaterializationFailure::BuildPlan);
                        }
                        Err(
                            PreparationFailure::TermDomain(_)
                            | PreparationFailure::Pins(_)
                            | PreparationFailure::RootScratchAllocationFailure,
                        ) => {
                            return Err(ResidentExceptionMaterializationFailure::HeapInstall);
                        }
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("a prepared resident-exception transaction admitted its inventory");
                    let commit = prepared
                        .build()
                        .map_err(|_| ResidentExceptionMaterializationFailure::HeapInstall)?;
                    let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    Ok::<_, ResidentExceptionMaterializationFailure>(built)
                },
            )
            .map_err(|_| ResidentExceptionMaterializationFailure::RootInventory)??;
            let owner_nil = heap_scope.nil();
            let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
            match metadata.term_count() {
                1 => {
                    let mut roles = [owner_nil; 1];
                    heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| ResidentExceptionMaterializationFailure::RoleProjection)?;
                    installed[..1].copy_from_slice(&roles);
                }
                2 => {
                    let mut roles = [owner_nil; 2];
                    heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| ResidentExceptionMaterializationFailure::RoleProjection)?;
                    installed[..2].copy_from_slice(&roles);
                }
                3 => {
                    let mut roles = [owner_nil; 3];
                    heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| ResidentExceptionMaterializationFailure::RoleProjection)?;
                    installed[..3].copy_from_slice(&roles);
                }
                4 => {
                    let mut roles = [owner_nil; 4];
                    heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| ResidentExceptionMaterializationFailure::RoleProjection)?;
                    installed[..4].copy_from_slice(&roles);
                }
                5 => {
                    let mut roles = [owner_nil; 5];
                    heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| ResidentExceptionMaterializationFailure::RoleProjection)?;
                    installed[..5].copy_from_slice(&roles);
                }
                6 => {
                    let mut roles = [owner_nil; 6];
                    heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| ResidentExceptionMaterializationFailure::RoleProjection)?;
                    installed[..6].copy_from_slice(&roles);
                }
                7 => {
                    let mut roles = [owner_nil; 7];
                    heap_scope
                        .unpack_built_tuple_into(built, &mut roles)
                        .map_err(|_| ResidentExceptionMaterializationFailure::RoleProjection)?;
                    installed[..7].copy_from_slice(&roles);
                }
                RESIDENT_EXCEPTION_TERM_CAPACITY => {
                    heap_scope
                        .unpack_built_tuple_into(built, &mut installed)
                        .map_err(|_| ResidentExceptionMaterializationFailure::RoleProjection)?;
                }
                _ => return Err(ResidentExceptionMaterializationFailure::RoleProjection),
            }
            let exception = metadata.finish_installed(installed, owner_nil);
            Ok::<_, ResidentExceptionMaterializationFailure>(exception)
        })();

        match transaction {
            Ok(exception) => task
                .interp
                .finish_resident_exception_materialization(request, exception),
            Err(failure) => match task
                .interp
                .abort_resident_exception_materialization(request)
            {
                Ok(()) => Err(failure),
                Err(abort_failure) => Err(abort_failure),
            },
        }
    }

    /// Build and publish the complete caught-exception register cohort.
    ///
    /// The installed exception remains part of the exact running inventory
    /// until the stacktrace and class outputs commit. Only then does the
    /// interpreter consume the holder, unwind scalar stacks, and publish X0
    /// through X3 in one infallible terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_running_resident_exception_unwind(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: dreamvm_interp::ResidentExceptionUnwindRequest,
    ) -> Result<
        dreamvm_interp::ResidentExceptionUnwindDisposition,
        dreamvm_interp::ResidentExceptionUnwindFailure,
    > {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_interp::ResidentExceptionUnwindFailure;

        let (request, exception_root_count, plan) = request.into_term_build_parts();
        let atom_table = self.context.state.arc_atom_table();
        let transaction = (|| {
            task.interp.prepare_resident_exception_unwind(&request)?;
            if task.interp.resident_exception_root_count() != exception_root_count {
                return Err(ResidentExceptionUnwindFailure::StaleRequest);
            }
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let root_plan =
                RootCountPlan::running(self.process(), &task.interp, x_extent, y_extent);
            let root_map = root_plan
                .exception_term_build_root_map()
                .map_err(|_| ResidentExceptionUnwindFailure::RootInventory)?;
            self.with_running_root_inventory(
                task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = heap_scope.prepare_term_build(
                        term_lease,
                        plan,
                        root_map,
                        |atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err(PreparationFailure::Inventory(_)) => {
                            return Err(ResidentExceptionUnwindFailure::RootInventory);
                        }
                        Err(PreparationFailure::Plan(_)) => {
                            return Err(ResidentExceptionUnwindFailure::BuildPlan);
                        }
                        Err(
                            PreparationFailure::TermDomain(_)
                            | PreparationFailure::Pins(_)
                            | PreparationFailure::RootScratchAllocationFailure,
                        ) => return Err(ResidentExceptionUnwindFailure::HeapInstall),
                    };
                    let retained_zero_roots = retained_zero_roots
                        .expect("a prepared exception-unwind transaction admitted its inventory");
                    let commit = prepared
                        .build()
                        .map_err(|_| ResidentExceptionUnwindFailure::HeapInstall)?;
                    let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                    let owner_nil = heap_scope.nil();
                    let mut outputs = [owner_nil; 4];
                    heap_scope
                        .unpack_built_tuple_into(built, &mut outputs)
                        .map_err(|_| ResidentExceptionUnwindFailure::ResultProjection)?;
                    let non_value = heap_scope.non_value();
                    let terminal_terms = if request.is_uncaught() {
                        Some(
                            heap_scope
                                .detach_owned_term_cohort(
                                    term_lease,
                                    &[outputs[0], outputs[1], outputs[3]],
                                )
                                .map_err(|_| ResidentExceptionUnwindFailure::TerminalDetach)?,
                        )
                    } else {
                        None
                    };
                    drop(retained_zero_roots);
                    Ok::<_, ResidentExceptionUnwindFailure>((outputs, non_value, terminal_terms))
                },
            )
            .map_err(|_| ResidentExceptionUnwindFailure::RootInventory)?
        })();

        match transaction {
            Ok((outputs, non_value, terminal_terms)) => task
                .interp
                .finish_resident_exception_unwind(request, outputs, non_value, terminal_terms),
            Err(failure) => match task.interp.abort_resident_exception_unwind(request) {
                Ok(()) => Err(failure),
                Err(abort_failure) => Err(abort_failure),
            },
        }
    }

    /// Publish the defined exception after a resident transaction fails.
    ///
    /// The owner-minted `system_limit` immediate is preferred. If atom-table
    /// admission or execution-word packing fails, owner-minted nil provides an
    /// allocation-free emergency reason. Publication retires every private
    /// request holder and replaces an exception whose unwind failed, so the
    /// interpreter can re-enter ordinary catch or uncaught routing without a
    /// stuck same-IP request.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_running_resident_transaction_failure(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) {
        let owner_nil = heap_scope.nil();
        let system_limit = self
            .context
            .state
            .arc_atom_table()
            .intern("system_limit")
            .ok()
            .and_then(|atom| heap_scope.atom(&atom).ok());
        let exception = match system_limit {
            Some(value) => dreamvm_error::ResidentExceptionInstallMetadata::resume_system_limit()
                .finish_owner_minted_value(value, owner_nil),
            None => dreamvm_error::ResidentExceptionInstallMetadata::resume_emergency_nil()
                .finish_owner_minted_value(owner_nil, owner_nil),
        };
        task.interp.finish_resident_transaction_failure(exception);
    }

    /// Lend the exact running root scope to schema-failure unit tests.
    ///
    /// Production consumers use [`Self::with_running_root_inventory`]. This
    /// test-only twin stops immediately before collection so a deliberately
    /// wrong declaration can prove fail-closed verification. It consumes the
    /// same lease-bound Store authority and cannot return a resident borrow.
    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn with_running_root_scope_for_test<R>(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        x_extent: usize,
        y_extent: usize,
        run: impl for<'roots> FnOnce(&'roots mut dreamvm_gc::ProcessHeap, RootScope<'roots>) -> R,
    ) -> Result<R, TasklessGcBlock> {
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            resource_owners: _,
            terminal: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM root scope owns its current resident")
        };
        let pid = resident.process().pid.clone();
        if fibers.contains(&pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if hosts.contains(&pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        let native_owner = TaskNativeOwnerAuthority {
            absence: NativeOwnerAbsence {
                host_attachments: hosts,
                fibers,
            },
        };
        let authorities = BeamResidentRootAuthorities {
            state: context.state.gc_root_authorities(),
            store: store_roots.reborrow(),
        };
        let mut task = task.split_gc_roots();
        let (heap, scope) = RootScope::split_running(
            resident.process_mut(),
            &mut task,
            native_owner,
            x_extent,
            y_extent,
            authorities,
        );
        Ok(run(heap, scope))
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_hibernate_root_inventory<R>(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        continuation: dreamvm_interp::HibernateContinuation,
        plan: RootCountPlan,
        run: impl for<'roots> FnOnce(
            &'roots mut dreamvm_gc::ProcessHeap,
            &mut RootInventory<'roots>,
        ) -> R,
    ) -> Result<R, TasklessGcBlock> {
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            resource_owners: _,
            terminal: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM hibernate inventory owns its current resident")
        };
        let pid = resident.process().pid.clone();
        if fibers.contains(&pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if hosts.contains(&pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        let native_owner = TaskNativeOwnerAuthority {
            absence: NativeOwnerAbsence {
                host_attachments: hosts,
                fibers,
            },
        };
        let authorities = BeamResidentRootAuthorities {
            state: context.state.gc_root_authorities(),
            store: store_roots.reborrow(),
        };
        let mut task = task.split_gc_roots();
        let (heap, scope) = RootScope::split_hibernate(
            resident.process_mut(),
            &mut task,
            native_owner,
            continuation,
            authorities,
        );
        let mut inventory = RootInventory::collect(scope, plan)
            .expect("an exact hibernate root plan matches its inventory");
        Ok(run(heap, &mut inventory))
    }

    /// Lend the exact hibernate root scope to admission-policy unit tests.
    ///
    /// Production collection uses [`Self::with_hibernate_root_inventory`].
    /// This test-only twin lets the root schema compare the safe and arena
    /// admission predicates against the same lease-bound Task and Process.
    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn with_hibernate_root_scope_for_test<R>(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        continuation: dreamvm_interp::HibernateContinuation,
        run: impl for<'roots> FnOnce(&'roots mut dreamvm_gc::ProcessHeap, RootScope<'roots>) -> R,
    ) -> Result<R, TasklessGcBlock> {
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            resource_owners: _,
            terminal: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM hibernate scope owns its current resident")
        };
        let pid = resident.process().pid.clone();
        if fibers.contains(&pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if hosts.contains(&pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        let native_owner = TaskNativeOwnerAuthority {
            absence: NativeOwnerAbsence {
                host_attachments: hosts,
                fibers,
            },
        };
        let authorities = BeamResidentRootAuthorities {
            state: context.state.gc_root_authorities(),
            store: store_roots.reborrow(),
        };
        let mut task = task.split_gc_roots();
        let (heap, scope) = RootScope::split_hibernate(
            resident.process_mut(),
            &mut task,
            native_owner,
            continuation,
            authorities,
        );
        Ok(run(heap, scope))
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn exit(
        &mut self,
        reason: ExitReason,
    ) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
        assert!(
            self.terminal.is_none(),
            "one BEAM slot selects terminal once"
        );
        let mut prepared = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            prepare_active_resident_terminal(resident, self.hosts, self.fibers)?
        };
        let selection = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            prepared.select_active_exit(
                resident,
                self.hosts,
                reason.clone(),
                self.context.state.atom_table(),
            )?
        };
        if selection == ResidentTerminalSelection::Deferred {
            return Ok(selection);
        }
        let pid = prepared.pid.clone();
        self.resource_owners.fire_owner_down(&pid);
        let retirement = dreamvm_process::exit_process(&mut self.context, &pid, reason)
            .expect("the selected current BEAM resident remains live until common exit");
        *self.terminal = Some(PreparedBeamTerminal::Legacy {
            prepared,
            retirement,
        });
        Ok(ResidentTerminalSelection::Continue)
    }

    /// Select one active BEAM owner exit while the exact task and heap remain
    /// withdrawn, then retain the move-only terminal for the outer lease.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn exit(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        reason: ActiveSelectedExitReason,
        completion: crate::run_loop::PendingActiveBeamCompletion,
    ) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
        assert!(
            self.terminal.is_none(),
            "one BEAM slot selects terminal once"
        );
        let pid = self.process().pid.clone();
        let retry = match &mut self.context.residents {
            ResidentAccess::Current(resident) => resident
                .prepare_pending_pid(&pid, PendingResidentKind::OwnerExit)
                .map_err(ResidentTerminalPrepareError::Resident)?,
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM terminal owns its current resident")
            }
        };
        let mut prepared = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            prepare_active_resident_terminal(resident, self.hosts, self.fibers)?
        };
        let (reason, replacement, status_replacement) = match reason {
            ActiveSelectedExitReason::Normal => (ExitReason::Normal, None, None),
            ActiveSelectedExitReason::Abnormal(reason) => (
                ExitReason::Normal,
                Some(reason),
                Some(ExitStatusReason { is_normal: false }),
            ),
        };
        let status = status_replacement
            .clone()
            .unwrap_or(ExitStatusReason { is_normal: true });
        let reason = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            prepared.select_active_exit_selected(resident, reason, status)?
        };
        prepared.active_completion = Some(completion);
        prepared.active_reason_replacement = replacement;
        prepared.active_status_replacement = status_replacement;
        *self.terminal = Some(PreparedBeamTerminal::Selected(SelectedResidentTerminal {
            prepared,
            reason,
            halted: false,
            retry: Some(retry),
        }));
        self.process_mut().seal_running_resident_inbox_admission();
        if self.drain_current_selected_staging(task, heap_scope) {
            let Some(PreparedBeamTerminal::Selected(selected)) = self.terminal.as_mut() else {
                unreachable!("the active selected terminal remains installed")
            };
            selected.replace_reason(ExitReason::SystemLimit);
        }
        Ok(ResidentTerminalSelection::Continue)
    }

    pub(crate) fn remove_halted(&mut self) -> Result<(), ResidentTerminalPrepareError> {
        assert!(
            self.terminal.is_none(),
            "one BEAM slot selects terminal once"
        );
        let mut prepared = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            prepare_active_resident_terminal(resident, self.hosts, self.fibers)?
        };
        {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            prepared.select_active_halt(resident)?;
        }
        let pid = prepared.pid.clone();
        self.resource_owners.fire_owner_down(&pid);
        let retirement = dreamvm_process::remove_process_halted(&mut self.context, &pid)
            .expect("the selected current BEAM resident remains live until common halt");
        *self.terminal = Some(PreparedBeamTerminal {
            prepared,
            retirement,
        });
        Ok(())
    }
}

/// Scheduler disposition of one completed selected yielding slice.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
pub(crate) enum RunningYieldingSlice {
    Yielded,
    Complete,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
struct RunningYieldingResumeDestination<'resume, 'scope> {
    resident: &'resume mut ActiveBeamKernelResidentScope<'scope>,
    task: &'resume mut crate::Task<crate::LatencyPolicy>,
    heap_scope: &'resume mut dreamvm_gc::ProcessTermScope<'scope>,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl RunningYieldingResumeDestination<'_, '_> {
    fn build_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

        let ordinals = self
            .task
            .interp
            .resident_yielding_root_category_ordinals(local_roots)?;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
        );
        let root_map = root_plan
            .yielding_bif_term_build_root_map(ordinals)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
        let atom_table = self.resident.context.state.arc_atom_table();
        self.resident
            .with_running_root_inventory(
                self.task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = self.heap_scope.prepare_term_build(
                        term_lease,
                        plan,
                        root_map,
                        |atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok(roots)
                        },
                    );
                    let prepared = match prepared {
                        Ok(prepared) => prepared,
                        Err(PreparationFailure::Inventory(_)) => {
                            return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                        }
                        Err(
                            PreparationFailure::TermDomain(_)
                            | PreparationFailure::Plan(_)
                            | PreparationFailure::Pins(_)
                            | PreparationFailure::RootScratchAllocationFailure,
                        ) => return Err(dreamvm_error::YieldingResumeFailure::Build),
                    };
                    let retained_zero_roots = retained_zero_roots
                        .ok_or(dreamvm_error::YieldingResumeFailure::RootInventory)?;
                    let commit = prepared
                        .build()
                        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                    let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    Ok(built)
                },
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
    }

    fn install_exception_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        metadata: dreamvm_error::ResidentExceptionInstallMetadata,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let built = self.build_plan(plan, local_roots)?;
        let owner_nil = self.heap_scope.nil();
        let mut installed = [owner_nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
        let term_count = metadata.term_count();
        self.heap_scope
            .unpack_built_tuple_into(built, &mut installed[..term_count])
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let exception = metadata.finish_installed(installed, owner_nil);
        self.task.interp.install_resident_exception(exception);
        Ok(())
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl dreamvm_error::YieldingResumeDestination for RunningYieldingResumeDestination<'_, '_> {
    fn pop_list_root(
        &mut self,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingListCell, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .pop_resident_yielding_list_root(self.heap_scope, source)
    }

    fn tuple_arity(
        &mut self,
        tuple: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_tuple_arity(self.heap_scope, tuple)
    }

    fn retain_tuple_element(
        &mut self,
        tuple: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .retain_resident_yielding_tuple_element(self.heap_scope, tuple, index)
    }

    fn retain_root(
        &mut self,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.retain_resident_yielding_root(source)
    }

    fn release_root(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        self.task.interp.release_resident_yielding_root(root)
    }

    fn roots_equal(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        relation: dreamvm_error::YieldingEquality,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_roots_equal(self.heap_scope, left, right, relation)
    }

    fn root_hash(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<u64, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_root_hash(self.heap_scope, root)
    }

    fn binary_len(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_binary_len(self.heap_scope, root)
    }

    fn copy_binary_window(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.copy_resident_yielding_binary_window(
            self.heap_scope,
            root,
            start,
            destination,
        )
    }

    fn visit_binary_window(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowVisitor,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.visit_resident_yielding_binary_window(
            self.heap_scope,
            root,
            start,
            len,
            visitor,
        )
    }

    fn visit_binary_window_pair(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        left_start: usize,
        right: dreamvm_error::YieldingRootId,
        right_start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowPairVisitor,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.visit_resident_yielding_binary_window_pair(
            self.heap_scope,
            left,
            left_start,
            right,
            right_start,
            len,
            visitor,
        )
    }

    fn small_integer(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<i64>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_small_integer(self.heap_scope, root)
    }

    fn install_map_snapshot_step(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingMapSnapshotStep, dreamvm_error::YieldingResumeFailure> {
        let prepared = self
            .task
            .interp
            .prepare_resident_yielding_map_snapshot_step(snapshot, accumulator)?;
        let local = self
            .task
            .interp
            .resident_yielding_root_category_ordinals(&[
                prepared.map_root(),
                prepared.accumulator_root(),
            ])?;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
        );
        let map = root_plan
            .yielding_bif_complete_ordinal(local[0])
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
        let accumulator = root_plan
            .yielding_bif_complete_ordinal(local[1])
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
        let direction = match prepared.direction() {
            dreamvm_error::YieldingMapSnapshotDirection::Forward => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Forward
            }
            dreamvm_error::YieldingMapSnapshotDirection::Reverse => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Reverse
            }
        };
        let role = match prepared.role() {
            dreamvm_error::YieldingMapSnapshotRole::Association => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Association
            }
            dreamvm_error::YieldingMapSnapshotRole::Key => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Key
            }
            dreamvm_error::YieldingMapSnapshotRole::Value => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Value
            }
        };
        let atom_table = self.resident.context.state.arc_atom_table();
        let mut retained_zero_roots = None;
        let step = self
            .resident
            .with_running_root_inventory(
                self.task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    self.heap_scope.install_persistent_map_snapshot_step(
                        term_lease,
                        map,
                        accumulator,
                        prepared.checkpoint(),
                        direction,
                        role,
                        |atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok(roots)
                        },
                    )
                },
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let retained_zero_roots =
            retained_zero_roots.ok_or(dreamvm_error::YieldingResumeFailure::RootInventory)?;
        match step {
            dreamvm_gc::ProcessRegionPersistentMapSnapshotStep::End => {
                drop(retained_zero_roots);
                Ok(dreamvm_error::YieldingMapSnapshotStep::End)
            }
            dreamvm_gc::ProcessRegionPersistentMapSnapshotStep::Advanced {
                commit,
                next_checkpoint,
                has_more,
            } => {
                let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                self.task
                    .interp
                    .resident_yielding_map_snapshot_result_partition(prepared, next_checkpoint)
                    .publish(built);
                drop(retained_zero_roots);
                Ok(dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more })
            }
        }
    }

    fn install_term_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        target: dreamvm_error::YieldingBuildTarget,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(target)?;
        let built = self.build_plan(plan, local_roots)?;
        self.task
            .interp
            .resident_yielding_build_result_partition(target)
            .publish(built);
        Ok(())
    }

    fn install_return_root(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(dreamvm_error::YieldingBuildTarget::Return)?;
        self.task
            .interp
            .resident_yielding_root_category_ordinals(&[root])?;
        self.task
            .interp
            .publish_resident_yielding_return_root(target, root);
        Ok(())
    }

    fn install_badarg(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_badarg(),
        )
    }

    fn install_length_badarg(
        &mut self,
        original: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let original = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let nil = builder.nil()?;
            let args = builder.cons(original, nil)?;
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let module = builder.atom(erly_symbols::Atom::known("erlang"))?;
            let function = builder.atom(erly_symbols::Atom::known("length"))?;
            let key = builder.atom(erly_symbols::Atom::known("module"))?;
            let error_module = builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
            let error_info = builder.singleton_map(key, error_module)?;
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[original],
            dreamvm_error::ResidentExceptionInstallMetadata::bif_badarg_with_synthetic_frame(),
        )
    }
}

#[cfg(feature = "beam")]
enum PreparedBeamTerminal {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Legacy {
        prepared: PreparedResidentTerminal,
        retirement: ResidentRetirement,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    Selected(SelectedResidentTerminal),
}

/// One completed BEAM slot plus any selected terminal retained by its outer
/// withdrawn lease.
#[cfg(feature = "beam")]
pub(crate) struct DrivenBeam<R> {
    pub(crate) value: R,
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) prepared_terminal: Option<PreparedSelectedResidentTerminal>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) owner_exit_retry_delay_ms: Option<u64>,
}

/// Ownership point for DREAM process identity and lifecycle semantics.
///
/// A native-only build drives it directly and therefore does not link the
/// interpreter, loader, code server, ETS, ports, distribution, or BIF
/// implementation crates.
pub struct ProcessKernel {
    pub(crate) state: ProcessState,
    pub(crate) residents: ResidentStore,
    /// Narrow VM identity and registered-name authority borrowed by each slot.
    pub(crate) services: ProcessServices,
    atom_table: Arc<AtomTable>,
    host_op_tx: std::sync::mpsc::Sender<HostOp>,
    host_op_rx: std::sync::mpsc::Receiver<HostOp>,
    host_op_router: Option<HostOpRouter>,
    bounded_tx: tokio::sync::mpsc::Sender<HostOp>,
    bounded_rx: tokio::sync::mpsc::Receiver<HostOp>,
    external_ingress_active: AtomicBool,
    #[cfg(feature = "beam")]
    quiescence_wake: Arc<AtomicBool>,
    pending_quiescence_acks: Vec<dreamvm_node_substrate::QuiescenceAck>,
    query_tx: std::sync::mpsc::Sender<SubstrateQuery>,
    query_rx: std::sync::mpsc::Receiver<SubstrateQuery>,
    #[cfg(feature = "beam")]
    query_router: Option<SubstrateQueryRouter>,
    spawn_child_tx: std::sync::mpsc::Sender<SpawnChildRequest>,
    #[cfg_attr(feature = "beam", allow(dead_code))]
    spawn_child_rx: std::sync::mpsc::Receiver<SpawnChildRequest>,
    host_attachments: HostAttachmentStore,
    /// The one scheduler-owned file-device bridge, never a resident owner.
    #[cfg(feature = "beam")]
    file_device_service: Option<Box<dyn FileDeviceServiceDriver>>,
    fibers: NativeFiberRegistry,
    /// Test-only proof that a non-collecting arena slot does not inspect opaque
    /// native-owner registries before the physical collection gate.
    #[cfg(test)]
    native_gc_owner_proof_checks: u64,
    eval_pending: EvalPending,
    live_node: LiveNodeIdentity,
    external_ingress_notify: Arc<tokio::sync::Notify>,
    reply_scope: ReplyScope,
    resource_owner_registry: Arc<ResourceOwnerRegistry>,
    /// VM-wide collection totals used by BEAM-visible system GC requests.
    ///
    /// Native-only kernels cannot receive `erts_internal` system tasks. In a
    /// BEAM scheduler this handle is replaced with the environment's shared
    /// accounting object before the kernel is driven.
    #[cfg(feature = "beam")]
    gc_accounting: Arc<dreamvm_gc::GcAccounting>,
}

#[cfg(feature = "beam")]
struct SubstrateQueryRouter {
    home: usize,
    senders: Vec<std::sync::mpsc::Sender<SubstrateQuery>>,
    notifies: Vec<Arc<tokio::sync::Notify>>,
}

// SAFETY: `ProcessKernel` is the native runtime's exclusive ownership
// boundary. `ResidentStore` owns every Process heap, every boxed BEAM Task and
// its interpreter Term roots, and the exact attachment keys which join parked
// Rust-host and fiber payloads in the sibling registries. Moving any owner
// independently would therefore be unsound. The runtime moves the complete
// kernel once, before `ResidentStore` claims its final home thread, then gives
// that thread the only mutable reference. It destroys the graph there or can
// recover the complete kernel only after joining the thread.
//
// This deliberately does not certify `Sync`. Shared ingress and query handles
// are independently synchronized and carry detached terms; raw terms remain
// under the kernel's single mutable owner. New fields must preserve that rule.
#[allow(unsafe_code)]
unsafe impl Send for ProcessKernel {}

#[allow(dead_code)]
fn assert_process_kernel_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<ProcessKernel>();
}

impl Drop for ProcessKernel {
    fn drop(&mut self) {
        let already_panicking = std::thread::panicking();
        // A scheduler runtime destroys the complete kernel on its final owner
        // thread. Close every remaining resident there so host and fiber
        // payloads retain their home-thread destruction contract, every
        // directory generation reaches Dead, and every +P seat is released.
        // Each close contains its own attachment and body destructors; this
        // outer boundary retains the first resumed panic while allowing the
        // sweep to settle later residents as well.
        let closed = self.shutdown_residents_contained();
        if !already_panicking && let Err(payload) = closed {
            std::panic::resume_unwind(payload);
        }
    }
}

impl ProcessKernel {
    /// Restore the exact membership saved by one unwind-abandoned lease.
    ///
    /// Shutdown is an owner-entry boundary just like the run loop. It must
    /// settle recovery before enumerating residents because ordinary leasing
    /// deliberately fails closed while a recovery marker is armed.
    pub(crate) fn settle_resident_recovery(&mut self) -> Result<(), ResidentSeatError> {
        self.residents.claim_current_thread()?;
        while self.residents.restore_one_recovery()? {}
        Ok(())
    }

    /// Halt every resident while containing each independent terminal panic.
    fn shutdown_residents_contained(&mut self) -> std::thread::Result<()> {
        // A unit-test fixture may move a completely drained Scheduler back to
        // its joiner after its claimed owner thread has finished. There is no
        // resident or exact attachment left to destroy in that state, so the
        // old owner need not be consulted. Any nonempty graph still enters the
        // ordinary home-checked shutdown path and fails closed on WrongHome.
        if self.residents.is_empty() && self.host_attachments.is_vacant() && self.fibers.is_empty()
        {
            return Ok(());
        }
        let mut first = None;
        let recovered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.settle_resident_recovery()
                .expect("shutdown restores the exact unwind-abandoned resident")
        }));
        retain_first_panic(recovered, &mut first);
        let pids =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.resident_pids())) {
                Ok(pids) => pids,
                Err(payload) => {
                    retain_first_panic(Err(payload), &mut first);
                    Vec::new()
                }
            };
        for pid in pids {
            let closed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match self
                    .select_resident_halt(&pid)
                    .expect("a shutdown resident retains exact terminal authority")
                {
                    ResidentTerminalStart::Ready(selected) => {
                        self.finish_selected_resident_terminal(selected);
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    ResidentTerminalStart::Prepared(prepared) => {
                        self.finish_prepared_selected_resident_terminal(prepared);
                    }
                    ResidentTerminalStart::Missing => {}
                    ResidentTerminalStart::Deferred => {
                        unreachable!("VM-halt selection never defers a host terminal")
                    }
                }
            }));
            retain_first_panic(closed, &mut first);
        }
        first.map_or(Ok(()), Err)
    }

    #[cfg(test)]
    pub(crate) fn test_shutdown_residents_contained(&mut self) -> std::thread::Result<()> {
        self.shutdown_residents_contained()
    }
    /// Admit one parentless BEAM child through the production boundary path.
    ///
    /// Integration tests use this narrow entry point to observe the interval
    /// between publication and task installation. It returns only the owned
    /// PID and does not expose either process-state or resident-store
    /// authority.
    #[cfg(feature = "beam")]
    pub(crate) fn test_admit_pending_beam(
        &mut self,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        self.residents
            .admit_boundary_beam_child(&mut self.state, opts, intent)
    }

    /// Resolve one immutable route observation for integration tests.
    ///
    /// The observation carries no directory mutation authority and may become
    /// stale immediately. That is precisely the contract exercised by routed
    /// delivery after an exact resident generation closes.
    #[cfg(feature = "beam")]
    pub(crate) fn test_resolve_resident_route(
        &self,
        pid: &DreamPid,
    ) -> Result<dreamvm_process::ResolvedPidRoute, dreamvm_process::PidMigrationError> {
        self.state.pid_directory_handle().resolve_route(pid)
    }

    /// Copy the directory generation of one currently published resident.
    ///
    /// This is scalar test instrumentation. It exposes neither the directory
    /// handle nor mutation authority and remains meaningful when sibling
    /// routing is not installed for a single-scheduler fixture.
    #[cfg(feature = "beam")]
    pub(crate) fn test_resident_generation(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::DirectoryGeneration> {
        self.state.pid_directory_handle().directory_generation(pid)
    }

    /// Issue one native-child request from an exact resident lease for a test.
    ///
    /// This is the test counterpart of the in-slot `ResidentOps` call. It
    /// validates and withdraws the caller before consulting the installed
    /// spawner, binds `CurrentResident` only to that body, and restores the
    /// lease's original parked or queued membership before returning. A
    /// foreign, retired, or otherwise stale caller therefore cannot mint
    /// native-spawn origin authority.
    #[cfg(feature = "beam")]
    pub(crate) fn test_request_native_spawn(
        &mut self,
        caller: &DreamPid,
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<erly_symbols::Atom>,
    ) -> Result<dreamvm_bif_traits::NativeSpawnFuture, dreamvm_bif_traits::NativeSpawnError> {
        use dreamvm_bif_traits::NativeSpawnError;

        let current_key = LocalPidKey::validated(self.state.identity_domain(), caller)
            .ok_or(NativeSpawnError::SchedulerGone)?;
        self.residents
            .claim_current_thread()
            .map_err(|_| NativeSpawnError::SchedulerGone)?;
        let Some(mut lease) = self
            .residents
            .lease_pid(caller)
            .map_err(|_| NativeSpawnError::SchedulerGone)?
        else {
            return Err(NativeSpawnError::SchedulerGone);
        };
        let result = lease.with_exact_resident(|resident| {
            debug_assert_eq!(resident.process().pid, *caller);
            let mut context = ResidentCallbackContext {
                state: &mut self.state,
                residents: ResidentAccess::Current(resident),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
            };
            ResidentOps::with_callbacks(
                &mut context,
                &ResidentCallbackContext::CALLBACKS,
                Some(CurrentResident::new(caller, &current_key)),
                |residents| residents.request_native_spawn(ty, init_args, name),
            )
        });
        lease
            .restore_origin()
            .map_err(|_| NativeSpawnError::SchedulerGone)?;
        result
    }

    /// Dequeue and drive one exact production BEAM resident lease.
    ///
    /// The Store owns both task selection and queue membership. The fresh
    /// callback scope joins its withdrawn task with the same current process,
    /// resident peers, and ProcessState. The caller returns only an owned
    /// disposition, after which this method consumes the lease exactly once.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_next_beam<R>(
        &mut self,
        run: impl for<'scope> FnOnce(ActiveBeamKernelScope<'scope>) -> R,
    ) -> Result<Option<DrivenBeam<R>>, ResidentSeatError> {
        let Self {
            state,
            residents,
            services,
            atom_table: _,
            host_op_tx: _,
            host_op_rx: _,
            host_op_router: _,
            bounded_tx: _,
            bounded_rx: _,
            external_ingress_active: _,
            #[cfg(feature = "beam")]
                quiescence_wake: _,
            pending_quiescence_acks: _,
            query_tx: _,
            query_rx: _,
            #[cfg(feature = "beam")]
                query_router: _,
            spawn_child_tx: _,
            spawn_child_rx: _,
            host_attachments,
            #[cfg(feature = "beam")]
                file_device_service: _,
            fibers,
            #[cfg(test)]
                native_gc_owner_proof_checks: _,
            eval_pending: _,
            live_node: _,
            external_ingress_notify: _,
            reply_scope: _,
            resource_owner_registry,
            #[cfg(feature = "beam")]
                gc_accounting: _,
        } = self;
        residents.claim_current_thread()?;
        let Some(mut lease) = residents.dequeue()? else {
            return Ok(None);
        };
        let mut terminal = None;
        let driven = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lease.with_active_beam(|scope| {
                #[cfg(feature = "term-heap-kernel-migration")]
                let (task, heap_scope, store_roots, resident) = scope.into_parts();
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let (task, store_roots, resident) = scope.into_parts();
                let context = ResidentCallbackContext {
                    state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };
                run(ActiveBeamKernelScope {
                    task,
                    #[cfg(feature = "term-heap-kernel-migration")]
                    heap_scope,
                    resident: ActiveBeamKernelResidentScope {
                        context,
                        store_roots,
                        services,
                        hosts: host_attachments,
                        fibers,
                        resource_owners: resource_owner_registry,
                        terminal: &mut terminal,
                    },
                })
            })
        }));
        let value = match driven {
            Ok(Ok(value)) => value,
            Ok(Err(kind)) => {
                panic!(
                    "only active BEAM residents may enter Store run lanes: {:?} is {kind:?}",
                    lease.process().pid
                )
            }
            Err(first_panic) => {
                match terminal {
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    Some(PreparedBeamTerminal::Legacy {
                        prepared,
                        retirement,
                    }) => {
                        let _later_panic = finish_prepared_resident_terminal(
                            lease,
                            prepared,
                            host_attachments,
                            fibers,
                            retirement,
                        );
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    Some(PreparedBeamTerminal::Selected(selected)) => {
                        park_selected_owner_exit_on_lease(lease, selected, false, 0, 0);
                    }
                    None => drop(lease),
                }
                std::panic::resume_unwind(first_panic);
            }
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let Some(PreparedBeamTerminal::Legacy {
            prepared,
            retirement,
        }) = terminal
        {
            if let Err(payload) = finish_prepared_resident_terminal(
                lease,
                prepared,
                host_attachments,
                fibers,
                retirement,
            ) {
                std::panic::resume_unwind(payload);
            }
            return Ok(Some(DrivenBeam { value }));
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(PreparedBeamTerminal::Selected(mut selected)) = terminal {
            let pid = selected.pid().clone();
            let retry = selected
                .retry
                .take()
                .expect("an active selected exit retains its reserved retry index");
            let mut claim = PendingSelectedOwnerExitClaim {
                lease: Some(lease),
                pending: None,
                reason: None,
                work: Some(ClaimedSelectedOwnerExitWork::Prepare {
                    selected: Some(selected),
                    containment: false,
                    attempt: 0,
                    retry_not_before_ms: 0,
                }),
                retry: Some(retry),
                post_close: None,
                post_prepared: None,
            };
            let mut advance = advance_claimed_selected_owner_exit(
                state,
                host_attachments,
                fibers,
                &mut claim,
                false,
            );
            if matches!(
                advance,
                ClaimedSelectedOwnerExitAdvance::Rejected(
                    SelectedOwnerExitPrepareDisposition::Capacity
                        | SelectedOwnerExitPrepareDisposition::Invariant
                )
            ) {
                let Some(ClaimedSelectedOwnerExitWork::Prepare {
                    selected,
                    containment,
                    ..
                }) = claim.work.as_mut()
                else {
                    unreachable!("active containment retains its selected source")
                };
                selected
                    .as_mut()
                    .expect("active containment retains its selected terminal")
                    .replace_reason(ExitReason::SystemLimit);
                *containment = true;
                advance = advance_claimed_selected_owner_exit(
                    state,
                    host_attachments,
                    fibers,
                    &mut claim,
                    true,
                );
            }
            return match advance {
                ClaimedSelectedOwnerExitAdvance::Prepared
                | ClaimedSelectedOwnerExitAdvance::Contained => Ok(Some(DrivenBeam {
                    value,
                    prepared_terminal: Some(claim.commit_prepared()),
                    owner_exit_retry_delay_ms: None,
                })),
                ClaimedSelectedOwnerExitAdvance::Deferred => {
                    claim.commit_deferred();
                    Ok(Some(DrivenBeam {
                        value,
                        prepared_terminal: None,
                        owner_exit_retry_delay_ms: None,
                    }))
                }
                ClaimedSelectedOwnerExitAdvance::Rejected(_) => {
                    let attempt = 1;
                    let delay = selected_owner_exit_retry_delay_ms(attempt);
                    claim.repark_selected(attempt, dreamvm_timer::now_ms().saturating_add(delay));
                    drop(claim);
                    residents.queue_wakeup(pid);
                    Ok(Some(DrivenBeam {
                        value,
                        prepared_terminal: None,
                        owner_exit_retry_delay_ms: Some(delay),
                    }))
                }
            };
        }
        match lease.process().status {
            ProcessStatus::Runnable | ProcessStatus::Running => {
                assert!(
                    lease.finish_queued(false),
                    "only an active BEAM resident reaches the interpreter disposition"
                );
            }
            ProcessStatus::Waiting
            | ProcessStatus::TrapWaiting
            | ProcessStatus::Hibernated
            | ProcessStatus::Suspended
            | ProcessStatus::Exiting(_) => lease.finish_parked(),
            ProcessStatus::Created => {
                panic!("a private Created resident cannot enter a production run lane")
            }
            ProcessStatus::Exited => {
                panic!("an Exited BEAM resident must carry its prepared terminal")
            }
        }
        Ok(Some(DrivenBeam {
            value,
            #[cfg(feature = "term-heap-kernel-migration")]
            prepared_terminal: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            owner_exit_retry_delay_ms: None,
        }))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn resume_beam_after_autoload(
        &mut self,
        pid: &DreamPid,
        failed: Option<dreamvm_term::AtomIndex>,
    ) -> Result<bool, ResidentSeatError> {
        self.residents.claim_current_thread()?;
        let Some(mut lease) = self.residents.lease_pid(pid)? else {
            return Ok(false);
        };
        let updated = lease
            .with_active_beam(|scope| {
                let (task, _store_roots, mut resident) = scope.into_parts();
                task.interp.failed_autoload = failed;
                resident.process_mut().status = ProcessStatus::Runnable;
            })
            .is_ok();
        if updated {
            lease.finish_queued(false);
        } else {
            lease.finish_parked();
        }
        Ok(updated)
    }

    /// Reserve one private parentless process for active publication.
    ///
    /// RESIDENT-AWARE, and the differing arity is the tell: the state method of
    /// the same name reserves the `+P` seat and builds the process, and nothing
    /// more. Three obligations belong to whichever owner will seat the
    /// resident, and only that owner can discharge them.
    ///
    /// A standalone `ProcessTable` discharges them by growing the resident map and the
    /// pending-work-limited set BEFORE `+P` admission, so a retained seat
    /// cannot be stranded by a later allocation failure; by deriving the
    /// physical resident home from its own routing rather than from the
    /// caller; and by binding the reservation to its unforgeable seat
    /// authority, so a sibling table cannot seat it.
    ///
    /// A store-backed owner owes the same three and answers each differently:
    /// its slot and limited-set capacity is retained by the seat preparation
    /// AFTER admission rather than before, which is equivalent only because the
    /// admission lives in a move-only reservation whose drop releases it; its
    /// home is the store's own; and `ReservedProcess::into_runtime_admission`
    /// refuses a reservation that still carries a table seat, which is the
    /// store's counterpart of the seat authority.
    pub(crate) fn reserve_direct_process(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<dreamvm_process::ReservedProcess, dreamvm_process::SpawnLimitError> {
        self.state
            .reserve_direct_process(opts, self.residents.home())
    }

    /// Reserve one private child process for `PendingSpawn` publication.
    ///
    /// RESIDENT-AWARE for the same three reasons as
    /// [`Self::reserve_direct_process`]; only the publication phase differs.
    /// The child transaction publishes the candidate as `PendingSpawn` once its
    /// execution payload is prepared, then activates the same directory
    /// generation once its scheduler attachment is seated.
    pub(crate) fn reserve_child_process(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<dreamvm_process::ReservedProcess, dreamvm_process::SpawnLimitError> {
        self.state
            .reserve_child_process(opts, self.residents.home())
    }

    /// Register one admitted child's name while retaining the collision owner.
    ///
    /// RESIDENT-AWARE, and again the arity is the tell. The registry itself is
    /// resident-independent state, but the liveness question is resident work:
    /// a process that is already `Exiting`, or that holds a queued fatal exit,
    /// is still in the live set, and OTP answers `notalive` for exactly those
    /// (`erts_register_name` sets `c_p->fvalue = am_notalive`). So this owner
    /// asks its residents first and hands the observation to the state half,
    /// rather than letting the registry re-derive a weaker answer from the live
    /// set alone.
    ///
    /// The observation is taken before the registry write lock, as the startup
    /// terminal has always taken it. The lock-ordered variant is
    /// `register_name`, whose serialization against exit cleanup is documented
    /// at its own definition.
    pub(crate) fn register_child_name(
        &mut self,
        name: AtomIndex,
        pid: DreamPid,
    ) -> Result<(), dreamvm_process::NameRegistrationFailure> {
        let observed_alive = self.with_resident_ops(|residents| residents.is_alive_observed(&pid));
        self.state_mut()
            .register_child_name(name, pid, observed_alive)
    }

    /// Publish one completely prepared native resident with its fixed home.
    ///
    /// The optional directory is present only in a BEAM scheduler set. Its
    /// fallible reservation happens while the process remains private. The
    /// consuming tail publishes the fixed-home record before the resident, so
    /// a PID cannot escape without coherent control routing.
    pub(crate) fn publish_reserved_native_process<F>(
        &mut self,
        reserved: dreamvm_process::ReservedProcess,
        execution: ResidentExecution,
        prepared_attachment: PreparedResidentAttachment,
        placement_directory: Option<&MigrationOverride>,
        before_publish: F,
    ) -> Result<(DreamPid, bool), NativePlacementCapacity>
    where
        F: FnOnce(),
    {
        assert!(
            prepared_attachment.matches_execution(&execution),
            "one native resident publication joins its exact prepared attachment"
        );
        let pid = reserved.pid().clone();
        let placement = if let (Some(directory), Some(home)) =
            (placement_directory, self.state().cross_sched_home())
            && self.state().resolve_home(&pid) != Some(home)
        {
            Some(
                directory
                    .prepare_fresh_set(&pid, home)
                    .map_err(|error| match error {
                        MigrationOverrideReservationError::Capacity => NativePlacementCapacity,
                        MigrationOverrideReservationError::ForeignPid => {
                            panic!("a reserved native pid must belong to the placement VM domain")
                        }
                        MigrationOverrideReservationError::AlreadyPresent => {
                            panic!("a reserved native pid cannot retain stale placement metadata")
                        }
                    })?,
            )
        } else {
            None
        };

        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .expect("a store admission rejects a table-bound reservation");
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            ..
        } = self;
        let seat = residents
            .prepare_runtime_seat(
                candidate,
                &publication,
                execution,
                InitialMembership::Parked,
            )
            .map_err(|_| NativePlacementCapacity)?;
        let attachment = prepared_attachment.install(host_attachments, fibers);
        let resident = seat.install();
        before_publish();
        let placement_published = placement.is_some();
        if let Some(placement) = placement {
            placement.publish();
        }
        assert!(
            publication.try_publish(),
            "a private native PID publishes once"
        );
        let _ = resident.commit();
        attachment.commit();
        Ok((pid, placement_published))
    }

    /// Split state and Store from lifetime-bound native-owner absence evidence.
    ///
    /// The exhaustive kernel projection is a compile-time tripwire: adding a
    /// new execution-owner registry requires deciding whether it blocks GC
    /// before either taskless or interpreter-task authority can be minted.
    #[cfg(feature = "beam")]
    fn split_resident_gc_owner(
        &mut self,
        pid: &DreamPid,
    ) -> Result<
        (
            &mut ProcessState,
            &mut ResidentStore,
            NativeOwnerAbsence<'_>,
        ),
        TasklessGcBlock,
    > {
        let Self {
            state,
            residents,
            services: _services,
            atom_table: _atom_table,
            host_op_tx: _host_op_tx,
            host_op_rx: _host_op_rx,
            host_op_router: _host_op_router,
            bounded_tx: _bounded_tx,
            bounded_rx: _bounded_rx,
            external_ingress_active: _external_ingress_active,
            quiescence_wake: _quiescence_wake,
            pending_quiescence_acks: _pending_quiescence_acks,
            query_tx: _query_tx,
            query_rx: _query_rx,
            query_router: _query_router,
            spawn_child_tx: _spawn_child_tx,
            spawn_child_rx: _spawn_child_rx,
            host_attachments,
            file_device_service: _file_device_service,
            fibers,
            #[cfg(test)]
            native_gc_owner_proof_checks,
            eval_pending: _eval_pending,
            live_node: _live_node,
            external_ingress_notify: _external_ingress_notify,
            reply_scope: _reply_scope,
            resource_owner_registry: _resource_owner_registry,
            gc_accounting: _gc_accounting,
        } = self;
        #[cfg(test)]
        {
            *native_gc_owner_proof_checks = native_gc_owner_proof_checks.saturating_add(1);
        }
        let _: fn(&mut NativeFiberRegistry) = NativeFiberRegistry::assert_gc_field_contract;
        if fibers.contains(pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if host_attachments.contains(pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        Ok((
            state,
            residents,
            NativeOwnerAbsence {
                host_attachments,
                fibers,
            },
        ))
    }

    /// Consume the selected stable producer under one exact resident owner.
    ///
    /// BEAM and taskless destinations admit the complete root inventory before
    /// installing rooted messages or signal recipes. Native holders consume
    /// rootless identity entries and leave a rooted FIFO front parked until a
    /// heap-owning holder transition nominates it again.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn drain_selected_resident_staging(
        &mut self,
        target: &DreamPid,
    ) -> ResidentStagedDrainOutcome {
        let Some(kind) = self.resident_execution_kind(target) else {
            return ResidentStagedDrainOutcome::Missing;
        };
        if kind == ResidentExecutionKind::PendingSpawn {
            return ResidentStagedDrainOutcome::PendingSpawn;
        }

        let transaction = match kind {
            ResidentExecutionKind::Beam | ResidentExecutionKind::Taskless => {
                let atom_table = Arc::clone(&self.atom_table);
                let Ok((state, residents, absence)) = self.split_resident_gc_owner(target) else {
                    return ResidentStagedDrainOutcome::Parked;
                };
                let Some(mut lease) = residents
                    .lease_pid(target)
                    .expect("a classified staged destination retains Store authority")
                else {
                    return ResidentStagedDrainOutcome::Missing;
                };
                let term_lease = state.term_domain_lease();
                let transaction = match kind {
                    ResidentExecutionKind::Beam => lease
                        .with_active_beam(|scope| {
                            let (task, mut heap_scope, mut store_roots, mut resident) =
                                scope.into_parts();
                            let producer = resident.process().inbox.producer();
                            let mut drain = producer.begin_guarded_resident_drain();
                            let mut retirement_incident = false;
                            loop {
                                let Some(front) = drain.claim_front() else {
                                    break ResidentStagedDrainTransaction::Drained {
                                        retirement_incident,
                                    };
                                };
                                let mut transaction = match resident
                                    .process_mut()
                                    .prepare_running_resident_inbox(heap_scope.nil(), front)
                                {
                                    dreamvm_process::ResidentStagedFrontPreparation::Prepared(
                                        transaction,
                                    ) => transaction,
                                    dreamvm_process::ResidentStagedFrontPreparation::Fatal(
                                        front,
                                    ) => {
                                        let retired = front.seal_admission_and_retire();
                                        drop(drain);
                                        break ResidentStagedDrainTransaction::Fatal(
                                            contain_failed_resident_staged_front(retired),
                                        );
                                    }
                                };
                                let publication = transaction.take_publication();
                                let x_extent = task.interp.x_regs.len();
                                let y_extent = task.interp.y_stack.len();
                                let plan = RootCountPlan::running(
                                    resident.process(),
                                    &task.interp,
                                    x_extent,
                                    y_extent,
                                );
                                let authorities = BeamResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store: store_roots.reborrow(),
                                };
                                let mut task_roots = task.split_gc_roots();
                                let scope = RootScope::split_running(
                                    resident.process_mut(),
                                    &mut task_roots,
                                    TaskNativeOwnerAuthority {
                                        absence: absence.reborrow(),
                                    },
                                    x_extent,
                                    y_extent,
                                    authorities,
                                );
                                let inventory = RunningRootInventory::new(scope, plan);
                                match install_and_publish_running_resident_inbox(
                                    publication,
                                    &mut heap_scope,
                                    term_lease,
                                    &atom_table,
                                    inventory,
                                ) {
                                    Ok(installed) => {
                                        retirement_incident |=
                                            installed.publish(resident.process_mut());
                                        transaction.commit();
                                    }
                                    Err(failure) => {
                                        match recover_running_resident_inbox_front(failure) {
                                            Ok(entry) => {
                                                transaction.restore_retry(entry);
                                                drop(transaction);
                                                break ResidentStagedDrainTransaction::Parked;
                                            }
                                            Err(()) => {
                                                let retired = transaction
                                                    .seal_admission_after_source_transit();
                                                drop(drain);
                                                break ResidentStagedDrainTransaction::Fatal(
                                                    contain_failed_resident_staged_front(retired),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        })
                        .expect("the classified BEAM resident keeps its execution"),
                    ResidentExecutionKind::Taskless => lease
                        .with_taskless_gc_scope(|process, mut heap_scope, mut store_roots| {
                            let producer = process.inbox.producer();
                            let mut drain = producer.begin_guarded_resident_drain();
                            let mut retirement_incident = false;
                            loop {
                                let Some(front) = drain.claim_front() else {
                                    break ResidentStagedDrainTransaction::Drained {
                                        retirement_incident,
                                    };
                                };
                                let mut transaction = match process
                                    .prepare_running_resident_inbox(heap_scope.nil(), front)
                                {
                                    dreamvm_process::ResidentStagedFrontPreparation::Prepared(
                                        transaction,
                                    ) => transaction,
                                    dreamvm_process::ResidentStagedFrontPreparation::Fatal(
                                        front,
                                    ) => {
                                        let retired = front.seal_admission_and_retire();
                                        drop(drain);
                                        break ResidentStagedDrainTransaction::Fatal(
                                            contain_failed_resident_staged_front(retired),
                                        );
                                    }
                                };
                                let publication = transaction.take_publication();
                                let plan = RootCountPlan::taskless(process);
                                let authorities = TasklessResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store: store_roots.reborrow(),
                                };
                                let scope = RootScope::split_taskless(
                                    process,
                                    authorities,
                                    TasklessNativeOwnerAuthority {
                                        absence: absence.reborrow(),
                                    },
                                );
                                let inventory = RunningRootInventory::new(scope, plan);
                                match install_and_publish_running_resident_inbox(
                                    publication,
                                    &mut heap_scope,
                                    term_lease,
                                    &atom_table,
                                    inventory,
                                ) {
                                    Ok(installed) => {
                                        retirement_incident |= installed.publish(process);
                                        transaction.commit();
                                    }
                                    Err(failure) => {
                                        match recover_running_resident_inbox_front(failure) {
                                            Ok(entry) => {
                                                transaction.restore_retry(entry);
                                                drop(transaction);
                                                break ResidentStagedDrainTransaction::Parked;
                                            }
                                            Err(()) => {
                                                let retired = transaction
                                                    .seal_admission_after_source_transit();
                                                drop(drain);
                                                break ResidentStagedDrainTransaction::Fatal(
                                                    contain_failed_resident_staged_front(retired),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        })
                        .expect("the classified taskless resident keeps its execution"),
                    ResidentExecutionKind::Fiber
                    | ResidentExecutionKind::RustHost
                    | ResidentExecutionKind::PendingSpawn => unreachable!(),
                };
                lease
                    .restore_origin()
                    .expect("a guarded staging drain restores exact resident membership");
                transaction
            }
            ResidentExecutionKind::Fiber | ResidentExecutionKind::RustHost => {
                self.residents
                    .claim_current_thread()
                    .expect("the staging consumer runs on its resident owner");
                let Some(mut lease) = self
                    .residents
                    .lease_pid(target)
                    .expect("a classified native destination retains Store authority")
                else {
                    return ResidentStagedDrainOutcome::Missing;
                };
                let transaction = lease.with_exact_resident(|mut resident, _heap_scope| {
                    let producer = resident.process().inbox.producer();
                    let mut drain = producer.begin_guarded_resident_drain();
                    loop {
                        let Some(front) = drain.claim_front() else {
                            break ResidentStagedDrainTransaction::Drained {
                                retirement_incident: false,
                            };
                        };
                        let publication = match resident
                            .process_mut()
                            .prepare_running_rootless_resident_inbox(front)
                        {
                            dreamvm_process::ResidentRootlessStagedFrontPreparation::Prepared(
                                publication,
                            ) => publication,
                            dreamvm_process::ResidentRootlessStagedFrontPreparation::Rooted(
                                front,
                            ) => {
                                drop(front);
                                break ResidentStagedDrainTransaction::Parked;
                            }
                            dreamvm_process::ResidentRootlessStagedFrontPreparation::Fatal(
                                front,
                            ) => {
                                let retired = front.seal_admission_and_retire();
                                drop(drain);
                                break ResidentStagedDrainTransaction::Fatal(
                                    contain_failed_resident_staged_front(retired),
                                );
                            }
                        };
                        match resident
                            .process_mut()
                            .publish_running_rootless_resident_inbox(publication)
                        {
                            Ok(_) => {}
                            Err(publication) => {
                                let retired = publication.seal_admission_and_retire();
                                drop(drain);
                                break ResidentStagedDrainTransaction::Fatal(
                                    contain_failed_resident_staged_front(retired),
                                );
                            }
                        }
                    }
                });
                lease
                    .restore_origin()
                    .expect("a native staged drain restores exact resident membership");
                transaction
            }
            ResidentExecutionKind::PendingSpawn => unreachable!(),
        };

        match transaction {
            ResidentStagedDrainTransaction::Drained {
                retirement_incident,
            } => ResidentStagedDrainOutcome::Drained {
                retirement_incident,
            },
            ResidentStagedDrainTransaction::Parked => ResidentStagedDrainOutcome::Parked,
            ResidentStagedDrainTransaction::Fatal(containment) => {
                self.exit_process(target, containment.reason);
                ResidentStagedDrainOutcome::Retired
            }
        }
    }

    /// Publish one selected heap-independent value into an exact local mailbox.
    ///
    /// Capacity and FIFO position are reserved while the destination resident
    /// is withdrawn. The complete destination root inventory then participates
    /// in one import transaction, after which publication is infallible. An
    /// import failure cancels the still-current reservation before restoring
    /// the resident's exact prior membership.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn publish_selected_message_envelope(
        &mut self,
        target: &DreamPid,
        message: OwnedMessageEnvelope,
        wake_target: bool,
    ) -> Result<Option<ResidentMailboxPublicationOutcome>, ResidentMailboxPublicationFailure> {
        let (payload, staged_token, priority) = message.into_parts();
        let payload = match payload {
            OwnedMessagePayload::Owned(message) => SelectedMailboxPayload::Owned(message),
            OwnedMessagePayload::Recipe(recipe) => SelectedMailboxPayload::Build(
                recipe
                    .as_ref()
                    .clone()
                    .prepare_plan()
                    .map_err(|_| ResidentMailboxPublicationFailure::ImportPreparation)?,
            ),
        };
        let token = match staged_token {
            StagedToken::Preserve => dreamvm_process::InboxMessageTokenPurpose::Preserve,
            StagedToken::Reset => dreamvm_process::InboxMessageTokenPurpose::Reset,
            StagedToken::Install(_) => {
                return Err(ResidentMailboxPublicationFailure::UnsupportedToken);
            }
        };
        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = self
            .split_resident_gc_owner(target)
            .map_err(ResidentMailboxPublicationFailure::NativeOwner)?;
        let Some(mut lease) = residents
            .lease_pid(target)
            .map_err(ResidentMailboxPublicationFailure::Resident)?
        else {
            return Ok(None);
        };
        let kind = lease.execution_kind();
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();

        let transaction = match kind {
            ResidentExecutionKind::Beam => {
                let native_owner = TaskNativeOwnerAuthority { absence };
                lease
                    .with_active_beam(|scope| {
                        let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                        let mut output = Vec::new();
                        output
                            .try_reserve_exact(1)
                            .map_err(|_| ResidentMailboxPublicationFailure::OutputAllocation)?;
                        output.push(heap_scope.non_value());
                        let mut output = output.into_boxed_slice();
                        let reservation = resident
                            .process_mut()
                            .inbox
                            .reserve_message_insertion(token, priority, output.len())
                            .map_err(|_| ResidentMailboxPublicationFailure::Reservation)?;

                        let target = resident.process().pid.clone();
                        let x_extent = task.interp.x_regs.len();
                        let y_extent = task.interp.y_stack.len();
                        let plan = RootCountPlan::running(
                            resident.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                        );
                        let authorities = BeamResidentRootAuthorities {
                            state: state_roots,
                            store,
                        };
                        let mut task_roots = task.split_gc_roots();
                        let scope = RootScope::split_running(
                            resident.process_mut(),
                            &mut task_roots,
                            native_owner,
                            x_extent,
                            y_extent,
                            authorities,
                        );
                        let inventory = RunningRootInventory::new(scope, plan);
                        let installed = match payload {
                            SelectedMailboxPayload::Owned(message) => {
                                install_selected_owned_mailbox_message(
                                    &mut heap_scope,
                                    term_lease,
                                    inventory,
                                    &atom_table,
                                    message,
                                    &mut output,
                                )
                            }
                            SelectedMailboxPayload::Build(plan) => {
                                install_selected_built_mailbox_message(
                                    &mut heap_scope,
                                    term_lease,
                                    inventory,
                                    &atom_table,
                                    plan,
                                    &mut output,
                                )
                            }
                        };
                        let retirement_incident = match installed {
                            Ok(retirement_incident) => retirement_incident,
                            Err(error) => {
                                resident
                                    .process_mut()
                                    .inbox
                                    .cancel_message_insertion(reservation)
                                    .expect("an exclusive destination retains its reservation");
                                return Err(error);
                            }
                        };
                        resident.process_mut().inbox.publish_reserved_messages(
                            reservation,
                            output,
                            None,
                        );
                        let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                            kind,
                            resident.process_mut(),
                            wake_target,
                        );
                        Ok((
                            ResidentMailboxPublicationOutcome {
                                target,
                                retirement_incident,
                            },
                            wake,
                            disposition,
                        ))
                    })
                    .map_err(ResidentMailboxPublicationFailure::UnsupportedExecution)?
            }
            ResidentExecutionKind::Taskless => {
                let native_owner = TasklessNativeOwnerAuthority { absence };
                lease
                    .with_taskless_gc_scope(|process, mut heap_scope, store| {
                        let mut output = Vec::new();
                        output
                            .try_reserve_exact(1)
                            .map_err(|_| ResidentMailboxPublicationFailure::OutputAllocation)?;
                        output.push(heap_scope.non_value());
                        let mut output = output.into_boxed_slice();
                        let reservation = process
                            .inbox
                            .reserve_message_insertion(token, priority, output.len())
                            .map_err(|_| ResidentMailboxPublicationFailure::Reservation)?;

                        let target = process.pid.clone();
                        let plan = RootCountPlan::taskless(process);
                        let authorities = TasklessResidentRootAuthorities {
                            state: state_roots,
                            store,
                        };
                        let scope = RootScope::split_taskless(process, authorities, native_owner);
                        let inventory = RunningRootInventory::new(scope, plan);
                        let installed = match payload {
                            SelectedMailboxPayload::Owned(message) => {
                                install_selected_owned_mailbox_message(
                                    &mut heap_scope,
                                    term_lease,
                                    inventory,
                                    &atom_table,
                                    message,
                                    &mut output,
                                )
                            }
                            SelectedMailboxPayload::Build(plan) => {
                                install_selected_built_mailbox_message(
                                    &mut heap_scope,
                                    term_lease,
                                    inventory,
                                    &atom_table,
                                    plan,
                                    &mut output,
                                )
                            }
                        };
                        let retirement_incident = match installed {
                            Ok(retirement_incident) => retirement_incident,
                            Err(error) => {
                                process
                                    .inbox
                                    .cancel_message_insertion(reservation)
                                    .expect("an exclusive destination retains its reservation");
                                return Err(error);
                            }
                        };
                        process
                            .inbox
                            .publish_reserved_messages(reservation, output, None);
                        let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                            kind,
                            process,
                            wake_target,
                        );
                        Ok((
                            ResidentMailboxPublicationOutcome {
                                target,
                                retirement_incident,
                            },
                            wake,
                            disposition,
                        ))
                    })
                    .map_err(|block| match block {
                        crate::resident_store::ResidentRootAuthorityBlock::Execution(kind) => {
                            ResidentMailboxPublicationFailure::UnsupportedExecution(kind)
                        }
                    })?
            }
            ResidentExecutionKind::Fiber
            | ResidentExecutionKind::RustHost
            | ResidentExecutionKind::PendingSpawn => Err(
                ResidentMailboxPublicationFailure::UnsupportedExecution(kind),
            ),
        };

        let disposition = transaction
            .as_ref()
            .map_or(PeerDisposition::Restore, |(_, _, disposition)| *disposition);
        match disposition {
            PeerDisposition::Restore => lease
                .restore_origin()
                .map_err(ResidentMailboxPublicationFailure::Resident)?,
            PeerDisposition::Parked => lease.finish_parked(),
            PeerDisposition::Queued { front } => {
                let _queued = lease.finish_queued(front);
            }
        }
        let (outcome, wake, _) = transaction?;
        if wake == ResidentDeliveryWake::Owner {
            residents.queue_wakeup(outcome.target.clone());
        }
        Ok(Some(outcome))
    }

    /// Import one owned trap result into its exact parked BEAM resident.
    ///
    /// The resident stays withdrawn while the owned source, complete running
    /// root inventory, destination atom authority, and unpublished X0 result
    /// participate in one fused process-region transaction. Every rejection
    /// precedes publication and the lease restores its original membership.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn install_parked_trap_owned_return(
        &mut self,
        pid: &DreamPid,
        owned: OwnedTerm,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let root = roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let value = builder.existing(root)?;
            builder.select_result(value)
        })
        .map_err(|_| {
            dreamvm_error::ResumeFailure::new(dreamvm_error::ResumeFailureKind::Build, false)
        })?;
        self.install_parked_trap_owned_return_build(pid, owned, plan)
    }

    /// Import one owned trap role and its prepared destination envelope.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn install_parked_trap_owned_return_build(
        &mut self,
        pid: &DreamPid,
        owned: OwnedTerm,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;

        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, absence) = self
            .split_resident_gc_owner(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
        else {
            return Err(ResumeFailure::new(
                ResumeFailureKind::DestinationUnavailable,
                false,
            ));
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let transaction = lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, store, mut resident) = scope.into_parts();
                if resident.process().status != ProcessStatus::TrapWaiting {
                    return Err(ResumeFailure::new(
                        ResumeFailureKind::DestinationUnavailable,
                        false,
                    ));
                }
                let x_extent = task.interp.x_regs.len();
                let y_extent = task.interp.y_stack.len();
                let root_plan =
                    RootCountPlan::running(resident.process(), &task.interp, x_extent, y_extent);
                let authorities = BeamResidentRootAuthorities {
                    state: state_roots,
                    store,
                };
                let mut task_roots = task.split_gc_roots();
                let scope = RootScope::split_running(
                    resident.process_mut(),
                    &mut task_roots,
                    native_owner,
                    x_extent,
                    y_extent,
                    authorities,
                );
                let inventory = RunningRootInventory::new(scope, root_plan);
                let mut retained_zero_roots = None;
                let prepared = heap_scope.prepare_same_vm_owned_term_term_build(
                    term_lease,
                    vec![owned],
                    plan,
                    |atom| atom_table.intern(atom.as_str()),
                    |admission| {
                        let inventory = inventory.admit(admission).map_err(|_| ())?;
                        let (roots, zero_roots) = inventory.into_process_region_install_parts();
                        retained_zero_roots = Some(zero_roots);
                        Ok::<_, ()>(roots)
                    },
                );
                let prepared = match prepared {
                    Ok(prepared) => prepared,
                    Err(PreparationFailure::Inventory(_)) => {
                        return Err(ResumeFailure::new(ResumeFailureKind::RootInventory, false));
                    }
                    Err(PreparationFailure::Build(_)) => {
                        return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
                    }
                    Err(
                        PreparationFailure::TermDomain(_)
                        | PreparationFailure::RootScratchAllocationFailure,
                    ) => {
                        return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
                    }
                };
                let retained_zero_roots = retained_zero_roots
                    .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::RootInventory, false))?;
                let commit = prepared
                    .install()
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?;
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                task.interp.trap_resume_result_partition().publish(built);
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::trap_resume",
                        "owned trap result committed after contained owner retirement panic"
                    );
                }
                Ok(())
            })
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let restored = lease.restore_origin();
        match transaction {
            Ok(()) => {
                restored.expect("a completed trap transaction restores its exact origin");
                Ok(())
            }
            Err(error) => {
                restored.expect("a rejected trap transaction restores its exact origin");
                Err(error)
            }
        }
    }

    /// Number of native-owner absence proofs requested from this kernel.
    ///
    /// The counter exists only in scheduler unit tests. Production builds have
    /// neither the field nor the recording statement.
    #[cfg(all(test, feature = "unsafe-arena"))]
    pub(crate) const fn native_gc_owner_proof_checks(&self) -> u64 {
        self.native_gc_owner_proof_checks
    }

    /// Retain a VM-owned pid only after proving it belongs to this kernel.
    fn local_pid_key(&self, pid: &DreamPid) -> Option<DreamPid> {
        pid.local_parts(self.state().identity_domain())?;
        Some(pid.clone())
    }

    /// Construct a native process kernel on the non-distributed local node.
    #[must_use]
    pub fn new() -> Self {
        Self::with_atom_table(AtomTable::default())
    }

    /// Construct a process kernel around an explicit atom table.
    #[must_use]
    pub fn with_atom_table(atom_table: AtomTable) -> Self {
        Self::with_atom_table_and_runtime_limits(
            atom_table,
            ProcessLimit::default(),
            PendingWorkLimits::new(),
        )
    }

    /// Construct a process kernel with exact initial VM-wide runtime limits.
    #[must_use]
    #[doc(hidden)]
    pub fn with_atom_table_and_runtime_limits(
        atom_table: AtomTable,
        process_limit: ProcessLimit,
        pending_work_limits: PendingWorkLimits,
    ) -> Self {
        let atom_table = Arc::new(atom_table);
        let state = ProcessState::new_with_runtime_limits(
            Arc::clone(&atom_table),
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::with_limits(pending_work_limits)),
            process_limit,
        );
        Self::from_state(atom_table, state, 0)
    }

    pub(crate) fn from_state(atom_table: Arc<AtomTable>, state: ProcessState, home: usize) -> Self {
        let services = state.process_services();
        let identity_domain = state.identity_domain().clone();
        let residents =
            ResidentStore::new(identity_domain.clone(), state.pid_directory_handle(), home);
        let live_node = LiveNodeIdentity::from_domain(identity_domain.clone());
        let reply_scope = ReplyScope::from_domain(identity_domain.clone());
        let (host_op_tx, host_op_rx) = std::sync::mpsc::channel();
        let (bounded_tx, bounded_rx) = tokio::sync::mpsc::channel(EXTERNAL_INGRESS_BOUND);
        let (query_tx, query_rx) = std::sync::mpsc::channel();
        let (spawn_child_tx, spawn_child_rx) = std::sync::mpsc::channel();
        Self {
            state,
            residents,
            services,
            atom_table,
            host_op_tx,
            host_op_rx,
            host_op_router: None,
            bounded_tx,
            bounded_rx,
            external_ingress_active: AtomicBool::new(false),
            #[cfg(feature = "beam")]
            quiescence_wake: Arc::new(AtomicBool::new(false)),
            pending_quiescence_acks: Vec::new(),
            query_tx,
            query_rx,
            #[cfg(feature = "beam")]
            query_router: None,
            spawn_child_tx,
            spawn_child_rx,
            host_attachments: HostAttachmentStore::new(identity_domain.clone()),
            #[cfg(feature = "beam")]
            file_device_service: None,
            fibers: NativeFiberRegistry::new(identity_domain.clone()),
            #[cfg(test)]
            native_gc_owner_proof_checks: 0,
            eval_pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
            live_node,
            external_ingress_notify: Arc::new(tokio::sync::Notify::new()),
            reply_scope,
            resource_owner_registry: Arc::new(ResourceOwnerRegistry::new(identity_domain)),
            #[cfg(feature = "beam")]
            gc_accounting: Arc::new(dreamvm_gc::GcAccounting::new()),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn admit_runtime_helper(&mut self) -> DreamPid {
        let reserved = self
            .state
            .reserve_direct_process(SpawnOpts::default(), self.residents.home())
            .expect("runtime helper process admission");
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .expect("a state reservation has no table seat");
        let pid = candidate.pid().clone();
        let seat = self
            .residents
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            )
            .expect("runtime helper resident capacity");
        let resident = seat.install();
        assert!(publication.try_publish(), "runtime helper PID publication");
        let _ = resident.commit();
        pid
    }

    /// Install the collection accounting shared by every scheduler in this VM.
    #[cfg(feature = "beam")]
    pub(crate) fn set_gc_accounting(&mut self, accounting: Arc<dreamvm_gc::GcAccounting>) {
        self.gc_accounting = accounting;
    }

    /// Use the owner registry shared by every scheduler in this VM.
    #[cfg(feature = "beam")]
    pub(crate) fn set_resource_owner_registry(&mut self, registry: Arc<ResourceOwnerRegistry>) {
        self.resource_owner_registry = registry;
    }

    /// Capture a VM-scoped resource owner for a process this kernel currently
    /// owns.
    ///
    /// The liveness check and mint run on the scheduler's sole owner thread,
    /// so an exit sweep cannot interleave between them. Higher runtime layers
    /// call this while constructing a native process context and retain the
    /// result for that context's lifetime.
    #[doc(hidden)]
    pub fn capture_resource_owner(&self, pid: &DreamPid) -> Option<ResourceOwner> {
        pid.local_parts(self.state().identity_domain())?;
        let owner = self
            .resident_is_alive(pid)
            .then(|| self.resident_pid(pid))??;
        self.resource_owner_registry
            .capture_live_process(owner)
            .ok()
    }

    /// Tear down an async or thread process whose body could not be launched
    /// after its pid and bridge were installed.
    ///
    /// This is the synchronous rollback half of process-home construction. It
    /// revokes resource-owner capabilities before removing the process and
    /// closes the installed bridge so a constructor panic or OS-thread spawn
    /// error cannot leave a live, registered pid behind.
    #[doc(hidden)]
    pub fn reap_failed_process_home_spawn(&mut self, pid: &DreamPid) {
        if pid.local_parts(self.state().identity_domain()).is_none() {
            return;
        }
        self.exit_process(pid, ExitReason::Kill);
    }

    /// Select one exact off-slot terminal before ordered external cleanup.
    pub(crate) fn select_resident_exit(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.select_resident_exit_with_mode(pid, reason, ResidentExitMode::Ordinary)
    }

    /// Claim and select one exact pre-ready child close request.
    ///
    /// An already-claimed request is inert. A stale or missing request's first
    /// claimant completes only that request's waiter. A matching request
    /// returns the selected terminal, whose resident-owned cleanup completes
    /// that same waiter only after the composite close publishes `Dead` and
    /// releases its process seat.
    pub(crate) fn select_startup_close_request(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        reason: ExitReason,
        ticket: &Arc<crate::spawn_child::StartupCloseTicket>,
    ) -> Result<Option<SelectedResidentTerminal>, ResidentTerminalPrepareError> {
        if !ticket.claim() {
            return Ok(None);
        }
        let selected = self.select_resident_exit_with_mode(
            pid,
            reason,
            ResidentExitMode::StartupClose {
                generation,
                kind,
                ticket,
            },
        )?;
        match selected {
            ResidentTerminalStart::Ready(selected) => Ok(Some(selected)),
            ResidentTerminalStart::Missing => {
                ticket.complete();
                Ok(None)
            }
            ResidentTerminalStart::Deferred => {
                unreachable!("a pre-ready child close cannot defer")
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            ResidentTerminalStart::Prepared(_) => {
                unreachable!("a pre-ready child close cannot already be prepared")
            }
        }
    }

    fn select_resident_exit_with_mode(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
        mode: ResidentExitMode<'_>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            ..
        } = self;
        residents
            .claim_current_thread()
            .map_err(ResidentTerminalPrepareError::Resident)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let retry = residents
            .prepare_pending_pid(pid, PendingResidentKind::OwnerExit)
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(ResidentTerminalPrepareError::Resident)?
        else {
            return Ok(ResidentTerminalStart::Missing);
        };
        if let ResidentExitMode::StartupClose {
            generation,
            kind,
            ticket,
        } = &mode
            && !lease.startup_cleanup_matches_close(pid, *generation, *kind, ticket)
        {
            lease.finish_parked();
            return Ok(ResidentTerminalStart::Missing);
        }
        let mut prepared = match prepare_resident_terminal(&lease, host_attachments, fibers) {
            Ok(prepared) => prepared,
            Err(error) => {
                lease.finish_parked();
                return Err(error);
            }
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let selection = match prepared.select_exit(
            &mut lease,
            host_attachments,
            reason.clone(),
            mode.force_immediate(),
            state.atom_table(),
        ) {
            Ok(selection) => selection,
            Err(error) => {
                // Selection may already have made the resident Exiting and
                // moved a host into its exact terminal phase. Keep that state
                // parked and fail closed; restoring a former queue origin
                // would publish a half-selected terminal as runnable.
                lease.finish_parked();
                return Err(error);
            }
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            prepared.force_immediate = reason.is_kill() || mode.force_immediate();
            lease.finish_parked();
            return Ok(ResidentTerminalStart::Ready(SelectedResidentTerminal {
                prepared,
                reason,
                halted: false,
                retry: Some(retry),
            }));
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        lease.finish_parked();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if selection == ResidentTerminalSelection::Deferred {
            debug_assert!(matches!(mode, ResidentExitMode::Ordinary));
            return Ok(ResidentTerminalStart::Deferred);
        }
        Ok(ResidentTerminalStart::Ready(SelectedResidentTerminal {
            prepared,
            reason,
            halted: false,
        }))
    }

    /// Select one exact halt terminal without running a host callback.
    pub(crate) fn select_resident_halt(
        &mut self,
        pid: &DreamPid,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.residents
            .claim_current_thread()
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(ResidentTerminalPrepareError::Resident)?
        else {
            return Ok(ResidentTerminalStart::Missing);
        };
        let mut prepared =
            match prepare_resident_terminal(&lease, &self.host_attachments, &self.fibers) {
                Ok(prepared) => prepared,
                Err(error) => {
                    lease.finish_parked();
                    return Err(error);
                }
            };
        if let Err(error) = prepared.select_halt(&mut lease) {
            lease.finish_parked();
            return Err(error);
        }
        lease.finish_parked();
        Ok(ResidentTerminalStart::Ready(SelectedResidentTerminal {
            prepared,
            reason: ExitReason::Normal,
            halted: true,
            #[cfg(feature = "term-heap-kernel-migration")]
            retry: None,
        }))
    }

    /// Select completion of an exact host tombstone without repeating exit.
    pub(crate) fn select_hosted_exit_completion(
        &mut self,
        pid: &DreamPid,
        event_reason: ExitReason,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let _ = event_reason;
            return self.select_hosted_exit_owned_completion(pid);
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            self.residents
                .claim_current_thread()
                .map_err(ResidentTerminalPrepareError::Resident)?;
            #[cfg(feature = "term-heap-kernel-migration")]
            let retry = self
                .residents
                .prepare_pending_pid(pid, PendingResidentKind::OwnerExit)
                .map_err(ResidentTerminalPrepareError::Resident)?;
            let Some(mut lease) = self
                .residents
                .lease_pid(pid)
                .map_err(ResidentTerminalPrepareError::Resident)?
            else {
                return Ok(ResidentTerminalStart::Missing);
            };
            let mut prepared =
                match prepare_resident_terminal(&lease, &self.host_attachments, &self.fibers) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        lease.finish_parked();
                        return Err(error);
                    }
                };
            let selected = match &prepared.attachment {
                PreparedTerminalAttachment::RustHost(host) if host.is_deferred() => {
                    prepared.select_deferred_completion(&mut lease, &self.host_attachments)
                }
                PreparedTerminalAttachment::RustHost(host) if host.is_terminal_pending() => {
                    prepared.select_completion(&mut lease, event_reason)
                }
                _ => Err(ResidentTerminalPrepareError::HostTerminalNotDeferred),
            };
            let reason = match selected {
                Ok(reason) => reason,
                Err(error) => {
                    // Completion can have selected startup cleanup after a host
                    // phase already changed. Preserve that fail-closed parked
                    // state while returning the typed error.
                    lease.finish_parked();
                    return Err(error);
                }
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Err(error) = prepared.reproject_selected_holder(
                &mut lease,
                &mut self.host_attachments,
                &mut self.fibers,
            ) {
                lease.finish_parked();
                return Err(error);
            }
            lease.finish_parked();
            Ok(ResidentTerminalStart::Ready(SelectedResidentTerminal {
                prepared,
                reason,
                halted: false,
                #[cfg(feature = "term-heap-kernel-migration")]
                retry: Some(retry),
            }))
        }
    }

    /// Select the rootless completion fence for one deferred selected host.
    ///
    /// The parked prepared transaction owns every reason carrier. The host
    /// task consumed only its callback role, so this fence never reconstructs
    /// a resident term or accepts a caller-supplied replacement reason.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn select_hosted_exit_owned_completion(
        &mut self,
        pid: &DreamPid,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let Some(mut claim) = self.claim_deferred_selected_owner_exit(pid)? else {
            return Ok(ResidentTerminalStart::Missing);
        };
        {
            let lease = claim
                .lease
                .as_mut()
                .expect("an armed deferred completion retains its resident");
            let prepared = claim
                .prepared
                .as_mut()
                .expect("an armed deferred completion retains its transaction");
            prepared
                .prepared
                .refresh_selected_host_phase(&self.host_attachments)?;
            prepared.prepared.reproject_selected_holder(
                lease,
                &mut self.host_attachments,
                &mut self.fibers,
            )?;
        }
        let (lease, prepared) = claim.into_parts();
        lease.finish_parked();
        Ok(ResidentTerminalStart::Prepared(prepared))
    }

    /// Select an exact supervised-host watcher outcome.
    ///
    /// A live host still receives its ordinary callback exactly once and may
    /// defer. Once deferred or terminal-pending, only the terminal producer can
    /// complete without repeating that callback; auxiliary outcomes are inert.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn select_supervised_host_task_stopped(
        &mut self,
        pid: &DreamPid,
        role: SupervisedHostTaskRole,
        outcome: SupervisedHostTaskOutcome,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.residents
            .claim_current_thread()
            .map_err(ResidentTerminalPrepareError::Resident)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let retry = self
            .residents
            .prepare_pending_pid(pid, PendingResidentKind::OwnerExit)
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(ResidentTerminalPrepareError::Resident)?
        else {
            return Ok(ResidentTerminalStart::Missing);
        };
        let mut prepared =
            match prepare_resident_terminal(&lease, &self.host_attachments, &self.fibers) {
                Ok(prepared) => prepared,
                Err(error) => {
                    lease.finish_parked();
                    return Err(error);
                }
            };
        let (reason, selection) = match prepared.select_supervised_host_task_stopped(
            &mut lease,
            &mut self.host_attachments,
            role,
            outcome,
            self.state.atom_table(),
        ) {
            Ok(reason) => reason,
            Err(error) => {
                // The host phase or process status may already reflect a
                // terminal watcher outcome. Keep it parked and fail closed;
                // only a panic is allowed to leave RecoveryPending.
                lease.finish_parked();
                return Err(error);
            }
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        if selection != ResidentTerminalSelection::Deferred
            && let Err(error) = prepared.reproject_selected_holder(
                &mut lease,
                &mut self.host_attachments,
                &mut self.fibers,
            )
        {
            lease.finish_parked();
            return Err(error);
        }
        lease.finish_parked();
        if selection == ResidentTerminalSelection::Deferred {
            return Ok(ResidentTerminalStart::Deferred);
        }
        Ok(ResidentTerminalStart::Ready(SelectedResidentTerminal {
            prepared,
            reason,
            halted: false,
            #[cfg(feature = "term-heap-kernel-migration")]
            retry: Some(retry),
        }))
    }

    /// Select one rootless supervised-host watcher outcome under the selected
    /// ownership model.
    ///
    /// Auxiliary completion never claims the parked close. A retained
    /// terminal-producer cancellation consumes the ordinary owned completion
    /// fence. A retained producer panic first reserves the shared retry index,
    /// then moves the full prepared close and rootless DTO into one atomic
    /// pending purpose.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn select_supervised_host_task_stopped(
        &mut self,
        pid: &DreamPid,
        role: SupervisedHostTaskRole,
        outcome: SupervisedHostTaskOutcome,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        self.residents
            .claim_current_thread()
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let Some(lease) = self
            .residents
            .lease_pid(pid)
            .map_err(ResidentTerminalPrepareError::Resident)?
        else {
            return Ok(ResidentTerminalStart::Missing);
        };
        let prepared = match prepare_resident_terminal(&lease, &self.host_attachments, &self.fibers)
        {
            Ok(prepared) => prepared,
            Err(error) => {
                lease.finish_parked();
                return Err(error);
            }
        };
        let selected = prepared.classify_selected_supervised_host_stop(role, outcome);
        lease.finish_parked();
        match selected? {
            SelectedSupervisedHostStop::AuxiliaryDeferred => Ok(ResidentTerminalStart::Deferred),
            SelectedSupervisedHostStop::CompleteRetained => {
                self.select_hosted_exit_owned_completion(pid)
            }
            SelectedSupervisedHostStop::ReplaceDeferred { message } => {
                let retry = self
                    .residents
                    .prepare_pending_pid(pid, PendingResidentKind::OwnerExit)
                    .map_err(ResidentTerminalPrepareError::Resident)?;
                let Some(claim) = self.claim_deferred_selected_owner_exit(pid)? else {
                    return Ok(ResidentTerminalStart::Missing);
                };
                let pid = claim.park_override(retry, message, 0, dreamvm_timer::now_ms());
                self.residents.queue_wakeup(pid);
                Ok(ResidentTerminalStart::Deferred)
            }
            SelectedSupervisedHostStop::LivePanicked { message } => {
                self.select_live_panicked_host_exit(pid, message)
            }
            SelectedSupervisedHostStop::LiveCancelled => self.select_resident_exit_with_mode(
                pid,
                ExitReason::Normal,
                ResidentExitMode::Ordinary,
            ),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn select_live_panicked_host_exit(
        &mut self,
        pid: &DreamPid,
        message: RustPanicMessage,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let selected = match self.select_resident_exit_with_mode(
            pid,
            ExitReason::Normal,
            ResidentExitMode::Ordinary,
        )? {
            ResidentTerminalStart::Ready(selected) => selected,
            ResidentTerminalStart::Missing => return Ok(ResidentTerminalStart::Missing),
            ResidentTerminalStart::Deferred | ResidentTerminalStart::Prepared(_) => {
                unreachable!("preselection does not invoke the live host callback")
            }
        };
        let payload = match build_live_panic_reason(self.state.term_domain_lease(), message) {
            Ok(reason) => LivePanicOwnerExitPayload::Owned {
                reason: Some(reason),
            },
            Err((payload, disposition)) => {
                return self.park_live_panic_selection(selected, payload, 0, disposition);
            }
        };
        self.prepare_live_panic_selection(selected, payload, 0)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_live_panic_selection(
        &mut self,
        selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        let LivePanicOwnerExitPayload::Owned {
            reason: Some(reason),
        } = payload
        else {
            unreachable!("live panic preparation starts with an owned exact reason")
        };
        match self.prepare_selected_resident_terminal_inner(selected, Some(reason), false) {
            Ok(Some(prepared)) => Ok(ResidentTerminalStart::Prepared(prepared)),
            Ok(None) => Ok(ResidentTerminalStart::Deferred),
            Err(failure) => {
                let disposition = failure.disposition();
                let (selected, replacement) = failure.into_terminal_and_preselection_replacement();
                let replacement =
                    replacement.expect("a rejected live preselection retains its owned reason");
                self.park_live_panic_selection(
                    selected,
                    LivePanicOwnerExitPayload::Owned {
                        reason: Some(replacement),
                    },
                    attempt,
                    disposition,
                )
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn park_live_panic_selection(
        &mut self,
        selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        disposition: SelectedOwnerExitPrepareDisposition,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        match disposition {
            SelectedOwnerExitPrepareDisposition::Retry => {
                let next_attempt = attempt.saturating_add(1);
                let delay = selected_owner_exit_retry_delay_ms(next_attempt);
                let pid = self.park_live_panic_owner_exit_retry(
                    selected,
                    payload,
                    next_attempt,
                    dreamvm_timer::now_ms().saturating_add(delay),
                );
                self.residents.queue_wakeup(pid);
                Ok(ResidentTerminalStart::Deferred)
            }
            SelectedOwnerExitPrepareDisposition::Capacity
            | SelectedOwnerExitPrepareDisposition::Invariant => {
                self.prepare_live_panic_containment(selected, payload, attempt)
            }
        }
    }

    /// Contain a structurally rejected watcher panic with its prepared scalar
    /// relationship retirement.
    ///
    /// The scalar `normal` seed already retained by `selected` can prepare the
    /// directory close without another resident reason build. The host callback
    /// is forced immediate so this framework-failure path cannot create a new
    /// deferred tombstone. Once startup and holder ownership are settled, the
    /// prepared transaction is marked for reason-independent scheduler cleanup.
    /// Its complete scalar fanout still retires relationship peers before the
    /// physical-close tail.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_live_panic_containment(
        &mut self,
        mut selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        selected.prepared.force_immediate = true;
        match self.prepare_selected_resident_terminal_inner(selected, None, true) {
            Ok(Some(mut prepared)) => {
                drop(payload);
                prepared.mark_contained();
                Ok(ResidentTerminalStart::Prepared(prepared))
            }
            Ok(None) => Ok(ResidentTerminalStart::Deferred),
            Err(failure) => {
                let selected = failure.into_terminal();
                let next_attempt = attempt.saturating_add(1);
                let delay = selected_owner_exit_retry_delay_ms(next_attempt);
                let pid = self.park_live_panic_owner_exit_retry(
                    selected,
                    payload,
                    next_attempt,
                    dreamvm_timer::now_ms().saturating_add(delay),
                );
                self.residents.queue_wakeup(pid);
                Ok(ResidentTerminalStart::Deferred)
            }
        }
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn drive_live_panic_containment(
        &mut self,
        selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
    ) -> PendingSelectedOwnerExitDrive {
        match self
            .prepare_live_panic_containment(selected, payload, attempt)
            .expect("live panic containment retains exact terminal authority")
        {
            ResidentTerminalStart::Prepared(prepared) => {
                debug_assert!(prepared.requires_containment());
                PendingSelectedOwnerExitDrive::Contained(prepared)
            }
            ResidentTerminalStart::Deferred => PendingSelectedOwnerExitDrive::Reparked {
                retry_not_before_ms: self
                    .pending_owner_exit_retry_deadline()
                    .expect("a deferred containment retry remains indexed"),
            },
            ResidentTerminalStart::Missing | ResidentTerminalStart::Ready(_) => {
                unreachable!("containment owns the exact selected resident")
            }
        }
    }

    /// Consume a legacy selected terminal through the common owner walk and
    /// close.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn finish_selected_resident_terminal(&mut self, selected: SelectedResidentTerminal) {
        let SelectedResidentTerminal {
            prepared,
            reason,
            halted,
        } = selected;
        let pid = prepared.pid.clone();
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            resource_owner_registry,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("a selected resident terminal remains on its Store home");
        let mut lease = residents
            .lease_pid(&pid)
            .expect("a selected resident terminal retains Store identity")
            .expect("a selected resident terminal remains resident until close");
        assert_eq!(
            lease.address().directory_generation(),
            prepared.directory,
            "a selected resident terminal retains its directory generation"
        );
        resource_owner_registry.fire_owner_down(&pid);
        let walk_reason = reason.clone();
        let retirement = lease.with_exact_resident(|resident| {
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
            };
            if halted {
                dreamvm_process::remove_process_halted(&mut context, &pid)
            } else {
                dreamvm_process::exit_process(&mut context, &pid, walk_reason)
            }
        });
        let retirement =
            retirement.expect("the selected current resident remains live until the common walk");
        if let Err(payload) =
            finish_prepared_resident_terminal(lease, prepared, host_attachments, fibers, retirement)
        {
            std::panic::resume_unwind(payload);
        }
    }

    /// Drive a selected terminal through preparation or its retained retry.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn finish_selected_resident_terminal(&mut self, selected: SelectedResidentTerminal) {
        match self.prepare_selected_resident_terminal(selected) {
            Ok(Some(prepared)) => self.finish_prepared_selected_resident_terminal(prepared),
            Ok(None) => {}
            Err(failure) if failure.disposition() == SelectedOwnerExitPrepareDisposition::Retry => {
                self.park_selected_owner_exit_retry(
                    failure.into_terminal(),
                    1,
                    dreamvm_timer::now_ms().saturating_add(2),
                );
            }
            Err(failure) => {
                match self.prepare_selected_resident_terminal_containment(failure.into_terminal()) {
                    Ok(Some(prepared)) => {
                        self.finish_contained_prepared_selected_resident_terminal(prepared)
                    }
                    Ok(None) => {}
                    Err(failure) => {
                        let attempt = 1;
                        self.park_selected_owner_exit_retry(
                            failure.into_terminal(),
                            attempt,
                            dreamvm_timer::now_ms()
                                .saturating_add(selected_owner_exit_retry_delay_ms(attempt)),
                        );
                    }
                }
            }
        }
    }

    /// Prepare every selected owner-exit carrier before external cleanup.
    ///
    /// Lower fanout rejection returns the exact selected terminal, including
    /// its original reason and attachment claim. No directory or relationship
    /// close is published until the source detach succeeds.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_resident_terminal(
        &mut self,
        selected: SelectedResidentTerminal,
    ) -> Result<Option<PreparedSelectedResidentTerminal>, SelectedResidentTerminalPrepareFailure>
    {
        self.prepare_selected_resident_terminal_inner(selected, None, false)
    }

    /// Prepare a scalar fail-closed terminal for contained relationship cleanup.
    ///
    /// `system_limit` is rootless, and forcing the holder callback immediate
    /// prevents a framework containment from creating another deferred owner.
    /// The ordinary preparation transaction still seals and folds the admitted
    /// producer prefix. Its complete carrier set is then consumed only by the
    /// contained cleanup and physical-close tail.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_selected_resident_terminal_containment(
        &mut self,
        mut selected: SelectedResidentTerminal,
    ) -> Result<Option<PreparedSelectedResidentTerminal>, SelectedResidentTerminalPrepareFailure>
    {
        selected.replace_reason(ExitReason::SystemLimit);
        selected.prepared.force_immediate = true;
        self.prepare_selected_resident_terminal_inner(selected, None, true)
            .map(|prepared| {
                prepared.map(|mut prepared| {
                    prepared.mark_contained();
                    prepared
                })
            })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_selected_resident_terminal_inner(
        &mut self,
        mut selected: SelectedResidentTerminal,
        preselection_replacement: Option<OwnedTerm>,
        containment: bool,
    ) -> Result<Option<PreparedSelectedResidentTerminal>, SelectedResidentTerminalPrepareFailure>
    {
        let pid = selected.pid().clone();
        #[cfg(feature = "beam")]
        {
            let mut execution_kind = self.resident_execution_kind(&pid);
            if matches!(
                execution_kind,
                Some(ResidentExecutionKind::Fiber | ResidentExecutionKind::PendingSpawn)
            ) {
                self.residents
                    .claim_current_thread()
                    .expect("holder settlement remains on the resident Store home");
                let mut lease = self
                    .residents
                    .lease_pid(&pid)
                    .expect("holder settlement retains Store identity")
                    .expect("holder settlement retains its exact resident");
                if selected
                    .prepared
                    .reproject_selected_holder(
                        &mut lease,
                        &mut self.host_attachments,
                        &mut self.fibers,
                    )
                    .is_err()
                {
                    lease.finish_parked();
                    return Err(SelectedResidentTerminalPrepareFailure {
                        terminal: selected,
                        lower: None,
                        forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Invariant),
                        preselection_replacement,
                    });
                }
                lease.finish_parked();
                execution_kind = Some(ResidentExecutionKind::Taskless);
            }
            self.with_resident(&pid, |process| {
                process.seal_running_resident_inbox_admission();
            })
            .expect("a selected terminal retains its resident before preparation");
            let outcome = self.drain_selected_resident_staging(&pid);
            match (execution_kind, outcome) {
                (
                    Some(
                        ResidentExecutionKind::Beam
                        | ResidentExecutionKind::Taskless
                        | ResidentExecutionKind::RustHost,
                    ),
                    ResidentStagedDrainOutcome::Drained {
                        retirement_incident,
                    },
                ) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::owner_exit",
                            "owner-exit prefix committed after contained owner retirement panic"
                        );
                    }
                }
                (Some(ResidentExecutionKind::Fiber | ResidentExecutionKind::PendingSpawn), _) => {
                    unreachable!("selected non-BEAM holders reproject before prefix folding")
                }
                (_, ResidentStagedDrainOutcome::Missing | ResidentStagedDrainOutcome::Retired) => {
                    panic!("selected owner-exit prefix fold lost its exact resident")
                }
                (
                    Some(
                        ResidentExecutionKind::Beam
                        | ResidentExecutionKind::Taskless
                        | ResidentExecutionKind::RustHost,
                    ),
                    ResidentStagedDrainOutcome::Parked,
                ) => {
                    return Err(SelectedResidentTerminalPrepareFailure {
                        terminal: selected,
                        lower: None,
                        forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Retry),
                        preselection_replacement,
                    });
                }
                (_, ResidentStagedDrainOutcome::PendingSpawn) => {
                    panic!("a non-pending holder returned a pending-spawn drain outcome")
                }
                (None, ResidentStagedDrainOutcome::Drained { .. }) => {
                    panic!("a selected owner-exit prefix drained without an execution holder")
                }
            }
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = pid;
            return Err(SelectedResidentTerminalPrepareFailure {
                terminal: selected,
                lower: None,
                forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Invariant),
                preselection_replacement,
            });
        }

        let now_ms = dreamvm_timer::now_ms();
        let pending_pid = if let Some(reason) = preselection_replacement {
            self.park_live_panic_owner_exit_retry(
                selected,
                LivePanicOwnerExitPayload::Owned {
                    reason: Some(reason),
                },
                0,
                now_ms,
            )
        } else {
            self.park_selected_owner_exit_retry_with_containment(selected, containment, 0, now_ms)
        };
        self.residents.queue_wakeup(pending_pid);
        Ok(None)
    }

    /// Park one recoverable selected owner-exit without losing either terminal
    /// half or allocating after preparation failed.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn park_selected_owner_exit_retry(
        &mut self,
        selected: SelectedResidentTerminal,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        self.park_selected_owner_exit_retry_with_containment(
            selected,
            false,
            attempt,
            retry_not_before_ms,
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn park_selected_owner_exit_retry_with_containment(
        &mut self,
        selected: SelectedResidentTerminal,
        containment: bool,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        assert!(
            !selected.halted,
            "the halt terminal never enters owner-exit retry"
        );
        assert!(
            selected.retry.is_some(),
            "a selected owner-exit pre-reserves its retry index"
        );
        let pid = selected.prepared.pid.clone();
        let directory = selected.prepared.directory;
        self.residents
            .claim_current_thread()
            .expect("an owner-exit retry parks on its Store home");
        let mut lease = self
            .residents
            .lease_pid(&pid)
            .expect("an owner-exit retry retains exact resident identity")
            .expect("an owner-exit retry retains its resident until commit");
        assert_eq!(
            lease.address().directory_generation(),
            directory,
            "an owner-exit retry retains its selected directory generation"
        );
        assert!(
            lease.body().pending_owner_exit.is_none(),
            "one resident parks at most one owner-exit attachment"
        );
        assert!(
            !lease.body().process.has_pending_owner_exit_reason(),
            "one resident parks at most one selected owner-exit reason"
        );
        let SelectedResidentTerminal {
            prepared,
            reason,
            halted,
            retry,
        } = selected;
        let retry = retry.expect("the prevalidated owner exit retains its retry index");
        lease
            .body_mut()
            .process
            .restore_claimed_owner_exit_reason(reason);
        lease.body_mut().pending_owner_exit = Some(PendingSelectedResidentTerminal::Prepare {
            prepared,
            halted,
            containment,
            attempt,
            retry_not_before_ms,
        });
        lease.commit_pending(retry);
        lease.finish_parked();
        pid
    }

    fn park_live_panic_owner_exit_retry(
        &mut self,
        selected: SelectedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        assert!(
            !selected.halted,
            "a live watcher panic is not a halt terminal"
        );
        assert!(
            selected.retry.is_some(),
            "a live watcher panic pre-reserves its retry index"
        );
        let pid = selected.prepared.pid.clone();
        let directory = selected.prepared.directory;
        self.residents
            .claim_current_thread()
            .expect("a live watcher panic parks on its Store home");
        let mut lease = self
            .residents
            .lease_pid(&pid)
            .expect("a live watcher panic retains Store identity")
            .expect("a live watcher panic retains its resident until commit");
        assert_eq!(
            lease.address().directory_generation(),
            directory,
            "a live watcher panic retains its selected directory generation"
        );
        assert!(
            lease.body().pending_owner_exit.is_none(),
            "one resident parks at most one owner-exit attachment"
        );
        assert!(
            !lease.body().process.has_pending_owner_exit_reason(),
            "one resident parks at most one selected owner-exit reason"
        );
        let SelectedResidentTerminal {
            prepared,
            reason,
            halted,
            retry,
        } = selected;
        let retry = retry.expect("the prevalidated live panic retains its retry index");
        lease
            .body_mut()
            .process
            .restore_claimed_owner_exit_reason(reason);
        lease.body_mut().pending_owner_exit = Some(PendingSelectedResidentTerminal::LivePanic {
            prepared,
            payload,
            attempt,
            retry_not_before_ms,
        });
        lease.commit_pending(retry);
        lease.finish_parked();
        pid
    }

    /// Claim the frozen owner-exit transaction completed by one deferred host.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn claim_deferred_selected_owner_exit(
        &mut self,
        pid: &DreamPid,
    ) -> Result<Option<DeferredSelectedOwnerExitClaim<'_>>, ResidentTerminalPrepareError> {
        self.residents
            .claim_current_thread()
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(ResidentTerminalPrepareError::Resident)?
        else {
            return Ok(None);
        };
        let Some(prepared) = lease.body_mut().deferred_owner_exit.take() else {
            lease.finish_parked();
            return Err(ResidentTerminalPrepareError::HostTerminalNotDeferred);
        };
        Ok(Some(DeferredSelectedOwnerExitClaim {
            lease: Some(lease),
            prepared: Some(prepared),
        }))
    }

    /// Number of exact owner-exit retry holders currently parked.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_owner_exit_retry_len(&self) -> usize {
        self.residents.pending_len(PendingResidentKind::OwnerExit)
    }

    /// Earliest absolute owner-exit retry deadline.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_owner_exit_retry_deadline(&self) -> Option<u64> {
        self.residents.pending_owner_exit_earliest_deadline()
    }

    /// Nearest scheduler-owned deadline across process timers and owner-exit
    /// retries.
    ///
    /// The retry holder is resident-store state rather than a process timer,
    /// but idle parking and virtual-clock compression must observe both through
    /// one scalar authority or a short owner-exit retry can hide behind a much
    /// later receive timer.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn next_scheduler_deadline(&mut self) -> Option<u64> {
        let process = self.state.next_timer_deadline();
        let owner_exit = self.residents.pending_owner_exit_earliest_deadline();
        match (process, owner_exit) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (Some(deadline), None) | (None, Some(deadline)) => Some(deadline),
            (None, None) => None,
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn next_scheduler_deadline(&mut self) -> Option<u64> {
        self.state.next_timer_deadline()
    }

    /// Claim one due retry while rotating later deadlines behind their FIFO
    /// peers. The returned guard restores both terminal halves on unwind.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn claim_due_pending_owner_exit(
        &mut self,
        now_ms: u64,
    ) -> Option<PendingSelectedOwnerExitClaim<'_>> {
        claim_due_pending_owner_exit_from_store(&mut self.residents, now_ms)
    }

    /// Drive one due owner-exit purpose without exposing its withdrawn lease.
    ///
    /// Ordinary preparation returns its exact move-only terminal to the
    /// scheduler cleanup policy. A deferred panic advances its staged reason
    /// under taskless root authority and returns the already prepared close
    /// only after every frozen owner adopts the replacement.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn drive_due_pending_owner_exit(
        &mut self,
        now_ms: u64,
    ) -> Option<PendingSelectedOwnerExitDrive> {
        let due_pid = due_pending_owner_exit_pid(&mut self.residents, now_ms)?;
        match self.drain_selected_resident_staging(&due_pid) {
            ResidentStagedDrainOutcome::Drained { .. } => {}
            ResidentStagedDrainOutcome::Parked | ResidentStagedDrainOutcome::PendingSpawn => {
                let mut claim =
                    claim_due_pending_owner_exit_from_store(&mut self.residents, now_ms)?;
                let attempt = match claim
                    .work
                    .as_ref()
                    .expect("a rooted-prefix retry retains its pending purpose")
                {
                    ClaimedSelectedOwnerExitWork::Prepare { attempt, .. }
                    | ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. } => *attempt,
                    ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
                    | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                        unreachable!("a prepared close has no stable-prefix work left")
                    }
                };
                let next_attempt = attempt.saturating_add(1);
                let retry_not_before_ms =
                    now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                claim.repark_selected(next_attempt, retry_not_before_ms);
                return Some(PendingSelectedOwnerExitDrive::Reparked {
                    retry_not_before_ms,
                });
            }
            ResidentStagedDrainOutcome::Missing | ResidentStagedDrainOutcome::Retired => {
                return None;
            }
        }

        let mut claim = claim_due_pending_owner_exit_from_store(&mut self.residents, now_ms)?;
        if matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::PreparedContainment { .. })
        ) {
            return Some(PendingSelectedOwnerExitDrive::Contained(
                claim.commit_prepared(),
            ));
        }

        let is_live_panic = matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::LivePanic { .. })
        );
        let mut containment = false;
        if is_live_panic {
            let rootless_message = match claim
                .work
                .as_ref()
                .expect("an armed live panic retains its pending purpose")
            {
                ClaimedSelectedOwnerExitWork::LivePanic {
                    payload: LivePanicOwnerExitPayload::Rootless(message),
                    ..
                } => Some(message.clone()),
                ClaimedSelectedOwnerExitWork::LivePanic {
                    payload: LivePanicOwnerExitPayload::Owned { .. },
                    ..
                } => None,
                _ => unreachable!("live panic classification retains its exact purpose"),
            };
            if let Some(message) = rootless_message {
                match build_live_panic_reason(self.state.term_domain_lease(), message) {
                    Ok(reason) => {
                        let ClaimedSelectedOwnerExitWork::LivePanic { payload, .. } = claim
                            .work
                            .as_mut()
                            .expect("built live panic retains its armed purpose")
                        else {
                            unreachable!("live panic build retains its exact purpose")
                        };
                        *payload = LivePanicOwnerExitPayload::Owned {
                            reason: Some(reason),
                        };
                    }
                    Err((_payload, SelectedOwnerExitPrepareDisposition::Retry)) => {
                        let attempt = match claim
                            .work
                            .as_ref()
                            .expect("retryable live panic retains its armed purpose")
                        {
                            ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. } => *attempt,
                            _ => unreachable!("live panic retry retains its exact purpose"),
                        };
                        let next_attempt = attempt.saturating_add(1);
                        let retry_not_before_ms =
                            now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                        claim.repark_selected(next_attempt, retry_not_before_ms);
                        return Some(PendingSelectedOwnerExitDrive::Reparked {
                            retry_not_before_ms,
                        });
                    }
                    Err((_, SelectedOwnerExitPrepareDisposition::Capacity))
                    | Err((_, SelectedOwnerExitPrepareDisposition::Invariant)) => {
                        containment = true;
                    }
                }
            }
        }

        if matches!(
            claim.work.as_ref(),
            Some(
                ClaimedSelectedOwnerExitWork::Prepare { .. }
                    | ClaimedSelectedOwnerExitWork::LivePanic { .. }
            )
        ) {
            let advance = advance_claimed_selected_owner_exit(
                &mut self.state,
                &mut self.host_attachments,
                &mut self.fibers,
                &mut claim,
                containment,
            );
            return match advance {
                ClaimedSelectedOwnerExitAdvance::Prepared => Some(
                    PendingSelectedOwnerExitDrive::Prepared(claim.commit_prepared()),
                ),
                ClaimedSelectedOwnerExitAdvance::Contained => Some(
                    PendingSelectedOwnerExitDrive::Contained(claim.commit_prepared()),
                ),
                ClaimedSelectedOwnerExitAdvance::Deferred => {
                    claim.commit_deferred();
                    Some(PendingSelectedOwnerExitDrive::Deferred)
                }
                ClaimedSelectedOwnerExitAdvance::Rejected(disposition) => {
                    let attempt = match claim
                        .work
                        .as_ref()
                        .expect("rejected selected fanout retains its armed purpose")
                    {
                        ClaimedSelectedOwnerExitWork::Prepare { attempt, .. }
                        | ClaimedSelectedOwnerExitWork::LivePanic { attempt, .. } => *attempt,
                        _ => unreachable!("fanout rejection retains selected work"),
                    };
                    if matches!(
                        disposition,
                        SelectedOwnerExitPrepareDisposition::Capacity
                            | SelectedOwnerExitPrepareDisposition::Invariant
                    ) {
                        let work = claim
                            .work
                            .as_mut()
                            .expect("containment retains its selected seed");
                        let selected = match work {
                            ClaimedSelectedOwnerExitWork::Prepare { selected, .. }
                            | ClaimedSelectedOwnerExitWork::LivePanic { selected, .. } => selected,
                            _ => unreachable!("containment retains selected work"),
                        };
                        selected
                            .as_mut()
                            .expect("containment retains its exact selected terminal")
                            .replace_reason(ExitReason::SystemLimit);
                        match advance_claimed_selected_owner_exit(
                            &mut self.state,
                            &mut self.host_attachments,
                            &mut self.fibers,
                            &mut claim,
                            true,
                        ) {
                            ClaimedSelectedOwnerExitAdvance::Prepared
                            | ClaimedSelectedOwnerExitAdvance::Contained => {
                                return Some(PendingSelectedOwnerExitDrive::Contained(
                                    claim.commit_prepared(),
                                ));
                            }
                            ClaimedSelectedOwnerExitAdvance::Deferred => {
                                unreachable!("forced containment cannot defer")
                            }
                            ClaimedSelectedOwnerExitAdvance::Rejected(_) => {}
                        }
                    }
                    let next_attempt = attempt.saturating_add(1);
                    let retry_not_before_ms =
                        now_ms.saturating_add(selected_owner_exit_retry_delay_ms(next_attempt));
                    claim.repark_selected(next_attempt, retry_not_before_ms);
                    Some(PendingSelectedOwnerExitDrive::Reparked {
                        retry_not_before_ms,
                    })
                }
            };
        }

        match advance_deferred_owner_exit_override(
            &self.state,
            &mut self.host_attachments,
            &mut self.fibers,
            &mut claim,
        ) {
            Ok(()) => {
                let (prepared, _attempt) = claim.commit_override();
                Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
            }
            Err(DeferredOwnerExitOverrideFailure::Retry) => {
                let attempt = match claim
                    .work
                    .as_ref()
                    .expect("a retryable override retains its pending purpose")
                {
                    ClaimedSelectedOwnerExitWork::DeferredOverride { attempt, .. } => *attempt,
                    ClaimedSelectedOwnerExitWork::Prepare { .. } => {
                        unreachable!("the override driver retains its exact purpose")
                    }
                    ClaimedSelectedOwnerExitWork::LivePanic { .. } => {
                        unreachable!("the live panic driver retains its exact purpose")
                    }
                    ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                        unreachable!("prepared containment bypasses override retry")
                    }
                };
                let next_attempt = attempt.saturating_add(1);
                let delay = selected_owner_exit_retry_delay_ms(next_attempt);
                let retry_not_before_ms = now_ms.saturating_add(delay);
                claim.repark_override(next_attempt, retry_not_before_ms);
                Some(PendingSelectedOwnerExitDrive::Reparked {
                    retry_not_before_ms,
                })
            }
            Err(DeferredOwnerExitOverrideFailure::Invariant) => Some(
                PendingSelectedOwnerExitDrive::Contained(claim.commit_override_containment()),
            ),
        }
    }

    /// Physically close one structurally failed prepared selected terminal.
    ///
    /// This consumes the exact directory close claim and complete prepared
    /// relationship retirement. Scheduler-only supplemental policy is
    /// suppressed, while peers, resident, attachment, and process-admission
    /// slot still retire once.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn finish_contained_prepared_selected_resident_terminal(
        &mut self,
        selected: PreparedSelectedResidentTerminal,
    ) {
        let PreparedSelectedResidentTerminal {
            mut prepared,
            owner_exit,
            was_application_controller: _,
            containment: _,
        } = selected;
        let pid = prepared.pid.clone();
        let mut first = prepared.holder_drop_panic.take();
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            resource_owner_registry,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("a contained selected terminal remains on its Store home");
        let mut lease = residents
            .lease_pid(&pid)
            .expect("a contained selected terminal retains Store identity")
            .expect("a contained selected terminal remains resident until close");
        let owner_down = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            resource_owner_registry.fire_owner_down(&pid);
        }));
        if first.is_none() {
            first = owner_down.err();
        }
        let (retirement, notification) = lease.with_exact_resident(|resident, _heap_scope| {
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
            };
            dreamvm_process::contain_prepared_selected_owner_exit(&mut context, owner_exit)
        });
        let close = finish_prepared_resident_terminal(
            lease,
            prepared,
            host_attachments,
            fibers,
            retirement,
        );
        if first.is_none() {
            first = notification.err();
        }
        if first.is_none() {
            first = close.err();
        }
        if let Some(payload) = first {
            std::panic::resume_unwind(payload);
        }
    }

    /// Commit one fully prepared selected owner-exit and physical close.
    ///
    /// Scheduler-owned ports, ETS objects, resources, and tracing borrow the
    /// prepared external reason before this method. This terminal publishes
    /// process relationships and then consumes the exact resident seat.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn finish_prepared_selected_resident_terminal(
        &mut self,
        selected: PreparedSelectedResidentTerminal,
    ) {
        if selected.requires_containment() {
            self.finish_contained_prepared_selected_resident_terminal(selected);
            return;
        }
        let PreparedSelectedResidentTerminal {
            mut prepared,
            owner_exit,
            was_application_controller: _,
            containment: _,
        } = selected;
        let pid = prepared.pid.clone();
        let mut first = prepared.holder_drop_panic.take();
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            resource_owner_registry,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("a prepared selected terminal remains on its Store home");
        let mut lease = residents
            .lease_pid(&pid)
            .expect("a prepared selected terminal retains Store identity")
            .expect("a prepared selected terminal remains resident until close");
        assert_eq!(
            lease.address().directory_generation(),
            prepared.directory,
            "a prepared selected terminal retains its directory generation"
        );
        let owner_down = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            resource_owner_registry.fire_owner_down(&pid);
        }));
        if first.is_none() {
            first = owner_down.err();
        }
        let (retirement, notification) = lease.with_exact_resident(|resident, _heap_scope| {
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
            };
            dreamvm_process::commit_selected_owner_exit(&mut context, owner_exit)
        });
        let close = finish_prepared_resident_terminal(
            lease,
            prepared,
            host_attachments,
            fibers,
            retirement,
        );
        if first.is_none() {
            first = notification.err();
        }
        if first.is_none() {
            first = close.err();
        }
        if let Some(payload) = first {
            std::panic::resume_unwind(payload);
        }
    }

    /// Select and close one resident when no higher cleanup layer intervenes.
    pub(crate) fn exit_process(&mut self, pid: &DreamPid, reason: ExitReason) {
        match self
            .select_resident_exit(pid, reason)
            .expect("resident terminal prevalidation must match exact authority")
        {
            ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_resident_terminal(selected)
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            ResidentTerminalStart::Prepared(prepared) => {
                self.finish_prepared_selected_resident_terminal(prepared)
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
        }
    }

    /// Terminate a native process through every kernel-owned lifecycle seam.
    ///
    /// Higher runtime layers use this instead of reaching into resident
    /// storage. The full BEAM scheduler provides the same method name and adds
    /// its ports, ETS, application, and trace cleanup.
    #[doc(hidden)]
    pub fn terminate_process(&mut self, pid: &DreamPid, reason: ExitReason) {
        if pid.local_parts(self.state().identity_domain()).is_none() {
            return;
        }
        let Some(pid) = self.resident_pid(pid) else {
            return;
        };
        self.exit_process(&pid, reason);
    }

    /// Reap a hosted service whose drive task never started.
    #[doc(hidden)]
    pub fn reap_failed_hosted_service_start(&mut self, pid: &DreamPid) {
        self.reap_failed_hosted_service_start_with_placement(pid, None);
    }

    /// Reap one failed hosted service after terminal prevalidation, removing
    /// its optional static placement only once the exact terminal is selected.
    ///
    /// A missing resident or any attachment/startup mismatch leaves placement
    /// untouched. After `Ready`, routing is withdrawn before the common owner
    /// walk makes the process unobservable and before composite destruction.
    pub(crate) fn reap_failed_hosted_service_start_with_placement(
        &mut self,
        pid: &DreamPid,
        placement: Option<&MigrationOverride>,
    ) {
        if pid.local_parts(self.state().identity_domain()).is_none() {
            return;
        }
        let Some(pid) = self.resident_pid(pid) else {
            return;
        };
        match self
            .select_resident_halt(&pid)
            .expect("a failed hosted-service start retains exact terminal authority")
        {
            ResidentTerminalStart::Ready(selected) => {
                if let Some(placement) = placement {
                    placement.remove(&pid);
                }
                self.finish_selected_resident_terminal(selected)
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            ResidentTerminalStart::Prepared(prepared) => {
                if let Some(placement) = placement {
                    placement.remove(&pid);
                }
                self.finish_prepared_selected_resident_terminal(prepared)
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {
                unreachable!("an installed unstarted host closes synchronously")
            }
        }
    }

    /// Borrow the VM atom table.
    #[must_use]
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
    }

    /// Count the VM's live aliases without exposing resident storage.
    ///
    /// This scalar observation exists for the host-runtime cancellation census.
    /// It performs no resident lookup and returns no registry or table borrow.
    #[doc(hidden)]
    #[must_use]
    pub fn channel_alias_count_for_runtime_observation(&self) -> usize {
        self.state()
            .alias_registry_handle()
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Clone the VM atom table handle.
    #[must_use]
    pub fn arc_atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.atom_table)
    }

    /// Clone the VM pid generator.
    #[must_use]
    pub fn arc_pid_gen(&self) -> Arc<dreamvm_process::PidGenerator> {
        self.state().arc_pid_gen()
    }

    /// Clone the trusted native-host effect sender.
    #[must_use]
    pub fn host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        self.external_ingress_active.store(true, Ordering::Relaxed);
        dreamvm_node_substrate::HostOpSender::new(
            self.host_op_tx.clone(),
            Arc::clone(&self.external_ingress_notify),
            self.reply_scope.clone(),
            self.live_node.clone(),
        )
        .with_pid_directory(self.state().pid_directory_handle())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn raw_host_op_sender(&self) -> std::sync::mpsc::Sender<HostOp> {
        self.host_op_tx.clone()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_host_op_router(
        &mut self,
        home: usize,
        senders: Vec<std::sync::mpsc::Sender<HostOp>>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
        home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
        activity: Arc<CrossSchedulerActivity>,
        quiescence_wakes: Vec<Arc<AtomicBool>>,
    ) {
        self.host_op_router = Some(HostOpRouter {
            home,
            senders,
            notifies,
            home_of,
            activity,
            quiescence_wakes,
        });
    }

    #[cfg(feature = "beam")]
    pub(crate) fn quiescence_wake_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.quiescence_wake)
    }

    /// Forward a substrate timer operation to the scheduler that owns its
    /// wheel. Returns `None` after a successful forward and the original value
    /// when this scheduler should apply it locally.
    pub(crate) fn route_substrate_timer_op(&self, op: HostOp) -> Option<HostOp> {
        let Some(router) = &self.host_op_router else {
            return Some(op);
        };
        let requested_home = match &op {
            HostOp::ArmSubstrateTimer { owner, .. } => Some((router.home_of)(owner)),
            HostOp::CancelSubstrateTimer { owner, ref_, .. } => {
                dreamvm_timer::arming_home_of_ref(ref_).or_else(|| Some((router.home_of)(owner)))
            }
            _ => return Some(op),
        };
        let Some(home) = requested_home.filter(|home| *home != router.home) else {
            return Some(op);
        };
        let Some(sender) = router.senders.get(home) else {
            return Some(op);
        };
        if sender.send(op).is_err() {
            return None;
        }
        if let Some(notify) = router.notifies.get(home) {
            notify.notify_one();
        }
        None
    }

    /// Clone the bounded off-VM ingress sender.
    #[must_use]
    pub fn host_op_bounded_sender(&self) -> tokio::sync::mpsc::Sender<HostOp> {
        self.external_ingress_active.store(true, Ordering::Relaxed);
        self.bounded_tx.clone()
    }

    /// Clone the authoritative process-query sender.
    #[must_use]
    pub fn substrate_query_sender(&self) -> std::sync::mpsc::Sender<SubstrateQuery> {
        self.query_tx.clone()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_substrate_query_router(
        &mut self,
        home: usize,
        senders: Vec<std::sync::mpsc::Sender<SubstrateQuery>>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
    ) {
        debug_assert!(home < senders.len());
        debug_assert_eq!(senders.len(), notifies.len());
        self.query_router = Some(SubstrateQueryRouter {
            home,
            senders,
            notifies,
        });
    }

    /// Forward a query to `home`, returning it only when this kernel owns it.
    ///
    /// A closed destination consumes and drops the request so its one-shot
    /// receiver observes scheduler shutdown. Answering from this scheduler's
    /// non-owning table would turn shutdown into a false authoritative result.
    #[cfg(feature = "beam")]
    pub(crate) fn route_substrate_query(
        &self,
        home: usize,
        query: SubstrateQuery,
    ) -> Option<SubstrateQuery> {
        let Some(router) = &self.query_router else {
            return Some(query);
        };
        if home == router.home {
            return Some(query);
        }
        if let Some(sender) = router.senders.get(home)
            && sender.send(query).is_ok()
            && let Some(notify) = router.notifies.get(home)
        {
            notify.notify_one();
        }
        None
    }

    /// Fan a node-wide memory read out to every scheduler.
    ///
    /// Each destination computes its own resident totals on its scheduler thread.
    /// The last contribution completes the caller's original one-shot. A
    /// closed destination aborts the aggregate so the caller observes
    /// scheduler shutdown instead of a plausible but incomplete total.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_memory_query(&self, query: SubstrateQuery) {
        let SubstrateQuery::Memory { reply } = query else {
            unreachable!("memory fan-out requires a Memory query");
        };
        let Some(router) = &self.query_router else {
            let _ = reply.send(self.resident_memory_stats());
            return;
        };
        let aggregation = Arc::new(MemoryQueryAggregation::new(router.senders.len(), reply));
        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::MemoryPart {
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
    }

    /// Snapshot the VM's live pids and route one memory lookup to each current
    /// owner for `memsup`'s largest-process reduction.
    ///
    /// Pid-targeted queries use the exact live coordination owner before the
    /// static or base placement fallback. Each lookup reaches the process's
    /// fixed owner, including before static initial placement is published or
    /// when it differs from the base pid resolver. Exits after the snapshot
    /// contribute `None`, matching OTP's `processes()` followed by
    /// `process_info/2` scan.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_largest_process_memory(
        &self,
        requester: DreamPid,
        tag: OffHeapTerm,
    ) -> bool {
        let Some(router) = &self.query_router else {
            return false;
        };
        let pids = self.state().live_pids();
        let aggregation = Arc::new(LargestProcessMemoryAggregation::new(
            pids.len(),
            requester,
            tag,
            self.host_op_sender(),
        ));
        if pids.is_empty() {
            aggregation.finish_if_empty();
            return true;
        }
        for pid in pids {
            let Some(home) = self.state().coordination_owner_home(&pid) else {
                // The process exited after the live-set snapshot and before
                // owner resolution. OTP's processes()/process_info scan skips
                // the same race.
                aggregation.contribute(pid.clone(), None);
                continue;
            };
            let Some(sender) = router.senders.get(home) else {
                aggregation.unavailable();
                continue;
            };
            if sender
                .send(SubstrateQuery::LargestProcessMemoryPart {
                    pid,
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.unavailable();
                continue;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
        true
    }

    /// Fan a node-wide process break-info or killer-list read out to every
    /// scheduler.
    ///
    /// Each destination renders only records from its owned resident Store. The
    /// shared aggregate orders those structured records globally after every
    /// scheduler contributes. A closed destination aborts the aggregate so the
    /// caller never receives a plausible but incomplete listing.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_process_list_query(
        &self,
        query: SubstrateQuery,
    ) -> Option<SubstrateQuery> {
        let Some(router) = &self.query_router else {
            return Some(query);
        };
        let aggregation = Arc::new(match query {
            SubstrateQuery::BreakInfo {
                kind: dreamvm_node_substrate::BreakInfoKind::ProcInfo,
                reply,
            } => ProcessListQueryAggregation::proc_info(router.senders.len(), reply),
            SubstrateQuery::ProcessKillerList { reply } => {
                ProcessListQueryAggregation::killer_list(router.senders.len(), reply)
            }
            _ => unreachable!("process-list fan-out requires ProcInfo or ProcessKillerList"),
        });

        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::ProcessListPart {
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return None;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
        None
    }

    /// Gather the process-owned portion of break-menu system info from every
    /// scheduler while retaining one snapshot of the shared environment.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_system_info_query(
        &self,
        reply: std::sync::mpsc::Sender<String>,
        shared: SystemInfoShared,
    ) -> Option<(std::sync::mpsc::Sender<String>, SystemInfoShared)> {
        let Some(router) = &self.query_router else {
            return Some((reply, shared));
        };
        let aggregation = Arc::new(SystemInfoQueryAggregation::new(
            router.senders.len(),
            shared,
            reply,
        ));
        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::SystemInfoPart {
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return None;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
        None
    }

    /// Complete an ETS or port break-menu view across every scheduler.
    ///
    /// ETS entries are a single snapshot of the shared environment; the
    /// fan-out is an availability barrier and siblings acknowledge with empty
    /// contributions. Port entries start empty and come from each scheduler's
    /// owned table. Either view aborts if a sibling has stopped.
    #[cfg(feature = "beam")]
    pub(crate) fn fanout_break_info_query(
        &self,
        kind: BreakInfoKind,
        reply: std::sync::mpsc::Sender<String>,
        shared_entries: Vec<BreakInfoEntry>,
    ) -> Option<(BreakInfoKind, std::sync::mpsc::Sender<String>)> {
        let Some(router) = &self.query_router else {
            return Some((kind, reply));
        };
        let aggregation = Arc::new(match kind {
            BreakInfoKind::DbTables => {
                BreakInfoQueryAggregation::db_tables(router.senders.len(), shared_entries, reply)
            }
            BreakInfoKind::PortInfo => {
                debug_assert!(shared_entries.is_empty());
                BreakInfoQueryAggregation::ports(router.senders.len(), reply)
            }
            _ => unreachable!("break-info fan-out requires DbTables or PortInfo"),
        });
        for (home, sender) in router.senders.iter().enumerate() {
            if sender
                .send(SubstrateQuery::BreakInfoPart {
                    kind,
                    aggregation: Arc::clone(&aggregation),
                })
                .is_err()
            {
                aggregation.fail();
                return None;
            }
            if let Some(notify) = router.notifies.get(home) {
                notify.notify_one();
            }
        }
        None
    }

    /// Clone the scheduler-thread child-spawn sender.
    #[must_use]
    pub fn spawn_child_sender(&self) -> std::sync::mpsc::Sender<SpawnChildRequest> {
        self.spawn_child_tx.clone()
    }

    /// Clone the VM identity carried by reply capabilities and fibers.
    #[cfg(feature = "beam")]
    pub(crate) fn reply_scope(&self) -> ReplyScope {
        self.reply_scope.clone()
    }

    /// Clone the wake signal used by application-facing ingress.
    #[cfg(feature = "beam")]
    pub(crate) fn external_ingress_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.external_ingress_notify)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn external_ingress_is_active(&self) -> bool {
        self.external_ingress_active.load(Ordering::Relaxed)
    }

    /// Build the local off-VM handle used for sends and native gen calls.
    ///
    /// # Panics
    ///
    /// Panics if [`dreamvm_term::VmIdentityDomain::mint_pid`] rejects the
    /// freshly generated `(id, serial)` pair.
    /// [`dreamvm_process::PidGenerator::next`] only
    /// ever issues an `id` within the 28-bit range `mint_pid`'s numeric
    /// check enforces, so in practice this can only fire via
    /// `mint_pid`'s other failure mode: the identity domain's distribution
    /// lifecycle has already reached `Terminal` (this VM's distributed
    /// identity retired, e.g. after `net_kernel:stop/0`). Calling
    /// `eval_handle` on a process kernel whose node has already gone through
    /// that transition is reachable from ordinary shutdown-time use of this
    /// public API, not only from an internal wiring bug.
    #[must_use]
    pub fn eval_handle(&self) -> EvalHandle {
        self.try_eval_handle()
            .expect("eval_handle requires a live VM identity")
    }

    /// Try to build an off-VM handle while the VM identity remains live.
    #[must_use]
    pub fn try_eval_handle(&self) -> Option<EvalHandle> {
        let caller_number = self.state().arc_pid_gen().next();
        let caller = self
            .state()
            .identity_domain()
            .mint_pid(caller_number.id, caller_number.serial)
            .ok()?;
        self.external_ingress_active.store(true, Ordering::Relaxed);
        Some(EvalHandle::with_live_node(
            self.bounded_tx.clone(),
            self.host_op_tx.clone(),
            Arc::clone(&self.eval_pending),
            self.live_node.clone(),
            caller,
            Arc::clone(&self.external_ingress_notify),
            self.reply_scope.clone(),
        ))
    }

    /// Native-only builds have no transient BEAM eval runners.
    #[doc(hidden)]
    #[must_use]
    pub fn off_vm_eval_runner_count(&self) -> usize {
        0
    }

    /// Number of off-VM reply senders waiting for the process kernel to accept
    /// their call operation.
    #[doc(hidden)]
    #[must_use]
    pub fn off_vm_eval_pending_count(&self) -> usize {
        self.eval_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Remove the reply route deposited for an admitted eval or call.
    #[cfg(feature = "beam")]
    pub(crate) fn take_pending_eval(
        &self,
        alias: &DreamRef,
    ) -> Option<dreamvm_process::CompletionSender> {
        self.eval_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(alias)
    }

    /// Drop a reply route cancelled before scheduler admission.
    #[cfg(feature = "beam")]
    pub(crate) fn cancel_pending_eval(&self, alias: &DreamRef) {
        self.eval_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(alias);
    }

    /// Native process homes do not consume Tokio's blocking pool directly.
    pub fn configure_blocking_pool_size(&self, _pool_size: Option<usize>) {}

    /// Install this scheduler's native child-spawn capability.
    ///
    /// Runtime assembly supplies the concrete host adapter through the
    /// scheduler boundary. ProcessState retains the capability while callers
    /// cannot recover resident storage authority from this operation.
    #[doc(hidden)]
    pub fn install_native_spawner(&mut self, spawner: Arc<dyn dreamvm_bif_traits::NativeSpawner>) {
        self.state_mut().set_native_spawner(spawner);
    }

    /// Admit one scheduler-owned root Rust host through a closed transaction.
    ///
    /// Process and attachment preparation remains private through every
    /// capacity failure. The consuming tail publishes the resident and installs
    /// its active execution attachment without yielding control. An optional
    /// root gen-server name is registered immediately afterward; a collision
    /// synchronously reaps the candidate before initialization, task start, or
    /// PID escape and returns the exact active owner captured under the shared
    /// registry lock.
    #[doc(hidden)]
    pub fn admit_root_rust_host<T: dreamvm_rust_process::RustProcess>(
        &mut self,
        process: T,
        config: RootRustHostConfig,
    ) -> Result<DreamPid, RootRustHostAdmissionError> {
        self.admit_root_rust_host_with(process, config, None, || {})
    }

    #[cfg(feature = "beam")]
    pub(crate) fn admit_root_rust_host_with_static_placement<
        T: dreamvm_rust_process::RustProcess,
    >(
        &mut self,
        process: T,
        config: RootRustHostConfig,
        placement_directory: &MigrationOverride,
    ) -> Result<DreamPid, RootRustHostAdmissionError> {
        self.admit_root_rust_host_with(process, config, Some(placement_directory), || {})
    }

    fn admit_root_rust_host_with<T, F>(
        &mut self,
        process: T,
        config: RootRustHostConfig,
        placement_directory: Option<&MigrationOverride>,
        before_publish: F,
    ) -> Result<DreamPid, RootRustHostAdmissionError>
    where
        T: dreamvm_rust_process::RustProcess,
        F: FnOnce(),
    {
        let RootRustHostConfig {
            opts,
            trap_exit,
            native_type,
            registration,
        } = config;
        let mut reserved = self
            .reserve_direct_process(opts)
            .map_err(|_| RootRustHostAdmissionError::ProcessLimit)?;
        let pid = reserved.pid().clone();
        let generation = reserved.directory_generation();
        let (host, tracker) =
            dreamvm_rust_process::prepare_reserved_rust_process(pid.clone(), process);
        reserved.prepare_native_child(tracker, trap_exit, native_type);
        let prepared = self
            .host_attachments
            .prepare_active(Box::new(host), generation)
            .map_err(|_| RootRustHostAdmissionError::AttachmentCapacity)?;
        let attachment_key = prepared.key();

        let (published, placement_published) = self
            .publish_reserved_native_process(
                reserved,
                ResidentExecution::Active(ActiveExecution::RustHost(attachment_key)),
                PreparedResidentAttachment::ActiveRustHost(prepared),
                placement_directory,
                before_publish,
            )
            .map_err(|_| RootRustHostAdmissionError::ProcessLimit)?;
        debug_assert_eq!(published, pid);

        if let Some(name) = registration
            && let Err(failure) = self.register_child_name(name, pid.clone())
        {
            let (reason, existing) = failure.into_parts();
            let placement = placement_published.then(|| {
                placement_directory.expect("a published static placement retains its directory")
            });
            self.reap_failed_hosted_service_start_with_placement(&pid, placement);
            return Err(RootRustHostAdmissionError::Name { reason, existing });
        }
        Ok(pid)
    }

    pub(crate) fn prepare_pending_rust_host(
        &mut self,
        host: Box<dyn dreamvm_rust_process::DriveRustProcess>,
        generation: dreamvm_process::DirectoryGeneration,
        gate: crate::spawn_child::ChildDriveGate,
    ) -> PreparedHostAttachment {
        self.host_attachments
            .prepare_pending(host, generation, gate)
    }

    /// Prepare one exact native-only fiber attachment before resident
    /// publication.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn prepare_pending_native_fiber(
        &mut self,
        pid: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        future: FiberFuture,
    ) -> Result<PreparedNativeFiber, ResidentSeatError> {
        self.fibers.prepare(
            pid,
            generation,
            NativeFiber {
                future,
                resume: Resume::Start,
                park: NativeFiberPark::Ready,
                #[cfg(test)]
                terminal_drop_probe: None,
            },
        )
    }

    pub(crate) fn install_pending_child_cleanup(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        cleanup: crate::spawn_child::ExactChildCleanup,
    ) -> Result<(), crate::spawn_child::ExactChildCleanup> {
        let Some(mut lease) = self.residents.lease_pid(pid).ok().flatten() else {
            return Err(cleanup);
        };
        let result = lease.install_startup_cleanup(pid, generation, kind, cleanup);
        lease.finish_parked();
        result
    }

    /// Install the VM's nonresident file-device mailbox driver.
    ///
    /// This is a singleton scheduler service, not a native process. It receives
    /// no PID and never enters the resident execution-owner registry.
    ///
    /// # Panics
    ///
    /// Panics if this scheduler already owns a file-device service.
    #[cfg(feature = "beam")]
    pub fn install_file_device_service(&mut self, service: Box<dyn FileDeviceServiceDriver>) {
        assert!(
            self.file_device_service.is_none(),
            "one scheduler owns at most one file-device service"
        );
        self.file_device_service = Some(service);
    }

    pub(crate) fn fiber_drive_gate_matches(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        let Ok(Some(lease)) = self.residents.lease_pid(pid) else {
            return false;
        };
        #[cfg(feature = "beam")]
        let kind = crate::spawn_child::ChildExecutionKind::BeamFiber;
        #[cfg(not(feature = "beam"))]
        let kind = crate::spawn_child::ChildExecutionKind::NativeFiber;
        let matches = lease.pending_child_gate_matches(pid, generation, kind, gate);
        let _ = lease.restore_origin();
        matches
    }

    pub(crate) fn release_fiber_drive_gate(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return false;
        };
        #[cfg(feature = "beam")]
        let kind = crate::spawn_child::ChildExecutionKind::BeamFiber;
        #[cfg(not(feature = "beam"))]
        let kind = crate::spawn_child::ChildExecutionKind::NativeFiber;
        let released = lease.release_pending_child_gate(pid, generation, kind, gate);
        let _ = lease.restore_origin();
        released
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn activate_pending_native_fiber(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        let directory = self.state.pid_directory_handle();
        let Some(mut lease) = self.residents.lease_pid(pid).ok().flatten() else {
            return false;
        };
        let activation = match directory.prepare_pending_spawn_activation(pid, generation) {
            Ok(activation) => activation,
            Err(_) => {
                lease.finish_parked();
                return false;
            }
        };
        if !lease.activate_pending_native_child(
            pid,
            generation,
            crate::spawn_child::ChildExecutionKind::NativeFiber,
            gate,
        ) {
            drop(activation);
            lease.finish_parked();
            return false;
        }
        activation.publish();
        lease.finish_parked();
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            if self.resident_has_staged_ingress(pid) {
                self.queue_wakeup(pid.clone());
            }
        }
        true
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn release_child_startup_wait(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
    ) -> bool {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(pid)
            != Some(generation)
        {
            return false;
        }
        let Some(fiber) = self.fibers.get_mut(pid) else {
            return false;
        };
        let park = std::mem::replace(&mut fiber.park, NativeFiberPark::Ready);
        match park {
            NativeFiberPark::StartupWaiting => {
                fiber.park = NativeFiberPark::StartupReleased;
                true
            }
            other => {
                fiber.park = other;
                false
            }
        }
    }

    pub(crate) fn fiber_drive_allowed(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_startup_drive_allowed(pid)
            .is_ok_and(|allowed| allowed.unwrap_or(false))
    }

    pub(crate) fn rust_host_gate_matches(
        &self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        key: HostAttachmentKey,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        self.host_attachments
            .pending_matches(pid, generation, key, gate)
    }

    pub(crate) fn activate_pending_rust_host(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        key: HostAttachmentKey,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        if !self.rust_host_gate_matches(pid, generation, key, gate) {
            return false;
        }
        let directory = self.state.pid_directory_handle();
        let Some(mut lease) = self.residents.lease_pid(pid).ok().flatten() else {
            return false;
        };
        let activation = match directory.prepare_pending_spawn_activation(pid, generation) {
            Ok(activation) => activation,
            Err(_) => {
                lease.finish_parked();
                return false;
            }
        };
        #[cfg(test)]
        let kind = if take_pending_native_activation_mismatch() {
            #[cfg(feature = "beam")]
            {
                crate::spawn_child::ChildExecutionKind::BeamFiber
            }
            #[cfg(not(feature = "beam"))]
            {
                crate::spawn_child::ChildExecutionKind::NativeFiber
            }
        } else {
            crate::spawn_child::ChildExecutionKind::RustHost(key)
        };
        #[cfg(not(test))]
        let kind = crate::spawn_child::ChildExecutionKind::RustHost(key);
        if !lease.activate_pending_native_child(pid, generation, kind, gate) {
            drop(activation);
            lease.finish_parked();
            return false;
        }
        activation.publish();
        lease.finish_parked();
        self.host_attachments.mark_active_gated(pid, key, gate);
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            if self.resident_has_staged_ingress(pid) {
                self.queue_wakeup(pid.clone());
            }
        }
        true
    }

    pub(crate) fn release_rust_host_gate(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        key: HostAttachmentKey,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(pid)
            != Some(generation)
        {
            return false;
        }
        self.host_attachments.release(pid, generation, key, gate)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn rust_hosts_is_empty(&self) -> bool {
        self.host_attachments.is_empty()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn native_drivers_are_empty(&self) -> bool {
        self.host_attachments.is_empty() && self.file_device_service.is_none()
    }

    pub(crate) fn rust_host_pids(&self) -> Vec<DreamPid> {
        self.host_attachments
            .pids()
            .filter_map(|pid| self.resident_pid(pid))
            .collect()
    }

    /// The exact resident PIDs whose execution owner is a native fiber.
    ///
    /// The fiber twin of [`Self::rust_host_pids`], and owned for the same
    /// reason: a diagnostic that needs to know a process's execution owner must
    /// ask this authority for owned values rather than scanning raw resident
    /// storage for the per-process flag.
    #[cfg(feature = "beam")]
    pub(crate) fn fiber_pids(&self) -> Vec<DreamPid> {
        self.fibers
            .keys()
            .filter_map(|pid| self.resident_pid(pid))
            .collect()
    }

    /// Return one joined native-fiber attachment generation for a test.
    ///
    /// The scalar exists only when the ResidentStore execution key and the
    /// native registry entry agree on the exact resident, directory, and
    /// attachment generation. It exposes neither owner.
    #[doc(hidden)]
    pub fn test_native_fiber_attachment_generation(&self, pid: &DreamPid) -> Option<u64> {
        let resident_key = self
            .residents
            .resident_fiber_attachment(pid)
            .ok()
            .flatten()?;
        let directory = self
            .state
            .pid_directory_handle()
            .directory_generation(pid)?;
        self.fibers
            .exact_terminal_matches(pid, directory, resident_key)
            .then(|| resident_key.attachment_generation().get())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn pending_work_limited_rust_host_pids(&self) -> Vec<DreamPid> {
        self.pending_work_limited_pids()
            .into_iter()
            .filter_map(|pid| {
                self.host_attachments
                    .contains(&pid)
                    .then(|| self.resident_pid(&pid))
                    .flatten()
            })
            .collect()
    }

    /// Mark a callback-requested hosted exit before applying its cleanup
    /// effects. The drive task is already running `terminate`, so this path
    /// does not send a second terminal event.
    pub(crate) fn mark_hosted_exit(&mut self, pid: &DreamPid, reason: &ExitReason) {
        self.residents
            .claim_current_thread()
            .expect("host terminal requests run on the Store home");
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .expect("a host terminal request retains Store identity")
        else {
            return;
        };
        let prepared = prepare_resident_terminal(&lease, &self.host_attachments, &self.fibers)
            .expect("a callback-owned terminal retains exact attachment authority");
        let PreparedTerminalAttachment::RustHost(host) = &prepared.attachment else {
            panic!("BeginHostedExit requires an exact Rust host attachment");
        };
        self.host_attachments
            .mark_terminal_pending(host, reason.term_clone(self.state.atom_table()), || {
                lease.process_mut().transition_to_exiting(ExitStatusReason {
                    is_normal: reason.is_normal(),
                });
            })
            .expect("a callback-owned terminal is selected exactly once");
        lease.finish_parked();
    }

    #[cfg_attr(feature = "beam", allow(dead_code))]
    fn spawn_fiber(&mut self, future: FiberFuture, mut opts: SpawnOpts) -> DreamPid {
        let install_identity_domain = future.identity_domain_setter();
        install_identity_domain(self.state().identity_domain().clone());
        opts.message_queue_data_off_heap = Some(true);
        let reserved = self
            .state
            .reserve_direct_process(opts, self.residents.home())
            .expect("native fiber process admission");
        let pid = reserved.pid().clone();
        let directory = reserved.directory_generation();
        let prepared_fiber = self
            .fibers
            .prepare(
                pid.clone(),
                directory,
                NativeFiber {
                    future,
                    resume: Resume::Start,
                    park: NativeFiberPark::Ready,
                    #[cfg(test)]
                    terminal_drop_probe: None,
                },
            )
            .expect("native fiber attachment capacity");
        let attachment = prepared_fiber.key();
        let (published, _) = self
            .publish_reserved_native_process(
                reserved,
                ResidentExecution::Active(ActiveExecution::Fiber(attachment)),
                PreparedResidentAttachment::NativeFiber(Box::new(prepared_fiber)),
                None,
                || {},
            )
            .expect("native fiber resident capacity");
        assert_eq!(
            published, pid,
            "the native fiber publishes its reserved PID"
        );
        pid
    }

    /// Drive one bounded pass of native process work.
    ///
    /// # Panics
    ///
    /// Panics if the resident Store is already claimed by another thread or a
    /// native owner invariant fails while the bounded pass is driven. It also
    /// propagates the first panic from contained native payload or
    /// [`FiberFuture`] destruction during composite cancellation or close.
    pub fn run_one(&mut self) -> RunResult {
        self.residents
            .claim_current_thread()
            .expect("native work runs only on its resident Store home");
        let mut progressed = self.expire_timers(dreamvm_timer::now_ms()) > 0;
        progressed |= self.drain_host_ops();
        progressed |= self.drain_queries();
        progressed |= self.drain_spawn_requests();
        progressed |= self.enforce_pending_limits();
        progressed |= self.drain_native_signals();
        progressed |= self.drive_hosts();
        #[cfg(not(feature = "beam"))]
        {
            progressed |= self.drive_fibers();
        }
        self.finish_quiescence_fences();
        if progressed {
            RunResult::Progress
        } else {
            RunResult::Drained
        }
    }

    /// Set the native-only per-process pending-message backstop. Zero disables
    /// the limit. A process at or above the limit exits through the ordinary
    /// cascade with `{message_queue_overflow, Limit}`.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_process::PendingWorkLimitError`] when `cap` is
    /// nonzero and exceeds [`dreamvm_process::PendingWorkLimit::MAX`]
    /// (`i64::MAX`), the largest value the `{message_queue_overflow, N}` exit
    /// reason can carry. A `cap` of `0` always succeeds (it disables the
    /// limit and never reaches the range check).
    pub fn set_max_message_queue_len(
        &self,
        cap: u64,
    ) -> Result<(), dreamvm_process::PendingWorkLimitError> {
        let limit = if cap == 0 {
            None
        } else {
            Some(dreamvm_process::PendingWorkLimit::new(cap)?)
        };
        self.state()
            .pending_work_defaults()
            .set_limit(dreamvm_process::PendingWorkKind::PendingMessages, limit);
        Ok(())
    }

    /// Current native-only pending-message backstop.
    pub fn max_message_queue_len(&self) -> u64 {
        self.state()
            .pending_work_defaults()
            .get()
            .pending_messages()
            .map(dreamvm_process::PendingWorkLimit::get)
            .unwrap_or(0)
    }

    /// Set the native-only per-process pending-signal backstop. Zero disables
    /// the limit. A process at or above the limit exits through the ordinary
    /// cascade with `{signal_queue_overflow, Limit}`.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_process::PendingWorkLimitError`] when `cap` is
    /// nonzero and exceeds [`dreamvm_process::PendingWorkLimit::MAX`]
    /// (`i64::MAX`), the largest value the `{signal_queue_overflow, N}` exit
    /// reason can carry. A `cap` of `0` always succeeds (it disables the
    /// limit and never reaches the range check).
    pub fn set_max_signal_queue_len(
        &self,
        cap: u64,
    ) -> Result<(), dreamvm_process::PendingWorkLimitError> {
        let limit = if cap == 0 {
            None
        } else {
            Some(dreamvm_process::PendingWorkLimit::new(cap)?)
        };
        self.state()
            .pending_work_defaults()
            .set_limit(dreamvm_process::PendingWorkKind::PendingSignals, limit);
        Ok(())
    }

    /// Current native-only pending-signal backstop.
    pub fn max_signal_queue_len(&self) -> u64 {
        self.state()
            .pending_work_defaults()
            .get()
            .pending_signals()
            .map(dreamvm_process::PendingWorkLimit::get)
            .unwrap_or(0)
    }

    fn enforce_pending_limits(&mut self) -> bool {
        let defaults = self.state().pending_work_defaults().get();
        if defaults.is_empty() && !self.has_pending_work_limited_residents() {
            return false;
        }
        let overloaded = if defaults.is_empty() {
            Self::collect_queue_overloads(self, self.pending_work_limited_pids().into_iter())
        } else {
            Self::collect_queue_overloads(self, self.resident_pids().into_iter())
        };
        for (pid, kind, cap) in &overloaded {
            let reason_atom = match kind {
                dreamvm_process::PendingWorkKind::PendingSignals => "signal_queue_overflow",
                dreamvm_process::PendingWorkKind::PendingMessages => "message_queue_overflow",
            };
            let reason = Term::tuple2(
                Term::atom(erly_symbols::Atom::known(reason_atom)),
                Term::int(i64::from(*cap)),
            );
            self.terminate_process(pid, ExitReason::Abnormal(reason));
        }
        !overloaded.is_empty()
    }

    fn collect_queue_overloads(
        kernel: &Self,
        pids: impl Iterator<Item = DreamPid>,
    ) -> Vec<(
        DreamPid,
        dreamvm_process::PendingWorkKind,
        dreamvm_process::PendingWorkLimit,
    )> {
        let defaults = kernel.state().pending_work_defaults();
        pids.filter_map(|pid| {
            kernel
                .with_resident(&pid, |process| {
                    let limits = defaults.effective(process.pending_work_limits());
                    limits
                        .pending_signals()
                        .filter(|limit| process.pending_signal_len() as u64 >= limit.get())
                        .map(|limit| {
                            (
                                process.pid.clone(),
                                dreamvm_process::PendingWorkKind::PendingSignals,
                                limit,
                            )
                        })
                        .or_else(|| {
                            limits
                                .pending_messages()
                                .filter(|limit| process.pending_message_len() as u64 >= limit.get())
                                .map(|limit| {
                                    (
                                        process.pid.clone(),
                                        dreamvm_process::PendingWorkKind::PendingMessages,
                                        limit,
                                    )
                                })
                        })
                })
                .flatten()
        })
        .collect()
    }

    /// Park briefly while waiting for local ingress.
    pub fn park_for_io_public(&mut self, max_wait_ms: u64) {
        if self.external_ingress_active.load(Ordering::Relaxed)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
            && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        {
            let ingress = Arc::clone(&self.external_ingress_notify);
            tokio::task::block_in_place(|| {
                handle.block_on(async move {
                    tokio::select! {
                        () = ingress.notified() => {}
                        () = tokio::time::sleep(Duration::from_millis(max_wait_ms)) => {}
                    }
                });
            });
        } else {
            std::thread::sleep(Duration::from_millis(max_wait_ms));
        }
    }

    /// Native shutdown has no OTP application-controller hooks to run.
    pub fn apply_kernel_shutdown_hooks_bounded(
        &mut self,
        _timeout_ms: &mut Option<u64>,
        _started: Instant,
        _fallback_ms: u64,
    ) -> bool {
        true
    }

    /// Native-only runtimes have no kernel application environment deadline.
    pub fn apply_kernel_shutdown_timeout(&self, _timeout_ms: &mut Option<u64>) {}

    /// Begin native shutdown by synchronously retiring every resident.
    ///
    /// A native-only runtime has no application-controller drain. Shutdown is
    /// therefore the same owner-thread halt sweep used by final kernel
    /// destruction: callbacks are skipped, but exact host/fiber payloads and
    /// resident bodies are destroyed under terminal containment.
    pub fn begin_shutdown_drain(&mut self) {
        if let Err(payload) = self.shutdown_residents_contained() {
            std::panic::resume_unwind(payload);
        }
    }

    /// Take one bounded host-ingress pass in scheduler order.
    pub(crate) fn take_host_ops(&mut self) -> Vec<HostOp> {
        let mut ops = Vec::new();
        if !self.external_ingress_active.load(Ordering::Relaxed) {
            ops.extend(self.host_op_rx.try_iter());
            return ops;
        }

        let mut external_taken = 0usize;
        loop {
            let mut progressed = false;
            if let Ok(op) = self.host_op_rx.try_recv() {
                ops.push(op);
                progressed = true;
            }
            if external_taken < EXTERNAL_INGRESS_BOUND
                && let Ok(op) = self.bounded_rx.try_recv()
            {
                ops.push(op);
                external_taken += 1;
                progressed = true;
            }
            if !progressed {
                break;
            }
        }
        ops
    }

    /// Accept a quiescence marker and fan its first round across the scheduler set.
    pub(crate) fn accept_quiescence_fence(&mut self, ack: dreamvm_node_substrate::QuiescenceAck) {
        let armed = if let Some(router) = &self.host_op_router {
            ack.arm_with_snapshot(router.senders.len(), || router.activity.snapshot())
        } else {
            ack.arm_with_snapshot(1, || vec![0].into_boxed_slice())
        };
        if armed && let Some(router) = &self.host_op_router {
            for (home, ((sender, notify), wake)) in router
                .senders
                .iter()
                .zip(&router.notifies)
                .zip(&router.quiescence_wakes)
                .enumerate()
            {
                if home != router.home
                    && sender
                        .send(HostOp::QuiescenceFence { ack: ack.clone() })
                        .is_ok()
                {
                    wake.store(true, Ordering::Release);
                    notify.notify_one();
                }
            }
        }
        self.pending_quiescence_acks.push(ack);
    }

    /// Complete a stable applied-quiescence round, or start another round when
    /// a scheduler routed new sibling work during the one that just finished.
    pub(crate) fn finish_quiescence_fences(&mut self) {
        for ack in std::mem::take(&mut self.pending_quiescence_acks) {
            let repeat = if let Some(router) = &self.host_op_router {
                ack.finish_round_with_snapshot(|| router.activity.snapshot())
            } else {
                ack.finish_round_with_snapshot(|| vec![0].into_boxed_slice())
            };
            if repeat {
                if let Some(router) = &self.host_op_router {
                    for ((sender, notify), wake) in router
                        .senders
                        .iter()
                        .zip(&router.notifies)
                        .zip(&router.quiescence_wakes)
                    {
                        if sender
                            .send(HostOp::QuiescenceFence { ack: ack.clone() })
                            .is_ok()
                        {
                            wake.store(true, Ordering::Release);
                            notify.notify_one();
                        }
                    }
                } else {
                    self.pending_quiescence_acks.push(ack.clone());
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn replace_bounded_ingress_for_test(
        &mut self,
        capacity: usize,
    ) -> tokio::sync::mpsc::Sender<HostOp> {
        let (sender, receiver) = tokio::sync::mpsc::channel(capacity);
        self.bounded_tx = sender.clone();
        self.bounded_rx = receiver;
        self.external_ingress_active.store(true, Ordering::Relaxed);
        sender
    }

    #[cfg(test)]
    pub(crate) fn bounded_ingress_len_for_test(&self) -> usize {
        self.bounded_rx.len()
    }

    fn drain_host_ops(&mut self) -> bool {
        let ops = self.take_host_ops();
        let progressed = !ops.is_empty();
        for op in ops {
            self.apply_host_op(op);
        }
        progressed
    }

    fn apply_host_op(&mut self, op: HostOp) {
        let op = match op {
            HostOp::Resident {
                subject,
                generation,
                op,
            } => {
                if self
                    .state()
                    .pid_directory_handle()
                    .directory_generation(&subject)
                    != Some(generation)
                    || !self.contains_resident(&subject)
                {
                    op.reject_process_gone();
                    return;
                }
                self.apply_host_op(op.into_host_op(subject));
                return;
            }
            op => op,
        };
        let Some(op) = self.route_substrate_timer_op(op) else {
            return;
        };
        match op {
            HostOp::Reply { from, to, msg } => {
                self.send(from, SendDest::LocalPid(to), msg.into_term())
            }
            HostOp::Send { from, dest, msg } => self.send(from, dest, msg.into_term()),
            HostOp::OffVmSend { from, dest, msg } => self.off_vm_send(from, dest, msg.into_term()),
            HostOp::LargestProcessMemory { requester, tag } => {
                let message = self.largest_local_process_memory_message(tag.into_term());
                self.send(requester.clone(), SendDest::LocalPid(requester), message);
            }
            HostOp::Register { name, pid } => {
                if let Ok(name) = self.atom_table.intern(name.as_str()) {
                    let _ = self.with_resident_ops(|residents| residents.register_name(name, pid));
                }
            }
            HostOp::Unregister { name } => {
                let _ = self.services.unregister_name(&AtomIndex::pack(name, 0, 0));
            }
            HostOp::TerminateLocal { pid, reason } => {
                if pid.local_parts(self.state().identity_domain()).is_none() {
                    return;
                }
                let reason = reason.map_or(ExitReason::Normal, |term| {
                    ExitReason::from_exit_term(term.into_term())
                });
                self.exit_process(&pid, reason);
            }
            HostOp::BeginHostedExit { pid, reason } => {
                if pid.local_parts(self.state().identity_domain()).is_none() {
                    return;
                }
                let reason = ExitReason::from_exit_term(reason.into_term());
                self.mark_hosted_exit(&pid, &reason);
            }
            HostOp::CompleteHostedExit { pid, reason } => {
                if pid.local_parts(self.state().identity_domain()).is_none() {
                    return;
                }
                if self.with_resident(&pid, |process| {
                    matches!(process.status, ProcessStatus::Exiting(_))
                }) != Some(true)
                {
                    return;
                }
                let reason = ExitReason::from_exit_term(reason.into_term());
                match self
                    .select_hosted_exit_completion(&pid, reason)
                    .expect("host completion retains exact terminal authority")
                {
                    ResidentTerminalStart::Ready(selected) => {
                        self.finish_selected_resident_terminal(selected)
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    ResidentTerminalStart::Prepared(prepared) => {
                        self.finish_prepared_selected_resident_terminal(prepared)
                    }
                    ResidentTerminalStart::Missing => {}
                    ResidentTerminalStart::Deferred => {
                        unreachable!("a host completion cannot defer again")
                    }
                }
            }
            HostOp::CompleteHostedExitOwned { pid } => {
                #[cfg(feature = "term-heap-kernel-migration")]
                if pid.local_parts(self.state().identity_domain()).is_some() {
                    match self
                        .select_hosted_exit_owned_completion(&pid)
                        .expect("owned host completion retains exact terminal authority")
                    {
                        ResidentTerminalStart::Prepared(prepared) => {
                            self.finish_prepared_selected_resident_terminal(prepared)
                        }
                        ResidentTerminalStart::Missing => {}
                        ResidentTerminalStart::Ready(_) | ResidentTerminalStart::Deferred => {
                            unreachable!(
                                "an owned host completion returns its prepared transaction"
                            )
                        }
                    }
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _ = pid;
            }
            HostOp::SupervisedHostTaskStopped { pid, role, outcome } => {
                if pid.local_parts(self.state().identity_domain()).is_none() {
                    return;
                }
                match self
                    .select_supervised_host_task_stopped(&pid, role, outcome)
                    .expect("a supervised host watcher retains exact terminal authority")
                {
                    ResidentTerminalStart::Ready(selected) => {
                        self.finish_selected_resident_terminal(selected)
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    ResidentTerminalStart::Prepared(prepared) => {
                        self.finish_prepared_selected_resident_terminal(prepared)
                    }
                    ResidentTerminalStart::Missing => {}
                    ResidentTerminalStart::Deferred => {}
                }
            }
            HostOp::Monitor {
                from,
                target,
                ref_,
                deferred,
                ack,
            } => {
                let Some(from_key) = self.local_pid_key(&from) else {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::ProcessGone));
                    }
                    return;
                };
                let outcome = if !self.resident_is_alive(&from) {
                    Err(ProcessEffectError::ProcessGone)
                } else if deferred {
                    match &target {
                        HostMonitorTarget::Pid(pid)
                            if pid.local_parts(self.state().identity_domain()).is_some() =>
                        {
                            Ok(ProcessEffectOutcome::Done)
                        }
                        HostMonitorTarget::Name(_) => Ok(ProcessEffectOutcome::Done),
                        HostMonitorTarget::Pid(_) => Err(ProcessEffectError::RemoteUnsupported),
                    }
                } else {
                    match target {
                        HostMonitorTarget::Pid(pid)
                            if pid.local_parts(self.state().identity_domain()).is_some() =>
                        {
                            if self
                                .with_resident_ops(|residents| {
                                    residents.monitor(&from, &pid, ref_.clone())
                                })
                                .is_none()
                            {
                                let pid_key = pid.clone();
                                self.deliver_immediate_pid_down(&from_key, &ref_, &pid_key);
                            }
                            Ok(ProcessEffectOutcome::Done)
                        }
                        HostMonitorTarget::Name(name) => {
                            let name = AtomIndex::pack(name, 0, 0);
                            if !self.monitor_by_name(&from, &name, ref_.clone()) {
                                self.with_resident_ops(|residents| {
                                    residents.deliver_immediate_named_down(
                                        &from_key, &ref_, &name, "noproc",
                                    );
                                });
                            }
                            Ok(ProcessEffectOutcome::Done)
                        }
                        HostMonitorTarget::Pid(pid) => {
                            if ack.is_none() {
                                self.deliver_immediate_pid_down_reason(
                                    &from_key,
                                    &ref_,
                                    &pid,
                                    "noconnection",
                                );
                                Ok(ProcessEffectOutcome::Done)
                            } else {
                                Err(ProcessEffectError::RemoteUnsupported)
                            }
                        }
                    }
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::CommitMonitor { from, target, ref_ } => {
                let Some(from_key) = self.local_pid_key(&from) else {
                    return;
                };
                if !self.resident_is_alive(&from) {
                    return;
                }
                match target {
                    HostMonitorTarget::Pid(pid)
                        if pid.local_parts(self.state().identity_domain()).is_some() =>
                    {
                        if self
                            .with_resident_ops(|residents| {
                                residents.monitor(&from, &pid, ref_.clone())
                            })
                            .is_none()
                        {
                            let pid_key = pid.clone();
                            self.deliver_immediate_pid_down(&from_key, &ref_, &pid_key);
                        }
                    }
                    HostMonitorTarget::Name(name) => {
                        let name = AtomIndex::pack(name, 0, 0);
                        if !self.monitor_by_name(&from, &name, ref_.clone()) {
                            self.with_resident_ops(|residents| {
                                residents.deliver_immediate_named_down(
                                    &from_key, &ref_, &name, "noproc",
                                );
                            });
                        }
                    }
                    HostMonitorTarget::Pid(_) => {}
                }
            }
            HostOp::Demonitor { from, ref_, ack } => {
                let Some(from_key) = self.local_pid_key(&from) else {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::ProcessGone));
                    }
                    return;
                };
                if !self.resident_is_alive(&from) {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::ProcessGone));
                    }
                    return;
                }
                let target = self
                    .with_resident(&from_key, |process| {
                        process.rare_opt()?.monitors_out.get(&ref_).cloned()
                    })
                    .flatten();
                let active = target.is_some();
                if let Some(target) = target {
                    self.with_resident_ops(|residents| {
                        residents.demonitor_target(
                            &from_key,
                            &target,
                            &dreamvm_process::MonitorRef(ref_),
                            false,
                        )
                    });
                }
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::Demonitored(active)));
                }
            }
            HostOp::Link {
                from,
                to,
                deferred,
                ack,
            } => {
                let Some(from_key) = self.local_pid_key(&from) else {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::ProcessGone));
                    }
                    return;
                };
                let Some(to_key) = self.local_pid_key(&to) else {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::RemoteUnsupported));
                    }
                    return;
                };
                let outcome = if !self.resident_is_alive(&from) {
                    Err(ProcessEffectError::ProcessGone)
                } else if deferred {
                    if self.resident_is_alive_observed(&to) {
                        let commit = from != to
                            && self
                                .with_resident(&from_key, |process| {
                                    process
                                        .rare_opt()
                                        .is_none_or(|rare| !rare.links.contains(&to))
                                })
                                .unwrap_or(true);
                        Ok(ProcessEffectOutcome::LinkPrepared { commit })
                    } else {
                        Err(ProcessEffectError::NoProcess)
                    }
                } else if self.with_resident_ops(|residents| residents.link(&from_key, &to_key)) {
                    Ok(ProcessEffectOutcome::Done)
                } else {
                    Err(ProcessEffectError::NoProcess)
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::CommitLink { from, to } => {
                let (Some(from_key), Some(to_key)) =
                    (self.local_pid_key(&from), self.local_pid_key(&to))
                else {
                    return;
                };
                if !self.resident_is_alive(&from) {
                    return;
                }
                if self.resident_is_alive_observed(&to)
                    && self.with_resident_ops(|residents| residents.link(&from_key, &to_key))
                {
                    return;
                }

                // Validation saw a live target, but it exited or already has a
                // fatal signal ahead of this commit.
                // Mirror OTP's link race: publish the source half, then deliver
                // a linked noproc exit. The link-active gate consumes that half
                // when the signal drains.
                self.with_resident_mut(&from_key, |process| {
                    process.rare_mut().links.insert(to.clone());
                    process.push_signal(Signal::Exit {
                        from: to,
                        reason: ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known(
                            "noproc",
                        ))),
                        link_exit: true,
                        normal_kills: false,
                        trace_token: None,
                        priority: false,
                    });
                });
            }
            HostOp::Unlink { from, to, ack } => {
                if from.local_parts(self.state().identity_domain()).is_none() {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::ProcessGone));
                    }
                    return;
                };
                if self.local_pid_key(&to).is_none() {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::RemoteUnsupported));
                    }
                    return;
                }
                let outcome = if !self.resident_is_alive(&from) {
                    Err(ProcessEffectError::ProcessGone)
                } else {
                    let _ = self.with_resident_ops(|residents| residents.unlink(&from, &to));
                    Ok(ProcessEffectOutcome::Done)
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::MonitorNodes { subscriber, ack } => {
                let subscriber = self.local_pid_key(&subscriber);
                let subscribed = subscriber.as_ref().and_then(|subscriber| {
                    self.with_resident_mut(subscriber, |process| {
                        process.flags.monitor_nodes_subscribe(
                            dreamvm_process::MonitorNodesOpts::NATIVE_FULL,
                        );
                        process.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                    })
                });
                if subscribed.is_some() {
                    ack.complete(Ok(ProcessEffectOutcome::NodeSnapshot(Vec::new())));
                } else {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                }
            }
            HostOp::TrapSignal { ack, .. } => {
                ack.complete(Err(ProcessEffectError::SignalUnsupported));
            }
            HostOp::Exit {
                from,
                to,
                reason,
                ack,
            } => {
                if self.local_pid_key(&from).is_none() {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::ProcessGone));
                    }
                    return;
                }
                let Some(to_key) = self.local_pid_key(&to) else {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::RemoteUnsupported));
                    }
                    return;
                };
                let outcome = if ack.is_some() && !self.resident_is_alive(&from) {
                    Err(ProcessEffectError::ProcessGone)
                } else {
                    let normal_kills = from == to;
                    if self.resident_is_alive(&to)
                        && self
                            .with_resident_mut(&to_key, |process| {
                                process.push_signal(Signal::Exit {
                                    from,
                                    reason: ExitReason::from_exit_term(reason.into_term()),
                                    link_exit: false,
                                    normal_kills,
                                    trace_token: None,
                                    priority: false,
                                });
                            })
                            .is_some()
                    {
                        self.queue_wakeup(to.clone());
                    }
                    Ok(ProcessEffectOutcome::Done)
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                deferred,
                ack,
            } => {
                let outcome = if deferred {
                    self.state_mut().prepare_native_timer_with_ref(
                        ref_,
                        &dest,
                        after_ms,
                        msg.into_term(),
                        wrapped,
                    )
                } else {
                    self.state_mut().arm_native_timer_with_ref(
                        ref_,
                        &dest,
                        after_ms,
                        msg.into_term(),
                        wrapped,
                    )
                }
                .map(|()| ProcessEffectOutcome::Done)
                .map_err(|_| ProcessEffectError::UnroutableDestination);
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
            }
            HostOp::CommitNativeTimer { ref_ } => {
                self.state_mut().commit_prepared_native_timer(&ref_);
            }
            HostOp::ArmSubstrateTimer {
                owner: _,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } => {
                let dest = Term::pid(dest);
                match self
                    .state_mut()
                    .arm_native_timer(&dest, after_ms, msg.into_term(), wrapped)
                {
                    Ok(ref_) => {
                        ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Armed(ref_))
                    }
                    Err(_) => ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Rejected),
                }
            }
            HostOp::CancelNativeTimer { ref_, ack } => {
                let remaining = self.state_mut().access_native_timer(&ref_, true);
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
                }
            }
            HostOp::CancelSubstrateTimer {
                owner: _,
                ref_,
                ack,
            } => {
                let remaining = self.state_mut().access_native_timer(&ref_, true);
                ack.complete(dreamvm_node_substrate::SubstrateTimerOutcome::Cancelled(
                    remaining,
                ));
            }
            HostOp::ReadNativeTimer { ref_, ack } => {
                let remaining = self.state_mut().access_native_timer(&ref_, false);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
            }
            HostOp::Call {
                alias,
                from,
                dest,
                envelope,
            } => {
                if alias.local_parts(self.state().identity_domain()).is_none() {
                    return;
                }
                let sender = self
                    .eval_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&alias);
                if let Some(sender) = sender {
                    let local_target = match &dest {
                        SendDest::LocalPid(pid) => Some(pid.clone()),
                        SendDest::LocalName(name) => self
                            .state()
                            .whereis_name(&AtomIndex::pack(name.clone(), 0, 0))
                            .and_then(|target| match target {
                                RegName::Pid(pid) => Some(pid),
                                RegName::Port(_) => None,
                            }),
                        SendDest::RemotePid(_)
                        | SendDest::RemoteName { .. }
                        | SendDest::AliasRef { .. }
                        | SendDest::LocalAliasRef { .. } => {
                            self.state_mut().insert_channel_alias(alias, sender);
                            self.send(from, dest, envelope.into_term());
                            return;
                        }
                    };
                    let Some(target) = local_target else {
                        sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
                        return;
                    };
                    if target.local_parts(self.state().identity_domain()).is_none() {
                        sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
                        return;
                    }
                    match self.state_mut().insert_monitored_channel_alias(
                        alias,
                        target.clone(),
                        sender,
                    ) {
                        Ok(()) => {
                            // `from` is EvalHandle's synthetic envelope identity,
                            // not a resident executing process. The admitted
                            // local call already resolved and monitored `target`,
                            // so use the explicit off-VM delivery seam rather
                            // than weakening ordinary BEAM send residency.
                            self.deliver_off_vm_send(&target, &envelope.into_term());
                        }
                        Err(sender) => {
                            sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")))
                        }
                    }
                }
            }
            HostOp::Wait {
                alias,
                watcher: _,
                target,
            } => {
                if alias.local_parts(self.state().identity_domain()).is_none() {
                    return;
                }
                let sender = self
                    .eval_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&alias);
                if let Some(sender) = sender {
                    if target.local_parts(self.state().identity_domain()).is_none() {
                        sender.server_down(Term::atom(erly_symbols::Atom::known("noconnection")));
                        return;
                    }
                    if let Err(sender) = self
                        .state_mut()
                        .insert_monitored_channel_alias(alias, target, sender)
                    {
                        sender.server_down(Term::atom(erly_symbols::Atom::known("noproc")));
                    }
                }
            }
            HostOp::CancelChannelAlias { alias } => {
                self.eval_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&alias);
                let _ = self.state_mut().take_channel_alias(&alias);
            }
            HostOp::QuiescenceFence { ack } => self.accept_quiescence_fence(ack),
            HostOp::Eval { alias, .. } => {
                self.eval_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&alias);
            }
            HostOp::SpawnReply { .. }
            | HostOp::ApplyMfa { .. }
            | HostOp::ApplyMfaNative { .. }
            | HostOp::ApplyFunNative { .. } => {
                tracing::warn!("ignored BEAM-only host operation in native process kernel");
            }
            HostOp::Resident { .. } => {
                unreachable!("resident effects are generation-validated before lowering")
            }
        }
    }

    pub(crate) fn largest_local_process_memory_message(&self, tag: Term) -> Term {
        let largest = self.largest_local_process_memory().map_or_else(
            || Term::atom(erly_symbols::Atom::known("undefined")),
            |(pid, bytes)| {
                Term::tuple2(
                    Term::pid(pid),
                    Term::int(i64::try_from(bytes).unwrap_or(i64::MAX)),
                )
            },
        );
        Term::tuple2(tag, largest)
    }

    pub(crate) fn largest_local_process_memory(&self) -> Option<(DreamPid, usize)> {
        self.resident_pids()
            .into_iter()
            .filter_map(|pid| {
                self.with_resident(&pid, |process| {
                    (process.pid.clone(), process.memory_bytes())
                })
            })
            .max_by(|(left_pid, left_bytes), (right_pid, right_bytes)| {
                left_bytes.cmp(right_bytes).then_with(|| {
                    (right_pid.id(), right_pid.serial()).cmp(&(left_pid.id(), left_pid.serial()))
                })
            })
    }

    fn send(&mut self, from: DreamPid, dest: SendDest, msg: Term) {
        let Some(from_key) = self.local_pid_key(&from) else {
            return;
        };
        let target = match dest {
            SendDest::LocalPid(pid) => Term::pid(pid),
            SendDest::LocalName(name) => Term::atom(name),
            SendDest::LocalAliasRef { alias_ref } => Term::reference(alias_ref),
            SendDest::RemotePid(_) | SendDest::RemoteName { .. } | SendDest::AliasRef { .. } => {
                tracing::warn!("remote send rejected by native process kernel");
                return;
            }
        };
        let _ = self
            .with_resident_ops(|residents| residents.deliver_send(&from_key, &target, &msg, true));
    }

    fn off_vm_send(&mut self, from: DreamPid, dest: SendDest, msg: Term) {
        if from.local_parts(self.state().identity_domain()).is_none() {
            return;
        }
        let target = match dest {
            SendDest::LocalPid(pid) => Some(pid),
            SendDest::LocalName(name) => self
                .state()
                .whereis_name(&AtomIndex::pack(name, 0, 0))
                .and_then(|target| match target {
                    RegName::Pid(pid) => Some(pid),
                    RegName::Port(_) => None,
                }),
            SendDest::LocalAliasRef { alias_ref } => {
                self.deliver_external_alias(&alias_ref, msg, None, false);
                return;
            }
            SendDest::RemotePid(_) | SendDest::RemoteName { .. } | SendDest::AliasRef { .. } => {
                tracing::warn!("remote or alias send rejected by native process kernel");
                return;
            }
        };
        if let Some(target) = target {
            self.deliver_off_vm_send(&target, &msg);
        }
    }

    pub(crate) fn take_queries(&mut self) -> Vec<SubstrateQuery> {
        self.query_rx.try_iter().collect()
    }

    fn drain_queries(&mut self) -> bool {
        let queries = self.take_queries();
        let progressed = !queries.is_empty();
        for query in queries {
            match query {
                SubstrateQuery::RustlerNifSend {
                    caller,
                    target,
                    msg,
                    reply,
                } => {
                    #[cfg(feature = "beam")]
                    let delivered = self.with_resident_ops(|residents| {
                        dreamvm_bif_erlang::trace::execute_nif_send(
                            residents,
                            &caller,
                            &target,
                            msg.into_term(),
                        )
                    });
                    #[cfg(not(feature = "beam"))]
                    let delivered = {
                        let _ = (caller, target, msg);
                        false
                    };
                    let _ = reply.send(delivered);
                }
                SubstrateQuery::IsProcessAlive { pid, reply } => {
                    let alive = pid.local_parts(self.services.identity_domain()).is_some()
                        && self.with_resident_ops(|residents| residents.is_alive(&pid));
                    let _ = reply.send(alive);
                }
                SubstrateQuery::CanonicalLocalPid { pid, reply } => {
                    let canonical = self.services.canonical_local_pid(&pid);
                    let _ = reply.send(canonical);
                }
                SubstrateQuery::Whereis { name, reply } => {
                    let pid = match self.services.whereis_name(&AtomIndex::pack(name, 0, 0)) {
                        Some(dreamvm_process::RegName::Pid(pid)) => Some(pid),
                        _ => None,
                    };
                    let _ = reply.send(pid);
                }
                SubstrateQuery::Registered { reply } => {
                    let _ = reply.send(self.services.registered_atoms());
                }
                SubstrateQuery::Nodes { reply } => {
                    let _ = reply.send(Vec::new());
                }
                SubstrateQuery::ProcessSummary { pid, reply } => {
                    let summary =
                        self.with_resident_ops(|residents| residents.process_summary(&pid));
                    let _ = reply.send(summary);
                }
                SubstrateQuery::Memory { reply } => {
                    let _ = reply.send(self.resident_memory_stats());
                }
                SubstrateQuery::MemoryPart { aggregation } => {
                    aggregation.contribute(self.resident_memory_stats());
                }
                SubstrateQuery::LargestProcessMemoryPart { pid, aggregation } => {
                    let Some(pid_key) = self.local_pid_key(&pid) else {
                        aggregation.unavailable();
                        continue;
                    };
                    let bytes =
                        self.with_resident(&pid_key, dreamvm_process::Process::memory_bytes);
                    aggregation.contribute(pid, bytes);
                }
                SubstrateQuery::KillProcess { pid, reply } => {
                    if self.local_pid_key(&pid).is_none() {
                        let _ = reply.send(false);
                        continue;
                    }
                    let alive = self.resident_is_alive(&pid);
                    if alive {
                        self.exit_process(&pid, ExitReason::Kill);
                    }
                    let _ = reply.send(alive);
                }
                SubstrateQuery::BreakInfo { reply, .. } => {
                    let _ = reply.send("native DREAM process kernel\n".into());
                }
                SubstrateQuery::ProcessKillerList { reply } => {
                    let _ = reply.send(Vec::new());
                }
                SubstrateQuery::ProcessListPart { aggregation } => {
                    aggregation.contribute(Vec::new());
                }
                SubstrateQuery::SystemInfoPart { aggregation } => {
                    aggregation.contribute(Default::default());
                }
                SubstrateQuery::BreakInfoPart { aggregation, .. } => {
                    aggregation.contribute(Vec::new());
                }
            }
        }
        progressed
    }

    pub(crate) fn take_spawn_child_requests(&mut self) -> Vec<SpawnChildRequest> {
        self.spawn_child_rx.try_iter().collect()
    }

    #[cfg(not(feature = "beam"))]
    fn drain_spawn_requests(&mut self) -> bool {
        let requests = self.take_spawn_child_requests();
        let progressed = !requests.is_empty();
        let cleanup = self.spawn_child_tx.clone();
        for request in requests {
            match request.into_kind() {
                crate::spawn_child::SpawnChildRequestKind::Admit {
                    opts,
                    builder,
                    runtime_receiver,
                    ready_link,
                    ready_link_witness,
                    requester,
                    reply,
                } => {
                    let Ok(reply) = reply.try_accept() else {
                        continue;
                    };
                    let ready_link = match crate::spawn_child::resolve_child_request_link(
                        self,
                        requester.as_deref(),
                        ready_link,
                        ready_link_witness,
                    ) {
                        Ok(ready_link) => ready_link,
                        Err(error) => {
                            let _ = reply.send(Err(Box::new(error)));
                            continue;
                        }
                    };
                    let mut admission = match crate::ChildAdmission::new(self, opts, ready_link) {
                        Ok(admission) => admission,
                        Err(error) => {
                            let _ = reply.send(Err(Box::new(error)));
                            continue;
                        }
                    };
                    let built = {
                        let _caught = dreamvm_resources::CaughtDispatch::new();
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            builder(&mut admission, runtime_receiver)
                        }))
                    };
                    let result = match built {
                        Ok(Ok(seat)) => admission.accept(seat, cleanup.clone()),
                        Ok(Err(error)) => {
                            admission.abort();
                            drop(admission);
                            Err(error)
                        }
                        Err(payload) => {
                            admission.abort();
                            drop(admission);
                            let message = payload
                                .downcast_ref::<&str>()
                                .map(|s| (*s).to_owned())
                                .or_else(|| payload.downcast_ref::<String>().cloned())
                                .unwrap_or_else(|| "non-string panic payload".to_owned());
                            let message =
                                dreamvm_resources::truncate_panic_message(&message).to_owned();
                            Err(Box::new(crate::ChildFactoryPanic::new(message))
                                as crate::ChildSpawnError)
                        }
                    };
                    if let Err(result) = reply.send(result)
                        && let Ok(receipt) = *result
                    {
                        let (pid, generation, close) = receipt.disarm_for_immediate_close();
                        if self
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation)
                        {
                            self.terminate_process(&pid, close.reason().into_exit_reason());
                        }
                        close.complete();
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::Close {
                    pid,
                    generation,
                    kind,
                    reason,
                    ticket,
                } => {
                    if let Some(selected) = self
                        .select_startup_close_request(
                            &pid,
                            generation,
                            kind,
                            reason.into_exit_reason(),
                            &ticket,
                        )
                        .expect("a matching startup close retains its exact terminal authority")
                    {
                        self.finish_selected_resident_terminal(selected);
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::Activate {
                    pid,
                    generation,
                    kind,
                    drive_gate,
                    runtime_slot,
                    reply,
                } => {
                    let mut owner_close = if reply.is_closed() {
                        runtime_slot
                            .claim_close_for_owner(crate::spawn_child::ChildCloseReason::Kill)
                    } else {
                        let result = match runtime_slot.run_while_armed(|| {
                            crate::spawn_child::activate_child(
                                self,
                                &pid,
                                generation,
                                kind,
                                &drive_gate,
                            )
                        }) {
                            Some(Ok(())) => Ok(crate::spawn_child::ChildActivationClaim::new(
                                pid.clone(),
                                generation,
                                kind,
                                drive_gate,
                                runtime_slot.clone(),
                            )),
                            Some(Err(_)) => Err(crate::ChildReadyError::ActivationFailed),
                            None => Err(crate::ChildReadyError::StartupTerminated),
                        };
                        let mut close = result
                            .is_err()
                            .then(|| {
                                runtime_slot.claim_close_for_owner(
                                    crate::spawn_child::ChildCloseReason::Kill,
                                )
                            })
                            .flatten();
                        match reply.send(result) {
                            Ok(()) => {}
                            Err(Ok(mut claim)) => {
                                close = claim.disarm_for_immediate_close().or(close);
                            }
                            Err(Err(_)) => {}
                        }
                        close
                    };
                    if let Some(close) = owner_close.take() {
                        if self
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation)
                        {
                            self.terminate_process(&pid, close.reason().into_exit_reason());
                        }
                        close.complete();
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::ReleaseDrive {
                    pid,
                    generation,
                    kind,
                    drive_gate,
                } => {
                    if drive_gate.is_released() {
                        let _ = crate::spawn_child::release_child_drive(
                            self,
                            &pid,
                            generation,
                            kind,
                            &drive_gate,
                        );
                    } else if crate::spawn_child::child_drive_gate_matches(
                        self,
                        &pid,
                        generation,
                        kind,
                        &drive_gate,
                    ) {
                        let _ = cleanup.send(SpawnChildRequest::release_drive(
                            pid, generation, kind, drive_gate,
                        ));
                    }
                }
                crate::spawn_child::SpawnChildRequestKind::ReleaseStartupWait {
                    pid,
                    generation,
                    kind,
                } => {
                    let _ = crate::spawn_child::release_child_startup_wait(
                        self, &pid, generation, kind,
                    );
                }
                crate::spawn_child::SpawnChildRequestKind::FinishReady {
                    pid,
                    generation,
                    link_to,
                    runtime_slot,
                    reply,
                } => {
                    let current = self
                        .state()
                        .pid_directory_handle()
                        .directory_generation(&pid)
                        == Some(generation);
                    if reply.is_closed() {
                        if let Some(close) = runtime_slot
                            .claim_close_for_owner(crate::spawn_child::ChildCloseReason::Kill)
                        {
                            if current {
                                self.terminate_process(&pid, close.reason().into_exit_reason());
                            }
                            close.complete();
                        }
                        continue;
                    }
                    let mut terminal = crate::spawn_child::finish_child_ready(
                        self,
                        pid.clone(),
                        generation,
                        link_to,
                        runtime_slot,
                    );
                    if let Some(close) = terminal.take_failure_close() {
                        if self
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation)
                        {
                            self.terminate_process(&pid, close.reason().into_exit_reason());
                        }
                        close.complete();
                    }
                    if let Some(close) = terminal.acknowledge(reply) {
                        if self
                            .state()
                            .pid_directory_handle()
                            .directory_generation(&pid)
                            == Some(generation)
                        {
                            self.terminate_process(&pid, close.reason().into_exit_reason());
                        }
                        close.complete();
                    }
                }
            }
        }
        progressed
    }

    #[cfg(feature = "beam")]
    fn drain_spawn_requests(&mut self) -> bool {
        false
    }

    fn drain_native_signals(&mut self) -> bool {
        let pids: Vec<_> = self
            .rust_host_pids()
            .into_iter()
            .chain(self.fibers.keys().cloned())
            .collect();
        let mut progressed = false;
        for pid in &pids {
            progressed |= self.drain_native_process_signals(pid);
        }
        let defaults = self.state().pending_work_defaults().get();
        let candidates = if defaults.pending_messages().is_some() {
            pids
        } else if !self.has_pending_work_limited_residents() {
            return progressed;
        } else {
            self.pending_work_limited_pids()
                .into_iter()
                .filter_map(|limited| pids.iter().find(|native| *native == &limited).cloned())
                .collect()
        };
        // A folded signal can become a mailbox message. Recheck only the
        // native homes selected by VM policy or a process-local constraint. With
        // unbounded defaults, ordinary native homes do no post-fold work.
        let overloaded: Vec<_> = candidates
            .into_iter()
            .filter_map(|pid| {
                self.with_resident(&pid, |process| {
                    let limit = defaults
                        .tightened_with(process.pending_work_limits())
                        .pending_messages()?;
                    (process.pending_message_len() as u64 >= limit.get())
                        .then_some((process.pid.clone(), limit))
                })
                .flatten()
            })
            .collect();
        for (pid, limit) in overloaded {
            let reason = Term::tuple2(
                Term::atom(erly_symbols::Atom::known("message_queue_overflow")),
                Term::int(i64::from(limit)),
            );
            self.terminate_process(&pid, ExitReason::Abnormal(reason));
            progressed = true;
        }
        progressed
    }

    /// Fold queued signals into one native process in unified-inbox order.
    ///
    /// Besides lifecycle bookkeeping, a BEAM-capable kernel executes system
    /// tasks here for processes that have no interpreter loop of their own.
    pub(crate) fn drain_native_process_signals(&mut self, resident_pid: &DreamPid) -> bool {
        let Some(pid_key) = self.local_pid_key(resident_pid) else {
            return false;
        };
        let Some(resident_pid) = self.resident_pid(resident_pid) else {
            return false;
        };
        let pid = &pid_key;
        // One handle for the whole drain: the exit-signal and port-exit arms
        // need the atom table inside a scoped resident visit, and a visit holds
        // the owner for its duration. One refcount bump per drain call, not per
        // signal.
        let atom_table = Arc::clone(&self.atom_table);
        let mut progressed = false;
        loop {
            // A socket can be handed to a Rust host, lifecycle-only process, or
            // fiber. Those owners have no Dispatcher slot, so advance the same
            // arrival-positioned HTTP charlist builder here. One invocation
            // performs at most one bounded slice; the scheduler wrapper
            // re-publishes a wake while construction remains.
            let deferred = self
                .with_resident_mut(pid, |process| {
                    process.inbox.take_next_deferred_message_signal()
                })
                .flatten();
            if let Some((index, id)) = deferred {
                progressed = true;
                #[cfg(feature = "unsafe-arena")]
                #[allow(unsafe_code)]
                let arena_guard = self.with_resident_mut(pid, |process| {
                    // SAFETY: this owner-thread drain exclusively owns the
                    // parked process for the duration of the builder slice.
                    unsafe { process.heap.install_arena() }
                });
                let step = self
                    .with_resident_mut(pid, |process| process.resume_deferred_message_builder(id))
                    .flatten();
                #[cfg(feature = "unsafe-arena")]
                drop(arena_guard);
                match step {
                    Some(dreamvm_error::DeferredMessageBuildStep::Yielded { reductions }) => {
                        self.with_resident_mut(pid, |process| {
                            process.reductions =
                                process.reductions.saturating_add(u64::from(reductions));
                            process
                                .inbox
                                .restore_signal_in_place(index, Signal::DeferredMessage { id });
                        });
                        break;
                    }
                    Some(dreamvm_error::DeferredMessageBuildStep::Complete {
                        messages,
                        reductions,
                        off_heap,
                    }) => {
                        let traces = messages.clone();
                        self.with_resident_mut(pid, |process| {
                            process.reductions =
                                process.reductions.saturating_add(u64::from(reductions));
                            process.finish_deferred_message_builder(id);
                            process
                                .inbox
                                .convert_signal_in_place_many(index, messages, off_heap);
                        });
                        for message in &traces {
                            self.with_resident_ops(|residents| {
                                residents.trace_message_enqueued(pid, message);
                            });
                        }
                        if reductions > 0 {
                            break;
                        }
                        continue;
                    }
                    None => {
                        self.with_resident_mut(pid, |process| {
                            process.discard_signal_slot(index);
                        });
                        continue;
                    }
                }
            }
            let signal = self
                .with_resident_mut(pid, dreamvm_process::Process::next_signal)
                .flatten();
            let Some(signal) = signal else { break };
            progressed = true;
            match signal {
                Signal::Down {
                    ref_id,
                    object,
                    reason,
                } => {
                    let still_subscribed = self
                        .with_resident(pid, |process| {
                            process
                                .rare_opt()
                                .is_some_and(|rare| rare.monitors_out.contains_key(&ref_id))
                        })
                        .unwrap_or(false);
                    if still_subscribed {
                        let message = down_message_with_object(
                            &ref_id,
                            object.into_term(),
                            reason,
                            &self.atom_table,
                        );
                        let deactivate_alias = self
                            .with_resident_mut(pid, |process| {
                                let rare = process.rare_mut();
                                // DOWN is one-shot: the monitor and its EEP-76
                                // priority mark leave together. `monitor(Target,
                                // [priority])` puts the mark on the observer's own
                                // half, and the DOWN it produces is inserted into
                                // the priority prefix rather than at the mailbox
                                // tail (OTP `erts_proc_sig_handle_monitor_down`).
                                rare.monitors_out.remove(&ref_id);
                                let priority = rare.priority_monitors_out.remove(&ref_id);
                                let deactivate_alias =
                                    rare.alias_monitors_out.remove(&ref_id).is_some();
                                if priority {
                                    process.push_priority_msg_token(
                                        message.clone(),
                                        dreamvm_process::MsgToken::Undefined,
                                    );
                                } else {
                                    process.push_with_token(message.clone(), None);
                                }
                                deactivate_alias
                            })
                            .unwrap_or(false);
                        if deactivate_alias {
                            self.state_mut().remove_alias(&ref_id);
                        }
                        self.with_resident_ops(|residents| {
                            residents.trace_message_enqueued(pid, &message);
                        });
                    }
                }
                Signal::Exit {
                    from,
                    reason,
                    link_exit,
                    normal_kills,
                    trace_token,
                    priority: alias_priority,
                } => {
                    if from.local_parts(self.state().identity_domain()).is_none() {
                        continue;
                    }
                    let cascade_reason = if reason.is_kill() && !link_exit {
                        ExitReason::Abnormal(Term::from(
                            self.atom_table.intern("killed").expect("atom capacity"),
                        ))
                    } else if reason.is_normal() {
                        ExitReason::Normal
                    } else if reason.is_kill() {
                        ExitReason::Kill
                    } else {
                        ExitReason::Abnormal(reason.term_clone(&self.atom_table))
                    };
                    // EEP-76 priority has two independent sources, and the
                    // interpreter drain reads both: `alias_priority`, carried on
                    // the signal for an `exit(PrioAlias, R, [priority])`, and the
                    // receiver's own `priority_links` for a `link(Peer,
                    // [priority])`. OTP reads the prio bit in the alias-exit and
                    // link-exit branches of `erts_proc_sig_handle_exit`.
                    let mut link_priority = false;
                    let died = {
                        if link_exit {
                            // A link-propagated exit only applies while the link
                            // is ACTIVE. OTP ignores and destroys the signal both
                            // when the link is gone and when this process has
                            // called `unlink` and is awaiting the ack: that is
                            // the unlink-before-kill invariant, without which a
                            // `kill` walking back over a severed link kills the
                            // unlinker and cascades onto its other links.
                            let gate = self.with_resident_mut(pid, |process| {
                                let rare = process.rare_mut();
                                let unlinking = rare.links_unlinking.contains_key(&from);
                                let had_link = rare.links.remove(&from);
                                let priority = rare.priority_links.remove(&from);
                                if !had_link || unlinking {
                                    // The peer is dead, so no UnlinkAck can ever
                                    // arrive; drop the in-flight bookkeeping too.
                                    rare.links_unlinking.remove(&from);
                                    return (false, priority);
                                }
                                (true, priority)
                            });
                            let Some((active, priority)) = gate else {
                                continue;
                            };
                            link_priority = priority;
                            if !active {
                                continue;
                            }
                        }
                        let priority = link_priority || alias_priority;
                        // A fatal delivery changes the process scheduling
                        // state to Exiting. Use the ResidentOwner write so the
                        // Store derives and publishes the resulting exact
                        // disposition instead of restoring the resident's old
                        // lane membership around that transition.
                        let died = self.with_resident_owner(|owner| {
                            ResidentOwner::with_resident_mut(owner, pid, |process| {
                                SignalDispatch::deliver_exit_signal_with_token(
                                    process,
                                    &from,
                                    reason,
                                    link_exit,
                                    normal_kills,
                                    &atom_table,
                                    dreamvm_process::ExitEnvelope {
                                        trace_token,
                                        priority,
                                    },
                                )
                            })
                        });
                        let Some(died) = died else {
                            break;
                        };
                        died
                    };
                    if died {
                        self.exit_process(&resident_pid, cascade_reason);
                    }
                }
                Signal::PortExit { from, reason } => {
                    let reason_term = reason.term_clone(&self.atom_table);
                    let trapping = self
                        .with_resident(pid, |process| process.flags.trap_exit)
                        .unwrap_or(false);
                    if trapping {
                        let message = Term::tuple(vec![
                            Term::atom_indexed(
                                self.atom_table.intern("EXIT").expect("atom capacity"),
                            ),
                            Term::port(from),
                            reason_term,
                        ]);
                        self.with_resident_mut(pid, |process| {
                            process.push_with_nil_token(message.clone());
                        });
                        self.with_resident_ops(|residents| {
                            residents.trace_message_enqueued(pid, &message);
                        });
                    } else if !reason.is_normal() {
                        self.exit_process(&resident_pid, reason);
                    }
                }
                Signal::Monitor {
                    ref_id,
                    by,
                    registered_name,
                } => {
                    // Distribution ingress has already classified remote
                    // relationship sources. Retain that external provenance;
                    // only the resident target needs this kernel's authority.
                    self.with_resident_mut(pid, |process| {
                        process.record_incoming_monitor(ref_id, by, registered_name);
                    });
                }
                Signal::Demonitor { ref_id } => {
                    self.with_resident_mut(pid, |process| {
                        process.remove_incoming_monitor(&ref_id);
                    });
                }
                Signal::Link { from } => {
                    self.with_resident_mut(pid, |process| {
                        process.rare_mut().links.insert(from);
                    });
                }
                Signal::Unlink { from, id } => {
                    let unlinking_back = self
                        .with_resident(pid, |process| {
                            process
                                .rare_opt()
                                .is_some_and(|rare| rare.links_unlinking.contains_key(&from))
                        })
                        .unwrap_or(false);
                    if !unlinking_back {
                        self.with_resident_mut(pid, |process| {
                            let rare = process.rare_mut();
                            rare.links.remove(&from);
                            rare.priority_links.remove(&from);
                        });
                    }

                    let ack = dreamvm_resources::cross_sched::CrossSchedSignal::UnlinkAck {
                        target: from.clone(),
                        from: resident_pid.clone(),
                        id,
                    };
                    if !self.home_is_local(&from) && self.try_route_cross_sched(ack) {
                        continue;
                    }
                    let from_key = from.clone();
                    let should_wake = self
                        .with_resident_mut(&from_key, |process| {
                            process.push_signal(Signal::UnlinkAck {
                                from: resident_pid.clone(),
                                id,
                            });
                            process.status == ProcessStatus::Waiting
                        })
                        .unwrap_or(false);
                    if should_wake {
                        self.queue_wakeup(from.clone());
                    }
                }
                Signal::UnlinkAck { from, id } => {
                    self.with_resident_mut(pid, |process| {
                        let pending_id = process
                            .rare_opt()
                            .and_then(|rare| rare.links_unlinking.get(&from).copied());
                        if pending_id == Some(id) {
                            let rare = process.rare_mut();
                            rare.links.remove(&from);
                            rare.links_unlinking.remove(&from);
                            rare.priority_links.remove(&from);
                        }
                    });
                }
                #[cfg(feature = "beam")]
                Signal::SystemTask {
                    request_id,
                    requester,
                    kind,
                } => self.serve_taskless_system_task(pid, requester, request_id, kind),
                #[cfg(feature = "term-heap-kernel-migration")]
                Signal::IsProcessAlive { ack } => ack.complete(true),
                _ => {}
            }
        }
        progressed
    }

    /// Execute a system task for a process that has lifecycle state but no
    /// interpreter `Task`.
    ///
    /// This is called from the ordinary native signal drain after all older
    /// signals have been applied. Continuing that same drain afterwards keeps
    /// later signals behind the completed operation. It is the task-less
    /// counterpart of OTP's `execute_sys_tasks`: result delivery is causally
    /// after the requested work.
    #[cfg(feature = "beam")]
    fn serve_taskless_system_task(
        &mut self,
        pid: &DreamPid,
        requester: DreamPid,
        request_id: Term,
        kind: SystemTaskKind,
    ) {
        let (tag, result) = match kind {
            SystemTaskKind::GarbageCollect { mode } => {
                match self.collect_taskless_process(pid, mode) {
                    Ok(Some(stats)) => {
                        self.gc_accounting.record(&stats);
                        ("garbage_collect", true)
                    }
                    Ok(None) => return,
                    Err(_opaque_native_owner) => ("garbage_collect", false),
                }
            }
            SystemTaskKind::CheckProcessCode { .. } => {
                // No interpreter task means no instruction pointer, stack, or
                // native frame can refer to an old module generation.
                ("check_process_code", false)
            }
        };
        let reply = Term::tuple(vec![
            Term::atom(erly_symbols::Atom::from_utf8(tag.as_bytes()).expect("static atom")),
            request_id,
            Term::atom(
                erly_symbols::Atom::from_utf8(if result { b"true" } else { b"false" })
                    .expect("static atom"),
            ),
        ]);
        let _ = self.with_resident_owner(|owner| {
            ResidentOwner::deliver_send(owner, pid, &Term::pid(requester), &reply, true)
        });
    }

    /// Collect the state owned by a process with no interpreter frame.
    #[cfg(feature = "beam")]
    pub(crate) fn collect_parked_beam_process(
        &mut self,
        pid: &DreamPid,
        mode: dreamvm_process::GcRequest,
    ) -> Result<Option<(dreamvm_gc::GcStats, u32)>, TasklessGcBlock> {
        let (state, residents, absence) = self.split_resident_gc_owner(pid)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("parked BEAM GC observes coherent resident authority")
        else {
            return Ok(None);
        };
        lease
            .prevalidate_gc_root_scope()
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        let state_roots = state.gc_root_authorities();
        let native_owner = TaskNativeOwnerAuthority { absence };
        let stats = lease
            .with_active_beam(|scope| {
                let (task, store, mut resident) = scope.into_parts();
                let requested_mode = resident.process_mut().take_gc_request()?;
                debug_assert_eq!(requested_mode, mode);
                let x_extent = task.interp.x_regs.len();
                let y_extent = task.interp.y_stack.len();
                let root_plan =
                    RootCountPlan::running(resident.process(), &task.interp, x_extent, y_extent);
                let root_authorities = BeamResidentRootAuthorities {
                    state: state_roots,
                    store,
                };
                let mut task = task.split_gc_roots();
                let (process_heap, scope) = RootScope::split_running(
                    resident.process_mut(),
                    &mut task,
                    native_owner,
                    x_extent,
                    y_extent,
                    root_authorities,
                );
                let mut inventory = RootInventory::collect(scope, root_plan)
                    .expect("the immutable parked root plan must match enumeration");

                #[cfg(not(feature = "unsafe-arena"))]
                for root in inventory.rootset().iter() {
                    process_heap.alloc(root.clone());
                }

                let hook = dreamvm_gc::ForceCloseResourceDropHook;
                let collected = match requested_mode {
                    dreamvm_process::GcRequest::Minor => {
                        process_heap.gc_minor_roots(inventory.rootset_mut(), Some(&hook))
                    }
                    dreamvm_process::GcRequest::Major => {
                        process_heap.gc_major_roots(inventory.rootset_mut(), Some(&hook))
                    }
                };
                let reductions = u32::try_from(collected.reduction_cost()).unwrap_or(u32::MAX);

                #[cfg(feature = "unsafe-arena")]
                {
                    dreamvm_gc::arm_alloc_pressure_cap(
                        process_heap.young_limit(),
                        process_heap.young_len(),
                    );
                    dreamvm_gc::set_stack_words(task.interp.stack_words);
                }
                Some((collected, reductions))
            })
            .map_err(|_| TasklessGcBlock::NotBeam)?;
        lease
            .restore_origin()
            .expect("parked BEAM GC restores exact resident membership");
        Ok(stats)
    }

    /// Collect the state owned by a process with no interpreter frame.
    #[cfg(feature = "beam")]
    fn collect_taskless_process(
        &mut self,
        pid: &DreamPid,
        mode: dreamvm_process::GcRequest,
    ) -> Result<Option<dreamvm_gc::GcStats>, TasklessGcBlock> {
        let (state, residents, absence) = self.split_resident_gc_owner(pid)?;
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("taskless GC observes coherent resident authority")
        else {
            return Ok(None);
        };
        let state_roots = state.gc_root_authorities();
        let native_owner = TasklessNativeOwnerAuthority { absence };
        let stats = lease
            .with_taskless_gc_scope(|process, store| {
                let root_authorities = TasklessResidentRootAuthorities {
                    state: state_roots,
                    store,
                };
                let root_plan = RootCountPlan::taskless(process);
                let (process_heap, scope) =
                    RootScope::split_taskless(process, root_authorities, native_owner);
                let mut inventory = RootInventory::collect(scope, root_plan)
                    .expect("the immutable taskless root plan must match enumeration");

                // The safe collector stores snapshots in the process heap; the
                // arena collector already owns the cells and rewrites these slots.
                #[cfg(not(feature = "unsafe-arena"))]
                for root in inventory.rootset().iter() {
                    process_heap.alloc(root.clone());
                }

                let hook = dreamvm_gc::ForceCloseResourceDropHook;
                match mode {
                    dreamvm_process::GcRequest::Minor => {
                        process_heap.gc_minor_roots(inventory.rootset_mut(), Some(&hook))
                    }
                    dreamvm_process::GcRequest::Major => {
                        process_heap.gc_major_roots(inventory.rootset_mut(), Some(&hook))
                    }
                }
            })
            .map_err(|_| TasklessGcBlock::NotTaskless)?;
        lease
            .restore_origin()
            .expect("taskless GC restores exact resident membership");
        Ok(Some(stats))
    }

    /// Borrow the resident-independent scheduler state.
    ///
    /// This is the half of the kernel that owns no resident: PID directory,
    /// identity, registries, timers, distribution queues. It is separated so
    /// that a consumer which needs none of the resident authority does not
    /// reach through the resident owner to get at it.
    pub(crate) fn state(&self) -> &ProcessState {
        &self.state
    }

    /// Mutably borrow the resident-independent scheduler state.
    pub(crate) fn state_mut(&mut self) -> &mut ProcessState {
        &mut self.state
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_runnable_resident(&self) -> bool {
        self.residents.has_queued()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn claim_resident_home(&mut self) -> Result<(), ResidentSeatError> {
        self.residents.claim_current_thread()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn ensure_beam_queued(&mut self, pid: &DreamPid, front: bool) -> bool {
        self.residents
            .ensure_beam_queued(pid, front)
            .unwrap_or(false)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn runnable_resident_count(&self) -> usize {
        self.residents.queued_count()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn resident_run_queue_observer(
        &self,
    ) -> crate::resident_store::ResidentRunQueueObserver {
        self.residents.run_queue_observer()
    }

    #[cfg(feature = "test-observability")]
    pub(crate) const fn resident_wake_observation(
        &self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.residents.wake_observation()
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn take_resident_wake_observation(
        &mut self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.residents.take_wake_observation()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_beam_task<R>(
        &self,
        pid: &DreamPid,
        read: impl FnOnce(&Task<LatencyPolicy>) -> R,
    ) -> Option<R> {
        self.residents.with_beam_task(pid, read).ok().flatten()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn with_beam_task_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut Task<LatencyPolicy>) -> R,
    ) -> Option<R> {
        self.residents.with_beam_task_mut(pid, write).ok().flatten()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn beam_task_count(&self) -> usize {
        self.residents.beam_task_count()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn beam_module_named(
        &self,
        name: &dreamvm_term::AtomIndex,
    ) -> Option<Arc<dreamvm_ir::DreamModule>> {
        self.residents.beam_module_named(name)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn activate_pending_beam(
        &mut self,
        pid: &DreamPid,
        task: Task<LatencyPolicy>,
        publish_external: impl FnOnce(&ProcessStatus),
    ) -> bool {
        let activated = self
            .residents
            .activate_pending_beam(pid, task, publish_external)
            .unwrap_or(false);
        activated
    }

    /// The exact resident PID this owner holds for `pid`, if it holds one.
    pub(crate) fn resident_pid(&self, pid: &DreamPid) -> Option<DreamPid> {
        self.residents
            .resident_pid_if_alive(pid, false)
            .ok()
            .flatten()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn resident_execution_kind(&self, pid: &DreamPid) -> Option<ResidentExecutionKind> {
        self.residents.resident_execution_kind(pid).ok().flatten()
    }

    /// Clone the entry intent retained by one exact pending BEAM resident.
    #[cfg(feature = "beam")]
    pub(crate) fn pending_beam_intent(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::SpawnIntent> {
        self.residents.pending_beam_intent(pid).ok().flatten()
    }

    /// Whether an exact VM-local PID names a resident of this owner.
    ///
    /// A shared read needs no lease, so this is an owner read rather than a
    /// `ResidentOps` binding.
    pub(crate) fn contains_resident(&self, pid: &DreamPid) -> bool {
        matches!(self.residents.observe(pid), Ok(Some(_)))
    }

    pub(crate) fn matches_local_resident_observation(
        &self,
        pid: &DreamPid,
        key: &LocalPidKey,
        generation: dreamvm_process::DirectoryGeneration,
    ) -> bool {
        self.residents
            .matches_local_observation(pid, key, generation)
            .unwrap_or(false)
    }

    /// Whether this owner holds no residents at all.
    #[cfg(feature = "beam")]
    pub(crate) fn has_no_residents(&self) -> bool {
        self.residents.is_empty()
    }

    /// Whether `target`'s current home is this owner.
    ///
    /// Needs both halves: a physically resident target is local even before
    /// its residency override is published, and only a pid this owner does not
    /// hold consults the state half's route and placement resolver. A caller
    /// that gets `false` forwards through [`Self::try_route_cross_sched`].
    pub(crate) fn home_is_local(&self, target: &DreamPid) -> bool {
        if target.local_parts(self.state.identity_domain()).is_none() {
            return false;
        }
        self.contains_resident(target)
            || self.state.cross_sched_home().is_none()
            || self.state.coordination_owner_home(target) == self.state.cross_sched_home()
    }

    /// The residents carrying explicit pending-work constraints.
    ///
    /// Collected rather than iterated: the store reaches its residents through
    /// a borrow that cannot be held across the caller's own resident work, and
    /// every caller of this candidate set immediately visits each resident.
    pub(crate) fn pending_work_limited_pids(&self) -> Vec<DreamPid> {
        self.residents
            .pending_work_limited_pids()
            .expect("an idle resident owner has coherent limited membership")
    }

    /// Drain the transient BEAM apply runners abandoned by exiting fibers.
    #[cfg(feature = "beam")]
    pub(crate) fn take_pending_fiber_apply_cancels(&mut self) -> Vec<DreamPid> {
        self.residents.take_pending_fiber_apply_cancels()
    }

    // -----------------------------------------------------------------------
    // Delivery and distribution boundaries
    //
    // Each of these needs BOTH halves at once -- the state half's directory,
    // routing, alias and name registries plus the target resident's mailbox --
    // so none of them splits. A store-backed owner keeps the same body and
    // reaches its residents through a visit instead of the local pid map.
    // -----------------------------------------------------------------------

    /// Deliver one runtime-originated message to an exact local resident.
    ///
    /// Treated as an ordinary tokenless user send: no executing BEAM process
    /// owns the sender's seq-trace state, so the delivery resets the
    /// receiver's token, routes across owner boundaries, and wakes the target.
    pub(crate) fn deliver_off_vm_send(&mut self, target: &DreamPid, message: &Term) -> bool {
        self.with_resident_owner(|owner| owner.deliver_off_vm_send(target, message))
    }

    /// Deliver one already-staged message with an explicit token and priority.
    #[cfg(feature = "beam")]
    pub(crate) fn send_msg_token_prio(
        &mut self,
        target: &DreamPid,
        msg: &Term,
        token: MsgToken,
        priority: bool,
    ) -> bool {
        self.with_resident_owner(|owner| owner.send_msg_token_prio(target, msg, token, priority))
    }

    /// Deliver one inbound distribution message to a local alias.
    pub(crate) fn deliver_external_alias(
        &mut self,
        alias: &DreamRef,
        msg: Term,
        wire_token: Option<Term>,
        priority: bool,
    ) -> bool {
        self.with_resident_owner(|owner| {
            owner.deliver_external_alias(alias, msg, wire_token, priority)
        })
    }

    /// Deliver one inbound distribution user message to a local resident.
    #[cfg(feature = "beam")]
    pub(crate) fn deliver_external_user(
        &mut self,
        target: &DreamPid,
        msg: Term,
        wire_token: Option<Term>,
    ) -> bool {
        self.with_resident_owner(|owner| owner.deliver_external_user(target, msg, wire_token))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn deliver_external(&mut self, target: &DreamPid, message: Term) -> bool {
        self.with_resident_owner(|owner| owner.deliver_external(target, message))
    }

    /// Deliver `{'DOWN', Ref, process, Pid, noproc}` for a monitor whose local
    /// target was already gone when it was established.
    pub(crate) fn deliver_immediate_pid_down(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &DreamRef,
        target: &DreamPid,
    ) {
        self.deliver_immediate_pid_down_reason(observer, monitor_ref, target, "noproc");
    }

    /// Deliver an immediate `{'DOWN', Ref, process, Pid, Reason}` for a pid
    /// monitor that resolves while it is being established.
    pub(crate) fn deliver_immediate_pid_down_reason(
        &mut self,
        observer: &DreamPid,
        monitor_ref: &DreamRef,
        target: &DreamPid,
        reason: &str,
    ) {
        self.with_resident_owner(|owner| {
            owner.deliver_immediate_pid_down_reason(observer, monitor_ref, target, reason);
        });
    }

    /// Establish a monitor on a registered name, answering whether the name
    /// resolved to a live target.
    pub(crate) fn monitor_by_name(
        &mut self,
        observer: &DreamPid,
        name: &AtomIndex,
        monitor_ref: DreamRef,
    ) -> bool {
        self.with_resident_owner(|owner| owner.monitor_by_name(observer, name, monitor_ref))
    }

    /// Apply one inbound `SPAWN_REQUEST` from a peer node.
    ///
    /// The arity mirrors the wire request's own fields; grouping them into a
    /// struct here would only rename the same seven values on the way through.
    #[allow(clippy::too_many_arguments)]
    #[cfg(feature = "beam")]
    pub(crate) fn apply_dist_spawn_request(
        &mut self,
        remote_parent: &DreamPid,
        request_ref: &DreamRef,
        group_leader: DreamPid,
        module: AtomIndex,
        function: AtomIndex,
        args: Vec<Term>,
        options: &Term,
    ) -> dreamvm_process::DistSpawnOutcome {
        self.with_resident_owner(|owner| {
            owner.apply_dist_spawn_request(
                remote_parent,
                request_ref,
                group_leader,
                module,
                function,
                args,
                options,
            )
        })
    }

    /// Apply one inbound `SPAWN_REPLY` to its local requester.
    #[cfg(feature = "beam")]
    pub(crate) fn apply_dist_spawn_reply(
        &mut self,
        reply: dreamvm_process::DistSpawnReplyInput,
    ) -> dreamvm_process::DistSpawnReplyOutcome {
        self.with_resident_owner(|owner| owner.apply_dist_spawn_reply(reply))
    }

    /// Suspend one sender on a busy distribution port.
    #[cfg(feature = "beam")]
    pub(crate) fn suspend_on_dist_port(
        &mut self,
        sender: &DreamPid,
        dist_port: &dreamvm_term::Port,
    ) {
        self.with_resident_owner(|owner| owner.suspend_on_dist_port(sender, dist_port));
    }

    /// Resume every sender parked on one distribution port.
    #[cfg(feature = "beam")]
    pub(crate) fn resume_dist_port(&mut self, dist_port: &dreamvm_term::Port) {
        self.with_resident_owner(|owner| owner.resume_dist_port(dist_port));
    }

    /// Cancel one caller's in-flight fiber `gen` call before its reply lands.
    #[cfg(feature = "beam")]
    pub(crate) fn cancel_pending_dist_gen_call(
        &mut self,
        caller: &DreamPid,
        server: &dreamvm_process::FiberCallTarget,
        reply_ref: &DreamRef,
    ) -> bool {
        self.state
            .cancel_pending_dist_gen_call(caller, server, reply_ref)
    }

    // -----------------------------------------------------------------------
    // Scheduler-owned pending-work publication
    //
    // The store already carries this as `PendingResidentKind`, but its
    // publication key is a generation-checked resident address rather than an
    // exact pid: a retired slot can no longer be handed back at all, while a
    // resident that left the work between publication and drain still can. The
    // drains keep their own validation either way.
    // -----------------------------------------------------------------------

    /// Park one resident on an async BIF trap and publish it for the next poll.
    ///
    /// A scheduling write plus a publication rather than one call: under the
    /// store the status flip names the resident's new run-lane membership and
    /// the publication is a separate `Trap` marking.
    /// Drain the published trap candidates.
    ///
    /// The drain validates every candidate, so a stale publication is
    /// harmless; see [`Self::with_resident_ops`]'s `publish_pending_trap` for
    /// the opposite obligation.
    #[cfg(feature = "beam")]
    pub(crate) fn pids_with_pending_traps(&mut self) -> Vec<DreamPid> {
        self.with_resident_owner(|owner| ResidentOwner::pids_with_pending_traps(owner))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn publish_pending_trap(&mut self, pid: &DreamPid) -> bool {
        self.with_resident_owner(|owner| ResidentOwner::publish_pending_trap(owner, pid))
    }

    /// Drain the published parked-introspection candidates.
    #[cfg(feature = "beam")]
    pub(crate) fn pids_with_pending_introspect(&mut self) -> Vec<DreamPid> {
        self.with_resident_owner(|owner| ResidentOwner::pids_with_pending_introspect(owner))
    }

    /// Drain the published spawn-intent candidates.
    #[cfg(feature = "beam")]
    pub(crate) fn pids_with_spawn_intents(&mut self) -> Vec<DreamPid> {
        self.with_resident_owner(|owner| ResidentOwner::pids_with_spawn_intents(owner))
    }

    // -----------------------------------------------------------------------
    // Timers
    //
    // These need no new store primitive. They are compositions whose ORDER is
    // load-bearing: the wheel is armed before the minted ref is retained on
    // the resident, so a resident that vanished in between leaves a lazy
    // tombstone rather than a retained ref for a timer that was never armed.
    // -----------------------------------------------------------------------

    /// Fire every timer due at `now`, answering how many fired.
    pub(crate) fn expire_timers(&mut self, now: u64) -> usize {
        self.with_resident_owner(|owner| owner.expire_timers(now))
    }

    /// Arm one resident's `receive ... after` timer and retain its resume IP.
    #[cfg(feature = "beam")]
    pub(crate) fn arm_receive_timer(&mut self, pid: &DreamPid, deadline: u64, resume_ip: usize) {
        self.with_resident_owner(|owner| owner.arm_receive_timer(pid, deadline, resume_ip));
    }

    /// Take the post-`receive` resume IP a fired receive timer left behind.
    ///
    /// A plain resident write: `Some(ip)` only when `expire_timers` recorded a
    /// timeout, and taking it makes a later wakeup drain idempotent.
    #[cfg(feature = "beam")]
    pub(crate) fn take_receive_timeout_resume_ip(&mut self, pid: &DreamPid) -> Option<usize> {
        self.with_resident_mut(pid, |process| process.receive_timed_out.take())
            .flatten()
    }

    /// Arm a mailbox-await deadline for one resident.
    ///
    /// The minted ref is retained by the caller on the resident's await state,
    /// not on `receive_timer`, which the bytecode `receive ... after` path
    /// owns.
    pub(crate) fn arm_await_timeout(&mut self, pid: &DreamPid, deadline: u64) -> Option<DreamRef> {
        self.with_resident_owner(|owner| owner.arm_await_timeout(pid, deadline))
    }

    /// Arm a timer that republishes one resident's fiber trap at `deadline`.
    #[cfg(feature = "beam")]
    pub(crate) fn arm_fiber_wake(&mut self, pid: &DreamPid, deadline: u64) -> Option<DreamRef> {
        self.with_resident_owner(|owner| owner.arm_fiber_wake(pid, deadline))
    }

    /// Disarm one resident's fiber wake.
    ///
    /// A plain resident write, never scheduler-owned: the wheel keeps lazy
    /// tombstones, so expiry observes the missing ref and does nothing.
    #[cfg(feature = "beam")]
    pub(crate) fn clear_fiber_wake(&mut self, pid: &DreamPid) {
        self.with_resident_mut(pid, |process| {
            process.take_fiber_wake_timer();
        });
    }

    // -----------------------------------------------------------------------
    // Pending-work limits
    // -----------------------------------------------------------------------

    /// Whether any resident carries explicit pending-work constraints.
    ///
    /// The store owes a membership-emptiness predicate here: the obvious
    /// substitute collects a pid vector on a path both owners deliberately
    /// keep allocation-free.
    pub(crate) fn has_pending_work_limited_residents(&self) -> bool {
        self.residents.has_pending_work_limited_residents()
    }

    /// The pending-work limit in force for one resident.
    ///
    /// Reads the cached VM defaults and answers from them before reaching any
    /// resident, so the common inherit-only path costs no lookup.
    #[cfg(feature = "beam")]
    pub(crate) fn effective_pending_work_limit(
        &self,
        pid: &DreamPid,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        let defaults = self.state.pending_work_defaults().get();
        let default = match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => defaults.pending_messages(),
            dreamvm_process::PendingWorkKind::PendingSignals => defaults.pending_signals(),
        };
        if default.is_none() && !self.residents.has_pending_work_limited_residents() {
            return None;
        }
        self.residents
            .with_resident(pid, |process| {
                let limits = self
                    .state
                    .pending_work_defaults()
                    .effective(process.pending_work_limits());
                match kind {
                    dreamvm_process::PendingWorkKind::PendingMessages => limits.pending_messages(),
                    dreamvm_process::PendingWorkKind::PendingSignals => limits.pending_signals(),
                }
            })
            .ok()
            .flatten()
            .flatten()
            .or(default)
    }

    // -----------------------------------------------------------------------
    // Resident enumeration
    // -----------------------------------------------------------------------

    /// Every resident PID this owner holds.
    pub(crate) fn resident_pids(&self) -> Vec<DreamPid> {
        self.residents.resident_pid_list()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn remote_link_pairs(&self, node: &str) -> Vec<(DreamPid, DreamPid)> {
        let mut pairs = Vec::new();
        self.residents.visit_residents(|process| {
            let Some(rare) = process.rare_opt() else {
                return;
            };
            for remote in rare.links.sorted_values() {
                if remote.to_erly().node().as_str() == node {
                    pairs.push((process.pid.clone(), remote));
                }
            }
        });
        pairs
    }

    /// Resolve every live distributed-spawn request for a disconnected peer.
    #[cfg(feature = "beam")]
    pub(crate) fn resolve_dist_spawn_nodedown(&mut self, node: &erly_symbols::NodeName) {
        self.state
            .pending_dist_spawn_requests
            .retain(|request| &request.target_node != node);
        let mut pending = Vec::new();
        self.residents.visit_residents(|process| {
            let Some(rare) = process.rare_opt() else {
                return;
            };
            for (request_ref, state) in rare.dist_spawn_reply_state.iter() {
                if &state.peer_node == node {
                    pending.push((process.pid.clone(), request_ref.clone()));
                }
            }
        });
        let reply_atoms = self
            .state
            .atom_table()
            .intern("error")
            .and_then(|error| {
                self.state
                    .atom_table()
                    .intern("noconnection")
                    .map(|noconnection| (error, noconnection))
            })
            .ok();
        for (requester, request_ref) in pending {
            let Some(state) = self.with_resident_mut(&requester, |process| {
                process
                    .rare_opt_mut()?
                    .dist_spawn_reply_state
                    .remove(&request_ref)
            }) else {
                continue;
            };
            let Some(state) = state else {
                continue;
            };
            if state.no_emsg {
                continue;
            }
            let Some((error, noconnection)) = reply_atoms.as_ref() else {
                continue;
            };
            let message = Term::tuple(vec![
                state.reply_tag.into_term(),
                Term::reference(request_ref),
                Term::atom_indexed(error.clone()),
                Term::atom_indexed(noconnection.clone()),
            ]);
            self.deliver_external(&requester, message);
        }
    }

    /// Read every resident in turn without collecting their identities.
    ///
    /// The allocation-free enumeration: `ResidentStore::visit_residents` is its
    /// store counterpart. Use [`Self::resident_pids`] only when the caller
    /// must keep the identities past the walk.
    #[cfg(feature = "beam")]
    pub(crate) fn visit_residents(&self, visit: impl FnMut(&dreamvm_process::Process)) {
        self.residents.visit_residents(visit);
    }

    /// A stopped-scheduler snapshot of every resident, for crash rendering.
    #[cfg(feature = "beam")]
    pub(crate) fn resident_snapshot(&self) -> Vec<dreamvm_process::ProcessSnapshot> {
        let mut snapshots = Vec::with_capacity(self.residents.resident_count());
        self.residents.visit_residents(|process| {
            let state = match &process.status {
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
            snapshots.push(dreamvm_process::ProcessSnapshot {
                pid: process.pid.to_string(),
                registered_name: self
                    .state
                    .registered_name(&process.pid)
                    .map(|name| name.as_str().to_owned()),
                state: state.to_owned(),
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
                stack_heap_words: (process.heap.young_len() + process.heap.old_len()) as u64,
            });
        });
        snapshots
    }

    /// Snapshot this stopped owner's physical lookup and route-authority work.
    #[cfg(feature = "test-observability")]
    pub(crate) fn resident_authority_observation(
        &self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        let mut snapshot = self.residents.resident_authority_observation();
        snapshot.merge_from(self.state.route_authority_observation());
        snapshot
    }

    /// Take and reset this stopped owner's physical authority counters.
    #[cfg(feature = "test-observability")]
    pub(crate) fn take_resident_authority_observation(
        &mut self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        let mut snapshot = self.residents.take_resident_authority_observation();
        snapshot.merge_from(self.state.take_route_authority_observation());
        snapshot
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn resident_message_observation(
        &self,
    ) -> dreamvm_process::message_observation::MessageSnapshot {
        self.state.message_observation()
    }

    /// Whether this owner holds a live resident for `pid`.
    pub(crate) fn resident_is_alive(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_pid_if_alive(pid, false)
            .is_ok_and(|pid| pid.is_some())
    }

    /// Whether `pid` is observably live in this VM.
    ///
    /// Stronger than [`Self::resident_is_alive`]: it also refuses a resident
    /// holding a queued fatal exit, and falls back to the node-global live set
    /// for a local pid this owner does not hold. A shared read needs no lease,
    /// so this is an owner read rather than a `ResidentOps` binding.
    pub(crate) fn resident_is_alive_observed(&self, pid: &DreamPid) -> bool {
        self.residents
            .with_resident(pid, |process| {
                matches!(
                    process.status,
                    ProcessStatus::Created
                        | ProcessStatus::Runnable
                        | ProcessStatus::Running
                        | ProcessStatus::Waiting
                        | ProcessStatus::TrapWaiting
                        | ProcessStatus::Hibernated
                        | ProcessStatus::Suspended
                ) && !process.inbox.pending_fatal_exit(process.flags.trap_exit)
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| self.state.live_set_handle().contains(pid))
    }

    /// Admit one bare resident under this owner, panicking at the `+P` limit.
    ///
    /// This is the low-level admission a composition test uses when it wants a
    /// resident and nothing else: no task, no execution payload, no host, no
    /// placement. Production admission reserves and publishes instead, because
    /// it must seat execution and publish the directory cell in the same
    /// transaction that takes `+P`.
    #[cfg(feature = "beam")]
    pub(crate) fn spawn_resident(&mut self, opts: SpawnOpts) -> DreamPid {
        self.try_spawn_resident(opts)
            .expect("test resident admission")
    }

    /// Admit one bare resident under this owner, enforcing the `+P` limit.
    ///
    /// The fallible counterpart of [`Self::spawn_resident`], for a test that
    /// drives the limit itself.
    #[cfg(feature = "beam")]
    pub(crate) fn try_spawn_resident(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        let reserved = self
            .state
            .reserve_direct_process(opts, self.residents.home())?;
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .map_err(|_| dreamvm_process::SpawnLimitError)?;
        let pid = candidate.pid().clone();
        let seat = self
            .residents
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            )
            .map_err(|_| dreamvm_process::SpawnLimitError)?;
        let resident = seat.install();
        if !publication.try_publish() {
            return Err(dreamvm_process::SpawnLimitError);
        }
        let _ = resident.commit();
        Ok(pid)
    }

    /// How many residents this owner currently holds.
    #[cfg(feature = "beam")]
    pub(crate) fn resident_count(&self) -> usize {
        self.residents.resident_count()
    }

    /// The wake nominations staged but not yet drained.
    ///
    /// [`Self::take_pending_wakeups`] consumes them, which a test asserting on
    /// the nomination a call just made cannot do without also changing what
    /// the drain under test then sees.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn pending_wakeup_nominations(&self) -> &[DreamPid] {
        self.residents.pending_wakeup_nominations()
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn pending_wakeup_nominations(&self) -> Vec<DreamPid> {
        self.residents.pending_wakeup_nominations()
    }

    /// Read one resident held by this owner.
    pub(crate) fn with_resident<R>(
        &self,
        pid: &DreamPid,
        read: impl FnOnce(&dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.residents.with_resident(pid, read).ok().flatten()
    }

    /// Whether one selected stable-producer entry awaits this resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_has_staged_ingress(&self, pid: &DreamPid) -> bool {
        self.with_resident(pid, |process| process.inbox.producer().has_staged())
            .unwrap_or(false)
    }

    /// Mutate one resident held by this owner without changing its scheduling
    /// state.
    ///
    /// A status or priority change has to name its new run-queue membership
    /// and therefore has its own path; see
    /// `ResidentStore::with_resident_mut`, which enforces that.
    pub(crate) fn with_resident_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.residents.with_resident_mut(pid, write).ok().flatten()
    }

    /// Mutate one resident held by this owner, deriving its run-queue
    /// membership from the status the write leaves behind.
    ///
    /// [`Self::with_resident_mut`] deliberately cannot express a scheduling
    /// change. Under the resident store the run lanes *are* the membership,
    /// so a write that flips a resident to `Runnable` and then republishes its
    /// prior parked membership strands it on no lane, and the store's
    /// membership-preserving primitive rejects such a write outright. This is
    /// the entry for a site that does change status: the store derives the new
    /// membership from the transition, exactly as the removal walks do.
    ///
    /// It is not a wake. A caller that owes the resident a scheduler slot
    /// still nominates it; the two are idempotent.
    #[cfg(feature = "beam")]
    pub(crate) fn with_rescheduled_resident_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.residents
            .with_resident_body_disposed(pid, |body| {
                let process = &mut body.process;
                let before = process.status.clone();
                let value = write(process);
                let disposition = membership_for_status(&before, &process.status);
                (value, disposition)
            })
            .ok()
            .flatten()
    }

    /// Run one process-aware operation sequence against this owner's
    /// residents, with no resident of its own executing.
    ///
    /// This is the scheduler's own boundary binding: drain, cross-scheduler
    /// routing, introspection replies, diagnostic rendering, shutdown
    /// liveness. It is scoped rather than returned because the resident-store
    /// owner supplies `ResidentOps` through a stack-borrowed callback context
    /// that cannot outlive its call, and because keeping the binding in one
    /// place is what stops every consumer from naming the storage.
    ///
    /// A resident executing its own slice binds with its exact current pid
    /// instead; that path stays with the run loop, which owns the lease.
    pub(crate) fn with_resident_ops<R>(
        &mut self,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R,
    ) -> R {
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
        };
        ResidentOps::with_callbacks(&mut context, &ResidentCallbackContext::CALLBACKS, None, run)
    }

    /// Run one off-slot operation as the exact resident it serves.
    ///
    /// A parked signal fold is scheduler work, but its interpreter service is
    /// semantically self-directed: accepting a system task and consuming the
    /// resulting yield bit must name the resident whose body owns that bit.
    /// Withdraw that body for the whole operation and bind the callback
    /// backend as `CurrentResident`. The lease is then restored to its exact
    /// origin unless the operation made it runnable, in which case the Store
    /// owns the one resulting queue publication.
    ///
    /// This is deliberately private and narrower than
    /// [`Self::with_resident_ops`]. It neither exposes the lease nor permits a
    /// caller to select terminal cleanup. A panic restores the original
    /// membership before it resumes so the kernel does not retain an armed
    /// recovery gap merely because an off-slot service failed.
    #[cfg(feature = "beam")]
    pub(crate) fn with_exact_current_resident_ops<R>(
        &mut self,
        pid: &DreamPid,
        run: impl for<'scope> FnOnce(&mut ResidentOps<'scope>) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        self.residents.claim_current_thread()?;
        let current_key = LocalPidKey::validated(self.state.identity_domain(), pid)
            .ok_or(ResidentSeatError::ForeignPid)?;
        let Some(mut lease) = self.residents.lease_pid(pid)? else {
            return Ok(None);
        };
        let driven = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lease.with_exact_resident(|resident| {
                let mut context = ResidentCallbackContext {
                    state: &mut self.state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };
                let value = ResidentOps::with_callbacks(
                    &mut context,
                    &ResidentCallbackContext::CALLBACKS,
                    Some(CurrentResident::new(pid, &current_key)),
                    run,
                );
                (value, context.current_disposition.get())
            })
        }));
        let (value, disposition) = match driven {
            Ok(value) => value,
            Err(payload) => {
                lease
                    .restore_origin()
                    .expect("a panicking off-slot service restores its exact resident");
                std::panic::resume_unwind(payload);
            }
        };
        match disposition {
            CurrentLeaseDisposition::Restore => lease.restore_origin()?,
            CurrentLeaseDisposition::Queued => {
                let _queued = lease.finish_queued(false);
            }
        }
        Ok(Some(value))
    }

    /// Run one owner-shaped operation against this kernel's resident owner.
    ///
    /// [`Self::with_resident_ops`] is the semantic surface a BIF sees.
    /// This is the surface the SCHEDULER owns: publication of pending work,
    /// delivery and distribution variants, timers. Neither is a resident visit
    /// nor a state read, and both halves are needed at once, so each is a
    /// [`ResidentOwner`] method whose two implementations the backend
    /// differential compares.
    ///
    /// The closure names no storage. That is the point: the parameter type is
    /// whichever concrete owner this kernel holds, so the storage flip changes
    /// this one body and every call site follows.
    pub(crate) fn with_resident_owner<R>(
        &mut self,
        run: impl FnOnce(&mut ResidentCallbackContext<'_, '_>) -> R,
    ) -> R {
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
        };
        run(&mut context)
    }

    /// Whether any resident holds a published trap awaiting a scheduler poll.
    ///
    /// A shared read needs no lease, so this is an owner read rather than a
    /// `ResidentOps` binding: the drive loops ask it from `&self` contexts to
    /// decide between parking and interleaving reductions with the reactor.
    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_trap_candidates(&self) -> bool {
        self.residents.has_pending(PendingResidentKind::Trap)
    }

    /// Whether one resident of this owner is alive.
    ///
    /// A shared read, so it is an owner read rather than a `ResidentOps`
    /// binding: `ResidentOps` needs `&mut`, and the callers that ask this are
    /// `&self` contexts filtering work whose owner may have died. A pid this
    /// owner does not hold answers `false`.
    ///
    /// Status-flag liveness, not the `erlang:is_process_alive/1` answer;
    /// The standalone [`ProcessTable::is_alive`] carries the shared OTP
    /// reasoning for the classification.
    #[cfg(feature = "beam")]
    pub(crate) fn is_alive(&self, pid: &DreamPid) -> bool {
        self.with_resident(pid, |process| {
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
        .unwrap_or(false)
    }

    /// Deliver `{nodedown, Node}` to every resident watching `node` and disarm
    /// those watches.
    ///
    /// An owner operation, not a resident visit: it walks residents to find
    /// the armed watches and then delivers to each, so it needs both halves at
    /// once.
    #[cfg(feature = "beam")]
    pub(crate) fn fire_node_monitors(&mut self, node: &erly_symbols::Atom) -> usize {
        let armed: Vec<_> = self
            .resident_pids()
            .into_iter()
            .filter_map(|pid| {
                let count = self.with_resident(&pid, |process| {
                    process.rare_opt().map_or(0, |rare| {
                        rare.node_monitors
                            .iter()
                            .filter(|watched| *watched == node)
                            .count()
                    })
                })?;
                (count > 0).then_some((pid, count))
            })
            .collect();
        let mut delivered = 0;
        for (pid, count) in armed {
            self.with_resident_mut(&pid, |process| {
                process
                    .rare_mut()
                    .node_monitors
                    .retain(|watched| watched != node);
            });
            let msg = Term::tuple(vec![
                Term::atom(erly_symbols::Atom::known("nodedown")),
                Term::atom(node.clone()),
            ]);
            for _ in 0..count {
                if self.with_resident_owner(|owner| {
                    ResidentCallbackContext::deliver_external(owner, &pid, msg.clone())
                }) {
                    delivered += 1;
                }
            }
        }
        delivered
    }

    /// Record that `pid` may have become runnable.
    pub(crate) fn queue_wakeup(&mut self, pid: DreamPid) {
        self.residents.queue_wakeup(pid);
    }

    /// Take every nominated wake.
    #[cfg(feature = "beam")]
    pub(crate) fn take_pending_wakeups(&mut self) -> Vec<DreamPid> {
        self.residents.take_pending_wakeups()
    }

    /// Hand the drained wake buffer back so the steady state reuses one
    /// allocation.
    #[cfg(feature = "beam")]
    pub(crate) fn restore_wakeups_buffer(&mut self, buffer: Vec<DreamPid>) {
        self.residents.restore_wakeups_buffer(buffer);
    }

    /// Aggregate memory across this owner's residents.
    pub(crate) fn resident_memory_stats(&self) -> dreamvm_bif_traits::MemoryStats {
        let mut process_count = 0usize;
        let mut total_heap_words = 0usize;
        let mut total_message_queue_len = 0usize;
        self.residents.visit_residents(|process| {
            process_count += 1;
            total_heap_words += process.heap.young_len() + process.heap.old_len();
            total_message_queue_len += process.inbox.message_len();
        });
        dreamvm_bif_traits::MemoryStats {
            process_count,
            total_heap_words,
            total_message_queue_len,
        }
    }

    /// This VM's local node name.
    #[cfg(feature = "beam")]
    pub(crate) fn local_node(&self) -> erly_symbols::Atom {
        self.state().local_node().clone()
    }

    /// Route one cross-scheduler signal to its owning sibling.
    pub(crate) fn try_route_cross_sched(
        &self,
        signal: dreamvm_resources::cross_sched::CrossSchedSignal,
    ) -> bool {
        let target = signal.target().clone();
        if self.contains_resident(&target) {
            return false;
        }
        self.state.try_route_nonresident_cross_sched(signal)
    }

    /// Drive installed Rust hosts and report each host's work to `observe`.
    pub(crate) fn drive_rust_hosts_with(
        &mut self,
        observe: impl FnMut(&'static str, u32, Duration),
    ) -> (bool, Vec<(DreamPid, ExitReason)>) {
        let Self {
            state,
            residents,
            host_attachments,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("Rust hosts run only on their resident Store home");
        host_attachments.drive_with(
            |pid, host| {
                let mut lease = residents
                    .lease_pid(pid)
                    .expect("an installed Rust host has coherent resident authority")
                    .expect("an installed Rust host retains its exact resident");
                if lease.process().has_deferred_message_builders() {
                    lease.finish_parked();
                    return None;
                }
                if !lease.startup_drive_allowed() {
                    lease.finish_parked();
                    return None;
                }
                let current_key =
                    dreamvm_process::LocalPidKey::validated(state.identity_domain(), pid)
                        .expect("an installed Rust host belongs to this VM");
                let outcome = lease.with_exact_resident(|resident| {
                    let mut context = ResidentCallbackContext {
                        state: &mut *state,
                        residents: ResidentAccess::Current(resident),
                        current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                    };
                    ResidentOps::with_callbacks(
                        &mut context,
                        &ResidentCallbackContext::CALLBACKS,
                        Some(dreamvm_process::CurrentResident::new(pid, &current_key)),
                        |residents| host.drive(residents),
                    )
                });
                lease.finish_parked();
                Some(outcome)
            },
            observe,
        )
    }

    /// Drive the nonresident file-device service under its narrow operation
    /// context and report its mailbox work to `observe`.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_file_device_service_with(
        &mut self,
        mut observe: impl FnMut(&'static str, u32, Duration),
    ) -> bool {
        let Self {
            state,
            residents,
            file_device_service,
            ..
        } = self;
        let Some(service) = file_device_service.as_mut() else {
            return false;
        };
        let started = Instant::now();
        let mut context = ResidentCallbackContext {
            state,
            residents: ResidentAccess::Unleased(residents),
            current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
        };
        let messages = ResidentOps::with_callbacks(
            &mut context,
            &ResidentCallbackContext::CALLBACKS,
            None,
            |residents| service.drive(&mut FileDeviceServiceContext { residents }),
        );
        observe(service.type_name(), messages, started.elapsed());
        if service.is_closed() {
            *file_device_service = None;
        }
        messages > 0
    }

    fn drive_hosts(&mut self) -> bool {
        let (progressed, fatal_exits) = self.drive_rust_hosts_with(|_, _, _| {});
        for (pid, reason) in fatal_exits {
            self.terminate_process(&pid, reason);
        }
        #[cfg(feature = "beam")]
        let progressed = progressed | self.drive_file_device_service_with(|_, _, _| {});
        progressed
    }

    #[cfg(not(feature = "beam"))]
    fn drive_fibers(&mut self) -> bool {
        let pids: Vec<_> = self.fibers.keys().cloned().collect();
        let mut progressed = false;
        for pid in pids {
            let pid_key = self
                .local_pid_key(&pid)
                .expect("an installed native fiber belongs to this VM");
            if !self.fiber_drive_allowed(&pid) {
                continue;
            }
            let Some(resume) = self.resolve_fiber_wake(&pid) else {
                continue;
            };
            match self.poll_fiber_under_exact_lease(&pid, resume) {
                NativeFiberPoll::Deferred => continue,
                NativeFiberPoll::Closed => {
                    progressed = true;
                }
                NativeFiberPoll::Pending(desire) => {
                    progressed = true;
                    let now = dreamvm_timer::now_ms();
                    let park = match desire {
                        Desire::SleepMs(ms) => NativeFiberPark::Sleep(now.saturating_add(ms)),
                        Desire::StartupTerminal => {
                            #[cfg(not(feature = "beam"))]
                            {
                                NativeFiberPark::StartupWaiting
                            }
                            #[cfg(feature = "beam")]
                            {
                                unreachable!("BEAM fibers use the scheduler task path")
                            }
                        }
                        Desire::MailboxAny { deadline_ms } => {
                            NativeFiberPark::RecvAny(deadline_ms.map(|ms| now.saturating_add(ms)))
                        }
                        Desire::MailboxRefs { refs, deadline_ms } => {
                            self.install_fiber_ref_await(&pid, refs, deadline_ms);
                            NativeFiberPark::RecvRefs
                        }
                        Desire::SelfPid => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::SelfPid(pid.clone());
                            NativeFiberPark::Ready
                        }
                        Desire::ArmPgMask => {
                            self.with_resident_mut(&pid_key, |process| {
                                process.flags.arm_kernel(dreamvm_process::KernelMask::PG);
                            });
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EffectDone;
                            NativeFiberPark::Ready
                        }
                        Desire::MonitorNodes => {
                            self.with_resident_mut(&pid_key, |process| {
                                process.flags.monitor_nodes_subscribe(
                                    dreamvm_process::MonitorNodesOpts::NATIVE_FULL,
                                );
                                process.flags.arm_kernel(dreamvm_process::KernelMask::NODES);
                            });
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::NodeSnapshot(Vec::new());
                            NativeFiberPark::Ready
                        }
                        Desire::TrapSignal { .. } => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EffectSignalUnsupported;
                            NativeFiberPark::Ready
                        }
                        Desire::Eval { .. } => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EvalUnavailable;
                            NativeFiberPark::Ready
                        }
                        Desire::Send { dest, msg } => {
                            let _ = self.with_resident_ops(|residents| {
                                residents.deliver_send(&pid_key, &dest, &msg, true)
                            });
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EffectDone;
                            NativeFiberPark::Ready
                        }
                        Desire::ResolveSend { .. } => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::EffectUnroutable;
                            NativeFiberPark::Ready
                        }
                        Desire::Link { target } => {
                            let resume = if let Some(target) = self.local_pid_key(&target) {
                                if self.with_resident_ops(|residents| {
                                    residents.link(&pid_key, &target)
                                }) {
                                    Resume::EffectDone
                                } else {
                                    Resume::EffectNoProcess
                                }
                            } else {
                                Resume::EffectRemoteUnsupported
                            };
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = resume;
                            NativeFiberPark::Ready
                        }
                        Desire::Unlink { target } => {
                            let resume =
                                if target.local_parts(self.state().identity_domain()).is_some() {
                                    let _ = self.with_resident_ops(|residents| {
                                        residents.unlink(&pid, &target)
                                    });
                                    Resume::EffectDone
                                } else {
                                    Resume::EffectRemoteUnsupported
                                };
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = resume;
                            NativeFiberPark::Ready
                        }
                        Desire::Exit { target, reason } => {
                            let resume = if let Some(target_key) = self.local_pid_key(&target) {
                                let normal_kills = pid == target;
                                if self.resident_is_alive(&target)
                                    && self
                                        .with_resident_mut(&target_key, |process| {
                                            process.push_signal(Signal::Exit {
                                                from: pid.clone(),
                                                reason: ExitReason::from_exit_term(reason),
                                                link_exit: false,
                                                normal_kills,
                                                trace_token: None,
                                                priority: false,
                                            });
                                        })
                                        .is_some()
                                {
                                    self.queue_wakeup(target.clone());
                                }
                                Resume::EffectDone
                            } else {
                                Resume::EffectRemoteUnsupported
                            };
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = resume;
                            NativeFiberPark::Ready
                        }
                        Desire::Monitor { target, ref_ } => {
                            let resume = if target
                                .local_parts(self.state().identity_domain())
                                .is_some()
                            {
                                if self
                                    .with_resident_ops(|residents| {
                                        residents.monitor(&pid, &target, ref_.clone())
                                    })
                                    .is_none()
                                {
                                    let target_key = target.clone();
                                    self.deliver_immediate_pid_down(&pid_key, &ref_, &target_key);
                                }
                                Resume::EffectDone
                            } else {
                                Resume::EffectRemoteUnsupported
                            };
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = resume;
                            NativeFiberPark::Ready
                        }
                        Desire::Demonitor { ref_ } => {
                            let target = self
                                .with_resident(&pid_key, |process| {
                                    process
                                        .rare_opt()
                                        .and_then(|rare| rare.monitors_out.get(&ref_).cloned())
                                })
                                .flatten();
                            let active = target.is_some();
                            if let Some(target) = target {
                                self.with_resident_ops(|residents| {
                                    residents.demonitor_target(
                                        &pid_key,
                                        &target,
                                        &MonitorRef(ref_),
                                        false,
                                    )
                                });
                            }
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = Resume::Demonitored(active);
                            NativeFiberPark::Ready
                        }
                        Desire::ArmTimer {
                            dest,
                            when,
                            msg,
                            wrapped,
                        } => {
                            let outcome = match self.state().normalize_fiber_timer_dest(&dest) {
                                Ok(dest) => {
                                    // The wheel mints the ref so it carries this
                                    // scheduler's arming-home stamp.
                                    let timer_ref = match when {
                                        TimerDeadline::After(delay_ms) => self
                                            .state_mut()
                                            .arm_native_timer(&dest, delay_ms, msg, wrapped),
                                        TimerDeadline::At(deadline_ms) => self
                                            .state_mut()
                                            .arm_native_timer_abs(&dest, deadline_ms, msg, wrapped),
                                    }
                                    .expect("normalized fiber timer destination is local");
                                    Resume::TimerArmed(timer_ref)
                                }
                                Err(_) => Resume::EffectRemoteUnsupported,
                            };
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = outcome;
                            NativeFiberPark::Ready
                        }
                        Desire::AccessTimer { ref_, cancel } => {
                            let remaining = self.state_mut().access_native_timer(&ref_, cancel);
                            self.fibers
                                .get_mut(&pid)
                                .expect("pending fiber exists")
                                .resume = Resume::TimerAccess(remaining);
                            NativeFiberPark::Ready
                        }
                        Desire::GenCall {
                            server,
                            req,
                            deadline_ms,
                        } => self.start_fiber_gen_call(&pid, server, req, deadline_ms),
                        Desire::ResolveGenCall { .. } => {
                            let fiber = self.fibers.get_mut(&pid).expect("pending fiber exists");
                            fiber.resume = Resume::CallUnroutable;
                            NativeFiberPark::Ready
                        }
                        Desire::MultiCall {
                            servers,
                            req,
                            deadline_ms,
                        } => self.start_fiber_multi_call(&pid, servers, req, deadline_ms),
                    };
                    self.fibers
                        .get_mut(&pid)
                        .expect("pending fiber exists")
                        .park = park;
                }
            }
        }
        progressed
    }

    /// Poll one installed native fiber while its exact resident is leased.
    ///
    /// A pending future restores the native resident to `Parked`. Completion
    /// retains the same lease through the common relationship walk and the
    /// composite close, which is the only operation allowed to detach the
    /// registry payload.
    #[cfg(not(feature = "beam"))]
    fn poll_fiber_under_exact_lease(
        &mut self,
        pid: &DreamPid,
        resume: Option<Resume>,
    ) -> NativeFiberPoll {
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            resource_owner_registry,
            reply_scope,
            ..
        } = self;
        let mut lease = residents
            .lease_pid(pid)
            .expect("an installed native fiber has coherent resident authority")
            .expect("an installed native fiber retains its exact resident");
        assert_eq!(
            lease.execution_kind(),
            ResidentExecutionKind::Fiber,
            "only an exact native-fiber resident may drive a native fiber"
        );
        if lease.process().has_deferred_message_builders() {
            lease.finish_parked();
            return NativeFiberPoll::Deferred;
        }
        let (polled, desire) = {
            let fiber = fibers
                .get_mut(pid)
                .expect("the exact fiber remains installed");
            if let Some(resume) = resume {
                fiber.resume = resume;
            }
            dreamvm_fiber::channel::install_scoped(
                std::mem::replace(&mut fiber.resume, Resume::Start),
                reply_scope.clone(),
            );
            let mut context = Context::from_waker(noop_waker_ref());
            let polled = Pin::new(&mut fiber.future).poll(&mut context);
            (polled, dreamvm_fiber::channel::take_down())
        };
        match polled {
            Poll::Pending => {
                let desire = desire.expect("a pending fiber must record a desire");
                lease.finish_parked();
                NativeFiberPoll::Pending(desire)
            }
            Poll::Ready(result) => {
                let reason = match result {
                    Ok(_) => ExitReason::Normal,
                    Err(exception) => ExitReason::from_exit_term(exception.value),
                };
                let mut prepared = prepare_resident_terminal(&lease, host_attachments, fibers)
                    .expect("a completed native fiber retains its exact terminal attachment");
                assert_eq!(
                    prepared
                        .select_exit(
                            &mut lease,
                            host_attachments,
                            reason.clone(),
                            false,
                            state.atom_table(),
                        )
                        .expect("a native fiber terminal cannot defer"),
                    ResidentTerminalSelection::Continue
                );
                resource_owner_registry.fire_owner_down(pid);
                let walk_reason = reason.clone();
                let retirement = lease.with_exact_resident(|resident| {
                    let mut context = ResidentCallbackContext {
                        state,
                        residents: ResidentAccess::Current(resident),
                        current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                    };
                    dreamvm_process::exit_process(&mut context, pid, walk_reason)
                });
                let retirement = retirement
                    .expect("the completed native fiber remains current through retirement");
                if let Err(payload) = finish_prepared_resident_terminal(
                    lease,
                    prepared,
                    host_attachments,
                    fibers,
                    retirement,
                ) {
                    std::panic::resume_unwind(payload);
                }
                NativeFiberPoll::Closed
            }
        }
    }

    fn resolve_fiber_wake(&mut self, pid: &DreamPid) -> Option<Option<Resume>> {
        let pid_key = self.local_pid_key(pid)?;
        let park = {
            let fiber = self.fibers.get_mut(pid)?;
            std::mem::replace(&mut fiber.park, NativeFiberPark::Ready)
        };
        let now = dreamvm_timer::now_ms();
        match park {
            NativeFiberPark::Ready => Some(None),
            #[cfg(not(feature = "beam"))]
            NativeFiberPark::StartupWaiting => {
                self.restore_fiber_park(pid, NativeFiberPark::StartupWaiting);
                None
            }
            #[cfg(not(feature = "beam"))]
            NativeFiberPark::StartupReleased => Some(Some(Resume::StartupReleased)),
            NativeFiberPark::Sleep(deadline) if now >= deadline => Some(Some(Resume::TimerFired)),
            NativeFiberPark::Sleep(deadline) => {
                self.restore_fiber_park(pid, NativeFiberPark::Sleep(deadline));
                None
            }
            NativeFiberPark::RecvAny(deadline) => {
                let message = self.with_resident_ops(|residents| {
                    dreamvm_rust_process::take_native_message_with_residents(residents, pid)
                });
                if let Some(message) = message {
                    Some(Some(Resume::Message(message)))
                } else if deadline.is_some_and(|deadline| now >= deadline) {
                    Some(Some(Resume::TimedOut))
                } else {
                    self.restore_fiber_park(pid, NativeFiberPark::RecvAny(deadline));
                    None
                }
            }
            NativeFiberPark::RecvRefs => match self.resolve_fiber_ref_await(pid) {
                Some(resume) => Some(Some(resume)),
                None => {
                    self.restore_fiber_park(pid, NativeFiberPark::RecvRefs);
                    None
                }
            },
            NativeFiberPark::GenCall { reply_ref, server } => {
                match self.resolve_fiber_ref_await(pid) {
                    Some(Resume::Message(message)) => {
                        let monitor_fired = is_gen_call_down(&message);
                        let server = self.local_pid_key(&server)?;
                        self.with_resident_ops(|residents| {
                            residents.demonitor(
                                &pid_key,
                                &server,
                                &MonitorRef(reply_ref),
                                !monitor_fired,
                            )
                        });
                        Some(Some(gen_call_reply_outcome(message)))
                    }
                    Some(Resume::TimedOut) => {
                        let server = self.local_pid_key(&server)?;
                        self.with_resident_ops(|residents| {
                            residents.demonitor(&pid_key, &server, &MonitorRef(reply_ref), true)
                        });
                        Some(Some(Resume::TimedOut))
                    }
                    Some(other) => Some(Some(other)),
                    None => {
                        self.restore_fiber_park(
                            pid,
                            NativeFiberPark::GenCall { reply_ref, server },
                        );
                        None
                    }
                }
            }
            NativeFiberPark::MultiCall {
                servers,
                mut pending,
                mut replies,
                mut server_down,
                unroutable,
                mut timed_out,
                deadline,
            } => {
                if deadline.is_some_and(|deadline| now >= deadline) {
                    for (index, reply_ref, server) in pending.drain(..) {
                        if let Some(server) = self.local_pid_key(&server) {
                            self.with_resident_ops(|residents| {
                                residents.demonitor(&pid_key, &server, &MonitorRef(reply_ref), true)
                            });
                        }
                        timed_out.push(index);
                    }
                }
                if pending.is_empty() {
                    Some(Some(build_multi_call_done(
                        servers,
                        replies,
                        server_down,
                        unroutable,
                        timed_out,
                    )))
                } else {
                    if let Some(Resume::Message(message)) = self.resolve_fiber_ref_await(pid)
                        && let Some((reply_ref, matched)) = split_gen_call_match(&message)
                        && let Some(position) = pending
                            .iter()
                            .position(|(_, candidate, _)| candidate == &reply_ref)
                    {
                        let (index, reply_ref, server) = pending.remove(position);
                        match matched {
                            MultiMatch::Down(reason) => {
                                server_down.push((index, OffHeapTerm::detach(&reason)));
                            }
                            MultiMatch::Reply(reply) => {
                                if let Some(server) = self.local_pid_key(&server) {
                                    self.with_resident_ops(|residents| {
                                        residents.demonitor(
                                            &pid_key,
                                            &server,
                                            &MonitorRef(reply_ref),
                                            true,
                                        )
                                    });
                                }
                                replies.push((index, OffHeapTerm::detach(&reply)));
                            }
                        }
                    }
                    if pending.is_empty() {
                        Some(Some(build_multi_call_done(
                            servers,
                            replies,
                            server_down,
                            unroutable,
                            timed_out,
                        )))
                    } else {
                        self.install_fiber_ref_await(
                            pid,
                            pending
                                .iter()
                                .map(|(_, reply_ref, _)| reply_ref.clone())
                                .collect(),
                            None,
                        );
                        self.restore_fiber_park(
                            pid,
                            NativeFiberPark::MultiCall {
                                servers,
                                pending,
                                replies,
                                server_down,
                                unroutable,
                                timed_out,
                                deadline,
                            },
                        );
                        None
                    }
                }
            }
        }
    }

    fn restore_fiber_park(&mut self, pid: &DreamPid, park: NativeFiberPark) {
        if let Some(fiber) = self.fibers.get_mut(pid) {
            fiber.park = park;
        }
    }

    fn install_fiber_ref_await(
        &mut self,
        pid: &DreamPid,
        refs: Vec<DreamRef>,
        deadline_ms: Option<u64>,
    ) {
        let Some(pid_key) = self.local_pid_key(pid) else {
            return;
        };
        let deadline = deadline_ms.map(|ms| dreamvm_timer::now_ms().saturating_add(ms));
        let timeout_ref = deadline.and_then(|deadline| self.arm_await_timeout(&pid_key, deadline));
        self.with_resident_mut(&pid_key, |process| {
            process.mailbox_await = Some(Box::new(MailboxAwaitState {
                spec: MailboxAwait::new(refs, deadline_ms),
                watermark: 0,
                removals_snapshot: process.inbox.removals(),
                timed_out: false,
                timeout_ref,
            }));
        });
    }

    fn resolve_fiber_ref_await(&mut self, pid: &DreamPid) -> Option<Resume> {
        let pid = self.local_pid_key(pid)?;
        match self.with_resident_mut(&pid, dreamvm_process::Process::resolve_mailbox_await)? {
            Some(MailboxAwaitResolution::Matched { reply, .. }) => {
                Some(Resume::Message(unwrap_ok_reply(reply)))
            }
            Some(MailboxAwaitResolution::TimedOut { .. }) => Some(Resume::TimedOut),
            _ => None,
        }
    }

    fn start_fiber_gen_call(
        &mut self,
        caller: &DreamPid,
        server: Term,
        request: Term,
        deadline_ms: Option<u64>,
    ) -> NativeFiberPark {
        if self.fiber_dest_is_remote(&server) {
            self.fibers.get_mut(caller).expect("fiber exists").resume = Resume::CallUnroutable;
            return NativeFiberPark::Ready;
        }
        let Some(server) = self.resolve_fiber_dest(&server) else {
            self.fibers.get_mut(caller).expect("fiber exists").resume =
                Resume::CallFailed(atom_term("noproc"));
            return NativeFiberPark::Ready;
        };
        let Some(reply_ref) = self.wire_out_gen_call(caller, &server, request) else {
            self.fibers.get_mut(caller).expect("fiber exists").resume =
                Resume::CallFailed(atom_term("noproc"));
            return NativeFiberPark::Ready;
        };
        self.install_fiber_ref_await(caller, vec![reply_ref.clone()], deadline_ms);
        NativeFiberPark::GenCall { reply_ref, server }
    }

    fn start_fiber_multi_call(
        &mut self,
        caller: &DreamPid,
        servers: Vec<Term>,
        request: Term,
        deadline_ms: Option<u64>,
    ) -> NativeFiberPark {
        let mut input_servers = Vec::with_capacity(servers.len());
        let mut pending = Vec::with_capacity(servers.len());
        let mut server_down = Vec::new();
        let mut unroutable = Vec::new();
        for server in servers {
            let ReprView::Pid(server) = server.view() else {
                continue;
            };
            let server = server.clone();
            let index = input_servers.len();
            input_servers.push(server.clone());
            if server
                .local_parts(self.services.identity_domain())
                .is_none()
            {
                unroutable.push(index);
                continue;
            }
            match self.wire_out_gen_call(caller, &server, request.clone()) {
                Some(reply_ref) => pending.push((index, reply_ref, server)),
                None => server_down.push((index, OffHeapTerm::detach(&atom_term("noproc")))),
            }
        }
        if !pending.is_empty() {
            self.install_fiber_ref_await(
                caller,
                pending
                    .iter()
                    .map(|(_, reply_ref, _)| reply_ref.clone())
                    .collect(),
                None,
            );
        }
        NativeFiberPark::MultiCall {
            servers: input_servers,
            pending,
            replies: Vec::new(),
            server_down,
            unroutable,
            timed_out: Vec::new(),
            deadline: deadline_ms.map(|ms| dreamvm_timer::now_ms().saturating_add(ms)),
        }
    }

    fn resolve_fiber_dest(&self, destination: &Term) -> Option<DreamPid> {
        match destination.view() {
            ReprView::Pid(pid) if pid.local_parts(self.services.identity_domain()).is_some() => {
                Some(pid.clone())
            }
            ReprView::Atom(atom) => {
                match self
                    .services
                    .whereis_name(&AtomIndex::pack(atom.atom().clone(), 0, 0))?
                {
                    RegName::Pid(pid) => Some(pid),
                    _ => None,
                }
            }
            ReprView::Tuple(fields) if fields.len() == 2 => {
                let (ReprView::Atom(name), ReprView::Atom(node)) =
                    (fields[0].view(), fields[1].view())
                else {
                    return None;
                };
                if !self.services.is_local_node(node.atom()) {
                    return None;
                }
                match self.services.whereis_name(name)? {
                    RegName::Pid(pid) => Some(pid),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn fiber_dest_is_remote(&self, destination: &Term) -> bool {
        match destination.view() {
            ReprView::Pid(pid) => pid.local_parts(self.services.identity_domain()).is_none(),
            ReprView::Tuple(fields) if fields.len() == 2 => {
                matches!(fields[1].view(), ReprView::Atom(node) if !self.services.is_local_node(node.atom()))
            }
            _ => false,
        }
    }

    fn wire_out_gen_call(
        &mut self,
        caller: &DreamPid,
        server: &DreamPid,
        request: Term,
    ) -> Option<DreamRef> {
        caller.local_parts(self.services.identity_domain())?;
        let server_key = self.local_pid_key(server)?;
        let reply_ref = self.services.mint_ref();
        self.with_resident_ops(|residents| residents.monitor(caller, server, reply_ref.clone()))?;
        let from = Term::tuple2(
            Term::pid(caller.clone()),
            Term::reference(reply_ref.clone()),
        );
        let envelope = Term::tuple3(atom_term("$gen_call"), from, request);
        self.with_resident_ops(|residents| residents.send(&server_key, envelope));
        Some(reply_ref)
    }
}

fn atom_term(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static ASCII atom"))
}

fn unwrap_ok_reply(reply: Term) -> Term {
    match reply.view() {
        ReprView::Tuple(elements) if elements.len() == 2 => elements[1].clone(),
        _ => reply,
    }
}

fn gen_call_reply_outcome(message: Term) -> Resume {
    if let ReprView::Tuple(elements) = message.view() {
        if elements.len() == 5
            && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN")
        {
            return Resume::CallFailed(elements[4].clone());
        }
        if elements.len() == 2 {
            return Resume::Message(elements[1].clone());
        }
    }
    Resume::Message(message)
}

fn is_gen_call_down(message: &Term) -> bool {
    matches!(
        message.view(),
        ReprView::Tuple(elements)
            if elements.len() == 5
                && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN")
    )
}

enum MultiMatch {
    Reply(Term),
    Down(Term),
}

fn split_gen_call_match(message: &Term) -> Option<(DreamRef, MultiMatch)> {
    let ReprView::Tuple(elements) = message.view() else {
        return None;
    };
    if elements.len() == 5
        && matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN")
        && let ReprView::Ref(reply_ref) = elements[1].view()
    {
        return Some((reply_ref.clone(), MultiMatch::Down(elements[4].clone())));
    }
    if elements.len() == 2
        && let ReprView::Ref(reply_ref) = elements[0].view()
    {
        return Some((reply_ref.clone(), MultiMatch::Reply(elements[1].clone())));
    }
    None
}

fn build_multi_call_done(
    servers: Vec<DreamPid>,
    replies: Vec<(usize, OffHeapTerm)>,
    server_down: Vec<(usize, OffHeapTerm)>,
    unroutable: Vec<usize>,
    timed_out: Vec<usize>,
) -> Resume {
    use dreamvm_fiber::channel::MultiCallCompletion;

    let mut completions: Vec<Option<MultiCallCompletion>> = std::iter::repeat_with(|| None)
        .take(servers.len())
        .collect();
    for (index, reply) in replies {
        completions[index] = Some(MultiCallCompletion::Reply(reply));
    }
    for (index, reason) in server_down {
        completions[index] = Some(MultiCallCompletion::ServerDown(reason));
    }
    for index in unroutable {
        completions[index] = Some(MultiCallCompletion::Unroutable);
    }
    for index in timed_out {
        completions[index] = Some(MultiCallCompletion::Timeout);
    }
    Resume::MultiCallDone {
        outcomes: servers
            .into_iter()
            .zip(completions)
            .map(|(pid, completion)| {
                (
                    pid,
                    completion.expect("every fiber multi-call slot must complete"),
                )
            })
            .collect(),
    }
}

impl Default for ProcessKernel {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_fiber::{CallError, DEFAULT_STACK_BYTES, FiberBuild, Timeout, normal_result_term};
    use dreamvm_messaging::{ProcessEffectError, Request, Sig};
    use dreamvm_nif::{Decode, Encode};
    use dreamvm_node_substrate::{ProcessEffectAck, ResidentHostOp};
    use dreamvm_process::SpawnOpts;
    use dreamvm_process::signal_queue::MonitorObject;
    use dreamvm_term::{ErasedResource, ResourceRef};
    use std::any::Any;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    #[cfg(feature = "beam")]
    use dreamvm_interp::ProcessImpl as InterpreterProcess;
    #[cfg(feature = "beam")]
    use dreamvm_ir::{DreamModule, Instruction, Label, LabelOffsets};

    fn claimed_kernel() -> ProcessKernel {
        let mut kernel = ProcessKernel::new();
        kernel
            .claim_resident_home()
            .expect("the unit fixture starts on its final owner thread");
        kernel
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[test]
    fn selected_routed_ready_link_drains_through_taskless_stable_producer() {
        use dreamvm_resources::cross_sched::Channel;

        let mut kernel = claimed_kernel();
        let parent = kernel.spawn_resident(SpawnOpts::default());
        let child = kernel.spawn_resident(SpawnOpts::default());
        let route = kernel
            .state()
            .pid_directory_handle()
            .resolve_route(&parent)
            .expect("the published parent retains one exact active route");
        let (raw_sender, _raw_receiver) = Channel::<CrossSchedSignal>::new();
        kernel
            .state_mut()
            .install_cross_sched_outbox(0, vec![raw_sender], Box::new(|_| 0));
        let (routed_sender, routed_receiver) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        kernel
            .state_mut()
            .install_routed_cross_sched_outbox(vec![routed_sender], Box::new(|_| None));

        assert!(
            kernel
                .with_resident_mut(&child, |process| process.try_reserve_ready_link().is_ok())
                .unwrap_or(false)
        );
        assert_eq!(
            kernel.state().stage_exact_ready_link(&child, route),
            Some(parent.clone())
        );
        kernel
            .with_resident_mut(&child, |process| {
                process.rare_mut().links.insert(parent.clone());
            })
            .expect("the child retains its reserved ready-link half");
        assert!(matches!(
            routed_receiver.drain().as_slice(),
            [routed]
                if matches!(
                    routed.signal(),
                    CrossSchedSignal::Wake { target } if target == &parent
                )
        ));
        assert!(kernel.resident_has_staged_ingress(&parent));
        assert_eq!(
            kernel.drain_selected_resident_staging(&parent),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        );
        assert!(!kernel.resident_has_staged_ingress(&parent));
        assert!(kernel.drain_native_process_signals(&parent));
        assert!(
            kernel
                .with_resident(&parent, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&child))
                })
                .unwrap_or(false)
        );
    }

    /// Render one resident's BEAM-observable state with PIDs normalised to
    /// fixture indexes, so two backends over different VM domains compare.
    fn observable(
        process: &dreamvm_process::Process,
        pids: &[DreamPid],
        refs: &[DreamRef],
    ) -> String {
        let index = |pid: &DreamPid| {
            pids.iter()
                .position(|candidate| candidate == pid)
                .map_or_else(|| "?".to_owned(), |at| at.to_string())
        };
        let ref_index = |monitor_ref: &DreamRef| {
            refs.iter()
                .position(|candidate| candidate == monitor_ref)
                .map_or_else(|| "?".to_owned(), |at| at.to_string())
        };
        let rare = process.rare_opt();
        let mut links: Vec<String> = rare
            .map(|rare| rare.links.iter().map(index).collect())
            .unwrap_or_default();
        links.sort();
        let mut monitors_in: Vec<String> = rare
            .map(|rare| {
                rare.monitors_in
                    .iter()
                    .map(|(monitor_ref, pid)| format!("{}->{}", ref_index(monitor_ref), index(pid)))
                    .collect()
            })
            .unwrap_or_default();
        monitors_in.sort();
        let mut monitors_out: Vec<String> = rare
            .map(|rare| {
                rare.monitors_out
                    .iter()
                    .map(|(monitor_ref, target)| {
                        format!(
                            "{}->{}",
                            ref_index(monitor_ref),
                            target.process_pid().map_or_else(|| "-".to_owned(), &index)
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        monitors_out.sort();
        let mut suspenders: Vec<String> = rare
            .map(|rare| {
                rare.suspenders
                    .iter()
                    .map(|(pid, count)| format!("{}:{count}", index(pid)))
                    .collect()
            })
            .unwrap_or_default();
        suspenders.sort();
        let mut suspending: Vec<String> = rare
            .map(|rare| rare.suspending.iter().map(index).collect())
            .unwrap_or_default();
        suspending.sort();
        format!(
            "status={:?} trap_exit={} gl={} mailbox={:?} links=[{}] monitors_out=[{}] \
             monitors_in=[{}] suspenders=[{}] suspending=[{}]",
            process.status,
            process.flags.trap_exit,
            process
                .group_leader
                .as_ref()
                .map_or_else(|| "-".to_owned(), index),
            process
                .inbox
                .peek_all()
                .iter()
                .map(|term| {
                    // Mailbox terms carry raw pids and refs, and the two VM
                    // domains mint different ones for the same fixture slot.
                    // Normalise both to their fixture index, exactly as the
                    // relationship sets above already do.
                    let mut rendered = format!("{term:?}");
                    for (at, pid) in pids.iter().enumerate() {
                        rendered = rendered.replace(&format!("{pid:?}"), &format!("pid{at}"));
                    }
                    for (at, monitor_ref) in refs.iter().enumerate() {
                        rendered =
                            rendered.replace(&format!("{monitor_ref:?}"), &format!("ref{at}"));
                    }
                    rendered
                })
                .collect::<Vec<_>>(),
            links.join(","),
            monitors_out.join(","),
            monitors_in.join(","),
            suspenders.join(","),
            suspending.join(","),
        )
    }

    /// Run one scripted `ResidentOps` sequence through the standalone
    /// `ProcessTable` reference and through a production `ResidentStore` lease, and require
    /// both the returned observations and the resulting resident state to
    /// match.
    ///
    /// `ProcessTable` remains a process-layer reference implementation of the
    /// same semantic contract. This comparison guards the Store-backed
    /// derivation without granting the table production storage authority.
    /// Which of the two callback bindings a comparison exercises.
    ///
    /// The scheduler binds `ResidentOps` with a current resident once per run
    /// slice and without one at every slot-boundary site - drain, routing,
    /// introspection, shutdown. Those are different code paths on both sides
    /// of the comparison, so every script runs through both.
    #[derive(Clone, Copy, Debug)]
    enum ResidentBinding {
        Current,
        Unleased,
    }

    /// A complete removal walk applied to the fixture's resident 0 after the
    /// script, through the owner seam rather than through `ResidentOps`.
    ///
    /// `exit_process` and `remove_process_halted` are the two bodies the
    /// switch has to run under a different physical owner, and they are the
    /// largest and most interleaved in the crate. Running them here is what
    /// proves the store-side `ResidentOwner` implementation, and in particular
    /// that its peer write derives the same run-lane membership the reference
    /// expresses as a wake nomination.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Removal {
        /// The script is the whole comparison.
        None,
        /// `exit_process` with an abnormal reason.
        Exit,
        /// `remove_process_halted`.
        Halted,
    }

    fn apply_removal(
        owner: &mut impl dreamvm_process::ResidentOwner,
        removal: Removal,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::ResidentRetirement> {
        match removal {
            Removal::None => None,
            Removal::Exit => dreamvm_process::exit_process(
                owner,
                pid,
                ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
            ),
            Removal::Halted => dreamvm_process::remove_process_halted(owner, pid),
        }
    }

    /// Apply the same common walk through the production table wrapper, which
    /// consumes its returned retirement through the table's concrete cleanup.
    fn apply_table_removal(table: &mut ProcessTable, removal: Removal, pid: &DreamPid) {
        match removal {
            Removal::None => {}
            Removal::Exit => table.exit_process(
                pid,
                ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
            ),
            Removal::Halted => table.remove_process_halted(pid),
        }
    }

    /// One scheduler-owned probe run against BOTH owners after the script.
    ///
    /// A `ResidentOps` script cannot reach a scheduler-owned operation:
    /// publication of pending work, the delivery and distribution variants,
    /// and the timers are `ResidentOwner` methods rather than semantic ones,
    /// because each needs both halves at once and none is what a BIF sees.
    /// Without this tier every one of them gets a store body at the storage
    /// flip with no backend comparison at all.
    ///
    /// It is a trait rather than a closure because the two owners are
    /// different concrete types and one closure cannot be generic over both.
    trait OwnerProbe {
        fn probe<O: ResidentOwner>(
            &self,
            owner: &mut O,
            pids: &[DreamPid],
            refs: &[DreamRef],
        ) -> Vec<String>;
    }

    /// The probe for a fixture whose whole question `ResidentOps` answers.
    struct NoProbe;

    impl OwnerProbe for NoProbe {
        fn probe<O: ResidentOwner>(
            &self,
            _owner: &mut O,
            _pids: &[DreamPid],
            _refs: &[DreamRef],
        ) -> Vec<String> {
            Vec::new()
        }
    }

    /// Render a PID list as fixture indexes, so two VM domains compare.
    fn pid_indexes(rendered: &[DreamPid], pids: &[DreamPid]) -> String {
        rendered
            .iter()
            .map(|pid| {
                pids.iter()
                    .position(|candidate| candidate == pid)
                    .map_or_else(|| "?".to_owned(), |at| at.to_string())
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Render one fixture resident, or say it is gone.
    fn observable_or_gone(
        process: Option<&dreamvm_process::Process>,
        pids: &[DreamPid],
        refs: &[DreamRef],
    ) -> String {
        process.map_or_else(
            || "gone".to_owned(),
            |process| observable(process, pids, refs),
        )
    }

    /// Observe the standalone backend's wake count without consuming the
    /// nomination the differential harness compares after the script.
    fn observe_pending_wakeup_count(ops: &mut ResidentOps<'_>) -> usize {
        let wakeups = ops.take_pending_wakeups();
        let count = wakeups.len();
        ops.queue_wakeups(wakeups);
        count
    }

    fn assert_backends_agree(
        residents: usize,
        monitor_refs: usize,
        prepare: impl Fn(usize, &mut dreamvm_process::Process),
        script: impl Fn(&mut ResidentOps<'_>, &[DreamPid], &[DreamRef]) -> Vec<String>,
    ) {
        assert_backends_agree_with_tags(
            residents,
            monitor_refs,
            prepare,
            |_, _| Vec::new(),
            script,
        );
    }

    /// As [`assert_backends_agree`], with a custom DOWN tag retained by an
    /// exact resident before the script runs.
    ///
    /// The two owners store tags in different places: `ProcessTable` keeps one
    /// scheduler-global map keyed by ref, while a resident store keeps them in
    /// the observing resident's own body. Seeding therefore has to name the
    /// owner even though the reference implementation ignores it, which is the
    /// whole reason the tag lookups carry one.
    fn assert_backends_agree_with_tags(
        residents: usize,
        monitor_refs: usize,
        prepare: impl Fn(usize, &mut dreamvm_process::Process),
        tags: impl Fn(usize, &[DreamRef]) -> Vec<(DreamRef, Term)>,
        script: impl Fn(&mut ResidentOps<'_>, &[DreamPid], &[DreamRef]) -> Vec<String>,
    ) {
        assert_backends_agree_through(
            residents,
            monitor_refs,
            prepare,
            tags,
            |_, _, _| {},
            script,
            &NoProbe,
            Removal::None,
        );
    }

    /// As [`assert_backends_agree`], with a scheduler-owned probe run against
    /// both owners after the script.
    fn assert_backends_agree_probed(
        residents: usize,
        monitor_refs: usize,
        prepare: impl Fn(usize, &mut dreamvm_process::Process),
        script: impl Fn(&mut ResidentOps<'_>, &[DreamPid], &[DreamRef]) -> Vec<String>,
        probe: &impl OwnerProbe,
    ) {
        assert_backends_agree_through(
            residents,
            monitor_refs,
            prepare,
            |_, _| Vec::new(),
            |_, _, _| {},
            script,
            probe,
            Removal::None,
        );
    }

    /// As [`assert_backends_agree_with_tags`], with a post-ref body seeding
    /// hook and a complete removal walk run through the owner seam after the
    /// script.
    ///
    /// `seed` exists because the fixture mints its monitor refs after
    /// `prepare` has run, so relationship state that is keyed by a ref -- an
    /// EEP-76 priority monitor, a recorded name-monitor object -- cannot be
    /// established until both exist. It writes through `Process` fields, which
    /// live in the same place under both owners, so it seeds identically.
    #[allow(clippy::too_many_arguments)]
    fn assert_backends_agree_through(
        residents: usize,
        monitor_refs: usize,
        prepare: impl Fn(usize, &mut dreamvm_process::Process),
        tags: impl Fn(usize, &[DreamRef]) -> Vec<(DreamRef, Term)>,
        seed: impl Fn(usize, &mut dreamvm_process::Process, &[DreamRef]),
        script: impl Fn(&mut ResidentOps<'_>, &[DreamPid], &[DreamRef]) -> Vec<String>,
        probe: &impl OwnerProbe,
        removal: Removal,
    ) {
        assert_binding_backends_agree(
            ResidentBinding::Current,
            residents,
            monitor_refs,
            &prepare,
            &tags,
            &seed,
            &script,
            probe,
            removal,
        );
        assert_binding_backends_agree(
            ResidentBinding::Unleased,
            residents,
            monitor_refs,
            &prepare,
            &tags,
            &seed,
            &script,
            probe,
            removal,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_binding_backends_agree(
        binding: ResidentBinding,
        residents: usize,
        monitor_refs: usize,
        prepare: &impl Fn(usize, &mut dreamvm_process::Process),
        tags: &impl Fn(usize, &[DreamRef]) -> Vec<(DreamRef, Term)>,
        seed: &impl Fn(usize, &mut dreamvm_process::Process, &[DreamRef]),
        script: &impl Fn(&mut ResidentOps<'_>, &[DreamPid], &[DreamRef]) -> Vec<String>,
        probe: &impl OwnerProbe,
        removal: Removal,
    ) {
        // Reference: the standalone ProcessTable semantic backend.
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let table_pids: Vec<DreamPid> = (0..residents)
            .map(|_| table.spawn(SpawnOpts::default()))
            .collect();
        for (at, pid) in table_pids.iter().enumerate() {
            prepare(
                at,
                table.get_mut(pid).expect("the fixture resident is seated"),
            );
        }
        let table_refs: Vec<DreamRef> = (0..monitor_refs).map(|_| table.mint_ref()).collect();
        for at in 0..table_pids.len() {
            for (monitor_ref, tag) in tags(at, &table_refs) {
                table
                    .monitor_tags
                    .insert(monitor_ref, dreamvm_term::OffHeapTerm::detach(&tag));
            }
        }
        for (at, pid) in table_pids.iter().enumerate() {
            seed(
                at,
                table.get_mut(pid).expect("the fixture resident is seated"),
                &table_refs,
            );
        }
        let current_key = table
            .local_pid_key(&table_pids[0])
            .expect("the fixture pid is local");
        let table_current = match binding {
            ResidentBinding::Current => Some(dreamvm_process::CurrentResident::new(
                &table_pids[0],
                &current_key,
            )),
            ResidentBinding::Unleased => None,
        };
        let mut residents_ops = ResidentOps::bind(&mut table, table_current);
        let mut table_returns = script(&mut residents_ops, &table_pids, &table_refs);
        table_returns.extend(probe.probe(&mut table, &table_pids, &table_refs));
        apply_table_removal(&mut table, removal, &table_pids[0]);
        let mut table_wakes: Vec<String> = table
            .take_pending_wakeups()
            .iter()
            .map(|pid| {
                table_pids
                    .iter()
                    .position(|candidate| candidate == pid)
                    .map_or_else(|| "?".to_owned(), |at| at.to_string())
            })
            .collect();
        table_wakes.sort();
        table_wakes.dedup();
        let table_state: Vec<String> = table_pids
            .iter()
            .map(|pid| observable_or_gone(table.get(pid), &table_pids, &table_refs))
            .collect();

        // Candidate: the lease-backed callback context.
        let atoms = Arc::new(AtomTable::default());
        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits(
            atoms,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            ProcessLimit::new(64).expect("the fixture process limit is valid"),
        );
        let mut store = crate::resident_store::ResidentStore::new(
            state.identity_domain().clone(),
            state.pid_directory_handle(),
            0,
        );
        store
            .claim_current_thread()
            .expect("the fixture starts on its final thread");
        let store_pids: Vec<DreamPid> = (0..residents)
            .map(|_| seat_beam_runtime_resident(&mut state, &mut store))
            .collect();
        for (at, pid) in store_pids.iter().enumerate() {
            let mut lease = store
                .lease_pid(pid)
                .expect("the store observes its own resident")
                .expect("the fixture resident is seated");
            prepare(at, lease.process_mut());
            lease.finish_parked();
        }
        let store_refs: Vec<DreamRef> = (0..monitor_refs).map(|_| state.mint_ref()).collect();
        for (at, pid) in store_pids.iter().enumerate() {
            let seeded = tags(at, &store_refs);
            if seeded.is_empty() {
                continue;
            }
            let mut lease = store
                .lease_pid(pid)
                .expect("the store observes its own resident")
                .expect("the fixture resident is seated");
            for (monitor_ref, tag) in seeded {
                lease.insert_monitor_tag(monitor_ref, dreamvm_term::OffHeapTerm::detach(&tag));
            }
            lease.finish_parked();
        }
        for (at, pid) in store_pids.iter().enumerate() {
            let mut lease = store
                .lease_pid(pid)
                .expect("the store observes its own resident")
                .expect("the fixture resident is seated");
            seed(at, lease.process_mut(), &store_refs);
            lease.finish_parked();
        }
        let observed_exited_before_drop = Arc::new(AtomicBool::new(false));
        if removal != Removal::None {
            let mut lease = store
                .lease_pid(&store_pids[0])
                .expect("the store observes its own resident")
                .expect("the fixture resident is seated");
            lease
                .body_mut()
                .install_terminal_status_drop_probe(Arc::clone(&observed_exited_before_drop));
            lease.finish_parked();
        }
        let current_key =
            dreamvm_process::LocalPidKey::validated(state.identity_domain(), &store_pids[0])
                .expect("the fixture pid is local");
        // A resident the store leaves runnable while scheduling nothing for it
        // sits on no run lane and nothing will ever pick it up. The comparison
        // below cannot see one: its status row matches the reference exactly
        // (both owners say `Runnable`), and a store that scheduled nothing
        // trivially satisfies the containment check. So the set is measured
        // before and after and required not to grow. The fixture seats every
        // resident parked while its status is still the `Runnable` a fresh
        // reservation carries, which is why this is a delta rather than an
        // absolute.
        let runnable_before: Vec<usize> = store_pids
            .iter()
            .enumerate()
            .filter(|(_, pid)| {
                store
                    .with_resident(pid, |process| process.status == ProcessStatus::Runnable)
                    .expect("the fixture store observes its own resident")
                    .expect("the fixture resident is seated")
            })
            .map(|(at, _)| at)
            .collect();
        let store_returns = match binding {
            ResidentBinding::Current => {
                let mut lease = store
                    .lease_pid(&store_pids[0])
                    .expect("the store observes its own resident")
                    .expect("the current resident is seated");
                let (returns, disposition, retirement) = lease
                    .with_active_beam(|scope| {
                        let (_task, _roots, residents) = scope.into_parts();
                        let mut context = ResidentCallbackContext {
                            state: &mut state,
                            residents: ResidentAccess::Current(residents),
                            current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                        };
                        let mut backend = dreamvm_process::ResidentCallbackBackend::new(
                            &mut context,
                            &ResidentCallbackContext::CALLBACKS,
                        );
                        let mut ops = ResidentOps::bind_callbacks(
                            &mut backend,
                            Some(dreamvm_process::CurrentResident::new(
                                &store_pids[0],
                                &current_key,
                            )),
                        );
                        let mut returns = script(&mut ops, &store_pids, &store_refs);
                        let _ = &ops;
                        let _ = &backend;
                        returns.extend(probe.probe(&mut context, &store_pids, &store_refs));
                        let retirement = apply_removal(&mut context, removal, &store_pids[0]);
                        (returns, context.current_disposition.get(), retirement)
                    })
                    .expect("the current differential installs active BEAM execution");
                // The store expresses a wake as queue membership, not as a
                // pending list, so the lease's own disposition is part of the
                // answer. A terminal walk returns its close claim to this
                // physical owner, which recovers and consumes the actual
                // lease by value.
                if let Some(retirement) = retirement {
                    let (pid, closing) = retirement.into_parts();
                    assert!(
                        lease.is_current_pid(&pid),
                        "a leased removal retires the resident whose slice is running"
                    );
                    lease.begin_close_with_claim(closing).finish();
                } else {
                    match disposition {
                        CurrentLeaseDisposition::Restore => lease.finish_parked(),
                        CurrentLeaseDisposition::Queued => {
                            let _queued = lease.finish_queued(false);
                        }
                    }
                }
                returns
            }
            ResidentBinding::Unleased => {
                let mut context = ResidentCallbackContext {
                    state: &mut state,
                    residents: ResidentAccess::Unleased(&mut store),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };
                let mut returns = ResidentOps::with_callbacks(
                    &mut context,
                    &ResidentCallbackContext::CALLBACKS,
                    None,
                    |ops| script(ops, &store_pids, &store_refs),
                );
                returns.extend(probe.probe(&mut context, &store_pids, &store_refs));
                let retirement = apply_removal(&mut context, removal, &store_pids[0]);
                let ResidentAccess::Unleased(store) = context.residents else {
                    unreachable!("an unleased binding retains the store boundary")
                };
                if let Some(retirement) = retirement {
                    let (pid, closing) = retirement.into_parts();
                    let lease = store
                        .lease_pid(&pid)
                        .expect("a retiring resident observes a coherent store")
                        .expect("a retiring resident remains seated until cleanup");
                    lease.begin_close_with_claim(closing).finish();
                }
                returns
            }
        };
        if removal != Removal::None {
            assert!(
                observed_exited_before_drop.load(Ordering::Acquire),
                "{removal:?} under {binding:?} must reach Exited before resident destruction"
            );
        }
        let _ = &current_key;
        store
            .drain_pending_wakeups()
            .expect("the fixture store drains its own wakeups");
        let mut store_wakes = Vec::new();
        while let Some(lease) = store.dequeue().expect("the fixture queue stays valid") {
            store_wakes.push(
                store_pids
                    .iter()
                    .position(|candidate| candidate == &lease.process().pid)
                    .map_or_else(|| "?".to_owned(), |at| at.to_string()),
            );
            lease.finish_parked();
        }
        store_wakes.sort();
        store_wakes.dedup();
        let store_state: Vec<String> = store_pids
            .iter()
            .map(|pid| {
                let Some(lease) = store
                    .lease_pid(pid)
                    .expect("the store observes its own resident")
                else {
                    return "gone".to_owned();
                };
                let rendered = observable_or_gone(Some(lease.process()), &store_pids, &store_refs);
                lease.finish_parked();
                rendered
            })
            .collect();

        assert_eq!(
            store_returns, table_returns,
            "the store backend answered differently from the table backend under {binding:?}"
        );
        // The two owners express a wake differently, and the difference is by
        // design rather than an artefact. ProcessTable has no run-lane
        // authority: it records wake candidates and lets its scheduler resolve
        // eligibility at drain time. Some operations, including resume, may
        // update process status before that drain. The Store decides physical
        // membership eagerly because its run lanes are the membership. The raw
        // lists therefore cannot be compared, nor can raw status while a wake
        // is in flight.
        //
        // What IS asserted is that each owner's answer is complete on its own
        // terms, in all four directions the switch can get wrong.

        // 1. The store must never schedule a resident the reference would not
        //    have considered at all.
        for scheduled in &store_wakes {
            assert!(
                table_wakes.contains(scheduled),
                "the store backend scheduled resident {scheduled} under {binding:?}, which \
                 the table backend never nominated (store={store_wakes:?} \
                 table={table_wakes:?})"
            );
        }

        // 2. A `Waiting` resident under the store is one that nothing woke.
        //    The reference nominating it means a delivery owed it a wake, and
        //    an owed wake the store did not encode as membership is simply
        //    lost: the resident holds a message it will never be scheduled to
        //    read. This is invisible to the row comparison below, because a
        //    lost wake leaves BOTH owners showing `Waiting`.
        for (at, store_row) in store_state.iter().enumerate() {
            let at = at.to_string();
            assert!(
                !(store_row.starts_with("status=Waiting ") && table_wakes.contains(&at)),
                "resident {at} is still waiting under {binding:?} while the table nominated a \
                 wake for it, so the store owes it a schedule it never took \
                 (store={store_wakes:?} table={table_wakes:?})"
            );
        }

        // 3. Rows compare exactly, except for the eager flip itself: where the
        //    reference nominated a wake and the store took it, the store has
        //    already made the transition the standalone table caller would make. Nothing
        //    else about the row may differ, and the allowance is granted per
        //    resident rather than globally.
        for (at, (table_row, store_row)) in table_state.iter().zip(&store_state).enumerate() {
            let key = at.to_string();
            let table_row = if table_wakes.contains(&key)
                && store_wakes.contains(&key)
                && table_row.starts_with("status=Waiting ")
            {
                table_row.replacen("status=Waiting ", "status=Runnable ", 1)
            } else {
                table_row.clone()
            };
            assert_eq!(
                *store_row, table_row,
                "resident {at} differs after the same operation sequence under {binding:?}"
            );
        }

        // 4. The converse of (2): a resident the store left runnable without
        //    scheduling sits on no run lane, and nothing will ever pick it up.
        //    Three exclusions, each a fixture fact rather than a weakening:
        //    the leased resident, whose disposition the run loop owns at the
        //    end of its own slice; a resident that was already runnable and
        //    parked before the sequence, which the fixture's own seating
        //    produces; and a resident the reference never nominated either,
        //    which is what a script that drains the wake buffer itself leaves
        //    behind on both sides.
        for (at, store_row) in store_state.iter().enumerate() {
            if (matches!(binding, ResidentBinding::Current) && at == 0)
                || runnable_before.contains(&at)
                || !store_row.starts_with("status=Runnable ")
                || store_wakes.contains(&at.to_string())
                || !table_wakes.contains(&at.to_string())
            {
                continue;
            }
            panic!(
                "resident {at} became runnable under {binding:?} without the store scheduling \
                 it, so it holds no run-lane membership and no nomination and nothing will \
                 ever pick it up (store={store_wakes:?} table={table_wakes:?})"
            );
        }
    }

    #[test]
    fn backends_agree_on_suspend_and_resume_of_a_waiting_target() {
        assert_backends_agree(
            2,
            0,
            |at, process| {
                // A waiting target must still be parked by a suspend: the
                // waiting-suspend law.
                if at == 1 {
                    process.status = ProcessStatus::Waiting;
                }
            },
            |ops, pids, _refs| {
                let mut out = Vec::new();
                out.push(format!("s1={}", ops.suspend_target(&pids[0], &pids[1])));
                out.push(format!("s2={}", ops.suspend_target(&pids[0], &pids[1])));
                out.push(format!("send={}", ops.send(&pids[1], Term::from(1_i64))));
                out.push(format!("wakes={}", observe_pending_wakeup_count(ops)));
                out.push(format!("r1={:?}", ops.resume_target(&pids[0], &pids[1])));
                out.push(format!("r2={:?}", ops.resume_target(&pids[0], &pids[1])));
                out.push(format!("wakes={}", observe_pending_wakeup_count(ops)));
                out
            },
        );
    }

    /// The interpreter consumes Store wake nominations into its slot-local
    /// signal buffer before the current lease settles. The membership write
    /// therefore has to queue an active BEAM peer at the resume transition;
    /// leaving it parked and relying only on the nomination strands a
    /// `Runnable` process when the slot-local drain observes no status change.
    #[test]
    fn current_resume_queues_the_active_beam_peer_before_wake_collection() {
        let atoms = Arc::new(AtomTable::default());
        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits(
            atoms,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            ProcessLimit::new(64).expect("the fixture process limit is valid"),
        );
        let mut store = crate::resident_store::ResidentStore::new(
            state.identity_domain().clone(),
            state.pid_directory_handle(),
            0,
        );
        store
            .claim_current_thread()
            .expect("the fixture starts on its final owner thread");
        let current = seat_beam_runtime_resident(&mut state, &mut store);
        let target = seat_beam_runtime_resident(&mut state, &mut store);
        let mut target_lease = store
            .lease_pid(&target)
            .expect("the store observes its peer")
            .expect("the active BEAM peer is seated");
        target_lease.process_mut().status = ProcessStatus::Waiting;
        target_lease.finish_parked();

        let current_key =
            dreamvm_process::LocalPidKey::validated(state.identity_domain(), &current)
                .expect("the current pid belongs to the fixture VM");
        let mut current_lease = store
            .lease_pid(&current)
            .expect("the store observes its current resident")
            .expect("the active BEAM current resident is seated");
        let nominations = current_lease
            .with_active_beam(|scope| {
                let (_task, _roots, residents) = scope.into_parts();
                let mut context = ResidentCallbackContext {
                    state: &mut state,
                    residents: ResidentAccess::Current(residents),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };
                ResidentOps::with_callbacks(
                    &mut context,
                    &ResidentCallbackContext::CALLBACKS,
                    Some(dreamvm_process::CurrentResident::new(
                        &current,
                        &current_key,
                    )),
                    |ops| {
                        assert_eq!(ops.suspend_target(&current, &target), 1);
                        assert_eq!(ops.resume_target(&current, &target), Some(0));
                        ops.take_pending_wakeups()
                    },
                )
            })
            .expect("the current fixture owns active BEAM execution");
        assert_eq!(
            nominations,
            vec![target.clone()],
            "the interpreter collects the exact resume nomination"
        );
        current_lease.finish_parked();

        let target_lease = store
            .dequeue()
            .expect("resume retains coherent lane membership")
            .expect("the resumed active BEAM peer owns a lane token");
        assert_eq!(target_lease.process().pid, target);
        assert_eq!(target_lease.process().status, ProcessStatus::Runnable);
        target_lease.finish_parked();
        assert!(
            store
                .dequeue()
                .expect("the fixture queue remains coherent")
                .is_none(),
            "resume publishes exactly one peer lane token"
        );
    }

    #[test]
    fn backends_agree_on_links_monitors_and_flags() {
        assert_backends_agree(
            3,
            0,
            |_, _| {},
            |ops, pids, _refs| {
                let mut out = Vec::new();
                out.push(format!(
                    "gl={}",
                    ops.set_group_leader(&pids[0], pids[1].clone())
                ));
                out.push(format!("trap={:?}", ops.set_trap_exit(&pids[1], true)));
                out.push(format!("link={}", ops.link(&pids[0], &pids[1])));
                out.push(format!("link2={}", ops.link(&pids[1], &pids[2])));
                out.push(format!("unlink={}", ops.unlink(&pids[1], &pids[2])));
                out.push(format!("alive0={}", ops.is_alive(&pids[0])));
                out.push(format!("alive2={}", ops.is_alive(&pids[2])));
                out.push(format!("count={}", ops.resident_count()));
                out
            },
        );
    }

    /// `TrapWaiting` is the one status the publication surface exists for,
    /// and nothing else in this region produces it.
    ///
    /// A trap republication that goes missing is the invisible failure: no
    /// panic, no wrong answer, just a resident that is never polled again. The
    /// two owners publish through genuinely different mechanisms -- the table
    /// keys its index by the exact pid, the store by a generation-checked
    /// resident address -- so there is nothing vacuous about comparing them.
    #[test]
    fn backends_agree_on_republishing_a_trap_parked_resident() {
        struct DrainPublishedTraps;

        impl OwnerProbe for DrainPublishedTraps {
            fn probe<O: ResidentOwner>(
                &self,
                owner: &mut O,
                pids: &[DreamPid],
                _refs: &[DreamRef],
            ) -> Vec<String> {
                let drained = owner.pids_with_pending_traps();
                let again = owner.pids_with_pending_traps();
                vec![
                    format!("traps={}", pid_indexes(&drained, pids)),
                    format!("drained={}", pid_indexes(&again, pids)),
                ]
            }
        }

        assert_backends_agree_probed(
            3,
            0,
            |_at, process| {
                // Every fixture resident is parked on an async trap. Only this
                // status reaches the republication path at all: a `Waiting`
                // resident is woken by a delivery, a `TrapWaiting` one only by
                // its own trap being polled again.
                process.status = ProcessStatus::TrapWaiting;
            },
            |ops, pids, _refs| {
                vec![
                    // Resident 0 is the LEASED one under the current binding,
                    // and that is the production shape: a trap future polled
                    // inside a slice republishes the resident running it.
                    format!("p0={}", ops.publish_pending_trap(&pids[0])),
                    format!("p1={}", ops.publish_pending_trap(&pids[1])),
                    // A second publication of the same resident must not
                    // produce a second candidate on either owner.
                    format!("again1={}", ops.publish_pending_trap(&pids[1])),
                    format!("p2={}", ops.publish_pending_trap(&pids[2])),
                ]
            },
            &DrainPublishedTraps,
        );
    }

    /// Parking a resident on a trap is a scheduling write plus a publication.
    ///
    /// The run loop parks the resident whose slice it is, so the leased
    /// binding is the production shape; the unleased arm covers the boundary
    /// paths that park a peer. Under the store the status flip names the
    /// resident's new run-lane membership, which is exactly the pairing a
    /// single `ProcessTable` field write hides.
    #[test]
    fn backends_agree_on_installing_a_trap_and_publishing_a_spawn_intent() {
        struct ParkOnTrapsAndIntents;

        impl OwnerProbe for ParkOnTrapsAndIntents {
            fn probe<O: ResidentOwner>(
                &self,
                owner: &mut O,
                pids: &[DreamPid],
                _refs: &[DreamRef],
            ) -> Vec<String> {
                let mut out = Vec::new();
                for at in [0, 1] {
                    let future: dreamvm_process::TrapFuture = Box::pin(std::future::pending());
                    out.push(format!(
                        "park{at}={}",
                        owner.install_pending_trap(&pids[at], future)
                    ));
                }
                owner.publish_spawn_intent(&pids[2]);
                owner.publish_spawn_intent(&pids[2]);
                out.push(format!(
                    "traps={}",
                    pid_indexes(&owner.pids_with_pending_traps(), pids)
                ));
                out.push(format!(
                    "intents={}",
                    pid_indexes(&owner.pids_with_spawn_intents(), pids)
                ));
                out.push(format!(
                    "introspect={}",
                    pid_indexes(&owner.pids_with_pending_introspect(), pids)
                ));
                out
            }
        }

        assert_backends_agree_probed(
            3,
            1,
            |_, _| {},
            |ops, pids, refs| {
                vec![format!(
                    "introspect={}",
                    ops.push_pending_introspect(
                        &pids[1],
                        dreamvm_process::PendingIntrospect {
                            requester: pids[0].clone(),
                            req_ref: refs[0].clone(),
                            items: dreamvm_resources::cross_sched::IntrospectItems::CurrentFunction,
                            reply: dreamvm_resources::cross_sched::IntrospectReply::new(),
                        },
                    )
                )]
            },
            &ParkOnTrapsAndIntents,
        );
    }

    /// The scheduler's own delivery and distribution variants.
    ///
    /// None of these is what a BIF sees, so a semantic script cannot name one
    /// and every one of them was invisible to this region until the owner
    /// probe existed. Each needs the state half's directory, alias table or
    /// name registry AND the target resident's mailbox in one operation, which
    /// is why they are owner methods rather than a state call plus a visit.
    ///
    /// The wake behaviour is the part worth comparing: an off-VM send and an
    /// inbound-distribution user message wake a parked receiver, a staged
    /// token send deliberately does not, and the immediate DOWN nominates the
    /// wake its semantic namesake correctly omits.
    #[test]
    fn backends_agree_on_the_owner_delivery_and_distribution_variants() {
        struct DeliveryVariants;

        impl OwnerProbe for DeliveryVariants {
            fn probe<O: ResidentOwner>(
                &self,
                owner: &mut O,
                pids: &[DreamPid],
                refs: &[DreamRef],
            ) -> Vec<String> {
                let named =
                    dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("named_server"), 0, 0);
                let absent =
                    dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("nobody"), 0, 0);
                let mut out = Vec::new();
                out.push(format!(
                    "offvm={}",
                    owner.deliver_off_vm_send(&pids[1], &Term::from(11_i64))
                ));
                out.push(format!(
                    "offvm_gone={}",
                    owner.deliver_off_vm_send(&pids[0], &Term::from(12_i64))
                ));
                out.push(format!(
                    "staged={}",
                    owner.send_msg_token_prio(
                        &pids[2],
                        &Term::from(13_i64),
                        MsgToken::Undefined,
                        false,
                    )
                ));
                out.push(format!(
                    "staged_prio={}",
                    owner.send_msg_token_prio(&pids[2], &Term::from(14_i64), MsgToken::Nil, true,)
                ));
                out.push(format!(
                    "extuser={}",
                    owner.deliver_external_user(&pids[1], Term::from(15_i64), None)
                ));
                out.push(format!(
                    "extalias={}",
                    owner.deliver_external_alias(&refs[0], Term::from(16_i64), None, false)
                ));
                out.push(format!(
                    "extalias_absent={}",
                    owner.deliver_external_alias(&refs[1], Term::from(17_i64), None, false)
                ));
                // Resident 3 is untouched by everything above, so it is
                // still parked when its DOWN arrives. That matters: every
                // other peer here has already been woken by one of the
                // deliveries, and a wake arm cannot be compared on a resident
                // that is already runnable.
                owner.deliver_immediate_pid_down_reason(&pids[3], &refs[1], &pids[1], "noproc");
                out.push(format!(
                    "byname={}",
                    owner.monitor_by_name(&pids[2], &named, refs[2].clone())
                ));
                out.push(format!(
                    "byname_absent={}",
                    owner.monitor_by_name(&pids[2], &absent, refs[3].clone())
                ));
                out
            }
        }

        assert_backends_agree_probed(
            4,
            4,
            |at, process| {
                // Both peers are parked at a receive, so every wake decision
                // the probe makes is observable: the ones that wake flip the
                // status, the staged send must leave it alone.
                if at > 0 {
                    process.status = ProcessStatus::Waiting;
                }
            },
            |ops, pids, refs| {
                let named =
                    dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("named_server"), 0, 0);
                vec![
                    format!("reg={:?}", ops.register_name(named, pids[1].clone())),
                    format!(
                        "alias={}",
                        ops.insert_alias(refs[0].clone(), pids[2].clone())
                    ),
                ]
            },
            &DeliveryVariants,
        );
    }

    /// Distribution back-pressure parks and resumes senders by PORT.
    ///
    /// The wake law here is the sharp one: a sender that still holds another
    /// suspend must NOT be resumed, and one whose last hold this releases must
    /// be. Under the store both directions are run-lane membership, so a wrong
    /// answer either strands a sender off every lane or schedules one BEAM
    /// says is suspended.
    #[test]
    fn backends_agree_on_busy_dist_port_parks_and_resumes() {
        struct BusyPortCycle;

        impl OwnerProbe for BusyPortCycle {
            fn probe<O: ResidentOwner>(
                &self,
                owner: &mut O,
                pids: &[DreamPid],
                _refs: &[DreamRef],
            ) -> Vec<String> {
                let first = owner
                    .state()
                    .identity_domain()
                    .mint_port(101)
                    .expect("the fixture port is local");
                let second = owner
                    .state()
                    .identity_domain()
                    .mint_port(102)
                    .expect("the fixture port is local");
                let status = |owner: &O, at: usize| {
                    owner
                        .with_resident(&pids[at], |process| format!("{:?}", process.status))
                        .unwrap_or_else(|| "gone".to_owned())
                };
                let mut out = Vec::new();
                // 1 parks on one port, 2 parks on both, 3 opted out of
                // back-pressure entirely.
                owner.suspend_on_dist_port(&pids[1], &first);
                owner.suspend_on_dist_port(&pids[2], &first);
                owner.suspend_on_dist_port(&pids[2], &second);
                // Re-parking the same pair adds no second hold.
                owner.suspend_on_dist_port(&pids[1], &first);
                owner.suspend_on_dist_port(&pids[3], &first);
                for at in 1..4 {
                    out.push(format!("parked{at}={}", status(owner, at)));
                }
                owner.resume_dist_port(&first);
                for at in 1..4 {
                    out.push(format!("resumed{at}={}", status(owner, at)));
                }
                // The second port still holds 2, and draining it releases the
                // last hold.
                owner.resume_dist_port(&second);
                out.push(format!("drained2={}", status(owner, 2)));
                // An already-drained port is a no-op.
                owner.resume_dist_port(&second);
                out
            }
        }

        assert_backends_agree_probed(
            4,
            0,
            |at, process| {
                // 3 carries `async_dist`, which OTP never suspends on a busy
                // port because it never adds one to the suspended set.
                if at == 3 {
                    process.flags.async_dist = true;
                }
            },
            |_ops, _pids, _refs| Vec::new(),
            &BusyPortCycle,
        );
    }

    /// The scheduler's own timer wheel, armed and expired through the owner.
    ///
    /// Three of the four kinds deliver no message at all: they act on the
    /// resident directly, which is precisely why they are owner work rather
    /// than a state call. Each carries a stale-ref guard, because the wheel
    /// keeps lazy tombstones and firing a resolved deadline would resume a
    /// resident parked on something else. The fourth resolves a registered
    /// name at FIRE time and delivers.
    #[test]
    fn backends_agree_on_arming_and_expiring_scheduler_deadlines() {
        struct DeadlineCycle;

        impl OwnerProbe for DeadlineCycle {
            fn probe<O: ResidentOwner>(
                &self,
                owner: &mut O,
                pids: &[DreamPid],
                _refs: &[DreamRef],
            ) -> Vec<String> {
                let named =
                    dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("timer_target"), 0, 0);
                let mut out = Vec::new();
                // Everything is armed in the past so one expiry pass fires it.
                owner.arm_receive_timer(&pids[1], 0, 4242);
                // The await ref is retained by the CALLER on the await state,
                // not by the arming call, and the expiry guard compares
                // against exactly that field. Retaining it here is the
                // production shape and the only way the await arm fires at
                // all.
                let await_ref = owner.arm_await_timeout(&pids[2], 0);
                out.push(format!("await={}", await_ref.is_some()));
                owner.with_resident_mut(&pids[2], |process| {
                    if let Some(state) = process.mailbox_await.as_mut() {
                        state.timeout_ref = await_ref;
                    }
                });
                out.push(format!(
                    "fiber={}",
                    owner.arm_fiber_wake(&pids[3], 0).is_some()
                ));
                // A deadline for a pid this owner does not hold arms nothing.
                out.push(format!(
                    "await_gone={}",
                    owner
                        .arm_await_timeout(&unseated_pid(owner, 9_999), 0)
                        .is_some()
                ));
                // A registered-name timer resolves its destination at fire
                // time, so it reaches 1 even though the name was bound after
                // the wheel entry existed.
                //
                // Deliberately the BARE form. The wrapped form embeds the
                // timer's own ref in the delivered message, and the two
                // fixtures mint refs from independent counters that have
                // advanced by different amounts, so the rendered mailboxes
                // would differ by an artefact rather than by behaviour. The
                // wrapping itself is one shared state function and cannot
                // diverge; the fire-time destination resolution is what is
                // worth comparing here, and both forms take the same path to
                // it.
                owner
                    .state_mut()
                    .arm_native_timer_abs(
                        &Term::atom_indexed(named.clone()),
                        0,
                        Term::from(99_i64),
                        false,
                    )
                    .expect("the fixture timer destination is valid");
                out.push(format!("fired={}", owner.expire_timers(1)));
                out.push(format!("fired_again={}", owner.expire_timers(1)));
                for (at, pid) in pids.iter().enumerate().take(4).skip(1) {
                    let rendered = owner
                        .with_resident(pid, |process| {
                            format!(
                                "status={:?} timed_out={:?} armed={} awaiting={:?} fiber_wake={}",
                                process.status,
                                process.receive_timed_out,
                                process.receive_timer.is_some(),
                                process.mailbox_await.as_ref().map(|state| state.timed_out),
                                process.fiber_wake_timer().is_some(),
                            )
                        })
                        .unwrap_or_else(|| "gone".to_owned());
                    out.push(format!("r{at}={rendered}"));
                }
                out
            }
        }

        /// One PID from this VM that no resident of either owner holds.
        fn unseated_pid<O: ResidentOwner>(owner: &O, id: u32) -> DreamPid {
            owner
                .state()
                .identity_domain()
                .mint_pid(id, 0)
                .expect("the fixture pid belongs to this VM")
        }

        assert_backends_agree_probed(
            4,
            0,
            |at, process| {
                // 1 is parked at a receive with a resume IP already stashed,
                // 2 is a native mailbox await, 3 is a fiber parked on a trap.
                match at {
                    1 => process.status = ProcessStatus::Waiting,
                    2 => {
                        process.status = ProcessStatus::Waiting;
                        process.mailbox_await =
                            Some(Box::new(dreamvm_process::MailboxAwaitState {
                                spec: dreamvm_error::MailboxAwait::new(Vec::new(), Some(0)),
                                watermark: 0,
                                removals_snapshot: 0,
                                timeout_ref: None,
                                timed_out: false,
                            }));
                    }
                    3 => {
                        process.status = ProcessStatus::TrapWaiting;
                        process.flags.is_fiber = true;
                        process.pending_trap = Some(Box::pin(std::future::pending()));
                    }
                    _ => {}
                }
            },
            |ops, pids, _refs| {
                let named =
                    dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("timer_target"), 0, 0);
                vec![format!(
                    "reg={:?}",
                    ops.register_name(named, pids[1].clone())
                )]
            },
            &DeadlineCycle,
        );
    }

    /// Inbound distributed spawn, both directions.
    ///
    /// The request arm is the one that needed a store primitive that did not
    /// exist: the requester is on a PEER node, so the child has no local
    /// parent and no slice to be admitted in. The reply arm's late branch is
    /// the silent one -- with the requester's reply state already consumed,
    /// a dropped teardown action leaks a remote monitor or link until the
    /// connection goes down, and nothing local ever notices.
    #[test]
    fn backends_agree_on_inbound_dist_spawn_requests_and_replies() {
        struct DistSpawnCycle;

        fn atom(name: &str) -> Term {
            Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static atom"))
        }

        fn list(elems: Vec<Term>) -> Term {
            elems
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, e| Term::cons(e, acc))
        }

        impl OwnerProbe for DistSpawnCycle {
            fn probe<O: ResidentOwner>(
                &self,
                owner: &mut O,
                pids: &[DreamPid],
                refs: &[DreamRef],
            ) -> Vec<String> {
                let module = owner
                    .state()
                    .atom_table()
                    .intern("mod")
                    .expect("the fixture atom table has room");
                let function = owner
                    .state()
                    .atom_table()
                    .intern("fun")
                    .expect("the fixture atom table has room");
                let mut out = Vec::new();

                // Options the receiver rejects create NO child at all: OTP
                // parses before `erl_create_process`.
                out.push(format!(
                    "badopt={:?}",
                    owner.apply_dist_spawn_request(
                        &pids[1],
                        &refs[0],
                        pids[2].clone(),
                        module.clone(),
                        function.clone(),
                        Vec::new(),
                        &list(vec![Term::tuple(vec![atom("reply"), atom("yes")])]),
                    )
                ));

                let spawned = owner.apply_dist_spawn_request(
                    &pids[1],
                    &refs[0],
                    pids[2].clone(),
                    module,
                    function,
                    Vec::new(),
                    &list(vec![atom("link"), atom("monitor")]),
                );
                let dreamvm_process::DistSpawnOutcome::Spawned {
                    child,
                    link_setup,
                    monitor_setup,
                } = spawned
                else {
                    out.push(format!("spawned={spawned:?}"));
                    return out;
                };
                out.push(format!(
                    "link_setup={link_setup} monitor_setup={monitor_setup}"
                ));
                // The child is not a fixture resident, so the row comparison
                // never sees it. Render it here or nothing checks it at all.
                out.push(
                    owner
                        .with_resident(&child, |process| {
                            format!(
                                "child status={:?} gl={:?} links={} monitors_in={}",
                                process.status,
                                process.group_leader.as_ref().and_then(|gl| pids
                                    .iter()
                                    .position(|candidate| candidate == gl)),
                                process.rare_opt().map_or(0, |rare| rare.links.len()),
                                process.rare_opt().map_or(0, |rare| rare.monitors_in.len()),
                            )
                        })
                        .unwrap_or_else(|| "child gone".to_owned()),
                );

                // The reply's ORDINARY arm: the requester still owns its reply
                // state, so the local link and monitor halves are installed
                // and the reply message is delivered.
                let outcome = owner.apply_dist_spawn_reply(dreamvm_process::DistSpawnReplyInput {
                    requester: pids[1].clone(),
                    request_ref: refs[1].clone(),
                    result: dreamvm_process::DistSpawnReplyResult::Accepted(child.clone()),
                    link_confirmed: true,
                    monitor_confirmed: true,
                });
                out.push(format!(
                    "reply delivered={:?} actions={}",
                    outcome
                        .delivered_to
                        .as_ref()
                        .and_then(|pid| pids.iter().position(|candidate| candidate == pid)),
                    outcome.actions.len()
                ));

                // The LATE arm: the same ref again, with the reply state now
                // consumed and no retained cleanup either, is a silent no-op.
                let late = owner.apply_dist_spawn_reply(dreamvm_process::DistSpawnReplyInput {
                    requester: pids[1].clone(),
                    request_ref: refs[1].clone(),
                    result: dreamvm_process::DistSpawnReplyResult::Accepted(child),
                    link_confirmed: true,
                    monitor_confirmed: true,
                });
                out.push(format!(
                    "late delivered={:?} actions={}",
                    late.delivered_to.is_some(),
                    late.actions.len()
                ));

                // A refused reply for a requester with no state at all.
                let refused = owner.apply_dist_spawn_reply(dreamvm_process::DistSpawnReplyInput {
                    requester: pids[2].clone(),
                    request_ref: refs[0].clone(),
                    result: dreamvm_process::DistSpawnReplyResult::Refused(
                        "system_limit".to_owned(),
                    ),
                    link_confirmed: false,
                    monitor_confirmed: false,
                });
                out.push(format!(
                    "refused delivered={:?} actions={}",
                    refused.delivered_to.is_some(),
                    refused.actions.len()
                ));
                out
            }
        }

        assert_backends_agree_probed(
            3,
            2,
            |at, process| {
                if at == 1 {
                    process.status = ProcessStatus::Waiting;
                }
            },
            |ops, pids, refs| {
                let peer =
                    erly_symbols::NodeName::parse("peer@host").expect("valid fixture node name");
                vec![format!(
                    "state={}",
                    ops.record_dist_spawn_reply_state(
                        &pids[1],
                        refs[1].clone(),
                        dreamvm_process::DistSpawnReplyState {
                            peer_node: peer,
                            reply_tag: dreamvm_term::OffHeapTerm::detach(&Term::atom(
                                erly_symbols::Atom::known("spawn_reply")
                            )),
                            no_smsg: false,
                            no_emsg: false,
                            link: true,
                            monitor: true,
                            monitor_tag: None,
                        },
                    )
                )]
            },
            &DistSpawnCycle,
        );
    }

    /// Render a fast-send outcome without its backend-specific PID.
    fn fast_send_shape(outcome: &dreamvm_process::FastSend) -> String {
        match outcome {
            dreamvm_process::FastSend::Fallback => "fallback".to_owned(),
            dreamvm_process::FastSend::DeadDrop => "dead".to_owned(),
            dreamvm_process::FastSend::DeliveredPlain(_) => "plain".to_owned(),
            dreamvm_process::FastSend::DeliveredPreflipped(_, priority) => {
                format!("preflipped:{priority:?}")
            }
        }
    }

    /// The delivery family is the largest hand-derived region of the lease
    /// context and the one whose divergence would be worst: a lost or
    /// misordered message is BEAM-visible and silent.
    #[test]
    fn backends_agree_on_one_wake_to_a_waiting_peer() {
        // The narrowest wake there is: one delivery to a peer parked in
        // `receive`, with nothing else in the sequence to schedule it. Under
        // the table the wake is a nomination its caller resolves later; under
        // the store the delivery itself has to name queued membership. If it
        // names `Restore` instead, this resident ends runnable on no lane and
        // only the stranded-resident check notices.
        assert_backends_agree(
            2,
            0,
            |at, process| {
                if at == 1 {
                    process.status = ProcessStatus::Waiting;
                }
            },
            |ops, pids, _refs| {
                vec![format!(
                    "send={:?}",
                    ops.deliver_send(
                        &pids[0],
                        &Term::pid(pids[1].clone()),
                        &Term::from(1_i64),
                        true,
                    )
                    .map(|delivered| delivered.is_some())
                )]
            },
        );
    }

    /// The leased resident uses a disposition rather than peer lane mutation.
    #[test]
    fn backends_agree_on_one_wake_to_the_waiting_current_resident() {
        assert_backends_agree(
            2,
            0,
            |at, process| {
                if at == 0 {
                    process.status = ProcessStatus::Waiting;
                }
            },
            |ops, pids, _refs| {
                vec![format!(
                    "send={:?}",
                    ops.deliver_send(
                        &pids[1],
                        &Term::pid(pids[0].clone()),
                        &Term::from(1_i64),
                        true,
                    )
                    .map(|delivered| delivered.is_some())
                )]
            },
        );
    }

    #[test]
    fn backends_agree_on_the_delivery_family() {
        assert_backends_agree(
            3,
            0,
            |at, process| {
                // One target parked in `receive`, so the preflip arm runs.
                if at == 2 {
                    process.status = ProcessStatus::Waiting;
                }
            },
            |ops, pids, _refs| {
                let mut out = Vec::new();
                out.push(format!(
                    "send_pid={:?}",
                    ops.deliver_send(
                        &pids[0],
                        &Term::pid(pids[1].clone()),
                        &Term::from(1_i64),
                        true,
                    )
                    .map(|delivered| delivered.is_some())
                ));
                out.push(format!(
                    "send_prio={:?}",
                    ops.deliver_send_prio(
                        &pids[0],
                        &Term::pid(pids[2].clone()),
                        &Term::from(2_i64),
                        true,
                        true,
                    )
                    .map(|delivered| delivered.is_some())
                ));
                out.push(format!(
                    "send_self={:?}",
                    ops.deliver_send(
                        &pids[0],
                        &Term::pid(pids[0].clone()),
                        &Term::from(3_i64),
                        true,
                    )
                    .map(|delivered| delivered.is_some())
                ));
                out.push(format!(
                    "routed={}",
                    ops.deliver_routed(&pids[1], Term::from(4_i64))
                ));
                out.push(format!(
                    "external={}",
                    ops.deliver_external(&pids[2], Term::from(5_i64))
                ));
                out.push(format!(
                    "fast_peer={}",
                    fast_send_shape(&ops.try_deliver_local_pid_user_fast(
                        &pids[0],
                        &pids[1],
                        &Term::from(6_i64)
                    ))
                ));
                out.push(format!(
                    "fast_self={}",
                    fast_send_shape(&ops.try_deliver_local_pid_user_fast(
                        &pids[0],
                        &pids[0],
                        &Term::from(7_i64)
                    ))
                ));
                out.push(format!(
                    "exit_reset={}",
                    ops.deliver_exit_reset(&pids[1], Term::from(8_i64))
                        .is_some()
                ));
                out
            },
        );
    }

    #[test]
    fn backends_agree_on_a_custom_down_tag_retained_by_a_peer_observer() {
        // `ProcessTable` keeps one scheduler-global tag map, so a lookup by
        // ref alone always finds the tag no matter which resident established
        // it. The store keeps tags in the observing resident's body, so an
        // immediate DOWN for an observer that is not the leased resident has
        // to reach that observer's own map. Resident 1 is never current under
        // either binding, which is what makes this the peer arm.
        assert_backends_agree_with_tags(
            2,
            1,
            |_, _| {},
            |at, refs| {
                if at == 1 {
                    vec![(
                        refs[0].clone(),
                        Term::atom(erly_symbols::Atom::known("mine")),
                    )]
                } else {
                    Vec::new()
                }
            },
            |ops, pids, refs| {
                let noproc = AtomIndex::pack(erly_symbols::Atom::known("noproc"), 0, 0);
                ops.deliver_immediate_process_down(
                    &pids[1],
                    &refs[0],
                    Term::pid(pids[0].clone()),
                    noproc.clone(),
                    Term::atom(erly_symbols::Atom::known("DOWN")),
                );
                // A one-shot tag: the second DOWN for the same ref must fall
                // back to the default under both owners.
                ops.deliver_immediate_process_down(
                    &pids[1],
                    &refs[0],
                    Term::pid(pids[0].clone()),
                    noproc,
                    Term::atom(erly_symbols::Atom::known("DOWN")),
                );
                Vec::new()
            },
        );
    }

    #[test]
    fn backends_agree_on_monitors_between_two_noncurrent_peers() {
        assert_backends_agree(
            3,
            2,
            |_, _| {},
            |ops, pids, refs| {
                let mut out = Vec::new();
                // Neither endpoint is the leased resident: the operation has to
                // reach two peers at once.
                out.push(format!(
                    "m12={}",
                    ops.monitor(&pids[1], &pids[2], refs[0].clone()).is_some()
                ));
                out.push(format!(
                    "m10={}",
                    ops.monitor(&pids[1], &pids[0], refs[1].clone()).is_some()
                ));
                out.push(format!(
                    "d12={}",
                    ops.demonitor(
                        &pids[1],
                        &pids[2],
                        &dreamvm_process::MonitorRef(refs[0].clone()),
                        true
                    )
                ));
                out
            },
        );
    }

    /// A self-monitor is one resident relationship, even when no resident is
    /// leased at the callback boundary.
    ///
    /// The Store's distinct-peer projection deliberately rejects two equal
    /// pids. Self-demonitor therefore has to select its one-body path before
    /// considering whether either endpoint is current. This comparison also
    /// pins the complete one-shot cleanup: both monitor maps, the EEP-76 and
    /// alias marks, the custom DOWN tag, and an already-queued DOWN all leave
    /// together.
    #[test]
    fn backends_agree_on_current_and_unleased_self_demonitor() {
        struct SelfDemonitorProbe;

        impl OwnerProbe for SelfDemonitorProbe {
            fn probe<O: ResidentOwner>(
                &self,
                owner: &mut O,
                pids: &[DreamPid],
                refs: &[DreamRef],
            ) -> Vec<String> {
                owner
                    .with_resident(&pids[0], |process| {
                        let rare = process
                            .rare_opt()
                            .expect("the self-monitor allocated relationship state");
                        assert!(!rare.monitors_out.contains_key(&refs[0]));
                        assert!(!rare.monitors_in.contains_key(&refs[0]));
                        assert!(!rare.priority_monitors_out.contains(&refs[0]));
                        assert!(!rare.alias_monitors_out.contains_key(&refs[0]));
                        assert_eq!(process.inbox.message_len(), 0, "flush removed the DOWN");
                        assert_eq!(process.inbox.signal_len(), 0, "flush removed its signal");
                    })
                    .expect("the self-monitor resident remains seated");
                assert!(
                    owner.take_monitor_tag(&pids[0], &refs[0]).is_none(),
                    "demonitor removed the observer-owned custom DOWN tag"
                );
                Vec::new()
            }
        }

        assert_backends_agree_through(
            1,
            1,
            |_, _| {},
            |at, refs| {
                if at == 0 {
                    vec![(
                        refs[0].clone(),
                        Term::atom(erly_symbols::Atom::known("mine")),
                    )]
                } else {
                    Vec::new()
                }
            },
            |_, _, _| {},
            |ops, pids, refs| {
                let monitor = ops
                    .monitor(&pids[0], &pids[0], refs[0].clone())
                    .expect("a resident can monitor itself");
                ops.mark_monitor_priority(&pids[0], &refs[0]);
                assert!(ops.record_alias_monitor_mode(
                    &pids[0],
                    refs[0].clone(),
                    dreamvm_process::AliasMonitorMode::Demonitor,
                ));
                assert!(ops.enqueue_monitor_down(
                    &pids[0],
                    refs[0].clone(),
                    MonitorObject::Pid(pids[0].clone()),
                    Term::atom(erly_symbols::Atom::known("noproc")),
                ));
                let accepted = ops.demonitor(&pids[0], &pids[0], &monitor, true);
                let residual_marks = ops.settle_monitor_down(&pids[0], &refs[0]);
                vec![format!(
                    "accepted={accepted} outgoing={} alias={} marks={residual_marks:?}",
                    ops.has_outgoing_monitor(&pids[0], &refs[0]),
                    ops.has_alias_monitor(&pids[0], &refs[0]),
                )]
            },
            &SelfDemonitorProbe,
            Removal::None,
        );
    }

    #[test]
    fn backends_agree_on_a_suspend_neither_endpoint_owns() {
        assert_backends_agree(
            3,
            0,
            |_, _| {},
            |ops, pids, _refs| {
                let mut out = Vec::new();
                out.push(format!("s={}", ops.suspend_target(&pids[1], &pids[2])));
                out.push(format!("wakes={}", observe_pending_wakeup_count(ops)));
                out.push(format!("r={:?}", ops.resume_target(&pids[1], &pids[2])));
                out.push(format!("wakes={}", observe_pending_wakeup_count(ops)));
                out
            },
        );
    }

    #[test]
    fn backends_agree_on_sends_and_name_registration() {
        assert_backends_agree(
            2,
            0,
            |_, _| {},
            |ops, pids, _refs| {
                let mut out = Vec::new();
                let name =
                    dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("fixture"), 0, 0);
                out.push(format!(
                    "reg={:?}",
                    ops.register_name(name.clone(), pids[1].clone())
                ));
                out.push(format!("where={}", ops.whereis_name(&name).is_some()));
                out.push(format!("send1={}", ops.send(&pids[1], Term::from(7_i64))));
                out.push(format!("send2={}", ops.send(&pids[0], Term::from(8_i64))));
                out.push(format!("peek={:?}", ops.peek_current_message(&pids[1])));
                out.push(format!("names={}", ops.registered_names().len()));
                out
            },
        );
    }

    /// The rich relationship fixture the exit walk is pinned against.
    ///
    /// Resident 0 is simultaneously a linker, a monitored target, a watcher, a
    /// suspender, a suspend target, and a registered name; 3 is parked in a
    /// receive so the DOWN it is owed has to schedule it. Every relationship
    /// the walk touches is present, so a walk that drops one, delivers one
    /// twice, or leaves a woken resident off every run lane cannot agree with
    /// the reference.
    fn exit_relationship_script(
        ops: &mut ResidentOps<'_>,
        pids: &[DreamPid],
        refs: &[DreamRef],
    ) -> Vec<String> {
        let name = dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("dying"), 0, 0);
        let mut out = Vec::new();
        out.push(format!("l1={}", ops.link(&pids[0], &pids[1])));
        out.push(format!("l2={}", ops.link(&pids[0], &pids[2])));
        out.push(format!(
            "m_in={}",
            ops.monitor(&pids[3], &pids[0], refs[0].clone()).is_some()
        ));
        out.push(format!(
            "m_out={}",
            ops.monitor(&pids[0], &pids[4], refs[1].clone()).is_some()
        ));
        out.push(format!("s_of={}", ops.suspend_target(&pids[5], &pids[0])));
        out.push(format!("s_by={}", ops.suspend_target(&pids[0], &pids[6])));
        out.push(format!(
            "reg={:?}",
            ops.register_name(name.clone(), pids[0].clone())
        ));
        out
    }

    fn exit_relationship_prepare(at: usize, process: &mut dreamvm_process::Process) {
        // 1 traps its EXIT and keeps the link half until it drains; 3 is
        // parked at a receive and is owed a wake by its DOWN.
        if at == 1 {
            process.flags.trap_exit = true;
        }
        if at == 3 {
            process.status = ProcessStatus::Waiting;
        }
    }

    /// The complete exit walk runs identically under both resident owners.
    ///
    /// `exit_process` is the largest interleaved body in `dreamvm-process` and
    /// the one the switch cannot compile without. It is written once against
    /// the owner seam, so the risk is not that the two owners run different
    /// code -- they cannot -- but that the store's implementation of the seam
    /// answers differently: a peer write that republishes stale run-lane
    /// membership around a status flip, a monitor tag looked up in the wrong
    /// resident's body, a terminal close that leaves the slot seated.
    #[test]
    fn backends_agree_on_the_whole_exit_walk() {
        assert_backends_agree_through(
            7,
            2,
            exit_relationship_prepare,
            |_, _| Vec::new(),
            |_, _, _| {},
            exit_relationship_script,
            &NoProbe,
            Removal::Exit,
        );
    }

    /// The halt walk runs identically under both resident owners.
    ///
    /// `remove_process_halted` reuses everything the exit walk built -- the
    /// suspend trio, the fiber-apply runner, the parked-introspect resolution,
    /// the dist-park sweep, the tag lookups, and the terminal close -- but
    /// pushes no DOWN or EXIT, so it is the arm where a dropped relationship
    /// is silent rather than loud.
    #[test]
    fn backends_agree_on_the_whole_halt_walk() {
        assert_backends_agree_through(
            7,
            2,
            exit_relationship_prepare,
            |_, _| Vec::new(),
            |_, _, _| {},
            exit_relationship_script,
            &NoProbe,
            Removal::Halted,
        );
    }

    /// Name-target DOWN conversion runs identically under both owners.
    ///
    /// The exit walk emits the same typed name object for each backend. The
    /// ordinary observer drain then owns the custom tag and EEP-76 priority
    /// conversion, so neither backend can bypass signal ordering.
    #[test]
    fn backends_agree_on_the_exit_walks_name_target_downs() {
        let watching = Term::atom(erly_symbols::Atom::known("watching"));
        assert_backends_agree_through(
            3,
            2,
            |at, process| {
                // 1 is parked at a receive: its DOWN owes it a wake.
                if at == 1 {
                    process.status = ProcessStatus::Waiting;
                }
            },
            move |at, refs| {
                if at == 1 {
                    vec![(refs[0].clone(), watching.clone())]
                } else {
                    Vec::new()
                }
            },
            |at, process, refs| {
                // 2 watches by name with EEP-76 priority, so its DOWN inserts
                // ahead of the ordinary message the script sends it.
                if at == 2 {
                    process
                        .rare_mut()
                        .priority_monitors_out
                        .insert(refs[1].clone());
                }
            },
            |ops, pids, refs| {
                let name =
                    dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("named_server"), 0, 0);
                let mut out = Vec::new();
                out.push(format!(
                    "reg={:?}",
                    ops.register_name(name.clone(), pids[0].clone())
                ));
                for (observer, monitor_ref) in [(1, &refs[0]), (2, &refs[1])] {
                    out.push(format!(
                        "m{observer}={}",
                        ops.monitor_with_registered_name(
                            &pids[observer],
                            &pids[0],
                            monitor_ref.clone(),
                            name.clone(),
                        )
                        .is_some()
                    ));
                }
                out.push(format!(
                    "earlier={}",
                    ops.send(&pids[2], Term::atom(erly_symbols::Atom::known("earlier")))
                ));
                out
            },
            &NoProbe,
            Removal::Exit,
        );
    }

    /// A fiber attachment key names one exact installation, not a pid.
    ///
    /// The composite resident close detaches the payload by key after its
    /// directory close claim. A stale key - a reinstalled fiber at the same
    /// wire-equal pid - must not authorize that detach, or a close would
    /// destroy a live successor's coroutine.
    #[test]
    fn a_stale_fiber_attachment_key_cannot_detach_a_reinstalled_fiber() {
        fn stub_fiber(label: &str) -> FiberFuture {
            FiberFuture::from_body(
                FiberBuild {
                    label: label.to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                |_fiber| Ok(normal_result_term()),
            )
            .expect("fiber stack allocation")
        }

        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_fiber(stub_fiber("first"), SpawnOpts::default());
        let first = kernel
            .fibers
            .exact_key(&pid)
            .expect("the installed fiber has one exact key");
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the fiber resident holds one directory generation");
        assert!(kernel.fibers.exact_terminal_matches(&pid, directory, first));

        // Reinstall at the same pid: the entry is replaced and the attachment
        // generation advances, so the retained key is stale.
        let replaced = kernel.fibers.insert(
            pid.clone(),
            directory,
            NativeFiber {
                future: stub_fiber("second"),
                resume: Resume::Start,
                park: NativeFiberPark::Ready,
                terminal_drop_probe: None,
            },
        );
        assert!(replaced.is_some(), "the fixture replaced the first fiber");
        let second = kernel
            .fibers
            .exact_key(&pid)
            .expect("the reinstalled fiber has one exact key");
        assert_ne!(first, second);

        assert!(!kernel.fibers.exact_terminal_matches(&pid, directory, first));
        assert!(kernel.fibers.take_exact(&pid, directory, first).is_none());
        assert!(
            kernel
                .fibers
                .exact_terminal_matches(&pid, directory, second)
        );
        let detached = kernel
            .fibers
            .take_exact(&pid, directory, second)
            .expect("the current exact key detaches its own fiber");
        assert!(kernel.fibers.exact_key(&pid).is_none());

        // The stale-key assertion deliberately exercised the registry below
        // the composite join. Restore a coherent attachment-free resident
        // before fixture destruction so Drop does not mistake that synthetic
        // mismatch for a production terminal state.
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the fixture Store remains coherent")
            .expect("the fiber resident remains live");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
        lease.finish_parked();
        drop(detached);
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn completed_native_fiber_stays_installed_until_composite_close() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).expect("the fixture process limit is valid"),
            PendingWorkLimits::new(),
        );
        let fiber = FiberFuture::from_body(
            FiberBuild {
                label: "exact-close".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            |_fiber| Ok(normal_result_term()),
        )
        .expect("the fixture allocates a fiber stack");
        let pid = kernel.spawn_fiber(fiber, SpawnOpts::default());
        let (status, is_fiber, off_heap) = kernel
            .with_resident(&pid, |process| {
                (
                    process.status.clone(),
                    process.flags.is_fiber,
                    process.flags.message_queue_data_off_heap,
                )
            })
            .expect("the root native fiber is resident after publication");
        assert_eq!(status, ProcessStatus::TrapWaiting);
        assert!(is_fiber, "Store admission marks the native execution kind");
        assert!(
            off_heap,
            "root native fibers retain their required mailbox policy"
        );
        let directory = kernel.state().pid_directory_handle();
        let generation = directory
            .directory_generation(&pid)
            .expect("the native fiber resident is live");
        let key = kernel
            .fibers
            .exact_key(&pid)
            .expect("the native fiber has one exact attachment");
        let exited = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        kernel
            .fibers
            .get_mut(&pid)
            .expect("the native fiber remains installed before its poll")
            .install_terminal_drop_probe(Arc::clone(&exited), Arc::clone(&dropped), None);
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the native fiber Store remains coherent")
            .expect("the native fiber remains seated before its poll");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        lease.finish_parked();
        assert!(kernel.fibers.exact_terminal_matches(&pid, generation, key));

        assert_eq!(kernel.run_one(), RunResult::Progress);

        assert!(exited.load(Ordering::Acquire));
        assert!(dropped.load(Ordering::Acquire));
        assert!(!kernel.fibers.exact_terminal_matches(&pid, generation, key));
        assert!(directory.directory_generation(&pid).is_none());
        let replacement = kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the native fiber composite close releases its +P seat");
        assert!(directory.directory_generation(&replacement).is_some());
    }

    /// Seat one taskless runtime resident in `store` and return its pid.
    fn seat_runtime_resident(
        state: &mut dreamvm_process::ProcessState,
        store: &mut crate::resident_store::ResidentStore,
    ) -> DreamPid {
        let reserved = state
            .reserve_direct_process(SpawnOpts::default(), store.home())
            .expect("the fixture reserves a private active process");
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .expect("a direct reservation carries a runtime admission");
        let pid = candidate.pid().clone();
        let seat = store
            .prepare_runtime_seat(
                candidate,
                &publication,
                crate::resident_store::ResidentExecution::Active(
                    crate::resident_store::ActiveExecution::Taskless,
                ),
                crate::resident_store::InitialMembership::Parked,
            )
            .expect("the matching runtime seat preflights");
        let resident = seat.install();
        assert!(publication.try_publish());
        let _ = resident.commit();
        pid
    }

    /// Seat one active BEAM resident for the backend differential fixture.
    #[cfg(feature = "beam")]
    fn seat_beam_runtime_resident(
        state: &mut dreamvm_process::ProcessState,
        store: &mut crate::resident_store::ResidentStore,
    ) -> DreamPid {
        let reserved = state
            .reserve_direct_process(SpawnOpts::default(), store.home())
            .expect("the fixture reserves a private active process");
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .expect("a direct reservation carries a runtime admission");
        let pid = candidate.pid().clone();
        let seat = store
            .prepare_runtime_seat(
                candidate,
                &publication,
                test_beam_execution(&pid, state.atom_table()),
                crate::resident_store::InitialMembership::Queued,
            )
            .expect("the matching BEAM seat preflights");
        let resident = seat.install();
        assert!(publication.try_publish());
        let _ = resident.commit();
        store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the freshly published BEAM resident is queued")
            .finish_parked();
        pid
    }

    struct CompositeTerminalFixture {
        state: dreamvm_process::ProcessState,
        store: crate::resident_store::ResidentStore,
        hosts: HostAttachmentStore,
        fibers: NativeFiberRegistry,
        directory: Arc<dreamvm_process::PidDirectory>,
    }

    impl CompositeTerminalFixture {
        fn new(limit: u32) -> Self {
            let state = dreamvm_process::ProcessState::new_with_runtime_limits(
                Arc::new(AtomTable::default()),
                Arc::new(SpawnDefaultsStore::new()),
                Arc::new(PendingWorkDefaultsStore::new()),
                ProcessLimit::new(limit).expect("the fixture process limit is valid"),
            );
            let directory = state.pid_directory_handle();
            let identity_domain = state.identity_domain().clone();
            let mut store = crate::resident_store::ResidentStore::new(
                identity_domain.clone(),
                Arc::clone(&directory),
                0,
            );
            store
                .claim_current_thread()
                .expect("the terminal fixture stays on its owner thread");
            Self {
                state,
                store,
                hosts: HostAttachmentStore::new(identity_domain.clone()),
                fibers: NativeFiberRegistry::new(identity_domain),
                directory,
            }
        }

        fn seat_taskless(&mut self) -> DreamPid {
            seat_runtime_resident(&mut self.state, &mut self.store)
        }

        fn install_host(
            &mut self,
            pid: &DreamPid,
            host: Box<dyn dreamvm_rust_process::DriveRustProcess>,
        ) -> HostAttachmentKey {
            let directory = self
                .directory
                .directory_generation(pid)
                .expect("the fixture host resident is live");
            let prepared = self
                .hosts
                .prepare_active(host, directory)
                .expect("the fixture reserves host capacity");
            let key = self.hosts.install_prepared_active(prepared);
            let mut lease = self
                .store
                .lease_pid(pid)
                .expect("the fixture store remains coherent")
                .expect("the fixture host resident is seated");
            lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
                crate::resident_store::ActiveExecution::RustHost(key),
            ));
            lease.finish_parked();
            key
        }

        fn install_fiber(&mut self, pid: &DreamPid, fiber: NativeFiber) -> FiberAttachmentKey {
            let directory = self
                .directory
                .directory_generation(pid)
                .expect("the fixture fiber resident is live");
            let prepared = self
                .fibers
                .prepare(pid.clone(), directory, fiber)
                .expect("the fixture reserves fiber capacity");
            let key = prepared.key();
            let installed = self.fibers.install_private(prepared);
            assert_eq!(installed.commit(), key);
            let mut lease = self
                .store
                .lease_pid(pid)
                .expect("the fixture store remains coherent")
                .expect("the fixture fiber resident is seated");
            lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
                crate::resident_store::ActiveExecution::Fiber(key),
            ));
            lease.finish_parked();
            key
        }
    }

    struct CompositeTerminalHost {
        pid: DreamPid,
        disposition: dreamvm_rust_process::ExitDisposition,
        callback_panic: Option<&'static str>,
        drop_panic: Option<&'static str>,
        closed: bool,
        exited: Option<Arc<AtomicBool>>,
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        reasons: Arc<std::sync::Mutex<Vec<OffHeapTerm>>>,
        order: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    impl Drop for CompositeTerminalHost {
        fn drop(&mut self) {
            if let Some(exited) = &self.exited {
                assert!(
                    exited.load(Ordering::Acquire),
                    "the resident reaches Exited before its host is destroyed"
                );
            }
            self.drops.fetch_add(1, Ordering::SeqCst);
            self.order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push("host");
            if let Some(label) = self.drop_panic {
                panic!("{label}");
            }
        }
    }

    impl dreamvm_rust_process::DriveRustProcess for CompositeTerminalHost {
        fn pid(&self) -> &DreamPid {
            &self.pid
        }

        fn type_name(&self) -> &'static str {
            "CompositeTerminalHost"
        }

        fn drive(
            &mut self,
            _residents: &mut ResidentOps<'_>,
        ) -> dreamvm_rust_process::DriveOutcome {
            unreachable!("a terminal fixture never drives its host")
        }

        fn exit(&mut self, reason: Term) -> dreamvm_rust_process::ExitDisposition {
            self.exits.fetch_add(1, Ordering::SeqCst);
            self.reasons
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(OffHeapTerm::detach(&reason));
            self.order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push("callback");
            if let Some(label) = self.callback_panic {
                panic!("{label}");
            }
            self.disposition
        }

        fn is_closed(&self) -> bool {
            self.closed
        }
    }

    struct CompositeHostProbe {
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        reasons: Arc<std::sync::Mutex<Vec<OffHeapTerm>>>,
        order: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    fn composite_host(
        pid: DreamPid,
        disposition: dreamvm_rust_process::ExitDisposition,
        callback_panic: Option<&'static str>,
        drop_panic: Option<&'static str>,
        exited: Option<Arc<AtomicBool>>,
    ) -> (
        Box<dyn dreamvm_rust_process::DriveRustProcess>,
        CompositeHostProbe,
    ) {
        composite_host_with_closed(pid, disposition, callback_panic, drop_panic, false, exited)
    }

    fn composite_host_with_closed(
        pid: DreamPid,
        disposition: dreamvm_rust_process::ExitDisposition,
        callback_panic: Option<&'static str>,
        drop_panic: Option<&'static str>,
        closed: bool,
        exited: Option<Arc<AtomicBool>>,
    ) -> (
        Box<dyn dreamvm_rust_process::DriveRustProcess>,
        CompositeHostProbe,
    ) {
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let reasons = Arc::new(std::sync::Mutex::new(Vec::new()));
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Box::new(CompositeTerminalHost {
                pid,
                disposition,
                callback_panic,
                drop_panic,
                closed,
                exited,
                exits: Arc::clone(&exits),
                drops: Arc::clone(&drops),
                reasons: Arc::clone(&reasons),
                order: Arc::clone(&order),
            }),
            CompositeHostProbe {
                exits,
                drops,
                reasons,
                order,
            },
        )
    }

    fn panic_label(result: std::thread::Result<()>) -> String {
        let payload = result.expect_err("the fixture injects one contained panic");
        if let Some(label) = payload.downcast_ref::<&'static str>() {
            (*label).to_owned()
        } else if let Some(label) = payload.downcast_ref::<String>() {
            label.clone()
        } else {
            "non-string panic".to_owned()
        }
    }

    fn stub_native_fiber(label: &str) -> NativeFiber {
        NativeFiber {
            future: FiberFuture::from_body(
                FiberBuild {
                    label: label.to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                |_fiber| Ok(normal_result_term()),
            )
            .expect("the fixture allocates a fiber stack"),
            resume: Resume::Start,
            park: NativeFiberPark::Ready,
            terminal_drop_probe: None,
        }
    }

    #[test]
    fn composite_immediate_terminal_runs_callback_once_then_releases_capacity() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let exited = Arc::new(AtomicBool::new(false));
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            None,
            None,
            Some(Arc::clone(&exited)),
        );
        fixture.install_host(&pid, host);
        let atoms = fixture.state.arc_atom_table();
        let directory = Arc::clone(&fixture.directory);

        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the immediate host resident is seated");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the complete terminal join prevalidates");
        assert_eq!(
            prepared
                .select_exit(&mut lease, hosts, ExitReason::Normal, false, &atoms)
                .expect("the host terminal phase remains exact"),
            ResidentTerminalSelection::Continue
        );
        assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
        assert!(!hosts.contains(&pid));
        assert!(hosts.pids().all(|candidate| candidate != &pid));
        let (progressed, fatal) = hosts.drive_with(
            |_, _| panic!("a terminal-pending host is not drivable"),
            |_, _, _| {},
        );
        assert!(!progressed);
        assert!(fatal.is_empty());
        assert!(
            finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, false,
            )
            .is_ok()
        );

        assert!(exited.load(Ordering::Acquire));
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            *probe
                .order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec!["callback", "host"]
        );
        assert!(directory.directory_generation(&pid).is_none());
        let replacement = fixture.seat_taskless();
        assert!(directory.directory_generation(&replacement).is_some());
    }

    #[test]
    fn closed_host_remains_exact_until_composite_close_releases_capacity() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let atoms = fixture.state.arc_atom_table();
        let exited = Arc::new(AtomicBool::new(false));
        let (host, probe) = composite_host_with_closed(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            None,
            None,
            true,
            Some(Arc::clone(&exited)),
        );
        let key = fixture.install_host(&pid, host);
        let generation = fixture
            .directory
            .directory_generation(&pid)
            .expect("the closed host resident is still live");
        let (progressed, fatal) = fixture.hosts.drive_with(
            |_, _| {
                Some(dreamvm_rust_process::DriveOutcome {
                    messages: 0,
                    fatal_exit: Some(ExitReason::Normal),
                })
            },
            |_, _, _| {},
        );
        assert!(!progressed);
        assert_eq!(fatal, vec![(pid.clone(), ExitReason::Normal)]);
        assert!(fixture.hosts.exact_terminal_matches(&pid, generation, key));

        {
            let CompositeTerminalFixture {
                store,
                hosts,
                fibers,
                directory,
                ..
            } = &mut fixture;
            let mut lease = store
                .lease_pid(&pid)
                .expect("the Store remains coherent")
                .expect("the closed host remains resident through terminal selection");
            lease
                .body_mut()
                .install_terminal_status_drop_probe(Arc::clone(&exited));
            let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
                .expect("the closed host still has its exact attachment");
            assert_eq!(
                prepared
                    .select_exit(&mut lease, hosts, ExitReason::Normal, false, &atoms)
                    .expect("the exact host terminal remains installed"),
                ResidentTerminalSelection::Continue
            );
            assert!(
                finish_prepared_resident_terminal_with_test_claim(
                    lease, prepared, hosts, fibers, directory, false,
                )
                .is_ok()
            );
        }

        assert!(exited.load(Ordering::Acquire));
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert!(!fixture.hosts.exact_terminal_matches(&pid, generation, key));
        assert!(fixture.directory.directory_generation(&pid).is_none());
        let replacement = fixture.seat_taskless();
        assert!(
            fixture
                .directory
                .directory_generation(&replacement)
                .is_some()
        );
    }

    fn install_shutdown_fault_fixture(
        kernel: &mut ProcessKernel,
        host_panic: Option<&'static str>,
        startup_panic: Option<&'static str>,
        body_panic: bool,
    ) -> (
        DreamPid,
        Arc<dreamvm_process::PidDirectory>,
        Arc<crate::spawn_child::StartupCloseTicket>,
        Arc<AtomicBool>,
        CompositeHostProbe,
    ) {
        kernel
            .residents
            .claim_current_thread()
            .expect("the shutdown fixture starts on its Store home");
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel.state().pid_directory_handle();
        let generation = directory
            .directory_generation(&pid)
            .expect("the shutdown fixture resident is live");
        let exited = Arc::new(AtomicBool::new(false));
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            host_panic,
            Some(Arc::clone(&exited)),
        );
        let prepared = kernel
            .host_attachments
            .prepare_active(host, generation)
            .expect("the shutdown fixture reserves its host attachment");
        let key = kernel.host_attachments.install_prepared_active(prepared);
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the shutdown fixture Store remains coherent")
            .expect("the shutdown fixture resident remains seated");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        if body_panic {
            lease.body_mut().install_terminal_body_drop_panic();
        }
        let mut cleanup = crate::spawn_child::ExactChildCleanup::new(
            pid.clone(),
            generation,
            crate::spawn_child::ChildExecutionKind::RustHost(key),
        );
        let ticket = cleanup.completion_ticket();
        if let Some(label) = startup_panic {
            cleanup.install_runtime_drop_panic(label);
        }
        lease.body_mut().startup_cleanup = Some(cleanup);
        lease.finish_parked();
        (pid, directory, ticket, exited, probe)
    }

    #[test]
    fn shutdown_settles_recovery_and_every_resident_before_resuming_first_panic() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(2).expect("the fixture process limit is valid"),
            PendingWorkLimits::new(),
        );
        let (faulted, directory, ticket, faulted_exited, probe) = install_shutdown_fault_fixture(
            &mut kernel,
            Some("shutdown-host"),
            Some("shutdown-startup"),
            true,
        );
        let sibling = kernel.spawn_resident(SpawnOpts::default());
        let sibling_exited = Arc::new(AtomicBool::new(false));
        let mut sibling_lease = kernel
            .residents
            .lease_pid(&sibling)
            .expect("the shutdown sibling Store remains coherent")
            .expect("the shutdown sibling remains seated");
        sibling_lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&sibling_exited));
        sibling_lease.finish_parked();

        let abandoned = kernel
            .residents
            .lease_pid(&faulted)
            .expect("the shutdown fixture can arm one exact lease")
            .expect("the faulted resident remains seated");
        drop(abandoned);

        assert_eq!(
            panic_label(kernel.shutdown_residents_contained()),
            "shutdown-host"
        );
        assert!(faulted_exited.load(Ordering::Acquire));
        assert!(sibling_exited.load(Ordering::Acquire));
        assert!(ticket.is_completed());
        assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert!(directory.directory_generation(&faulted).is_none());
        assert!(directory.directory_generation(&sibling).is_none());

        let first_replacement = kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the first shutdown close releases its +P seat");
        let second_replacement = kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the second shutdown close releases its +P seat");
        assert!(directory.directory_generation(&first_replacement).is_some());
        assert!(
            directory
                .directory_generation(&second_replacement)
                .is_some()
        );
    }

    #[test]
    fn kernel_drop_during_existing_panic_suppresses_sweep_panics() {
        let mut directory = None;
        let mut pid = None;
        let mut ticket = None;
        let mut exited = None;
        let mut probe = None;
        let original = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
                AtomTable::default(),
                ProcessLimit::new(1).expect("the fixture process limit is valid"),
                PendingWorkLimits::new(),
            );
            let (resident, resident_directory, startup, observed, host_probe) =
                install_shutdown_fault_fixture(
                    &mut kernel,
                    Some("suppressed-host"),
                    Some("suppressed-startup"),
                    true,
                );
            directory = Some(resident_directory);
            pid = Some(resident.clone());
            ticket = Some(startup);
            exited = Some(observed);
            probe = Some(host_probe);
            let _abandoned = kernel
                .residents
                .lease_pid(&resident)
                .expect("the unwind fixture can arm one exact lease")
                .expect("the unwind fixture resident remains seated");
            panic!("original-slot-panic");
        }));

        assert_eq!(panic_label(original), "original-slot-panic");
        let directory = directory.expect("the unwind fixture exports its directory");
        let pid = pid.expect("the unwind fixture exports its resident");
        assert!(directory.directory_generation(&pid).is_none());
        assert!(
            ticket
                .expect("the unwind fixture exports its startup ticket")
                .is_completed()
        );
        assert!(
            exited
                .expect("the unwind fixture exports its status probe")
                .load(Ordering::Acquire)
        );
        let probe = probe.expect("the unwind fixture exports its host probe");
        assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn composite_deferred_terminal_retains_reason_without_repeating_callback() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            Some("deferred-host"),
            None,
        );
        fixture.install_host(&pid, host);
        let atoms = fixture.state.arc_atom_table();
        let directory = Arc::clone(&fixture.directory);
        let begin_reason = ExitReason::Abnormal(Term::int(77));

        {
            let CompositeTerminalFixture {
                store,
                hosts,
                fibers,
                ..
            } = &mut fixture;
            let mut lease = store
                .lease_pid(&pid)
                .expect("the fixture store remains coherent")
                .expect("the deferred host resident is seated");
            let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
                .expect("the live host terminal prevalidates");
            assert_eq!(
                prepared
                    .select_exit(&mut lease, hosts, begin_reason.clone(), false, &atoms)
                    .expect("the host terminal phase remains exact"),
                ResidentTerminalSelection::Deferred
            );
            assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
            assert!(!hosts.contains(&pid));
            assert!(hosts.pids().all(|candidate| candidate != &pid));
            lease.finish_parked();
        }
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);

        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the deferred host resident remains seated");
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the exact deferred tombstone prevalidates");
        assert_eq!(
            prepared
                .select_deferred_completion(&mut lease, hosts)
                .expect("only a deferred tombstone reaches completion"),
            begin_reason
        );
        assert_eq!(
            panic_label(finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, false,
            )),
            "deferred-host"
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            *probe
                .order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec!["callback", "host"]
        );
        assert!(directory.directory_generation(&pid).is_none());
        let replacement = fixture.seat_taskless();
        assert!(directory.directory_generation(&replacement).is_some());
    }

    #[test]
    fn startup_close_forces_deferred_registered_host_through_composite_completion() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).expect("the fixture process limit is valid"),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its Store home");
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel.state().pid_directory_handle();
        let generation = directory
            .directory_generation(&pid)
            .expect("the startup host resident is live");
        let exited = Arc::new(AtomicBool::new(false));
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            None,
            Some(Arc::clone(&exited)),
        );
        let prepared_host = kernel
            .host_attachments
            .prepare_active(host, generation)
            .expect("the startup fixture reserves its host attachment");
        let key = kernel
            .host_attachments
            .install_prepared_active(prepared_host);
        let kind = crate::spawn_child::ChildExecutionKind::RustHost(key);
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the startup fixture Store remains coherent")
            .expect("the startup host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        let cleanup = crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
        let ticket = cleanup.completion_ticket();
        lease.body_mut().startup_cleanup = Some(cleanup);
        lease.finish_parked();

        let name = kernel
            .atom_table
            .intern("deferred_startup_close")
            .expect("atom capacity");
        kernel
            .register_child_name(name.clone(), pid.clone())
            .expect("the startup host registers its exact name");

        // A request with the same resident identity but a different ticket has
        // no terminal authority. Its own waiter completes while the installed
        // cleanup and resident remain untouched.
        let stale_cleanup =
            crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
        let stale_ticket = stale_cleanup.completion_ticket();
        assert!(
            kernel
                .select_startup_close_request(
                    &pid,
                    generation,
                    kind,
                    ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("stale_init"))),
                    &stale_ticket,
                )
                .expect("a stale startup request is rejected without mutation")
                .is_none()
        );
        assert!(stale_ticket.is_completed());
        assert!(!ticket.is_completed());
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(pid.clone()))
        );
        assert!(
            kernel
                .host_attachments
                .exact_terminal_matches(&pid, generation, key)
        );

        let init_reason = Term::tuple2(
            Term::atom(erly_symbols::Atom::known("init_failed")),
            Term::int(73),
        );
        let selected = kernel
            .select_startup_close_request(
                &pid,
                generation,
                kind,
                ExitReason::from_exit_term(init_reason.clone()),
                &ticket,
            )
            .expect("the exact startup close prevalidates")
            .expect("the exact startup close selects one terminal");

        assert!(!ticket.is_completed());
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(pid.clone()))
        );
        assert_eq!(directory.directory_generation(&pid), Some(generation));
        assert!(
            kernel
                .host_attachments
                .exact_terminal_matches(&pid, generation, key)
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 0);
        let reasons = probe
            .reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(reasons.len(), 1);
        assert_eq!(reasons[0].as_term(), &init_reason);
        drop(reasons);

        kernel.finish_selected_resident_terminal(selected);

        assert!(ticket.is_completed());
        assert_eq!(kernel.state().whereis_name(&name), None);
        assert!(directory.directory_generation(&pid).is_none());
        assert!(kernel.host_attachments.is_empty());
        assert_eq!(kernel.resident_count(), 0);
        assert!(exited.load(Ordering::Acquire));
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);

        let replacement = kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the composite startup close returns the sole +P seat");
        assert!(directory.directory_generation(&replacement).is_some());

        // A late request for the retired generation completes only its stale
        // ticket and cannot close the replacement resident.
        let late_cleanup =
            crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
        let late_ticket = late_cleanup.completion_ticket();
        assert!(
            kernel
                .select_startup_close_request(
                    &pid,
                    generation,
                    kind,
                    ExitReason::Kill,
                    &late_ticket,
                )
                .expect("the retired generation is a stale close")
                .is_none()
        );
        assert!(late_ticket.is_completed());
        assert!(kernel.resident_pid(&replacement).is_some());
        kernel.exit_process(&replacement, ExitReason::Kill);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[derive(Clone, Copy)]
    enum SupervisedStopFixturePhase {
        Live,
        Deferred,
        TerminalPending,
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn run_supervised_stop_fixture(
        phase: SupervisedStopFixturePhase,
        outcome: SupervisedHostTaskOutcome,
    ) -> (ExitReason, CompositeHostProbe) {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let disposition = match phase {
            SupervisedStopFixturePhase::Live => dreamvm_rust_process::ExitDisposition::Immediate,
            SupervisedStopFixturePhase::Deferred | SupervisedStopFixturePhase::TerminalPending => {
                dreamvm_rust_process::ExitDisposition::Deferred
            }
        };
        let (host, probe) = composite_host(pid.clone(), disposition, None, None, None);
        let key = fixture.install_host(&pid, host);
        let generation = fixture
            .directory
            .directory_generation(&pid)
            .expect("the supervised host resident is live");
        let begin_reason = ExitReason::Abnormal(Term::int(41));
        let atoms = fixture.state.arc_atom_table();
        let directory = Arc::clone(&fixture.directory);

        let mut lease = fixture
            .store
            .lease_pid(&pid)
            .expect("the supervised host Store remains coherent")
            .expect("the supervised host remains seated");
        let cleanup = crate::spawn_child::ExactChildCleanup::new(
            pid.clone(),
            generation,
            crate::spawn_child::ChildExecutionKind::RustHost(key),
        );
        let ticket = cleanup.completion_ticket();
        lease.body_mut().startup_cleanup = Some(cleanup);
        let mut prepared = prepare_resident_terminal(&lease, &fixture.hosts, &fixture.fibers)
            .expect("the supervised host terminal prevalidates");
        match phase {
            SupervisedStopFixturePhase::Live => {}
            SupervisedStopFixturePhase::Deferred => {
                assert_eq!(
                    prepared
                        .select_exit(&mut lease, &mut fixture.hosts, begin_reason, false, &atoms,)
                        .expect("the deferred host callback remains exact"),
                    ResidentTerminalSelection::Deferred
                );
                lease.finish_parked();
                lease = fixture
                    .store
                    .lease_pid(&pid)
                    .expect("the deferred Store remains coherent")
                    .expect("the deferred host remains seated");
                prepared = prepare_resident_terminal(&lease, &fixture.hosts, &fixture.fibers)
                    .expect("the deferred tombstone prevalidates");
            }
            SupervisedStopFixturePhase::TerminalPending => {
                let PreparedTerminalAttachment::RustHost(host) = &prepared.attachment else {
                    unreachable!("the fixture installed one Rust host")
                };
                fixture
                    .hosts
                    .mark_terminal_pending(host, begin_reason.term_clone(&atoms), || {
                        lease
                            .process_mut()
                            .transition_to_exiting(ExitStatusReason { is_normal: false });
                    })
                    .expect("the exact host becomes terminal pending");
                lease.finish_parked();
                lease = fixture
                    .store
                    .lease_pid(&pid)
                    .expect("the terminal-pending Store remains coherent")
                    .expect("the terminal-pending host remains seated");
                prepared = prepare_resident_terminal(&lease, &fixture.hosts, &fixture.fibers)
                    .expect("the terminal-pending host prevalidates");
            }
        }

        let (selected, selection) = prepared
            .select_supervised_host_task_stopped(
                &mut lease,
                &mut fixture.hosts,
                SupervisedHostTaskRole::TerminalProducer,
                outcome,
                &atoms,
            )
            .expect("the watcher outcome selects the exact host terminal");
        assert_eq!(selection, ResidentTerminalSelection::Continue);
        assert!(
            finish_prepared_resident_terminal_with_test_claim(
                lease,
                prepared,
                &mut fixture.hosts,
                &mut fixture.fibers,
                &directory,
                false,
            )
            .is_ok()
        );
        assert!(ticket.is_completed());
        assert!(directory.directory_generation(&pid).is_none());
        assert!(
            fixture
                .seat_taskless()
                .local_parts(fixture.state.identity_domain())
                .is_some()
        );
        (selected, probe)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn supervised_host_task_stop_retains_or_overrides_exact_terminal_reason() {
        let panic = || SupervisedHostTaskOutcome::Panicked {
            reason: OffHeapTerm::detach(&dreamvm_resources::rust_panic_reason("watcher panic")),
        };
        let panic_reason =
            || ExitReason::from_exit_term(dreamvm_resources::rust_panic_reason("watcher panic"));
        let cases = [
            (
                SupervisedStopFixturePhase::Live,
                SupervisedHostTaskOutcome::Cancelled,
                ExitReason::Normal,
                1,
            ),
            (
                SupervisedStopFixturePhase::Deferred,
                SupervisedHostTaskOutcome::Cancelled,
                ExitReason::Abnormal(Term::int(41)),
                1,
            ),
            (
                SupervisedStopFixturePhase::TerminalPending,
                SupervisedHostTaskOutcome::Cancelled,
                ExitReason::Abnormal(Term::int(41)),
                0,
            ),
            (
                SupervisedStopFixturePhase::Deferred,
                panic(),
                panic_reason(),
                1,
            ),
            (
                SupervisedStopFixturePhase::TerminalPending,
                panic(),
                panic_reason(),
                0,
            ),
        ];
        for (phase, outcome, expected, callback_count) in cases {
            let (selected, probe) = run_supervised_stop_fixture(phase, outcome);
            assert_eq!(selected, expected);
            assert_eq!(probe.exits.load(Ordering::SeqCst), callback_count);
            assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn supervised_auxiliary_cannot_close_a_deferred_terminal_producer() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            None,
            None,
        );
        let key = fixture.install_host(&pid, host);
        let generation = fixture
            .directory
            .directory_generation(&pid)
            .expect("the supervised host resident is live");
        let atoms = fixture.state.arc_atom_table();
        let directory = Arc::clone(&fixture.directory);
        let watcher_reason =
            ExitReason::from_exit_term(dreamvm_resources::rust_panic_reason("watcher panic"));

        let mut lease = fixture
            .store
            .lease_pid(&pid)
            .expect("the supervised host Store remains coherent")
            .expect("the supervised host remains seated");
        let cleanup = crate::spawn_child::ExactChildCleanup::new(
            pid.clone(),
            generation,
            crate::spawn_child::ChildExecutionKind::RustHost(key),
        );
        let ticket = cleanup.completion_ticket();
        lease.body_mut().startup_cleanup = Some(cleanup);
        let mut prepared = prepare_resident_terminal(&lease, &fixture.hosts, &fixture.fibers)
            .expect("the live host terminal prevalidates");
        let (selected, disposition) = prepared
            .select_supervised_host_task_stopped(
                &mut lease,
                &mut fixture.hosts,
                SupervisedHostTaskRole::Auxiliary,
                SupervisedHostTaskOutcome::Panicked {
                    reason: OffHeapTerm::detach(&dreamvm_resources::rust_panic_reason(
                        "watcher panic",
                    )),
                },
                &atoms,
            )
            .expect("the live callback selects its deferred terminal");
        assert_eq!(selected, watcher_reason);
        assert_eq!(disposition, ResidentTerminalSelection::Deferred);
        lease.finish_parked();
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert!(!ticket.is_completed());

        let mut lease = fixture
            .store
            .lease_pid(&pid)
            .expect("the deferred Store remains coherent")
            .expect("the deferred host remains seated");
        let mut prepared = prepare_resident_terminal(&lease, &fixture.hosts, &fixture.fibers)
            .expect("the exact deferred tombstone prevalidates");
        let (selected, disposition) = prepared
            .select_supervised_host_task_stopped(
                &mut lease,
                &mut fixture.hosts,
                SupervisedHostTaskRole::Auxiliary,
                SupervisedHostTaskOutcome::Cancelled,
                &atoms,
            )
            .expect("a second auxiliary stop observes the deferred tombstone");
        assert_eq!(selected, watcher_reason);
        assert_eq!(disposition, ResidentTerminalSelection::Deferred);
        lease.finish_parked();
        assert!(!ticket.is_completed());
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);

        let mut lease = fixture
            .store
            .lease_pid(&pid)
            .expect("the producer Store remains coherent")
            .expect("the producer still owns the deferred resident");
        let mut prepared = prepare_resident_terminal(&lease, &fixture.hosts, &fixture.fibers)
            .expect("the producer still sees the exact deferred tombstone");
        let (selected, disposition) = prepared
            .select_supervised_host_task_stopped(
                &mut lease,
                &mut fixture.hosts,
                SupervisedHostTaskRole::TerminalProducer,
                SupervisedHostTaskOutcome::Cancelled,
                &atoms,
            )
            .expect("the stopped terminal producer may finish the tombstone");
        assert_eq!(selected, watcher_reason);
        assert_eq!(disposition, ResidentTerminalSelection::Continue);
        assert!(
            finish_prepared_resident_terminal_with_test_claim(
                lease,
                prepared,
                &mut fixture.hosts,
                &mut fixture.fibers,
                &directory,
                false,
            )
            .is_ok()
        );
        assert!(ticket.is_completed());
        assert!(directory.directory_generation(&pid).is_none());
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn composite_halt_closes_multiple_hosts_without_callbacks() {
        let mut fixture = CompositeTerminalFixture::new(3);
        let mut residents = Vec::new();
        for _ in 0..3 {
            let pid = fixture.seat_taskless();
            let (host, probe) = composite_host(
                pid.clone(),
                dreamvm_rust_process::ExitDisposition::Deferred,
                None,
                None,
                None,
            );
            fixture.install_host(&pid, host);
            residents.push((pid, probe));
        }
        let directory = Arc::clone(&fixture.directory);

        for (pid, probe) in &residents {
            let CompositeTerminalFixture {
                store,
                hosts,
                fibers,
                ..
            } = &mut fixture;
            let mut lease = store
                .lease_pid(pid)
                .expect("the fixture store remains coherent")
                .expect("the halted host resident is seated");
            let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
                .expect("the halted host terminal prevalidates");
            prepared
                .select_halt(&mut lease)
                .expect("halt selects exact startup cleanup without a callback");
            assert!(
                finish_prepared_resident_terminal_with_test_claim(
                    lease, prepared, hosts, fibers, &directory, true,
                )
                .is_ok()
            );
            assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
            assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
            assert!(directory.directory_generation(pid).is_none());
        }
        assert!(fixture.store.resident_pids().unwrap().is_empty());
    }

    fn run_composite_host_fault_case(
        callback_panic: Option<&'static str>,
        host_panic: Option<&'static str>,
        startup_panic: Option<&'static str>,
        body_panic: Option<&'static str>,
    ) -> String {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let exited = Arc::new(AtomicBool::new(false));
        let (host, _probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            callback_panic,
            host_panic,
            Some(Arc::clone(&exited)),
        );
        let key = fixture.install_host(&pid, host);
        let atoms = fixture.state.arc_atom_table();
        let directory = Arc::clone(&fixture.directory);
        let generation = directory
            .directory_generation(&pid)
            .expect("the faulted resident starts live");

        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the faulted host resident is seated");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        if body_panic.is_some() {
            lease.body_mut().install_terminal_body_drop_panic();
        }
        let ticket = startup_panic.map(|label| {
            let mut cleanup = crate::spawn_child::ExactChildCleanup::new(
                pid.clone(),
                generation,
                crate::spawn_child::ChildExecutionKind::RustHost(key),
            );
            let ticket = cleanup.completion_ticket();
            cleanup.install_runtime_drop_panic(label);
            lease.body_mut().startup_cleanup = Some(cleanup);
            ticket
        });
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the faulted terminal join still prevalidates");
        assert_eq!(
            prepared
                .select_exit(&mut lease, hosts, ExitReason::Normal, false, &atoms)
                .expect("callback panic is retained instead of escaping selection"),
            ResidentTerminalSelection::Continue
        );
        let label = panic_label(finish_prepared_resident_terminal_with_test_claim(
            lease, prepared, hosts, fibers, &directory, false,
        ));
        assert!(exited.load(Ordering::Acquire));
        assert!(directory.directory_generation(&pid).is_none());
        if let Some(ticket) = ticket {
            assert!(
                ticket.is_completed(),
                "a faulted terminal cannot strand its startup waiter"
            );
        }
        let replacement = fixture.seat_taskless();
        assert!(directory.directory_generation(&replacement).is_some());
        label
    }

    #[test]
    fn composite_terminal_faults_resume_the_chronologically_first_panic_last() {
        let cases = [
            (Some("callback"), None, None, None, "callback"),
            (None, None, Some("startup"), None, "startup"),
            (
                None,
                None,
                None,
                Some("body"),
                "injected resident-body destructor panic",
            ),
            (
                Some("callback"),
                Some("host"),
                Some("startup"),
                Some("body"),
                "callback",
            ),
        ];
        for (callback, host, startup, body, expected) in cases {
            assert_eq!(
                run_composite_host_fault_case(callback, host, startup, body),
                expected
            );
        }
    }

    #[test]
    fn composite_kill_forces_a_deferred_host_into_immediate_close() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            None,
            None,
        );
        fixture.install_host(&pid, host);
        let atoms = fixture.state.arc_atom_table();
        let directory = Arc::clone(&fixture.directory);
        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the killed host resident is seated");
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the killed host terminal prevalidates");
        assert_eq!(
            prepared
                .select_exit(&mut lease, hosts, ExitReason::Kill, false, &atoms)
                .expect("kill retains the exact host terminal"),
            ResidentTerminalSelection::Continue
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 0);
        assert!(
            finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, false,
            )
            .is_ok()
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    }

    fn faulting_native_fiber(
        exited: Arc<AtomicBool>,
        observed: Arc<AtomicBool>,
        panic: Option<&'static str>,
    ) -> NativeFiber {
        let mut fiber = NativeFiber {
            future: FiberFuture::from_body(
                FiberBuild {
                    label: "terminal-fiber".to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                |_fiber| Ok(normal_result_term()),
            )
            .expect("the fixture allocates a fiber stack"),
            resume: Resume::Start,
            park: NativeFiberPark::Ready,
            terminal_drop_probe: None,
        };
        fiber.install_terminal_drop_probe(exited, observed, panic);
        fiber
    }

    #[test]
    fn composite_fiber_terminal_stays_on_home_and_precedes_body_destruction() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let exited = Arc::new(AtomicBool::new(false));
        let fiber_dropped = Arc::new(AtomicBool::new(false));
        let fiber = faulting_native_fiber(
            Arc::clone(&exited),
            Arc::clone(&fiber_dropped),
            Some("fiber"),
        );
        fixture.install_fiber(&pid, fiber);
        let atoms = fixture.state.arc_atom_table();
        let directory = Arc::clone(&fixture.directory);
        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the fiber resident is seated");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        lease.body_mut().install_terminal_body_drop_panic();
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the exact fiber terminal prevalidates");
        assert_eq!(
            prepared
                .select_exit(&mut lease, hosts, ExitReason::Normal, false, &atoms)
                .expect("the fiber terminal has no host phase to change"),
            ResidentTerminalSelection::Continue
        );
        assert_eq!(
            panic_label(finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, false,
            )),
            "fiber"
        );
        assert!(fiber_dropped.load(Ordering::Acquire));
        assert!(directory.directory_generation(&pid).is_none());
        let replacement = fixture.seat_taskless();
        assert!(directory.directory_generation(&replacement).is_some());
    }

    #[test]
    fn composite_fiber_preflight_rejects_a_stale_registry_directory_without_mutation() {
        let mut fixture = CompositeTerminalFixture::new(2);
        let pid = fixture.seat_taskless();
        let sibling = fixture.seat_taskless();
        let directory = fixture
            .directory
            .directory_generation(&pid)
            .expect("the fiber resident is live");
        let stale_directory = fixture
            .directory
            .directory_generation(&sibling)
            .expect("the sibling supplies a distinct directory generation");
        assert_ne!(directory, stale_directory);

        let stale = fixture
            .fibers
            .prepare(
                pid.clone(),
                stale_directory,
                stub_native_fiber("stale-directory"),
            )
            .expect("the registry can represent the corrupted stale join");
        let stale_key = stale.key();
        let installed = fixture.fibers.install_private(stale);
        assert_eq!(installed.commit(), stale_key);
        let current_key = FiberAttachmentKey::validated(
            fixture.state.identity_domain(),
            &pid,
            directory,
            stale_key.attachment_generation(),
        )
        .expect("the test cleanup can restore the current directory join");

        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            directory: pid_directory,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the stale-directory resident is seated");
        lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::Fiber(stale_key),
        ));
        #[cfg(not(feature = "beam"))]
        {
            lease.body_mut().startup_cleanup = Some(crate::spawn_child::ExactChildCleanup::new(
                pid.clone(),
                directory,
                crate::spawn_child::ChildExecutionKind::NativeFiber,
            ));
        }
        let startup_ticket = lease
            .body()
            .startup_cleanup
            .as_ref()
            .map(crate::spawn_child::ExactChildCleanup::completion_ticket);

        assert!(matches!(
            prepare_resident_terminal(&lease, hosts, fibers),
            Err(ResidentTerminalPrepareError::Resident(
                ResidentSeatError::StaleDirectory
            ))
        ));
        assert_eq!(lease.process().pid, pid);
        assert!(matches!(lease.process().status, ProcessStatus::Runnable));
        assert_eq!(lease.address().directory_generation(), directory);
        assert_eq!(
            lease.terminal_attachment_for_test(),
            crate::resident_store::ResidentTerminalAttachment::Fiber(stale_key),
            "preflight cannot repair the resident-side stale token"
        );
        assert_eq!(
            pid_directory.directory_generation(&pid),
            Some(directory),
            "preflight cannot claim the PID directory"
        );
        assert!(
            fibers.exact_terminal_matches(&pid, stale_directory, stale_key),
            "the former key-derived condition would admit the stale join"
        );
        assert!(
            !fibers.exact_terminal_matches(&pid, directory, stale_key),
            "the current lease directory rejects that otherwise exact stale join"
        );
        match (
            startup_ticket.as_ref(),
            lease.body().startup_cleanup.as_ref(),
        ) {
            (Some(before), Some(after)) => {
                assert!(Arc::ptr_eq(before, &after.completion_ticket()));
                assert!(!before.is_completed());
            }
            (None, None) => {}
            _ => panic!("preflight cannot change startup cleanup ownership"),
        }
        // Repair only the deliberately corrupted resident fixture so its lease
        // can return through the ordinary invariant-checked path.
        lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::Fiber(current_key),
        ));
        lease.finish_parked();
        assert!(
            store
                .resident_pids()
                .expect("the rejected store remains coherent")
                .contains(&pid),
            "the rejected terminal leaves the resident published"
        );
    }

    #[test]
    fn composite_preflight_rejects_mismatched_joins_without_claiming_or_detaching() {
        // A missing host attachment is rejected while both lease and directory
        // remain live.
        let mut missing = CompositeTerminalFixture::new(2);
        let missing_pid = missing.seat_taskless();
        let other_pid = missing.seat_taskless();
        let missing_generation = missing
            .directory
            .directory_generation(&missing_pid)
            .expect("the missing-host fixture is live");
        let missing_key = HostAttachmentKey::validated(
            missing.state.identity_domain(),
            &missing_pid,
            missing_generation,
        )
        .expect("the missing-host key is locally shaped");
        let mut missing_lease = missing
            .store
            .lease_pid(&missing_pid)
            .expect("the fixture store remains coherent")
            .expect("the missing-host resident is seated");
        missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::RustHost(missing_key),
        ));
        assert!(matches!(
            prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
            Err(ResidentTerminalPrepareError::MissingHostAttachment)
        ));
        let stale_generation = missing
            .directory
            .directory_generation(&other_pid)
            .expect("the sibling fixture supplies a distinct generation");
        assert_ne!(missing_generation, stale_generation);
        let stale_key = HostAttachmentKey::validated(
            missing.state.identity_domain(),
            &missing_pid,
            stale_generation,
        )
        .expect("the stale key retains local PID shape");
        missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::RustHost(stale_key),
        ));
        assert!(matches!(
            prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
            Err(ResidentTerminalPrepareError::Resident(
                ResidentSeatError::StaleDirectory
            ))
        ));
        missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::RustHost(missing_key),
        ));
        let cleanup = crate::spawn_child::ExactChildCleanup::new(
            missing_pid.clone(),
            missing_generation,
            crate::spawn_child::ChildExecutionKind::RustHost(stale_key),
        );
        missing_lease.body_mut().startup_cleanup = Some(cleanup);
        assert!(matches!(
            prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
            Err(ResidentTerminalPrepareError::StartupCleanupMismatch)
        ));
        assert_eq!(
            missing.directory.directory_generation(&missing_pid),
            Some(missing_generation)
        );
        assert!(matches!(
            missing_lease.process().status,
            ProcessStatus::Runnable
        ));
        missing_lease.finish_parked();

        // An opposite-kind entry cannot coexist with a host resident.
        let mut opposite = CompositeTerminalFixture::new(1);
        let opposite_pid = opposite.seat_taskless();
        let (host, _probe) = composite_host(
            opposite_pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            None,
            None,
            None,
        );
        let host_key = opposite.install_host(&opposite_pid, host);
        let generation = opposite
            .directory
            .directory_generation(&opposite_pid)
            .expect("the opposite-kind fixture is live");
        let _ = opposite.fibers.insert(
            opposite_pid.clone(),
            generation,
            stub_native_fiber("opposite"),
        );
        let opposite_fiber_key = opposite
            .fibers
            .exact_key(&opposite_pid)
            .expect("the opposite fiber is installed");
        let opposite_lease = opposite
            .store
            .lease_pid(&opposite_pid)
            .expect("the fixture store remains coherent")
            .expect("the opposite-kind resident is seated");
        assert!(matches!(
            prepare_resident_terminal(&opposite_lease, &opposite.hosts, &opposite.fibers),
            Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment)
        ));
        assert!(
            opposite
                .hosts
                .exact_terminal_matches(&opposite_pid, generation, host_key)
        );
        assert!(opposite.fibers.exact_terminal_matches(
            &opposite_pid,
            generation,
            opposite_fiber_key
        ));
        assert!(matches!(
            opposite_lease.process().status,
            ProcessStatus::Runnable
        ));
        opposite_lease.finish_parked();

        // Replacing a fiber advances its attachment generation. The retained
        // resident key cannot detach the successor.
        let mut successor = CompositeTerminalFixture::new(1);
        let successor_pid = successor.seat_taskless();
        let old_key = successor.install_fiber(&successor_pid, stub_native_fiber("old"));
        let generation = successor
            .directory
            .directory_generation(&successor_pid)
            .expect("the successor fixture is live");
        assert!(
            successor
                .fibers
                .insert(
                    successor_pid.clone(),
                    generation,
                    stub_native_fiber("successor")
                )
                .is_some()
        );
        let successor_key = successor
            .fibers
            .exact_key(&successor_pid)
            .expect("the successor fiber has a fresh key");
        assert_ne!(old_key, successor_key);
        let successor_lease = successor
            .store
            .lease_pid(&successor_pid)
            .expect("the fixture store remains coherent")
            .expect("the stale-key resident is seated");
        assert!(matches!(
            prepare_resident_terminal(&successor_lease, &successor.hosts, &successor.fibers),
            Err(ResidentTerminalPrepareError::MissingFiberAttachment)
        ));
        assert!(
            successor
                .fibers
                .exact_terminal_matches(&successor_pid, generation, successor_key),
            "preflight cannot detach the live successor"
        );
        assert_eq!(
            successor.directory.directory_generation(&successor_pid),
            Some(generation)
        );
        successor_lease.finish_parked();

        // An attachment-free resident rejects any registry payload.
        let mut none = CompositeTerminalFixture::new(1);
        let none_pid = none.seat_taskless();
        let generation = none
            .directory
            .directory_generation(&none_pid)
            .expect("the attachment-free fixture is live");
        let (host, _probe) = composite_host(
            none_pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            None,
            None,
            None,
        );
        let prepared_host = none
            .hosts
            .prepare_active(host, generation)
            .expect("the stray host reserves capacity");
        let stray_key = none.hosts.install_prepared_active(prepared_host);
        let none_lease = none
            .store
            .lease_pid(&none_pid)
            .expect("the fixture store remains coherent")
            .expect("the attachment-free resident is seated");
        assert!(matches!(
            prepare_resident_terminal(&none_lease, &none.hosts, &none.fibers),
            Err(ResidentTerminalPrepareError::UnexpectedHostAttachment)
        ));
        assert!(
            none.hosts
                .exact_terminal_matches(&none_pid, generation, stray_key)
        );
        assert_eq!(
            none.directory.directory_generation(&none_pid),
            Some(generation)
        );
        none_lease.finish_parked();
    }

    #[cfg(feature = "beam")]
    fn install_test_beam_execution(
        lease: &mut crate::resident_store::RunLease<'_>,
        atoms: &AtomTable,
    ) {
        let pid = lease.process().pid.clone();
        lease.replace_execution_for_test(test_beam_execution(&pid, atoms));
    }

    #[cfg(feature = "beam")]
    fn test_beam_execution(
        pid: &DreamPid,
        atoms: &AtomTable,
    ) -> crate::resident_store::ResidentExecution {
        let name = atoms
            .intern("lease_projection_test")
            .expect("atom capacity");
        let module = Arc::new(DreamModule::with_defaults(
            name,
            vec![],
            vec![Instruction::Return],
            LabelOffsets::from_iter([(Label(1), 0)]),
        ));
        crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::Beam(Box::new(crate::Task::new(
                pid.clone(),
                InterpreterProcess::new(pid.clone()),
                module,
            ))),
        )
    }

    #[test]
    fn store_name_monitor_reassignment_demonitors_the_exact_original_ref() {
        let atoms = Arc::new(AtomTable::new(0));
        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits(
            Arc::clone(&atoms),
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            ProcessLimit::new(64).expect("the fixture process limit is valid"),
        );
        let mut store = crate::resident_store::ResidentStore::new(
            state.identity_domain().clone(),
            state.pid_directory_handle(),
            0,
        );
        store
            .claim_current_thread()
            .expect("the fixture starts on its final thread");
        let observer = seat_runtime_resident(&mut state, &mut store);
        let original = seat_runtime_resident(&mut state, &mut store);
        let replacement = seat_runtime_resident(&mut state, &mut store);
        let name = AtomIndex::pack(
            erly_symbols::Atom::known("store_reassigned_monitor_target"),
            0,
            0,
        );
        let node = AtomIndex::pack(state.local_node(), 0, 0);
        let original_ref = state.mint_ref();
        let replacement_ref = state.mint_ref();
        let replacement_self_ref = state.mint_ref();
        let mut context = ResidentCallbackContext {
            state: &mut state,
            residents: ResidentAccess::Unleased(&mut store),
            current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
        };

        context
            .register_name(name.clone(), original.clone())
            .expect("register the original target");
        assert!(context.monitor_by_name(&observer, &name, original_ref.clone()));
        let original_target = dreamvm_process::OutgoingMonitorTarget::Name {
            name: name.clone(),
            node: node.clone(),
            resolved_local_pid: Some(original.clone()),
        };
        context.read_process(&observer, |process| {
            assert_eq!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .and_then(|rare| rare.monitors_out.get(&original_ref)),
                Some(&original_target),
                "the Store owner publishes the complete creation-time name target"
            );
        });

        assert!(context.unregister_name(&name));
        context
            .register_name(name.clone(), replacement.clone())
            .expect("reassign the name");
        assert!(context.monitor_by_name(&observer, &name, replacement_ref.clone()));
        let replacement_target = dreamvm_process::OutgoingMonitorTarget::Name {
            name: name.clone(),
            node,
            resolved_local_pid: Some(replacement.clone()),
        };
        context.read_process(&observer, |process| {
            assert_eq!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .and_then(|rare| rare.monitors_out.get(&replacement_ref)),
                Some(&replacement_target),
                "the later ref captures the replacement without rewriting the first"
            );
        });
        assert!(context.monitor_by_name(&replacement, &name, replacement_self_ref.clone()));
        context.read_process(&replacement, |process| {
            assert_eq!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .and_then(|rare| rare.monitors_out.get(&replacement_self_ref)),
                Some(&replacement_target),
                "the Store self-monitor route publishes the complete name target"
            );
        });

        assert!(ResidentCallbackContext::demonitor(
            &mut context,
            &observer,
            &original,
            &MonitorRef(original_ref.clone()),
            false,
        ));
        context.read_process(&observer, |process| {
            let rare = process
                .and_then(dreamvm_process::Process::rare_opt)
                .expect("the observer retains its second monitor");
            assert!(!rare.monitors_out.contains_key(&original_ref));
            assert_eq!(
                rare.monitors_out.get(&replacement_ref),
                Some(&replacement_target),
                "the Store demonitor follows the exact ref and original pid"
            );
        });
        context.read_process(&original, |process| {
            assert!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .is_some_and(|rare| !rare.monitors_in.contains_key(&original_ref))
            );
        });
        context.read_process(&replacement, |process| {
            assert!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .is_some_and(|rare| rare.monitors_in.contains_key(&replacement_ref))
            );
        });
        assert!(
            atoms.is_empty(),
            "the Store owner cannot admit VM-owned node identity"
        );
    }

    /// The production lease-backed callback context answers the same
    /// process-aware operations as the standalone `ProcessTable` reference.
    ///
    /// The same `ResidentOps` calls, run against a real Store lease, must
    /// observe the same current resident, reach a real peer, and leave both
    /// bodies where the Store expects them.
    #[test]
    fn the_lease_callback_context_answers_process_aware_operations() {
        let atoms = Arc::new(AtomTable::default());
        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits(
            atoms,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            ProcessLimit::new(64).expect("the fixture process limit is valid"),
        );
        let mut store = crate::resident_store::ResidentStore::new(
            state.identity_domain().clone(),
            state.pid_directory_handle(),
            0,
        );
        store
            .claim_current_thread()
            .expect("the fixture starts on its final thread");
        let current = seat_runtime_resident(&mut state, &mut store);
        let peer = seat_runtime_resident(&mut state, &mut store);
        let current_key =
            dreamvm_process::LocalPidKey::validated(state.identity_domain(), &current)
                .expect("the fixture pid belongs to the state domain");

        let mut lease = store
            .lease_pid(&current)
            .expect("the store observes its own resident")
            .expect("the current resident is seated");
        install_test_beam_execution(&mut lease, state.atom_table());
        lease
            .with_active_beam(|scope| {
                let (task, _roots, residents) = scope.into_parts();
                assert_eq!(task.pid, current);
                task.interp.stack_words = 17;
                let mut context = ResidentCallbackContext {
                    state: &mut state,
                    residents: ResidentAccess::Current(residents),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };

                ResidentOps::with_callbacks(
                    &mut context,
                    &ResidentCallbackContext::CALLBACKS,
                    Some(dreamvm_process::CurrentResident::new(
                        &current,
                        &current_key,
                    )),
                    |ops| {
                        assert_eq!(ops.process_limit(), 64);
                        assert!(ops.is_alive(&current));
                        assert!(ops.is_alive(&peer), "a peer is reachable through the lease");
                        assert!(!ops.is_waiting(&peer));
                        assert!(ops.set_group_leader(&current, peer.clone()));
                        assert_eq!(ops.group_leader(&current), Some(peer.clone()));
                        assert_eq!(
                            ops.set_trap_exit(&peer, true),
                            Some(false),
                            "a mutating callback withdraws and restores the exact peer"
                        );
                        assert!(ops.send(&peer, Term::from(7_i64)));
                        assert_eq!(ops.peek_current_message(&peer), Some(Term::from(7_i64)));
                        assert_eq!(ops.resident_count(), 2);
                        let mut pids = ops.resident_pids();
                        pids.sort();
                        let mut expected = vec![current.clone(), peer.clone()];
                        expected.sort();
                        assert_eq!(pids, expected);
                    },
                );
                assert_eq!(task.pid, current);
                assert_eq!(task.interp.stack_words, 17);
                task.interp.stack_words = 23;
            })
            .expect("the callback fixture installs active BEAM execution");
        assert_eq!(lease.process().pid, current);
        lease.finish_parked();

        let peer_lease = store
            .lease_pid(&peer)
            .expect("the store observes its restored peer")
            .expect("the peer returned to its slot");
        assert!(peer_lease.process().flags.trap_exit);
        assert_eq!(
            peer_lease.process().inbox.peek_all(),
            vec![Term::from(7_i64)]
        );
        peer_lease.finish_parked();
    }

    struct TwoSliceDeferredBuilder(bool);

    struct EffectDropProbe(Arc<AtomicUsize>);

    struct RootAdmissionProbe {
        tracker: dreamvm_process::PendingMessageTracker,
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        panic_on_exit: bool,
        panic_on_drop: bool,
    }

    impl Drop for RootAdmissionProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            assert!(!self.panic_on_drop, "injected root-host drop panic");
        }
    }

    impl dreamvm_rust_process::RustProcess for RootAdmissionProbe {
        fn pending_message_tracker(&self) -> Option<dreamvm_process::PendingMessageTracker> {
            Some(self.tracker.clone())
        }

        fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
            Vec::new()
        }

        fn handle_exit(&mut self, _reason: Term) -> dreamvm_rust_process::ExitDisposition {
            self.exits.fetch_add(1, Ordering::SeqCst);
            assert!(!self.panic_on_exit, "unstarted exit callback must not run");
            dreamvm_rust_process::ExitDisposition::Immediate
        }
    }

    fn root_admission_probe(
        panic_on_exit: bool,
    ) -> (
        RootAdmissionProbe,
        dreamvm_process::PendingMessageTracker,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let tracker = dreamvm_process::PendingMessageTracker::new();
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        (
            RootAdmissionProbe {
                tracker: tracker.clone(),
                exits: Arc::clone(&exits),
                drops: Arc::clone(&drops),
                panic_on_exit,
                panic_on_drop: false,
            },
            tracker,
            exits,
            drops,
        )
    }

    #[cfg(feature = "beam")]
    fn install_nondefault_static_placement(kernel: &mut ProcessKernel) -> Arc<MigrationOverride> {
        let placement = Arc::new(MigrationOverride::new(
            kernel.state().identity_domain().clone(),
        ));
        let resolver = Arc::clone(&placement);
        let (sender, _receiver) = dreamvm_resources::cross_sched::Channel::<
            dreamvm_resources::cross_sched::CrossSchedSignal,
        >::new();
        kernel.state_mut().install_cross_sched_outbox(
            0,
            vec![sender],
            Box::new(move |pid| resolver.get(pid).unwrap_or(1)),
        );
        placement
    }

    impl Drop for EffectDropProbe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl ErasedResource for EffectDropProbe {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn configured_runtime_limits_exist_before_kernel_publication() {
        let pending_limits = PendingWorkLimits::new()
            .with_pending_messages(dreamvm_process::PendingWorkLimit::new(11).unwrap())
            .with_pending_signals(dreamvm_process::PendingWorkLimit::new(13).unwrap());
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            pending_limits,
        );

        assert!(kernel.has_no_residents());
        assert_eq!(kernel.state().max_processes(), 1);
        assert_eq!(kernel.state().pending_work_defaults().get(), pending_limits);
        kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the configured first slot is available");
        assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
    }

    #[test]
    fn root_host_capacity_failure_restores_private_process_and_host() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel.host_attachments.fail_next_active_prepare();
        let (probe, tracker, exits, drops) = root_admission_probe(true);
        let limits = PendingWorkLimits::new().with_pending_messages(
            dreamvm_process::PendingWorkLimit::new(1).expect("positive limit"),
        );

        assert_eq!(
            kernel.admit_root_rust_host(
                probe,
                RootRustHostConfig::new(
                    SpawnOpts {
                        pending_work_limits: limits,
                        ..SpawnOpts::default()
                    },
                    "capacity_probe",
                ),
            ),
            Err(RootRustHostAdmissionError::AttachmentCapacity)
        );
        assert!(kernel.has_no_residents());
        assert!(kernel.host_attachments.is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert!(tracker.is_empty());
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        let (replacement, _, _, _) = root_admission_probe(false);
        assert!(
            kernel
                .admit_root_rust_host(
                    replacement,
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                )
                .is_ok(),
            "the failed attachment preflight returns the sole +P slot"
        );
        assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
    }

    #[test]
    fn root_host_prepublication_unwind_drops_every_private_claim() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            PendingWorkLimits::new(),
        );
        #[cfg(feature = "beam")]
        let placement = install_nondefault_static_placement(&mut kernel);
        let name = kernel
            .atom_table
            .intern("unwind_root")
            .expect("atom capacity");
        let (probe, tracker, exits, drops) = root_admission_probe(true);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = kernel.admit_root_rust_host_with(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "unwind_probe")
                    .registered(name.clone()),
                #[cfg(feature = "beam")]
                Some(&placement),
                #[cfg(not(feature = "beam"))]
                None,
                || panic!("injected root-host preparation unwind"),
            );
        }));

        assert!(result.is_err());
        assert!(kernel.has_no_residents());
        assert!(kernel.host_attachments.is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert_eq!(kernel.state().whereis_name(&name), None);
        assert!(tracker.is_empty());
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        #[cfg(feature = "beam")]
        assert!(
            placement.is_empty(),
            "unwinding after static-home preparation publishes no route"
        );
        assert!(
            kernel
                .admit_root_rust_host(
                    root_admission_probe(false).0,
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                )
                .is_ok(),
            "the unwind returns the sole +P slot"
        );
    }

    #[test]
    fn root_host_name_collision_aborts_without_running_exit_callback() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(2).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let holder = kernel.spawn_resident(SpawnOpts::default());
        let name = kernel
            .atom_table
            .intern("occupied_root")
            .expect("atom capacity");
        kernel
            .with_resident_ops(|residents| residents.register_name(name.clone(), holder.clone()))
            .expect("first holder registers");
        #[cfg(feature = "beam")]
        let placement = install_nondefault_static_placement(&mut kernel);
        let (probe, tracker, exits, drops) = root_admission_probe(true);
        let limits = PendingWorkLimits::new().with_pending_messages(
            dreamvm_process::PendingWorkLimit::new(1).expect("positive limit"),
        );

        assert_eq!(
            kernel.admit_root_rust_host_with(
                probe,
                RootRustHostConfig::new(
                    SpawnOpts {
                        pending_work_limits: limits,
                        ..SpawnOpts::default()
                    },
                    "collision_probe",
                )
                .registered(name.clone()),
                #[cfg(feature = "beam")]
                Some(&placement),
                #[cfg(not(feature = "beam"))]
                None,
                || {},
            ),
            Err(RootRustHostAdmissionError::Name {
                reason: NameRegError::NameAlreadyRegistered,
                existing: Some(RegName::Pid(holder.clone())),
            })
        );
        assert_eq!(kernel.resident_count(), 1);
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(holder))
        );
        assert!(kernel.host_attachments.is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert!(tracker.is_empty());
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        #[cfg(feature = "beam")]
        assert!(
            placement.is_empty(),
            "name rollback removes the candidate's published fixed home"
        );

        assert!(
            kernel
                .admit_root_rust_host_with(
                    root_admission_probe(false).0,
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                    #[cfg(feature = "beam")]
                    Some(&placement),
                    #[cfg(not(feature = "beam"))]
                    None,
                    || {},
                )
                .is_ok(),
            "collision rollback returns the candidate's +P slot"
        );
        assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn failed_host_reap_preserves_placement_until_terminal_prevalidation_succeeds() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let placement = install_nondefault_static_placement(&mut kernel);
        let (probe, _, exits, drops) = root_admission_probe(true);
        let pid = kernel
            .admit_root_rust_host_with_static_placement(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "prevalidation_probe"),
                &placement,
            )
            .expect("root host admission");
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the resident has one directory generation");
        let key = HostAttachmentKey::validated(kernel.state().identity_domain(), &pid, directory)
            .expect("the admitted host has a local attachment key");
        assert!(
            kernel
                .host_attachments
                .exact_key_matches(&pid, directory, key)
        );
        assert_eq!(placement.get(&pid), Some(0));

        // Break only the Store/attachment kind join. Terminal preparation must
        // reject without changing the resident, exact attachment, placement,
        // callback count, or +P ownership.
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the Store remains coherent")
            .expect("the host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
        lease.finish_parked();
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
        }));
        assert!(rejected.is_err(), "the mismatched terminal fails closed");
        assert!(kernel.resident_pid(&pid).is_some());
        assert!(
            kernel
                .host_attachments
                .exact_key_matches(&pid, directory, key)
        );
        assert_eq!(placement.get(&pid), Some(0));
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the rejected Store remains coherent")
            .expect("the rejected host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();
        kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
        assert!(kernel.resident_pid(&pid).is_none());
        assert_eq!(placement.get(&pid), None);
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        // A repeated rollback is a no-op and cannot disturb unrelated routing.
        kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
        assert!(placement.is_empty());
    }

    #[test]
    fn typed_terminal_selection_errors_settle_the_lease_before_retry() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let (probe, _, exits, drops) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "selector_retry_probe"),
            )
            .expect("root host admission");
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the resident has one directory generation");
        let key = HostAttachmentKey::validated(kernel.state().identity_domain(), &pid, directory)
            .expect("the admitted host has a local attachment key");

        assert!(matches!(
            kernel.select_hosted_exit_completion(&pid, ExitReason::Normal),
            Err(ResidentTerminalPrepareError::HostTerminalNotDeferred)
        ));
        let lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("a typed completion error settles Store recovery")
            .expect("a typed completion error preserves the resident");
        lease.finish_parked();

        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the Store remains coherent")
            .expect("the host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
        lease.finish_parked();
        assert!(matches!(
            kernel.select_resident_exit(&pid, ExitReason::Normal),
            Err(ResidentTerminalPrepareError::UnexpectedHostAttachment)
        ));
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("a typed exit error settles Store recovery")
            .expect("a typed exit error preserves the resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();

        let selected = match kernel
            .select_resident_exit(&pid, ExitReason::Normal)
            .expect("the repaired exact join retries")
        {
            ResidentTerminalStart::Ready(selected) => selected,
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {
                panic!("the immediate host selects one terminal")
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            ResidentTerminalStart::Prepared(_) => {
                panic!("ordinary host selection cannot already be prepared")
            }
        };
        kernel.finish_selected_resident_terminal(selected);
        assert!(kernel.resident_pid(&pid).is_none());
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn supervised_host_stop_rejects_non_host_and_settles_the_exact_lease() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        assert!(matches!(
            kernel.select_supervised_host_task_stopped(
                &pid,
                SupervisedHostTaskRole::TerminalProducer,
                SupervisedHostTaskOutcome::Cancelled,
            ),
            Err(ResidentTerminalPrepareError::HostTerminalNotRustHost)
        ));
        let lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the typed supervised-host rejection settles Store recovery")
            .expect("the rejected taskless resident remains present");
        lease.finish_parked();
    }

    #[test]
    fn root_host_name_collision_cleans_authority_before_panicking_drop() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(2).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let holder = kernel.spawn_resident(SpawnOpts::default());
        let name = kernel
            .atom_table
            .intern("occupied_drop_root")
            .expect("atom capacity");
        kernel
            .with_resident_ops(|residents| residents.register_name(name.clone(), holder.clone()))
            .expect("first holder registers");
        let (mut probe, tracker, exits, drops) = root_admission_probe(true);
        probe.panic_on_drop = true;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            kernel.admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "drop_panic_probe")
                    .registered(name.clone()),
            )
        }));

        assert!(
            matches!(
                result,
                Ok(Err(RootRustHostAdmissionError::Name {
                    reason: NameRegError::NameAlreadyRegistered,
                    existing: Some(RegName::Pid(existing)),
                })) if existing == holder
            ),
            "the resource boundary contains the user destructor panic"
        );
        assert_eq!(kernel.resident_count(), 1);
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(holder))
        );
        assert!(kernel.host_attachments.is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert!(tracker.is_empty());
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(
            kernel
                .admit_root_rust_host(
                    root_admission_probe(false).0,
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                )
                .is_ok(),
            "a panicking user drop cannot strand the candidate's +P slot"
        );
    }

    #[test]
    fn root_host_first_visibility_has_exact_native_fields_and_attachment() {
        let mut kernel = claimed_kernel();
        let name = kernel
            .atom_table
            .intern("visible_root")
            .expect("atom capacity");
        let (probe, tracker, _, _) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "visible_probe")
                    .trap_exit(true)
                    .registered(name.clone()),
            )
            .expect("root admission succeeds");

        assert!(kernel.host_attachments.contains(&pid));
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(pid.clone()))
        );
        kernel
            .with_resident(&pid, |process| {
                assert!(process.flags.message_queue_data_off_heap);
                assert!(process.flags.trap_exit);
                let (module, function, arity) = process
                    .initial_call
                    .as_ref()
                    .expect("native initial call is stamped privately");
                assert_eq!(module.atom().as_str(), "dreamvm_native");
                assert_eq!(function.atom().as_str(), "visible_probe");
                assert_eq!(*arity, 0);
            })
            .expect("published root process");

        let pending = tracker.track(());
        assert_eq!(
            kernel
                .with_resident(&pid, |process| process.pending_message_len())
                .expect("published root process"),
            1,
            "the exact host tracker is installed before first visibility"
        );
        drop(pending);
        assert_eq!(
            kernel
                .with_resident(&pid, |process| process.pending_message_len())
                .expect("published root process"),
            0
        );
    }

    #[cfg(all(feature = "beam", feature = "unsafe-arena"))]
    struct TasklessRootBuilder(Term);

    #[cfg(all(feature = "beam", feature = "unsafe-arena"))]
    impl dreamvm_error::DeferredMessageBuilder for TasklessRootBuilder {
        fn resume(&mut self) -> dreamvm_error::DeferredMessageBuildStep {
            unreachable!("the root-inventory test does not resume deferred work")
        }

        fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
            Box::new(std::iter::once(&mut self.0))
        }

        fn term_root_count(&self) -> usize {
            1
        }
    }

    #[cfg(all(feature = "beam", feature = "unsafe-arena"))]
    fn taskless_heap_term(value: i64) -> Term {
        Term::cons(Term::int(value), Term::nil())
    }

    #[cfg(all(feature = "beam", feature = "unsafe-arena"))]
    fn assert_taskless_singleton(term: &Term, expected: i64) {
        let (head, tail) = term
            .as_cons()
            .expect("root remains a cons after collection");
        assert_eq!(head.as_int(), Some(expected));
        assert!(tail.is_nil());
    }

    fn inbox_root_count(process: &mut dreamvm_process::Process) -> usize {
        let mut count = 0usize;
        let _authority = process.inbox.visit_roots_mut(|_, _| count += 1);
        count
    }

    fn deferred_builder_root_count(process: &dreamvm_process::Process) -> usize {
        process.rare_opt().map_or(0, |rare| {
            rare.deferred_message_builders
                .values()
                .map(|builder| builder.term_root_count())
                .sum()
        })
    }

    impl dreamvm_error::DeferredMessageBuilder for TwoSliceDeferredBuilder {
        fn resume(&mut self) -> dreamvm_error::DeferredMessageBuildStep {
            if !self.0 {
                self.0 = true;
                dreamvm_error::DeferredMessageBuildStep::Yielded { reductions: 256 }
            } else {
                dreamvm_error::DeferredMessageBuildStep::Complete {
                    messages: vec![Term::int(100), Term::int(101)],
                    reductions: 1,
                    off_heap: false,
                }
            }
        }

        fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
            Box::new(std::iter::empty())
        }

        fn term_root_count(&self) -> usize {
            0
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn taskless_collection_requires_absent_native_owners() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let stats = kernel
            .collect_taskless_process(&pid, dreamvm_process::GcRequest::Minor)
            .expect("plain taskless process has no opaque native owner")
            .expect("the taskless resident remains present");
        assert_eq!(stats.total_dropped(), 0);
    }

    #[cfg(all(feature = "beam", feature = "unsafe-arena"))]
    #[test]
    #[allow(unsafe_code)]
    fn taskless_collection_rewrites_every_mutable_process_root_category() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let io_key = kernel
            .atom_table()
            .intern("taskless_moving_root_io")
            .expect("test atom");
        let arena = kernel
            .with_resident_mut(&pid, |process| {
                // SAFETY: this test exclusively owns the kernel, keeps the
                // heap alive through collection, and installs every arena term
                // in a process slot exposed by the taskless inventory.
                unsafe { process.heap.install_arena() }
            })
            .expect("resident process");
        kernel
            .with_resident_mut(&pid, |process| {
                process.flags.seq_trace_token = Some(dreamvm_process::SeqTraceToken {
                    label: taskless_heap_term(101),
                    ..dreamvm_process::SeqTraceToken::default()
                });
                process.inbox.push_message(
                    taskless_heap_term(102),
                    dreamvm_process::MsgToken::Token(Box::new(dreamvm_process::SeqTraceToken {
                        label: taskless_heap_term(103),
                        ..dreamvm_process::SeqTraceToken::default()
                    })),
                );
                let rare = process.rare_mut();
                rare.deferred_message_builders
                    .insert(1, Box::new(TasklessRootBuilder(taskless_heap_term(104))));
                rare.pending_pdict_writes
                    .push((taskless_heap_term(105), taskless_heap_term(106)));
                rare.io_opts.insert(io_key.clone(), taskless_heap_term(107));
            })
            .expect("resident process");

        kernel
            .collect_taskless_process(&pid, dreamvm_process::GcRequest::Minor)
            .expect("plain taskless process has no opaque owner")
            .expect("resident taskless process collects");

        kernel
            .with_resident_mut(&pid, |process| {
                assert_taskless_singleton(
                    &process
                        .flags
                        .seq_trace_token
                        .as_ref()
                        .expect("active token")
                        .label,
                    101,
                );
                assert_taskless_singleton(&process.inbox.peek_all()[0], 102);
                assert_taskless_singleton(
                    &process
                        .inbox
                        .message_token(0)
                        .flatten()
                        .expect("message token")
                        .label,
                    103,
                );
                let rare = process.rare_opt_mut().expect("seeded rare process state");
                let builder = rare
                    .deferred_message_builders
                    .get_mut(&1)
                    .expect("deferred builder");
                let mut builder_roots = builder.term_roots_mut();
                assert_taskless_singleton(builder_roots.next().expect("deferred root"), 104);
                assert!(builder_roots.next().is_none());
                drop(builder_roots);
                assert_taskless_singleton(&rare.pending_pdict_writes[0].0, 105);
                assert_taskless_singleton(&rare.pending_pdict_writes[0].1, 106);
                assert_taskless_singleton(rare.io_opts.get(&io_key).expect("io option"), 107);
            })
            .expect("resident process");
        drop(arena);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn taskless_collection_refuses_native_owner_fiber() {
        let mut kernel = claimed_kernel();
        let future = FiberFuture::from_body(
            FiberBuild {
                label: "taskless-gc-owner".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            |_fiber| Ok(normal_result_term()),
        )
        .expect("fiber stack allocation");
        let pid = kernel.spawn_fiber(future, SpawnOpts::default());

        assert!(matches!(
            kernel.collect_taskless_process(&pid, dreamvm_process::GcRequest::Minor),
            Err(TasklessGcBlock::NativeFiber)
        ));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn every_collection_lifecycle_refuses_native_owner_rust_host() {
        struct OpaqueHost;

        impl dreamvm_rust_process::RustProcess for OpaqueHost {
            fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
                Vec::new()
            }
        }

        let mut kernel = claimed_kernel();
        let pid = kernel
            .admit_root_rust_host(
                OpaqueHost,
                RootRustHostConfig::new(SpawnOpts::default(), "gc_owner_test"),
            )
            .expect("test process capacity");

        assert!(matches!(
            kernel.collect_taskless_process(&pid, dreamvm_process::GcRequest::Minor),
            Err(TasklessGcBlock::RustHost)
        ));
    }

    #[test]
    fn native_kernel_drives_rust_host_through_resident_operations() {
        struct RecordingHost(Arc<AtomicUsize>);

        impl dreamvm_rust_process::RustProcess for RecordingHost {
            fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            }
        }

        let mut kernel = claimed_kernel();
        let seen = Arc::new(AtomicUsize::new(0));
        let pid = kernel
            .admit_root_rust_host(
                RecordingHost(Arc::clone(&seen)),
                RootRustHostConfig::new(SpawnOpts::default(), "resident-ops-drive-test"),
            )
            .expect("test process capacity");
        assert!(kernel.with_resident_ops(|residents| residents.send(&pid, Term::int(1))));
        assert!(kernel.drive_hosts());
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[derive(Encode)]
    #[term(tuple)]
    struct MultiPing(u32);

    #[derive(Decode, Encode)]
    #[term(tuple)]
    struct MultiPong(u32);

    impl Request for MultiPing {
        type Reply = MultiPong;
    }

    #[test]
    fn existing_eval_handles_observe_complete_live_identity_assignment() {
        let kernel = claimed_kernel();
        let before = kernel.eval_handle();
        let assigned = erly_symbols::NodeName::parse("embedded@host").unwrap();
        let creation = 17;

        assert!(kernel.reply_scope().belongs_to(before.vm_identity_domain()));
        let incarnation = kernel
            .state()
            .identity_domain()
            .begin_distribution_incarnation()
            .unwrap();
        let mut reservation =
            dreamvm_term::NodeIdentityReservation::exact(assigned.clone(), creation).unwrap();
        kernel
            .state()
            .identity_domain()
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();
        let after = kernel.eval_handle();

        assert!(
            before
                .vm_identity_domain()
                .same_vm(after.vm_identity_domain())
        );
        assert_eq!(before.live_node(), assigned);
        assert_eq!(after.live_node(), assigned);
        assert_eq!(
            after.vm_identity_domain().wire_identity().creation(),
            creation
        );
        assert_eq!(
            before.vm_identity_domain().wire_identity(),
            after.vm_identity_domain().wire_identity(),
            "a handle created before activation observes the same complete snapshot"
        );
        assert_eq!(before.node().as_str(), assigned.as_str());
        assert_eq!(
            before
                .mint_alias()
                .expect("mint live eval alias")
                .node_atom()
                .as_str(),
            assigned.as_str()
        );
    }

    /// EEP-76 priority delivery in the task-less drain: a `[priority]` link's
    /// trapped `{'EXIT', ...}` and a `[priority]` monitor's `{'DOWN', ...}` go
    /// into the priority prefix, ahead of ordinary mailbox traffic.
    ///
    /// A Rust host or fiber runs no bytecode, so nothing drives its signal
    /// queue except this drain. It read neither priority source: not the
    /// receiver's own `priority_links` (which it also never removed alongside
    /// the link, leaving the set a superset of `links`), and not the
    /// alias-exit flag on the signal, which it discarded with `..`. Both
    /// messages therefore landed at the mailbox tail, behind whatever ordinary
    /// traffic was already queued. OTP reads both in
    /// `erts_proc_sig_handle_exit` and delivers to the priority prefix; the
    /// interpreter's own drain has done the same all along.
    #[test]
    fn taskless_drain_delivers_priority_exit_and_down_to_the_prefix() {
        let mut kernel = claimed_kernel();
        let host = kernel.spawn_resident(SpawnOpts::default());
        let peer = kernel.spawn_resident(SpawnOpts::default());
        kernel
            .with_resident_mut(&host, |host| host.flags.trap_exit = true)
            .expect("host");

        // An ordinary message is already queued, so a tail enqueue is visibly
        // wrong: the priority entries must land in front of it.
        kernel
            .with_resident_mut(&host, |host| host.push_with_nil_token(Term::int(1)))
            .expect("host");

        // A `[priority]` link and a `[priority]` monitor, both marked on the
        // receiver's own half exactly as `link/2` and `monitor/3` do.
        assert!(kernel.with_resident_ops(|residents| residents.link(&host, &peer)));
        kernel.with_resident_ops(|residents| residents.mark_link_priority(&host, &peer));
        let mref = kernel.services.mint_ref();
        kernel
            .with_resident_ops(|residents| residents.monitor(&host, &peer, mref.clone()))
            .expect("monitor the peer");
        kernel.with_resident_ops(|residents| residents.mark_monitor_priority(&host, &mref));

        let peer_snapshot = kernel
            .with_resident(&peer, |peer| peer.pid.clone())
            .expect("peer");
        kernel
            .with_resident_mut(&host, |host_proc| {
                host_proc.push_signal(dreamvm_process::Signal::Exit {
                    from: peer_snapshot.clone(),
                    reason: ExitReason::Abnormal(Term::int(7)),
                    link_exit: true,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
                host_proc.push_signal(dreamvm_process::Signal::Down {
                    ref_id: mref.clone(),
                    object: dreamvm_process::MonitorObject::Pid(peer_snapshot),
                    reason: Term::int(8),
                });
            })
            .expect("host");

        assert!(kernel.drain_native_process_signals(&host));

        let messages: Vec<Term> = kernel
            .with_resident_mut(&host, |host_proc| {
                std::mem::take(&mut host_proc.inbox)
                    .drain_messages()
                    .collect()
            })
            .expect("host survives a trapped exit");
        assert_eq!(messages.len(), 3);
        assert!(
            matches!(messages[0].view(), ReprView::Tuple(t)
                if matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "EXIT")),
            "the priority EXIT must precede the already-queued ordinary message, got {:?}",
            messages[0]
        );
        assert!(
            matches!(messages[1].view(), ReprView::Tuple(t)
                if matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DOWN")),
            "the priority DOWN must follow the priority EXIT and precede ordinary traffic, got {:?}",
            messages[1]
        );
        assert!(
            matches!(messages[2].view(), ReprView::Int(1)),
            "ordinary FIFO is untouched: the pre-existing message stays behind both"
        );

        // The marks leave with their relationships, keeping `priority_links` a
        // subset of `links` and `priority_monitors_out` of `monitors_out`.
        kernel
            .with_resident(&host, |host| {
                let rare = host.rare_opt().expect("host has rare state");
                assert!(rare.priority_links.is_empty());
                assert!(!rare.priority_monitors_out.contains(&mref));
            })
            .expect("host");
    }

    /// A link-propagated exit arriving after this process called `unlink` and
    /// while it awaits the ack is ignored and destroyed, not applied.
    ///
    /// OTP's `erts_proc_sig_handle_exit` treats a present-but-`unlinking` link
    /// as no longer active, which is the unlink-before-kill invariant: without
    /// it a `kill` walking back over the severed link kills the unlinker and
    /// cascades onto every other process it is still linked to. The
    /// interpreter's drain has always honoured it; the task-less drain checked
    /// only whether the link was present.
    #[test]
    fn taskless_drain_ignores_a_link_exit_from_a_peer_being_unlinked() {
        let mut kernel = claimed_kernel();
        let host = kernel.spawn_resident(SpawnOpts::default());
        let peer = kernel.spawn_resident(SpawnOpts::default());
        assert!(kernel.with_resident_ops(|residents| residents.link(&host, &peer)));

        let peer_snapshot = kernel
            .with_resident(&peer, |peer| peer.pid.clone())
            .expect("peer");
        kernel
            .with_resident_mut(&host, |host_proc| {
                // `unlink/1` severs the caller's half from its own view
                // immediately and records the in-flight ack.
                host_proc
                    .rare_mut()
                    .links_unlinking
                    .insert(peer_snapshot.clone(), 1);
                host_proc.push_signal(dreamvm_process::Signal::Exit {
                    from: peer_snapshot,
                    reason: ExitReason::Kill,
                    link_exit: true,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .expect("host");

        assert!(kernel.drain_native_process_signals(&host));

        kernel
            .with_resident(&host, |host_proc| {
                assert_eq!(host_proc.inbox.message_len(), 0, "no EXIT message either");
                let rare = host_proc.rare_opt().expect("host has rare state");
                assert!(
                    rare.links_unlinking.is_empty(),
                    "the peer is dead, so the pending unlink ack can never arrive"
                );
                assert!(rare.links.is_empty());
            })
            .expect("the unlinker must survive");
    }

    #[test]
    fn taskless_signal_drain_builds_deferred_message_in_bounded_turns() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        kernel
            .with_resident_mut(&pid, |process| {
                process.push_with_nil_token(Term::int(1));
                process.push_deferred_message_builder(Box::new(TwoSliceDeferredBuilder(false)));
                process.push_with_nil_token(Term::int(2));
            })
            .expect("spawned process");

        assert!(kernel.drain_native_process_signals(&pid));
        kernel
            .with_resident(&pid, |process| {
                assert!(process.has_deferred_message_builders());
                assert_eq!(process.reductions, 256);
            })
            .expect("live process");

        assert!(kernel.drain_native_process_signals(&pid));
        kernel
            .with_resident_mut(&pid, |process| {
                assert!(!process.has_deferred_message_builders());
                assert_eq!(process.reductions, 257);
                assert_eq!(
                    std::mem::take(&mut process.inbox)
                        .drain_messages()
                        .collect::<Vec<_>>(),
                    vec![Term::int(1), Term::int(100), Term::int(101), Term::int(2)],
                    "taskless DATA and PASSIVE replace the placeholder without overtaking"
                );
            })
            .expect("live process");
    }

    /// Under `unsafe-arena` an off-heap msgq message is built in its own
    /// fragment: never in the young region, never in the rootset. The safe
    /// snapshot collector has no moving young region, so
    /// `deferred_message_stored_off_heap` is deliberately forced `false`
    /// there (see `Process::message_stored_off_heap`): every message is an
    /// owned value that stays ROOTED, and no message ever enters the
    /// snapshot heap accounting regardless of msgq mode. Both arms deliver
    /// exactly one message without touching the young generation; only the
    /// residency marker and rootset membership differ, and this test pins
    /// each arm's contract.
    #[test]
    fn off_heap_taskless_http_builder_never_enters_process_heap_or_roots() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts {
            message_queue_data_off_heap: Some(true),
            ..SpawnOpts::default()
        });
        let (young_before, off_heap) = kernel
            .with_resident_mut(&pid, |process| {
                let young_before = process.heap.young_len();
                let off_heap = process.deferred_message_stored_off_heap();
                #[cfg(feature = "unsafe-arena")]
                assert!(
                    off_heap,
                    "the production arena collector honours off_heap msgq"
                );
                #[cfg(not(feature = "unsafe-arena"))]
                assert!(
                    !off_heap,
                    "the snapshot collector forces the residency marker off"
                );
                process.push_deferred_message_builder(Box::new(
                    dreamvm_resources::http_delivery::DeferredHttpMessageBuilder::new(
                        dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                        Term::int(55),
                        dreamvm_resources::socket_delivery::SocketKind::Tcp,
                        false,
                        off_heap,
                    ),
                ));
                (young_before, off_heap)
            })
            .expect("spawned process");

        assert!(kernel.drain_native_process_signals(&pid));
        kernel
            .with_resident_mut(&pid, |process| {
                assert!(process.has_deferred_message_builders());
                if off_heap {
                    assert_eq!(deferred_builder_root_count(process), 0);
                } else {
                    assert!(deferred_builder_root_count(process) > 0);
                }
                assert_eq!(process.heap.young_len(), young_before);
            })
            .expect("live process");

        assert!(kernel.drain_native_process_signals(&pid));
        kernel
            .with_resident_mut(&pid, |process| {
                assert!(!process.has_deferred_message_builders());
                assert_eq!(process.heap.young_len(), young_before);
                assert_eq!(
                    inbox_root_count(process),
                    usize::from(!off_heap),
                    "off-heap DATA sits outside the rootset; a snapshot-collector \
                     message stays rooted"
                );
                assert_eq!(process.inbox.message_len(), 1);
            })
            .expect("live process");
    }

    /// Under `unsafe-arena` the on-heap builder bump-allocates its owner
    /// cells directly in the receiver's young region, so completion adds
    /// only the closing tuple words on top of the already-inserted cons
    /// cells (no second copy) and the exact word growth is observable. The
    /// safe snapshot collector has no physical region: builder terms are
    /// owned values outside the snapshot heap, so the young count never
    /// moves and the no-second-copy property has no word-level observable.
    /// Both arms keep the builder rooted while incomplete and deliver
    /// exactly one rooted message.
    #[test]
    fn on_heap_http_builder_inserts_its_owner_cells_without_a_second_copy() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let young_before = kernel
            .with_resident_mut(&pid, |process| {
                let young_before = process.heap.young_len();
                process.push_deferred_message_builder(Box::new(
                    dreamvm_resources::http_delivery::DeferredHttpMessageBuilder::new(
                        dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                        Term::int(55),
                        dreamvm_resources::socket_delivery::SocketKind::Tcp,
                        false,
                        false,
                    ),
                ));
                young_before
            })
            .expect("spawned process");

        assert!(kernel.drain_native_process_signals(&pid));
        kernel
            .with_resident_mut(&pid, |process| {
                #[cfg(feature = "unsafe-arena")]
                assert_eq!(process.heap.young_len() - young_before, 512);
                #[cfg(not(feature = "unsafe-arena"))]
                assert_eq!(process.heap.young_len(), young_before);
                assert!(deferred_builder_root_count(process) > 0);
            })
            .expect("live process");

        assert!(kernel.drain_native_process_signals(&pid));
        kernel
            .with_resident_mut(&pid, |process| {
                #[cfg(feature = "unsafe-arena")]
                assert_eq!(
                    process.heap.young_len() - young_before,
                    607,
                    "completion adds only its 7 tuple words and reuses the 300 owner cons cells"
                );
                #[cfg(not(feature = "unsafe-arena"))]
                assert_eq!(process.heap.young_len(), young_before);
                assert_eq!(inbox_root_count(process), 1);
                assert_eq!(process.inbox.message_len(), 1);
            })
            .expect("live process");
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_fiber_multi_call_reports_remote_pid_as_unroutable() {
        let mut kernel = claimed_kernel();
        let remote =
            DreamPid::external(ErlPid::new(erly_symbols::Atom::known("peer@host"), 1, 0, 1));
        let expected = remote.clone();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_in_body = Arc::clone(&completed);
        let future = FiberFuture::from_body(
            FiberBuild {
                label: "native-multi-remote".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                let outcomes = fiber.multi_call(
                    std::slice::from_ref(&expected),
                    MultiPing(7),
                    Timeout::infinity(),
                );
                let (server, result) = outcomes
                    .into_iter()
                    .next()
                    .expect("remote input slot")
                    .into_parts();
                assert_eq!(server, expected);
                assert!(matches!(result, Err(CallError::Unroutable(_))));
                completed_in_body.store(true, Ordering::SeqCst);
                Ok(normal_result_term())
            },
        )
        .expect("fiber stack allocation");
        let pid = kernel.spawn_fiber(future, SpawnOpts::default());

        for _ in 0..100 {
            let _ = kernel.run_one();
            if !kernel.resident_is_alive(&pid) {
                assert!(
                    completed.load(Ordering::SeqCst),
                    "the fiber exited before its outcome assertions completed"
                );
                return;
            }
        }
        panic!("native multi-call fiber did not complete");
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_child_startup_wait_releases_once_for_the_exact_generation() {
        let mut kernel = claimed_kernel();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_in_body = Arc::clone(&completed);
        let future = FiberFuture::from_body(
            FiberBuild {
                label: "native-child-startup-wait".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                assert!(fiber.park_startup_terminal());
                completed_in_body.store(true, Ordering::SeqCst);
                Ok(normal_result_term())
            },
        )
        .expect("fiber stack allocation");
        let pid = kernel.spawn_fiber(future, SpawnOpts::default());
        let generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the native fiber has one directory generation");
        let other = kernel.spawn_resident(SpawnOpts::default());
        let stale_generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&other)
            .expect("the sibling has another generation");

        assert!(matches!(kernel.run_one(), RunResult::Progress));
        assert!(matches!(
            kernel.fibers.get_mut(&pid).map(|fiber| &fiber.park),
            Some(NativeFiberPark::StartupWaiting)
        ));
        assert!(!kernel.release_child_startup_wait(&pid, stale_generation));
        assert!(matches!(
            kernel.fibers.get_mut(&pid).map(|fiber| &fiber.park),
            Some(NativeFiberPark::StartupWaiting)
        ));
        assert!(kernel.release_child_startup_wait(&pid, generation));
        assert!(!kernel.release_child_startup_wait(&pid, generation));
        assert!(matches!(kernel.run_one(), RunResult::Progress));
        assert!(completed.load(Ordering::SeqCst));
        assert!(!kernel.resident_is_alive(&pid));
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_fiber_reports_signal_delivery_as_unavailable() {
        let mut kernel = claimed_kernel();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_in_body = Arc::clone(&completed);
        let future = FiberFuture::from_body(
            FiberBuild {
                label: "native-signal".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                assert_eq!(
                    fiber.trap_signal(Sig::Winch),
                    Err(ProcessEffectError::SignalUnsupported)
                );
                completed_in_body.store(true, Ordering::SeqCst);
                Ok(normal_result_term())
            },
        )
        .expect("fiber stack allocation");
        let pid = kernel.spawn_fiber(future, SpawnOpts::default());

        for _ in 0..100 {
            let _ = kernel.run_one();
            if !kernel.resident_is_alive(&pid) {
                assert!(completed.load(Ordering::SeqCst));
                return;
            }
        }
        panic!("native signal fiber did not complete");
    }

    #[test]
    fn ownership_graph_survives_exclusive_thread_move() {
        let mut kernel = ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());

        let (kernel, pid) = std::thread::spawn(move || {
            kernel
                .claim_resident_home()
                .expect("the destination thread claims the unclaimed graph once");
            assert!(kernel.with_resident_ops(|residents| residents.send(
                &pid,
                Term::tuple2(
                    Term::atom(erly_symbols::Atom::known("message")),
                    Term::int(42)
                ),
            )));
            assert_eq!(
                kernel
                    .with_resident(&pid, |process| process.inbox.message_len())
                    .expect("process moves with the kernel"),
                1,
            );
            kernel
                .shutdown_residents_contained()
                .expect("the claimed owner drains the graph before move-back");
            (kernel, pid)
        })
        .join()
        .expect("kernel thread must not panic");

        assert!(!kernel.contains_resident(&pid));
    }

    #[test]
    fn demonitor_discards_a_down_signal_already_waiting_to_be_folded() {
        let mut kernel = claimed_kernel();
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([1, 0, 0])
            .expect("valid local monitor reference");
        let monitor = kernel
            .with_resident_ops(|residents| {
                residents.monitor(&observer, &target, monitor_ref.clone())
            })
            .expect("both processes are alive");
        let target_pid = kernel
            .resident_pid(&target)
            .expect("target remains resident");

        assert!(kernel.with_resident_ops(|residents| {
            residents.demonitor(&observer, &target, &monitor, false)
        }));
        kernel
            .with_resident_mut(&observer, |observer| {
                observer.push_signal(Signal::Down {
                    ref_id: monitor_ref,
                    object: MonitorObject::Pid(target_pid),
                    reason: Term::atom(erly_symbols::Atom::known("normal")),
                });
            })
            .expect("observer is alive");

        assert!(kernel.drain_native_process_signals(&observer));
        assert_eq!(
            kernel
                .with_resident(&observer, |observer| observer.inbox.message_len())
                .expect("observer remains alive"),
            0,
            "a cancelled monitor must not deliver a stale DOWN"
        );
    }

    #[test]
    fn host_name_monitor_demonitors_the_creation_time_target_after_reassignment() {
        let mut kernel = ProcessKernel::with_atom_table(AtomTable::new(0));
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let original = kernel.spawn_resident(SpawnOpts::default());
        let replacement = kernel.spawn_resident(SpawnOpts::default());
        let observer_pid = kernel.resident_pid(&observer).expect("live observer");
        let original_pid = kernel
            .resident_pid(&original)
            .expect("live original target");
        let replacement_pid = kernel
            .resident_pid(&replacement)
            .expect("live replacement target");
        let name_atom = erly_symbols::Atom::known("host_reassigned_monitor_target");
        let name = AtomIndex::pack(name_atom.clone(), 0, 0);
        let node = AtomIndex::pack(kernel.local_node(), 0, 0);
        let original_ref = kernel.state().mint_ref();
        let replacement_ref = kernel.state().mint_ref();
        kernel
            .with_resident_ops(|residents| {
                residents.register_name(name.clone(), original_pid.clone())
            })
            .expect("register the original target");

        let (original_ack, original_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Monitor {
            from: observer_pid.clone(),
            target: HostMonitorTarget::Name(name_atom.clone()),
            ref_: original_ref.clone(),
            deferred: false,
            ack: Some(original_ack),
        });
        assert_eq!(
            original_rx
                .blocking_recv()
                .expect("monitor acknowledgement"),
            Ok(ProcessEffectOutcome::Done)
        );
        let original_target = dreamvm_process::OutgoingMonitorTarget::Name {
            name: name.clone(),
            node: node.clone(),
            resolved_local_pid: Some(original_pid.clone()),
        };
        kernel
            .with_resident(&observer, |process| {
                assert_eq!(
                    process
                        .rare_opt()
                        .and_then(|rare| rare.monitors_out.get(&original_ref)),
                    Some(&original_target)
                );
            })
            .expect("observer remains live");

        assert!(kernel.with_resident_ops(|residents| residents.unregister_name(&name)));
        kernel
            .with_resident_ops(|residents| {
                residents.register_name(name.clone(), replacement_pid.clone())
            })
            .expect("reassign the name");
        let (replacement_ack, replacement_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Monitor {
            from: observer_pid.clone(),
            target: HostMonitorTarget::Name(name_atom),
            ref_: replacement_ref.clone(),
            deferred: false,
            ack: Some(replacement_ack),
        });
        assert_eq!(
            replacement_rx
                .blocking_recv()
                .expect("replacement monitor acknowledgement"),
            Ok(ProcessEffectOutcome::Done)
        );
        let replacement_target = dreamvm_process::OutgoingMonitorTarget::Name {
            name,
            node,
            resolved_local_pid: Some(replacement_pid),
        };

        let (demonitor_ack, demonitor_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Demonitor {
            from: observer_pid,
            ref_: original_ref.clone(),
            ack: Some(demonitor_ack),
        });
        assert_eq!(
            demonitor_rx
                .blocking_recv()
                .expect("demonitor acknowledgement"),
            Ok(ProcessEffectOutcome::Demonitored(true))
        );
        kernel
            .with_resident(&observer, |process| {
                let rare = process
                    .rare_opt()
                    .expect("the observer retains its replacement monitor");
                assert!(!rare.monitors_out.contains_key(&original_ref));
                assert_eq!(
                    rare.monitors_out.get(&replacement_ref),
                    Some(&replacement_target),
                    "HostOp demonitor follows the original ref, not the live name"
                );
            })
            .expect("observer remains live");
        assert!(
            kernel
                .with_resident(&original, |process| process
                    .rare_opt()
                    .is_some_and(|rare| !rare.monitors_in.contains_key(&original_ref)))
                .expect("original target remains live")
        );
        assert!(
            kernel.state().atom_table().is_empty(),
            "HostOp name monitoring cannot admit VM-owned node identity"
        );
    }

    #[test]
    fn deferred_dead_monitor_has_no_down_until_commit() {
        let mut kernel = claimed_kernel();
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let observer_pid = kernel.resident_pid(&observer).expect("live observer");
        let dead_target = kernel
            .state()
            .identity_domain()
            .mint_pid(99, 0)
            .expect("valid absent local pid");
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([3, 0, 0])
            .expect("valid local monitor reference");
        let (ack, ack_rx) = ProcessEffectAck::channel();

        kernel.apply_host_op(HostOp::Monitor {
            from: observer_pid.clone(),
            target: HostMonitorTarget::Pid(dead_target.clone()),
            ref_: monitor_ref.clone(),
            deferred: true,
            ack: Some(ack),
        });
        assert_eq!(
            ack_rx.blocking_recv().expect("monitor prepare ack"),
            Ok(ProcessEffectOutcome::Done)
        );
        kernel
            .with_resident(&observer, |observer_process| {
                assert!(observer_process.inbox.message_is_empty());
                assert!(
                    observer_process
                        .rare_opt()
                        .is_none_or(|rare| !rare.monitors_out.contains_key(&monitor_ref)),
                    "preparation does not publish an unreachable monitor"
                );
            })
            .expect("observer remains alive");

        kernel.apply_host_op(HostOp::CommitMonitor {
            from: observer_pid,
            target: HostMonitorTarget::Pid(dead_target),
            ref_: monitor_ref,
        });
        assert_eq!(
            kernel
                .with_resident(&observer, |observer| observer.inbox.message_len())
                .expect("observer remains alive"),
            1,
            "a completed monitor retains BEAM's immediate noproc DOWN"
        );
    }

    #[test]
    fn stale_resident_effects_are_inert_and_complete_owned_terminals() {
        let mut kernel = claimed_kernel();
        let retired = kernel.spawn_resident(SpawnOpts::default());
        let retired_generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&retired)
            .expect("the retired process has one directory generation");
        kernel.terminate_process(&retired, ExitReason::Kill);

        let replacement = kernel.spawn_resident(SpawnOpts::default());
        let replacement_generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&replacement)
            .expect("the replacement has one directory generation");
        assert_ne!(retired_generation, replacement_generation);
        let peer = kernel.spawn_resident(SpawnOpts::default());
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([91, 0, 0])
            .expect("valid local monitor reference");
        let (link_ack, link_result) = ProcessEffectAck::channel();
        let (monitor_ack, monitor_result) = ProcessEffectAck::channel();
        let drops = Arc::new(AtomicUsize::new(0));
        let payload = Term::resource(ResourceRef::from_erased(
            Arc::new(EffectDropProbe(Arc::clone(&drops))),
            "stale_resident_effect",
        ));
        let sender = kernel.host_op_sender();

        for op in [
            ResidentHostOp::TerminateSelf { reason: None },
            ResidentHostOp::SupervisedHostTaskStopped {
                role: SupervisedHostTaskRole::TerminalProducer,
                outcome: SupervisedHostTaskOutcome::Cancelled,
            },
            ResidentHostOp::Link {
                to: peer.clone(),
                deferred: false,
                ack: Some(link_ack),
            },
            ResidentHostOp::Monitor {
                target: HostMonitorTarget::Pid(peer.clone()),
                ref_: monitor_ref.clone(),
                deferred: false,
                ack: Some(monitor_ack),
            },
            ResidentHostOp::Send {
                dest: SendDest::LocalPid(peer.clone()),
                msg: OffHeapTerm::detach(&payload),
            },
        ] {
            sender
                .send(HostOp::Resident {
                    subject: replacement.clone(),
                    generation: retired_generation,
                    op,
                })
                .expect("the stale envelope reaches owner validation");
        }
        drop(payload);

        assert!(kernel.drain_host_ops());
        assert_eq!(
            link_result
                .blocking_recv()
                .expect("link rejection completes"),
            Err(ProcessEffectError::ProcessGone)
        );
        assert_eq!(
            monitor_result
                .blocking_recv()
                .expect("monitor rejection completes"),
            Err(ProcessEffectError::ProcessGone)
        );
        assert!(
            kernel.resident_is_alive(&replacement),
            "a stale lifecycle effect cannot terminate the current resident"
        );
        kernel
            .with_resident(&replacement, |replacement_process| {
                assert!(replacement_process.rare_opt().is_none_or(|rare| {
                    !rare.links.contains(&peer) && !rare.monitors_out.contains_key(&monitor_ref)
                }));
            })
            .expect("the replacement remains resident");
        kernel
            .with_resident(&peer, |peer_process| {
                assert!(
                    peer_process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&replacement))
                );
                assert!(peer_process.inbox.message_is_empty());
            })
            .expect("the peer remains live");
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "rejection drops the queued payload exactly once"
        );
    }

    #[test]
    fn deferred_link_validates_without_publishing_and_commits_target_loss_as_noproc() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target_pid = kernel.resident_pid(&target).expect("live target");
        let (ack, rx) = ProcessEffectAck::channel();

        kernel.apply_host_op(HostOp::Link {
            from: source_pid.clone(),
            to: target_pid.clone(),
            deferred: true,
            ack: Some(ack),
        });
        assert_eq!(
            rx.blocking_recv().expect("link prepare acknowledgement"),
            Ok(ProcessEffectOutcome::LinkPrepared { commit: true })
        );
        assert!(
            kernel
                .with_resident(&source, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&target))
                })
                .unwrap_or(true),
            "prepare must not publish the source half"
        );

        kernel.exit_process(
            &target,
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
        );
        kernel.apply_host_op(HostOp::CommitLink {
            from: source_pid,
            to: target_pid,
        });

        kernel
            .with_resident(&source, |source_process| {
                assert!(
                    source_process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&target))
                );
                assert!(matches!(
                    source_process.inbox.signal_iter().next(),
                    Some(Signal::Exit {
                        from,
                        reason: ExitReason::Abnormal(reason),
                        link_exit: true,
                        ..
                    }) if from == &target
                        && *reason == Term::atom(erly_symbols::Atom::known("noproc"))
                ));
            })
            .expect("source remains alive");
    }

    #[test]
    fn deferred_link_commit_does_not_overtake_an_older_fatal_exit() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target_pid = kernel.resident_pid(&target).expect("live target");
        let (ack, rx) = ProcessEffectAck::channel();

        kernel.apply_host_op(HostOp::Link {
            from: source_pid.clone(),
            to: target_pid.clone(),
            deferred: true,
            ack: Some(ack),
        });
        assert_eq!(
            rx.blocking_recv().expect("link prepare acknowledgement"),
            Ok(ProcessEffectOutcome::LinkPrepared { commit: true })
        );
        kernel.apply_host_op(HostOp::Exit {
            from: source_pid.clone(),
            to: target_pid.clone(),
            reason: OffHeapTerm::detach(&Term::atom(erly_symbols::Atom::known("boom"))),
            ack: None,
        });
        assert!(
            kernel.contains_resident(&target),
            "target record is still resident"
        );
        assert!(!kernel.resident_is_alive_observed(&target));

        kernel.apply_host_op(HostOp::CommitLink {
            from: source_pid,
            to: target_pid,
        });

        kernel
            .with_resident(&source, |source_process| {
                assert!(matches!(
                    source_process.inbox.signal_iter().next(),
                    Some(Signal::Exit {
                        from,
                        reason: ExitReason::Abnormal(reason),
                        link_exit: true,
                        ..
                    }) if from == &target
                        && *reason == Term::atom(erly_symbols::Atom::known("noproc"))
                ));
            })
            .expect("source remains alive");
        assert!(
            kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&source))
                })
                .unwrap_or(true),
            "commit must not install a target half behind the fatal exit"
        );
    }

    #[test]
    fn deferred_link_rejects_a_target_dead_at_prepare() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target = kernel
            .state()
            .identity_domain()
            .mint_pid(99, 0)
            .expect("valid absent local pid");
        let (ack, rx) = ProcessEffectAck::channel();

        kernel.apply_host_op(HostOp::Link {
            from: source_pid,
            to: target,
            deferred: true,
            ack: Some(ack),
        });
        assert_eq!(
            rx.blocking_recv().expect("link prepare acknowledgement"),
            Err(ProcessEffectError::NoProcess)
        );
    }

    #[test]
    fn deferred_link_rejects_a_pending_fatal_exit_at_prepare() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target_pid = kernel.resident_pid(&target).expect("live target");

        kernel.apply_host_op(HostOp::Exit {
            from: source_pid.clone(),
            to: target_pid.clone(),
            reason: OffHeapTerm::detach(&Term::atom(erly_symbols::Atom::known("boom"))),
            ack: None,
        });
        assert!(
            kernel.contains_resident(&target),
            "target record is still resident"
        );
        assert!(!kernel.resident_is_alive_observed(&target));

        let (ack, rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Link {
            from: source_pid,
            to: target_pid,
            deferred: true,
            ack: Some(ack),
        });
        assert_eq!(
            rx.blocking_recv().expect("link prepare acknowledgement"),
            Err(ProcessEffectError::NoProcess)
        );
    }

    #[test]
    fn fire_and_forget_exit_remains_available_during_source_termination() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target_pid = kernel.resident_pid(&target).expect("live target");
        kernel.exit_process(
            &source,
            ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("shutdown"))),
        );
        assert!(!kernel.resident_is_alive(&source));

        kernel.apply_host_op(HostOp::Exit {
            from: source_pid,
            to: target_pid,
            reason: OffHeapTerm::detach(&Term::atom(erly_symbols::Atom::known("cleanup"))),
            ack: None,
        });

        assert!(
            !kernel.resident_is_alive_observed(&target),
            "terminate callbacks retain their existing fire-and-forget exit capability"
        );
    }

    #[test]
    fn native_signal_limit_uses_typed_overflow_reason() {
        let mut kernel = claimed_kernel();
        kernel.set_max_signal_queue_len(1).unwrap();
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let queued_link_source = kernel.spawn_resident(SpawnOpts::default());
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([2, 0, 0])
            .expect("valid local monitor reference");
        kernel
            .with_resident_ops(|residents| residents.monitor(&observer, &target, monitor_ref))
            .expect("both processes are alive");
        let queued_link_source_pid = kernel
            .resident_pid(&queued_link_source)
            .expect("queued link source remains resident");
        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Link {
                    // Keep the backlog producer distinct from the monitor
                    // observer. Exit cleanup resolves this not-yet-established
                    // link with an earlier `noproc` signal to its source; the
                    // observer should receive only the overflow `DOWN` this
                    // test is asserting.
                    from: queued_link_source_pid,
                });
            })
            .expect("target remains alive");

        assert!(kernel.enforce_pending_limits());
        assert!(!kernel.resident_is_alive(&target));
        let (_, signal) = kernel
            .with_resident_mut(&observer, |observer| {
                observer.inbox.take_next_queued_signal()
            })
            .expect("observer remains alive")
            .expect("monitor receives DOWN");
        let Signal::Down { reason, .. } = signal else {
            panic!("expected monitor DOWN");
        };
        let ReprView::Tuple(parts) = reason.view() else {
            panic!("expected tuple overflow reason: {reason:?}");
        };
        assert_eq!(parts.len(), 2);
        assert!(matches!(
            parts[0].view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "signal_queue_overflow"
        ));
        assert!(matches!(parts[1].view(), ReprView::Int(1)));
    }

    #[test]
    fn unbounded_queue_policy_keeps_native_scan_fast_path_disarmed() {
        let mut kernel = claimed_kernel();
        assert!(kernel.state().pending_work_defaults().get().is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert!(!kernel.enforce_pending_limits());
    }

    #[test]
    fn invalid_legacy_queue_cap_is_typed_and_does_not_mutate_policy() {
        let kernel = claimed_kernel();
        let rejected = dreamvm_process::PendingWorkLimit::MAX + 1;
        let error = kernel.set_max_message_queue_len(rejected).unwrap_err();
        assert_eq!(error.value(), rejected);
        assert_eq!(kernel.max_message_queue_len(), 0);
        assert!(kernel.state().pending_work_defaults().get().is_empty());
    }

    #[test]
    fn per_process_limit_is_enforced_under_unbounded_vm_default() {
        let mut kernel = claimed_kernel();
        for _ in 0..100 {
            kernel.spawn_resident(SpawnOpts::default());
        }
        let pid = kernel
            .try_spawn_resident(SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .with_pending_messages(dreamvm_process::PendingWorkLimit::new(1).unwrap()),
                ..SpawnOpts::default()
            })
            .unwrap();
        assert_eq!(
            kernel.pending_work_limited_pids(),
            vec![pid.clone()],
            "unbounded VM defaults inspect only the explicitly limited process"
        );
        assert!(kernel.with_resident_ops(|residents| residents.send(&pid, Term::from(1i64))));
        assert!(kernel.enforce_pending_limits());
        assert!(!kernel.resident_is_alive(&pid));
    }

    #[test]
    fn native_signal_drain_completes_the_unlink_id_handshake() {
        let mut kernel = claimed_kernel();
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        assert!(kernel.with_resident_ops(|residents| residents.link(&observer, &target)));
        let unlink_id = kernel
            .with_resident(&observer, |observer| observer.next_unlink_id())
            .expect("observer is alive");
        kernel
            .with_resident_mut(&observer, |observer| {
                observer
                    .rare_mut()
                    .links_unlinking
                    .insert(target.clone(), unlink_id);
            })
            .expect("observer is alive");
        let observer_pid = kernel
            .resident_pid(&observer)
            .expect("observer remains resident");
        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Unlink {
                    from: observer_pid,
                    id: unlink_id,
                });
            })
            .expect("target is alive");

        assert!(kernel.drain_native_process_signals(&target));
        assert!(
            !kernel
                .with_resident(&target, |target| {
                    target
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&observer))
                })
                .expect("target is alive"),
            "the target removes its link before acknowledging the unlink"
        );
        assert!(kernel.drain_native_process_signals(&observer));
        kernel
            .with_resident(&observer, |observer| {
                assert!(
                    !observer
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&target))
                );
                assert!(
                    !observer
                        .rare_opt()
                        .is_some_and(|rare| rare.links_unlinking.contains_key(&target))
                );
            })
            .expect("observer is alive");
    }

    #[test]
    fn native_signal_drain_retains_and_removes_external_monitor_authority_in_order() {
        let mut kernel = claimed_kernel();
        let target = kernel.spawn_resident(SpawnOpts::default());
        let remote_node = erly_symbols::Atom::known("peer@host");
        let watcher = DreamPid::external(ErlPid::new(remote_node.clone(), 42, 0, 7));
        let monitor_ref = DreamRef::external(
            erly_symbols::Ref::new(remote_node, 7, &[91]).expect("valid remote monitor ref"),
        );
        assert!(
            watcher
                .local_parts(kernel.state().identity_domain())
                .is_none(),
            "the remote watcher must not acquire local VM authority"
        );
        assert!(
            monitor_ref
                .local_parts(kernel.state().identity_domain())
                .is_none(),
            "the remote monitor ref must not acquire local VM authority"
        );

        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Monitor {
                    ref_id: monitor_ref.clone(),
                    by: watcher.clone(),
                    registered_name: None,
                });
            })
            .expect("target is alive");
        assert!(kernel.drain_native_process_signals(&target));
        assert_eq!(
            kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .and_then(|rare| rare.monitors_in.get(&monitor_ref))
                        .cloned()
                })
                .flatten(),
            Some(watcher.clone()),
            "the hosted target retains the exact external watcher"
        );

        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Demonitor {
                    ref_id: monitor_ref.clone(),
                });
            })
            .expect("target remains alive");
        assert!(kernel.drain_native_process_signals(&target));
        assert!(
            !kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.monitors_in.contains_key(&monitor_ref))
                })
                .unwrap_or(false),
            "the later exact demonitor removes the external relationship"
        );
    }

    #[test]
    fn native_signal_drain_applies_external_link_unlink_and_ack_in_order() {
        let mut kernel = claimed_kernel();
        let target = kernel.spawn_resident(SpawnOpts::default());
        let remote = DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("peer@host"),
            43,
            0,
            8,
        ));
        assert!(
            remote
                .local_parts(kernel.state().identity_domain())
                .is_none(),
            "the remote linker must not acquire local VM authority"
        );

        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Link {
                    from: remote.clone(),
                });
            })
            .expect("target is alive");
        assert!(kernel.drain_native_process_signals(&target));
        assert!(
            kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&remote))
                })
                .unwrap_or(false),
            "the hosted target retains the exact external linker"
        );

        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Unlink {
                    from: remote.clone(),
                    id: 71,
                });
            })
            .expect("target remains alive");
        assert!(kernel.drain_native_process_signals(&target));
        assert!(
            !kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&remote))
                })
                .unwrap_or(false),
            "the later external unlink removes the relationship"
        );

        kernel
            .with_resident_mut(&target, |process| {
                let rare = process.rare_mut();
                rare.links.insert(remote.clone());
                rare.links_unlinking.insert(remote.clone(), 72);
                process.push_signal(Signal::UnlinkAck {
                    from: remote.clone(),
                    id: 72,
                });
            })
            .expect("target remains alive");
        assert!(kernel.drain_native_process_signals(&target));
        kernel
            .with_resident(&target, |process| {
                let rare = process
                    .rare_opt()
                    .expect("relationship state remains materialized");
                assert!(!rare.links.contains(&remote));
                assert!(!rare.links_unlinking.contains_key(&remote));
            })
            .expect("target remains alive");
    }

    #[test]
    fn local_name_on_node_call_resolves_in_the_native_process_kernel() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let resident = kernel
            .with_resident(&pid, |worker| worker.pid.clone())
            .expect("spawned worker must remain resident");
        let name = erly_symbols::Atom::known("worker");
        kernel
            .with_resident_ops(|residents| {
                residents.register_name(AtomIndex::pack(name.clone(), 17, 0), resident.clone())
            })
            .expect("register worker");
        let destination = Term::tuple2(Term::atom(name), Term::atom(kernel.local_node()));

        assert_eq!(kernel.resolve_fiber_dest(&destination), Some(resident));
    }

    #[test]
    fn remote_name_on_node_is_unroutable_in_the_native_process_kernel() {
        let kernel = claimed_kernel();
        let destination = Term::tuple2(
            Term::atom(erly_symbols::Atom::known("worker")),
            Term::atom(erly_symbols::Atom::known("peer@host")),
        );

        assert!(kernel.fiber_dest_is_remote(&destination));
        assert_eq!(kernel.resolve_fiber_dest(&destination), None);
    }

    #[test]
    fn native_process_kernel_rejects_remote_lifecycle_effects() {
        let mut kernel = claimed_kernel();
        let from = kernel.spawn_resident(SpawnOpts::default());
        let from_pid = kernel
            .with_resident(&from, |from| from.pid.clone())
            .expect("live source");
        let remote = DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("peer@host"),
            42,
            0,
            1,
        ));

        let (monitor_ack, monitor_rx) = ProcessEffectAck::channel();
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([1, 0, 0])
            .expect("valid monitor ref");
        kernel.apply_host_op(HostOp::Monitor {
            from: from_pid.clone(),
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: monitor_ref,
            deferred: false,
            ack: Some(monitor_ack),
        });
        assert_eq!(
            monitor_rx.blocking_recv().expect("monitor ack"),
            Err(ProcessEffectError::RemoteUnsupported)
        );

        let (link_ack, link_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Link {
            from: from_pid,
            to: remote,
            deferred: false,
            ack: Some(link_ack),
        });
        assert_eq!(
            link_rx.blocking_recv().expect("link ack"),
            Err(ProcessEffectError::RemoteUnsupported)
        );
    }

    #[test]
    fn ackless_remote_monitor_without_distribution_delivers_noconnection_down() {
        let mut kernel = claimed_kernel();
        let from = kernel.spawn_resident(SpawnOpts::default());
        let from_pid = kernel
            .with_resident(&from, |from| from.pid.clone())
            .expect("live source");
        let remote = DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("peer@host"),
            42,
            0,
            1,
        ));
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([2, 0, 0])
            .expect("valid monitor ref");

        kernel.apply_host_op(HostOp::Monitor {
            from: from_pid,
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: monitor_ref.clone(),
            deferred: false,
            ack: None,
        });

        let messages = kernel
            .with_resident(&from, |from| from.inbox.peek_all())
            .unwrap();
        assert_eq!(messages.len(), 1, "push-only monitor must resolve locally");
        let ReprView::Tuple(elements) = messages[0].view() else {
            panic!("DOWN must be a tuple, got {:?}", messages[0]);
        };
        assert_eq!(elements.len(), 5);
        assert!(
            matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN")
        );
        assert_eq!(elements[1], Term::reference(monitor_ref));
        assert!(
            matches!(elements[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == "process")
        );
        assert_eq!(elements[3], Term::pid(remote));
        assert!(
            matches!(elements[4].view(), ReprView::Atom(atom) if atom.atom().as_str() == "noconnection")
        );
    }

    #[test]
    fn native_liveness_query_preserves_local_and_nonlocal_terminals() {
        let mut kernel = claimed_kernel();
        let live = kernel.spawn_resident(SpawnOpts::default());
        let stale = kernel
            .state()
            .identity_domain()
            .mint_pid(live.id(), live.serial().wrapping_add(1))
            .expect("a stale serial remains a valid local pid identity");
        let remote = DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("peer@host"),
            42,
            0,
            1,
        ));
        let query_tx = kernel.substrate_query_sender();

        let (live_tx, live_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: live.clone(),
                reply: live_tx,
            })
            .expect("query lane remains open");
        let (stale_tx, stale_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: stale,
                reply: stale_tx,
            })
            .expect("query lane remains open");
        let (remote_tx, remote_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: remote,
                reply: remote_tx,
            })
            .expect("query lane remains open");
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        drop(dropped_rx);
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: live.clone(),
                reply: dropped_tx,
            })
            .expect("query lane remains open");

        assert!(kernel.drain_queries());
        assert!(live_rx.recv().expect("the live query replies"));
        assert!(!stale_rx.recv().expect("the stale query replies"));
        assert!(
            !remote_rx.recv().expect("the remote query replies"),
            "the native-only kernel cannot claim remote liveness"
        );

        kernel.exit_process(&live, ExitReason::Kill);
        let (dead_tx, dead_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: live,
                reply: dead_tx,
            })
            .expect("query lane remains open");
        assert!(kernel.drain_queries());
        assert!(!dead_rx.recv().expect("the dead query replies"));
    }

    #[test]
    fn query_authority_rejects_foreign_domain_pid_with_matching_wire_fields() {
        let mut kernel = claimed_kernel();
        let local_key = kernel.spawn_resident(SpawnOpts::default());
        let local_pid = kernel
            .with_resident(&local_key, |process| process.pid.clone())
            .expect("spawned process remains resident");
        let foreign_domain = dreamvm_term::VmIdentityDomain::new();
        let foreign_pid = foreign_domain
            .mint_pid(local_pid.id(), local_pid.serial())
            .expect("matching visible pid fields remain valid in a foreign domain");
        assert!(
            foreign_pid
                .local_parts(kernel.state().identity_domain())
                .is_none(),
            "matching wire fields do not confer this kernel's authority"
        );

        let query_tx = kernel.substrate_query_sender();
        let (canonical_tx, canonical_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::CanonicalLocalPid {
                pid: foreign_pid.clone(),
                reply: canonical_tx,
            })
            .expect("query lane remains open");
        let (alive_tx, alive_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: foreign_pid.clone(),
                reply: alive_tx,
            })
            .expect("query lane remains open");
        let (kill_tx, kill_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::KillProcess {
                pid: foreign_pid,
                reply: kill_tx,
            })
            .expect("query lane remains open");

        assert!(kernel.drain_queries());
        assert_eq!(
            canonical_rx.recv().expect("canonical query replies"),
            None,
            "a foreign-domain wrapper cannot be canonicalized as local"
        );
        assert!(
            !alive_rx.recv().expect("liveness query replies"),
            "a foreign-domain wrapper cannot observe the matching local process"
        );
        assert!(
            !kill_rx.recv().expect("kill query replies"),
            "a foreign-domain wrapper cannot kill the matching local process"
        );
        assert!(
            kernel.resident_is_alive(&local_key),
            "the local process survives the rejected foreign-domain query"
        );
    }

    #[test]
    fn native_process_summary_query_preserves_owned_fields_and_terminal_none() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let name = kernel.atom_table.intern("native_summary").unwrap();
        let module = kernel.atom_table.intern("summary_module").unwrap();
        let function = kernel.atom_table.intern("summary_function").unwrap();
        kernel
            .with_resident_ops(|residents| residents.register_name(name.clone(), pid.clone()))
            .expect("the summary fixture name is available");
        let heap_words = kernel
            .with_rescheduled_resident_mut(&pid, |process| {
                process.status = ProcessStatus::Waiting;
                process.reductions = 41;
                process.initial_call = Some((module.clone(), function.clone(), 2));
                process.flags.trap_exit = true;
                process.heap.young_len() + process.heap.old_len()
            })
            .expect("live summary target");
        let stale_pid = kernel
            .state()
            .identity_domain()
            .mint_pid(pid.id(), pid.serial().wrapping_add(1))
            .expect("a stale serial remains a valid local pid identity");

        let query_tx = kernel.substrate_query_sender();
        let (summary_tx, summary_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::ProcessSummary {
                pid: pid.clone(),
                reply: summary_tx.into(),
            })
            .expect("query lane remains open");
        let (stale_tx, stale_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::ProcessSummary {
                pid: stale_pid,
                reply: stale_tx.into(),
            })
            .expect("query lane remains open");
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        drop(dropped_rx);
        query_tx
            .send(SubstrateQuery::ProcessSummary {
                pid: pid.clone(),
                reply: dropped_tx.into(),
            })
            .expect("query lane remains open");

        assert!(kernel.drain_queries());
        let summary = summary_rx
            .recv()
            .expect("the live summary query replies")
            .expect("the exact resident remains live");
        assert_eq!(summary.pid, pid.to_erly());
        assert_eq!(summary.registered_name, Some(name.atom().clone()));
        assert_eq!(summary.status, "waiting");
        assert_eq!(summary.message_queue_len, 0);
        assert_eq!(summary.pending_message_count, 0);
        assert_eq!(summary.pending_signal_count, 0);
        assert_eq!(summary.pending_message_limit, None);
        assert_eq!(summary.pending_signal_limit, None);
        assert_eq!(summary.heap_words, heap_words);
        assert_eq!(summary.reductions, 41);
        assert_eq!(
            summary.initial_call,
            Some((module.atom().clone(), function.atom().clone(), 2))
        );
        assert!(summary.trap_exit);
        assert!(
            stale_rx
                .recv()
                .expect("the stale summary query replies")
                .is_none(),
            "a wire-shaped pid with the wrong serial cannot name the resident"
        );

        kernel.exit_process(&pid, ExitReason::Kill);
        let (absent_tx, absent_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::ProcessSummary {
                pid,
                reply: absent_tx.into(),
            })
            .expect("query lane remains open");
        assert!(kernel.drain_queries());
        assert!(
            absent_rx
                .recv()
                .expect("the absent summary query replies")
                .is_none(),
            "a retired exact pid has no summary"
        );
    }
}

#[cfg(not(feature = "beam"))]
/// The native-only scheduler is the process kernel itself.
pub type Scheduler = ProcessKernel;

#[cfg(not(feature = "beam"))]
/// Fiber integration for the native process kernel.
pub mod fiber {
    use dreamvm_fiber::FiberFuture;
    use dreamvm_process::SpawnOpts;
    use dreamvm_term::Pid;

    use super::ProcessKernel;

    /// Spawn a fiber directly into the shared process kernel.
    pub fn spawn_fiber(kernel: &mut ProcessKernel, fiber: FiberFuture) -> Pid {
        kernel.spawn_fiber(fiber, SpawnOpts::default())
    }

    /// Spawn a fiber with process-local spawn policy.
    pub fn spawn_fiber_with_opts(
        kernel: &mut ProcessKernel,
        fiber: FiberFuture,
        opts: SpawnOpts,
    ) -> Pid {
        kernel.spawn_fiber(fiber, opts)
    }
}
