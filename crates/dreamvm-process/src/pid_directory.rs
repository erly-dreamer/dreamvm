//! Joined fresh-PID allocation, admission, and publication authority.
//!
//! A [`PidDirectory`] is shared by every scheduler and host adapter in one VM.
//! It is the only production owner which may combine a process-bound PID with
//! a `+P` reservation and a stable publication generation. Identity-only PID
//! minting remains available through the contained generator for source-erased
//! host probes, but it cannot publish a process.

use std::sync::{Arc, OnceLock};

use dreamvm_resources::trace_lifecycle::{
    TraceLifecycleControl, TraceLifecyclePermit, TraceLifecycleRefusal,
};

use dreamvm_term::{Pid, VmIdentityDomain};

use crate::inbox_directory::InboxDirectory;
#[cfg(feature = "test-observability")]
use crate::live_set::LifecycleObservation;
use crate::live_set::{
    CapturedPidTarget, ClosingProcessPublication, DirectoryGeneration, GenerationCellClaim,
    PreparedInitialRoute, PreparedPendingSpawnActivation, PreparedProcessPublication,
    PreparedRouteMigrationActivation, PreparedRouteMigrationRestoration, PublicationPhase,
    ResolvedRoute, ResolvedRoutePhase, RouteEpoch, SharedLiveSet, StartedRouteMigration,
    new_shared,
};

/// The owning resident's unique authority over one published PID generation.
///
/// Cross-owner readers retain the directory cell for routing and staging, but
/// only this move-only value may authorize its lifecycle transition.
#[doc(hidden)]
pub struct ResidentGenerationClaim {
    cell: GenerationCellClaim,
}

impl ResidentGenerationClaim {
    #[doc(hidden)]
    #[must_use]
    pub fn generation(&self) -> DirectoryGeneration {
        self.cell.generation()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn route_epoch(&self) -> RouteEpoch {
        self.cell.epoch()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn home(&self) -> Option<usize> {
        self.cell.home()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn belongs_to_directory(&self, directory: &Arc<PidDirectory>) -> bool {
        self.cell.belongs_to(&directory.live_set)
    }

    /// Check the private seat against the cell's immutable local identity.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_resident(&self, directory: &Arc<PidDirectory>, pid: &Pid) -> bool {
        self.cell.matches_pid(&directory.live_set, pid)
    }

    /// Read the retained ingress without re-proving an owner-held route.
    #[doc(hidden)]
    #[must_use]
    pub fn has_staged_arrival(&self) -> bool {
        self.cell.has_staged_arrival()
    }

    /// Open the selected ingress through the owner-held cell before transfer.
    #[doc(hidden)]
    pub fn open_arrival_ingress(&self) -> Result<Arc<crate::ArrivalIngress>, PidMigrationError> {
        self.cell.open_arrival_ingress()
    }

    /// Exhaust this paused fixture's exact cell and held claim together.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn exhaust_route_epoch_for_test(&mut self) {
        self.cell.exhaust_route_epoch_for_test();
    }
}
use crate::pid_gen::{PidAllocationError, PidGenerator};
use crate::process_limit::{ProcessAdmission, ProcessAdmissionReservation};

/// One VM's joined process-birth authority.
#[doc(hidden)]
pub struct PidDirectory {
    seq_trace_generation: crate::SeqTraceResetGeneration,
    identity_domain: VmIdentityDomain,
    pid_gen: Arc<PidGenerator>,
    admission: Arc<ProcessAdmission>,
    live_set: SharedLiveSet,
    trace_lifecycle: OnceLock<Arc<TraceLifecycleControl>>,
    #[cfg(feature = "test-observability")]
    migration_counters: PidMigrationCounters,
}

/// Infallible final directory half of one scheduler-set route adoption.
#[doc(hidden)]
#[must_use = "an initial route remains absent until its resident adopts it"]
pub struct PreparedRuntimeInitialRoute<'a> {
    prepared: PreparedInitialRoute<'a>,
    claim: &'a mut ResidentGenerationClaim,
    home: usize,
}

impl PreparedRuntimeInitialRoute<'_> {
    /// Publish the directory route after the resident slot adopted its epoch.
    #[doc(hidden)]
    pub fn publish(self) {
        self.prepared.publish();
        self.claim.cell.install_initial_route(self.home);
    }
}

impl PidDirectory {
    pub(crate) fn new(
        identity_domain: VmIdentityDomain,
        pid_gen: Arc<PidGenerator>,
        process_limit: u32,
    ) -> Arc<Self> {
        Arc::new(Self {
            seq_trace_generation: crate::SeqTraceResetGeneration::new(),
            live_set: new_shared(identity_domain.clone()),
            trace_lifecycle: OnceLock::new(),
            identity_domain,
            pid_gen,
            admission: Arc::new(ProcessAdmission::new(process_limit)),
            #[cfg(feature = "test-observability")]
            migration_counters: PidMigrationCounters::default(),
        })
    }

    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            seq_trace_generation,
            identity_domain,
            pid_gen,
            admission,
            live_set,
            trace_lifecycle,
            #[cfg(feature = "test-observability")]
            migration_counters,
        } = self;
        let _: &crate::SeqTraceResetGeneration = seq_trace_generation;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Arc<PidGenerator> = pid_gen;
        let _: &Arc<ProcessAdmission> = admission;
        let _: &SharedLiveSet = live_set;
        let _: &OnceLock<Arc<TraceLifecycleControl>> = trace_lifecycle;
        #[cfg(feature = "test-observability")]
        let _: &PidMigrationCounters = migration_counters;
        let _: fn(&PidGenerator) = PidGenerator::assert_gc_field_contract;
        let _: fn(&ProcessAdmission) = ProcessAdmission::assert_gc_field_contract;
        // Retain compile-time coverage of the migration capability surface
        // without publishing a facade outside this crate.
        let _ = PidMigration::pid;
        let _ = PidMigration::generation;
        let _ = PidMigration::epoch;
        let _ = PidMigration::source;
        let _ = PidMigration::destination;
        let _ = PidMigration::prepare_activation;
        let _ = PidMigration::prepare_source_restoration;
        let _ = PreparedPidMigrationActivation::publish;
        let _ = PreparedPidMigrationRestoration::publish;
    }

    pub(crate) fn seq_trace_generation(&self) -> crate::SeqTraceResetGeneration {
        self.seq_trace_generation.clone()
    }

    /// Observe the VM-wide process-seat release epoch.
    ///
    /// A caller snapshots this before a failed `+P` admission and retries only
    /// after the value changes. The value names no reservation or resident.
    #[doc(hidden)]
    #[must_use]
    pub fn process_capacity_epoch(&self) -> u64 {
        self.admission.capacity_epoch()
    }

    /// Reserve one private process identity and one VM process slot.
    ///
    /// The returned token is not discoverable through liveness or routing.
    /// Dropping it restores exactly one `+P` slot and burns the PID identity.
    ///
    /// # Errors
    ///
    /// Returns [`PidReserveError::ProcessLimit`] when `+P` is full,
    /// [`PidReserveError::IdentityExhausted`] after the final PID, or
    /// [`PidReserveError::Publication`] when the private cell cannot be reserved.
    pub fn reserve_fresh(self: &Arc<Self>) -> Result<FreshPidReservation, PidReserveError> {
        let mut lifecycle = self.try_admit_lifecycle()?;
        self.reserve_fresh_inner(&mut lifecycle)
    }

    /// Bind the same Environment coordinator before runtime publication begins.
    /// A standalone process model without a VM Environment has no bulk control.
    ///
    /// # Panics
    /// Panics if VM assembly tries to install a different lifecycle authority.
    #[doc(hidden)]
    pub fn bind_trace_lifecycle(&self, control: &Arc<TraceLifecycleControl>) {
        if let Some(current) = self.trace_lifecycle.get() {
            assert!(
                Arc::ptr_eq(current, control),
                "one VM has one lifecycle control"
            );
        } else if let Err(control) = self.trace_lifecycle.set(Arc::clone(control)) {
            assert!(
                Arc::ptr_eq(
                    self.trace_lifecycle
                        .get()
                        .expect("concurrent binding installed"),
                    &control
                ),
                "one VM has one lifecycle control"
            );
        }
    }

    /// Admit before the selected lifecycle producer withdraws any source.
    /// An unbound standalone process directory has no VM control consumer.
    ///
    /// # Errors
    /// Returns typed Busy/Terminal/Exhausted refusal without changing a source.
    #[doc(hidden)]
    pub fn try_admit_lifecycle(&self) -> Result<Option<TraceLifecyclePermit>, PidReserveError> {
        self.trace_lifecycle
            .get()
            .map(|control| control.try_admit())
            .transpose()
            .map_err(PidReserveError::Lifecycle)
    }

    /// Continue the exact birth admitted before freezing its inherited sources.
    /// A private target does not reacquire admission during Gathering.
    ///
    /// # Errors
    /// Returns the original permit with the exact PID admission failure.
    #[doc(hidden)]
    pub fn reserve_fresh_with_lifecycle(
        self: &Arc<Self>,
        permit: TraceLifecyclePermit,
    ) -> Result<FreshPidReservation, PidLifecycleReserveFailure> {
        let mut lifecycle = Some(permit);
        if !self.trace_lifecycle.get().is_some_and(|control| {
            lifecycle
                .as_ref()
                .expect("original permit")
                .belongs_to(control)
        }) {
            return Err(PidLifecycleReserveFailure {
                error: PidReserveError::LifecycleAuthority,
                permit: lifecycle.take().expect("unchanged original permit"),
            });
        }
        match self.reserve_fresh_inner(&mut lifecycle) {
            Ok(reservation) => Ok(reservation),
            Err(error) => Err(PidLifecycleReserveFailure {
                error,
                permit: lifecycle
                    .take()
                    .expect("failed reserve retains its original permit"),
            }),
        }
    }

    fn reserve_fresh_inner(
        self: &Arc<Self>,
        lifecycle: &mut Option<TraceLifecyclePermit>,
    ) -> Result<FreshPidReservation, PidReserveError> {
        let admission = self
            .admission
            .try_reserve()
            .ok_or(PidReserveError::ProcessLimit)?;
        let number = self
            .pid_gen
            .try_next()
            .map_err(|PidAllocationError| PidReserveError::IdentityExhausted)?;
        let pid = self
            .identity_domain
            .mint_pid(number.id, number.serial)
            .map_err(|_| PidReserveError::IdentityExhausted)?;
        let publication = self
            .live_set
            .reserve_publication(&pid)
            .map_err(|_| PidReserveError::Publication)?;
        Ok(FreshPidReservation {
            owner: Arc::clone(self),
            pid,
            admission: Some(admission),
            publication: Some(publication),
            lifecycle: lifecycle.take(),
            #[cfg(any(test, feature = "test-observability"))]
            generation_claim: None,
        })
    }

    /// Join an already privately minted local PID to process admission.
    ///
    /// This is the bounded bridge for adapters whose generic substrate surface
    /// minted the identity before the scheduler could construct its resident.
    /// It still returns the same move-only publication capability and never
    /// stores a PID-keyed side reservation.
    ///
    /// # Errors
    ///
    /// Returns [`PidReserveError::ForeignPid`] for another VM,
    /// [`PidReserveError::ProcessLimit`] when `+P` is full, or
    /// [`PidReserveError::Publication`] when the private cell cannot be reserved.
    pub fn reserve_existing(
        self: &Arc<Self>,
        pid: Pid,
    ) -> Result<FreshPidReservation, PidReserveError> {
        pid.local_parts(&self.identity_domain)
            .ok_or(PidReserveError::ForeignPid)?;
        let lifecycle = self.try_admit_lifecycle()?;
        let admission = self
            .admission
            .try_reserve()
            .ok_or(PidReserveError::ProcessLimit)?;
        let publication = self
            .live_set
            .reserve_publication(&pid)
            .map_err(|_| PidReserveError::Publication)?;
        Ok(FreshPidReservation {
            owner: Arc::clone(self),
            pid,
            admission: Some(admission),
            publication: Some(publication),
            lifecycle,
            #[cfg(any(test, feature = "test-observability"))]
            generation_claim: None,
        })
    }

    pub(crate) fn live_set(&self) -> SharedLiveSet {
        Arc::clone(&self.live_set)
    }

    pub(crate) fn live_set_len(&self) -> usize {
        self.live_set.len()
    }

    /// Enable cross-scheduler routes and return their read-only facade.
    ///
    /// Route storage belongs to this joined authority. The facade cannot seed
    /// or update entries independently.
    #[doc(hidden)]
    pub fn enable_inbox_routes(self: &Arc<Self>) -> Arc<InboxDirectory> {
        self.live_set.enable_routes();
        Arc::new(InboxDirectory::new(Arc::clone(&self.live_set)))
    }

    /// Commit an already-reserved Port link while this exact caller remains live.
    ///
    /// The callback may only install the prepared endpoint. It must not allocate,
    /// publish traces, destroy user sources, or reenter the PID directory.
    /// A refused callback is not invoked; its sources remain with its caller.
    #[doc(hidden)]
    pub fn with_port_link_publication<R>(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        commit: impl FnOnce() -> R,
    ) -> Option<R> {
        self.live_set
            .with_port_link_publication(pid, generation, commit)
    }

    /// Return the exact generation of an already-published local PID.
    #[doc(hidden)]
    pub fn directory_generation(&self, pid: &Pid) -> Option<DirectoryGeneration> {
        self.live_set.generation(pid)
    }

    /// Whether one published resident still owns its original cleanup.
    ///
    /// Unlike semantic liveness, this includes `Closing` until physical
    /// retirement publishes `Dead`. Private reservations, missing PIDs and
    /// foreign VM identities return false. The observation locks only the
    /// PID's shard and its cell and allocates nothing. An invalid cell keeps
    /// the waiter pending rather than claiming cleanup has completed.
    #[doc(hidden)]
    #[must_use]
    pub fn is_published_non_dead(&self, pid: &Pid) -> bool {
        self.live_set.is_published_non_dead(pid)
    }

    /// Capture every published PID generation with its exact route cell.
    ///
    /// Literal retirement uses this snapshot to distinguish an original
    /// target that is `Closing` from a generation whose heap has reached
    /// `Dead`. Private reservations and already-dead tombstones are excluded.
    #[doc(hidden)]
    pub fn try_snapshot_published_targets(
        &self,
    ) -> Result<Vec<CapturedPidTarget>, std::collections::TryReserveError> {
        self.live_set.try_snapshot_published_targets()
    }

    /// Read the original directory while borrowing its exact live runtime owner.
    /// Identity terminalization is excluded, but PID liveness is read freshly.
    #[doc(hidden)]
    #[must_use]
    pub fn directory_generation_in_runtime(
        &self,
        pid: &Pid,
        owner: &dreamvm_term::VmIdentityRuntimeOwner,
    ) -> Option<DirectoryGeneration> {
        self.live_set.generation_in_runtime(pid, owner)
    }

    /// Prevalidate one exact already-live row for joined scheduler adoption.
    #[doc(hidden)]
    pub fn prepare_initial_route<'a>(
        &'a self,
        claim: &'a mut ResidentGenerationClaim,
        home: usize,
    ) -> Result<PreparedRuntimeInitialRoute<'a>, PidRouteUpdateError> {
        self.live_set
            .prepare_initial_route(&claim.cell, home)
            .map(|prepared| PreparedRuntimeInitialRoute {
                prepared,
                claim,
                home,
            })
    }

    /// Capture the original live target's mailbox mode for a selected copy.
    /// A missing target returns None; corrupt or foreign identities remain typed.
    ///
    /// # Errors
    /// Returns the original PID-domain or directory-state refusal.
    #[doc(hidden)]
    pub fn prepare_send_copy_acceptance(
        &self,
        pid: &Pid,
    ) -> Result<Option<crate::live_set::PreparedResidentSendCopyAcceptance>, PidMigrationError>
    {
        self.live_set.prepare_send_copy_acceptance(pid)
    }

    /// Resolve the complete route state of one exact live PID.
    ///
    /// One coherent arrival-cell read selects the exact PID, directory
    /// generation, route epoch, exhaustive visible phase, and stable producer.
    /// The immutable result is optimistic input only. It pins the stable cell
    /// and therefore its existing delivery handle through terminal cleanup, but
    /// grants no process admission, resident access, or movement authority. Its
    /// visible key and state can become stale immediately after this method
    /// returns.
    #[doc(hidden)]
    ///
    /// # Errors
    /// Returns the original PID-domain, lifecycle or directory-state refusal.
    pub fn resolve_route(&self, pid: &Pid) -> Result<ResolvedPidRoute, PidMigrationError> {
        let result = self
            .live_set
            .resolve_route(pid)
            .map(|route| ResolvedPidRoute::from_route(pid.clone(), route));
        #[cfg(feature = "test-observability")]
        if matches!(result, Err(PidMigrationError::CorruptState)) {
            self.migration_counters.mark_inconclusive();
        }
        result
    }

    /// Observe the current home scheduler index of `pid` without acquiring a
    /// cell lookup pin or mutating route-observation counters.
    ///
    /// Returns `Ok(Some(home))` for active or pending-spawn residents, and
    /// `Ok(None)` when the resident is currently moving so wakeup callers can
    /// fall back to conservative broadcast.
    ///
    /// # Errors
    /// Returns the original PID-domain, liveness, or directory-state refusal.
    #[doc(hidden)]
    pub fn peek_route_home(&self, pid: &Pid) -> Result<Option<usize>, PidMigrationError> {
        self.live_set.peek_route_home(pid)
    }

    /// Resolve the original route under the exact borrowed runtime lifetime.
    /// The result remains observational and grants no arrival admission.
    /// # Errors
    /// Returns the same fresh directory, phase and generation refusals as ordinary resolution.
    #[doc(hidden)]
    pub fn resolve_route_in_runtime(
        &self,
        pid: &Pid,
        owner: &dreamvm_term::VmIdentityRuntimeOwner,
    ) -> Result<ResolvedPidRoute, PidMigrationError> {
        let result = self
            .live_set
            .resolve_route_in_runtime(pid, owner)
            .map(|route| ResolvedPidRoute::from_route(pid.clone(), route));
        #[cfg(feature = "test-observability")]
        if matches!(result, Err(PidMigrationError::CorruptState)) {
            self.migration_counters.mark_inconclusive();
        }
        result
    }

    /// Re-resolve one observed route and classify its relation to the current one.
    ///
    /// The comparison performs one fresh coherent arrival-cell read. Its result
    /// remains observational: the fresh resolution pins its exact stable cell,
    /// but even [`crate::PidRouteRelation::Current`] grants no admission,
    /// resident, wake, or movement authority. A superseded observation must be
    /// rejected before a consumer retries with the returned current resolution.
    #[doc(hidden)]
    #[must_use]
    pub fn re_resolve_route(&self, observed: &ResolvedPidRoute) -> crate::PidRouteRelation {
        crate::pid_route::classify_re_resolution(observed, self.resolve_route(observed.key().pid()))
    }

    /// Begin one exact visible-phase route transition to `Moving(e + 1)`
    /// without an ingress consumer fence. Test-only twin of
    /// [`Self::begin_owner_migration`], which production owner handoff uses.
    ///
    /// Every field of the complete observational resolution is revalidated
    /// under the PID shard. Abandonment restores the exact source phase.
    /// Stale, invalid, or unsupported input leaves the cell, route, producer,
    /// and admission reservation unchanged. Route-epoch exhaustion instead
    /// enters fail-closed `Closing` and retains admission until resident
    /// cleanup.
    ///
    /// # Errors
    ///
    /// Returns [`PidMigrationError`] for foreign or stale identity, generation,
    /// epoch, source, producer, lifecycle, destination, topology, or exhausted
    /// epoch input.
    #[cfg(test)]
    pub(crate) fn begin_migration(
        self: &Arc<Self>,
        resolved: ResolvedPidRoute,
        destination: usize,
    ) -> Result<PidMigration, PidMigrationError> {
        self.begin_migration_inner(resolved, destination, None)
            .map_err(|(error, _)| error)
    }

    /// Begin an owner handoff using the canonical ingress consumer fence.
    ///
    /// The integrator retains the complete withdrawn resident and claim,
    /// seats it before route activation, and finishes arrival restamping before
    /// allowing destination execution. Refusal returns the original fence.
    ///
    /// # Errors
    /// Returns exact route refusal together with the unchanged consumer fence.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the source consumer fence"
    )]
    pub fn begin_owner_migration(
        self: &Arc<Self>,
        claim: &mut ResidentGenerationClaim,
        pid: &Pid,
        destination: usize,
        fence: crate::inbox::ArrivalOwnerTransferFence,
    ) -> Result<PidMigration, (PidMigrationError, crate::inbox::ArrivalOwnerTransferFence)> {
        #[cfg(feature = "test-observability")]
        self.migration_counters.record_attempt();
        let result = if !claim.matches_resident(self, pid) {
            Err(PidMigrationError::StaleGeneration)
        } else {
            self.live_set
                .begin_route_migration_claim(pid, &mut claim.cell, destination, &fence)
        };
        #[cfg(feature = "test-observability")]
        match &result {
            Ok(_) => self.migration_counters.record_begin(),
            Err(error) => {
                self.migration_counters.record_decline();
                if matches!(error, PidMigrationError::CorruptState) {
                    self.migration_counters.mark_inconclusive();
                }
            }
        }
        match result {
            Ok(migration) => Ok(PidMigration {
                owner: Arc::clone(self),
                pid: pid.clone(),
                migration,
                active: true,
                fence: Some(fence),
            }),
            Err(error) => Err((error, fence)),
        }
    }

    #[cfg(test)]
    fn begin_migration_inner(
        self: &Arc<Self>,
        resolved: ResolvedPidRoute,
        destination: usize,
        mut fence: Option<crate::inbox::ArrivalOwnerTransferFence>,
    ) -> Result<
        PidMigration,
        (
            PidMigrationError,
            Option<crate::inbox::ArrivalOwnerTransferFence>,
        ),
    > {
        #[cfg(feature = "test-observability")]
        self.migration_counters.record_attempt();

        let result = match resolved.into_route() {
            Err(error) => Err(error),
            Ok((pid, _resolved)) if pid.local_parts(&self.identity_domain).is_none() => {
                Err(PidMigrationError::ForeignPid)
            }
            Ok((pid, resolved)) => self
                .live_set
                .begin_route_migration(&pid, &resolved, destination, fence.as_ref())
                .map(|migration| PidMigration {
                    owner: Arc::clone(self),
                    pid,
                    migration,
                    active: true,
                    fence: fence.take(),
                }),
        };

        #[cfg(feature = "test-observability")]
        match &result {
            Ok(_) => self.migration_counters.record_begin(),
            Err(error) => {
                self.migration_counters.record_decline();
                if matches!(error, PidMigrationError::CorruptState) {
                    self.migration_counters.mark_inconclusive();
                }
            }
        }
        result.map_err(|error| (error, fence))
    }

    /// Snapshot VM-shared movement counters after movement workers stop.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn migration_observation(&self) -> PidMigrationObservation {
        self.migration_counters.snapshot()
    }

    /// Return the identity-only allocator for source-erased compatibility seams.
    #[doc(hidden)]
    pub fn identity_allocator(&self) -> Arc<PidGenerator> {
        Arc::clone(&self.pid_gen)
    }

    /// Whether this directory belongs to the supplied VM identity domain.
    #[doc(hidden)]
    pub fn belongs_to_vm(&self, domain: &VmIdentityDomain) -> bool {
        self.identity_domain.same_vm(domain)
    }

    pub(crate) fn set_limit(&self, limit: u32) -> bool {
        self.admission.set_limit(limit)
    }

    pub(crate) fn limit(&self) -> u32 {
        self.admission.limit()
    }

    /// Snapshot lifecycle counters and physical directory state after workers stop.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn lifecycle_observation(&self) -> PidLifecycleObservation {
        PidLifecycleObservation::from_inner(
            self.live_set.lifecycle_observation(),
            self.admission.count(),
        )
    }

    /// Publish one unrouted active row for a cross-crate lifecycle fixture.
    ///
    /// This observer-only constructor lets host effect tests address a live
    /// PID without manufacturing a resident in a [`ProcessTable`](crate::ProcessTable).
    /// Ordinary builds expose no such direct publication surface.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn publish_observation_fixture(
        self: &Arc<Self>,
    ) -> Result<(Pid, DirectoryGeneration), PidReserveError> {
        let mut reservation = self.reserve_fresh()?;
        let pid = reservation.pid().clone();
        let generation = reservation.prepare_publication(None, PublicationPhase::Active)?;
        assert!(reservation.try_publish());
        Ok((pid, generation))
    }

    #[cfg(test)]
    pub(crate) fn begin_close(self: &Arc<Self>, pid: &Pid) -> Option<ClosingPid> {
        self.live_set
            .begin_close(pid, None, true)
            .map(|inner| ClosingPid {
                owner: Arc::clone(self),
                inner: Some(inner),
                lifecycle: None,
            })
    }

    /// Claim terminal publication for one exact scheduler resident generation.
    #[doc(hidden)]
    pub fn claim_resident_close(
        self: &Arc<Self>,
        claim: ResidentGenerationClaim,
        pid: &Pid,
    ) -> Result<ResidentCloseClaim, (PidReserveError, ResidentGenerationClaim)> {
        let mut lifecycle = match self.try_admit_lifecycle() {
            Ok(lifecycle) => lifecycle,
            Err(error) => return Err((error, claim)),
        };
        Ok(self.claim_resident_close_with_lifecycle(claim, pid, &mut lifecycle))
    }

    /// Complete an already admitted close without a second lifecycle admission.
    /// A missing/stale PID leaves the original permit in its retry carrier.
    #[doc(hidden)]
    pub fn claim_resident_close_with_lifecycle(
        self: &Arc<Self>,
        claim: ResidentGenerationClaim,
        pid: &Pid,
        lifecycle: &mut Option<TraceLifecyclePermit>,
    ) -> ResidentCloseClaim {
        match (self.trace_lifecycle.get(), lifecycle.as_ref()) {
            (Some(control), Some(permit)) => {
                assert!(permit.belongs_to(control), "exact original close admission")
            }
            (None, None) => {}
            _ => panic!("a VM close retains the exact original lifecycle admission"),
        }
        let mut inner = self.begin_close_claim(&claim, pid, true);
        inner.lifecycle = lifecycle.take();
        ResidentCloseClaim { inner }
    }

    /// Claim terminal publication for one exact resident during VM halt.
    ///
    /// This differs from an ordinary close only in suppressing resource
    /// notification from the directory transition. The scheduler still owns
    /// payload destruction and publishes `Dead` through the returned token.
    #[doc(hidden)]
    pub fn claim_resident_close_for_vm_halt(
        self: &Arc<Self>,
        claim: ResidentGenerationClaim,
        pid: &Pid,
    ) -> ResidentCloseClaim {
        ResidentCloseClaim {
            inner: self.begin_close_claim(&claim, pid, false),
        }
    }

    fn begin_close_claim(
        self: &Arc<Self>,
        claim: &ResidentGenerationClaim,
        pid: &Pid,
        notify_resources: bool,
    ) -> ClosingPid {
        assert!(claim.matches_resident(self, pid));
        self.live_set
            .begin_close_claim(pid, &claim.cell, notify_resources)
            .map(|inner| ClosingPid {
                owner: Arc::clone(self),
                inner: Some(inner),
                lifecycle: None,
            })
            .expect("a seated generation retains exact close authority")
    }

    #[cfg(test)]
    pub(crate) fn remove(self: &Arc<Self>, pid: &Pid) -> bool {
        self.begin_close(pid).is_some_and(ClosingPid::finish)
    }

    /// Validate and pin one exact `PendingSpawn` generation for activation.
    ///
    /// The returned move-only token retains the directory shard while the
    /// scheduler privately seats execution state. Its publication flips only
    /// the validated cell to `Active`; a stale or already-active generation
    /// cannot be accepted idempotently.
    #[doc(hidden)]
    pub fn prepare_pending_spawn_activation(
        &self,
        claim: &mut ResidentGenerationClaim,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> Result<PendingSpawnActivation<'_>, PidActivationError> {
        self.live_set
            .prepare_pending_spawn_activation(&claim.cell, pid, generation)
            .map(|inner| PendingSpawnActivation {
                inner,
                pid: pid.clone(),
            })
    }
}

/// Move-only completion authority for one exact `Closing` generation.
///
/// `finish` publishes `Dead` after the caller removes the resident, releases
/// the VM's `+P` slot exactly once, and only then drops the final cleanup pin.
/// Older route observations can retain the weak directory tombstone, but they
/// no longer consume process admission.
pub(crate) struct ClosingPid {
    owner: Arc<PidDirectory>,
    inner: Option<ClosingProcessPublication>,
    lifecycle: Option<TraceLifecyclePermit>,
}

/// Move-only exact PID-directory close authority for a scheduler resident.
#[doc(hidden)]
pub struct ResidentCloseClaim {
    inner: ClosingPid,
}

impl ResidentCloseClaim {
    /// Validate the directory object, PID coordinate, and generation retained
    /// by this exact terminal authority.
    #[doc(hidden)]
    pub fn matches(
        &self,
        directory: &Arc<PidDirectory>,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> bool {
        Arc::ptr_eq(&self.inner.owner, directory)
            && self
                .inner
                .inner
                .as_ref()
                .is_some_and(|claim| claim.matches(pid, generation))
    }

    /// Publish `Dead` and release the exact process-admission claim.
    #[doc(hidden)]
    pub fn finish(self) -> bool {
        self.inner.finish()
    }
}

impl ClosingPid {
    pub(crate) fn finish(mut self) -> bool {
        let published = self
            .inner
            .as_mut()
            .expect("an unfinished close retains its exact cell")
            .publish_dead();
        if !published {
            return false;
        }
        self.owner.admission.release();
        drop(self.inner.take());
        drop(self.lifecycle.take());
        true
    }
}

/// Exact identity of one observed PID route.
///
/// This immutable key names no authority and may become stale immediately
/// after resolution.
#[doc(hidden)]
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ExactRouteKey {
    pid: Pid,
    directory_generation: DirectoryGeneration,
    route_epoch: RouteEpoch,
}

impl ExactRouteKey {
    /// PID whose route was resolved.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// Exact publication generation resolved.
    #[must_use]
    pub const fn directory_generation(&self) -> DirectoryGeneration {
        self.directory_generation
    }

    /// Nonwrapping route epoch resolved.
    #[must_use]
    pub const fn route_epoch(&self) -> RouteEpoch {
        self.route_epoch
    }
}

/// Visible phase which a moving route must restore or publish at destination.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolvedPidRouteSourcePhase {
    /// The process is published but not yet activated for execution.
    PendingSpawn,
    /// The process is active.
    Active,
}

impl From<PublicationPhase> for ResolvedPidRouteSourcePhase {
    fn from(value: PublicationPhase) -> Self {
        match value {
            PublicationPhase::PendingSpawn => Self::PendingSpawn,
            PublicationPhase::Active => Self::Active,
        }
    }
}

impl From<ResolvedPidRouteSourcePhase> for PublicationPhase {
    fn from(value: ResolvedPidRouteSourcePhase) -> Self {
        match value {
            ResolvedPidRouteSourcePhase::PendingSpawn => Self::PendingSpawn,
            ResolvedPidRouteSourcePhase::Active => Self::Active,
        }
    }
}

/// Exhaustive visible phase of one resolved route.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolvedPidRouteState {
    /// The exact generation is published but has not entered execution.
    PendingSpawn { home: usize },
    /// The exact generation is active at one scheduler home.
    Active { home: usize },
    /// The exact generation is between one source and destination home.
    Moving {
        source: usize,
        destination: usize,
        source_phase: ResolvedPidRouteSourcePhase,
    },
}

/// One coherent, optimistic observation of a complete PID route.
///
/// The value pins the generation's stable arrival cell selected by the same
/// coherent read as its exact key and phase. The cell retains the producer
/// through `Closing` and `Dead`, but the observation grants no admission,
/// resident, or movement authority. Every consuming operation revalidates the
/// visible fields and exact cell under the PID shard.
#[doc(hidden)]
#[derive(Clone)]
pub struct ResolvedPidRoute {
    key: ExactRouteKey,
    state: ResolvedPidRouteState,
    route: ResolvedRoute,
}

impl ResolvedPidRoute {
    /// Read the selected target's effective mailbox mode under ingress admission.
    #[doc(hidden)]
    #[must_use]
    pub fn effective_mailbox_off_heap(&self) -> bool {
        self.route.effective_mailbox_off_heap()
    }
    fn from_route(pid: Pid, route: ResolvedRoute) -> Self {
        let state = match route.phase {
            ResolvedRoutePhase::PendingSpawn { home } => ResolvedPidRouteState::PendingSpawn {
                home: usize::from(home),
            },
            ResolvedRoutePhase::Active { home } => ResolvedPidRouteState::Active {
                home: usize::from(home),
            },
            #[cfg(test)]
            ResolvedRoutePhase::Moving {
                source,
                destination,
                source_phase,
            } => ResolvedPidRouteState::Moving {
                source: usize::from(source),
                destination: usize::from(destination),
                source_phase: source_phase.into(),
            },
        };
        Self {
            key: ExactRouteKey {
                pid,
                directory_generation: route.generation,
                route_epoch: route.epoch,
            },
            state,
            route,
        }
    }

    #[cfg(test)]
    fn into_route(self) -> Result<(Pid, ResolvedRoute), PidMigrationError> {
        let phase = match self.state {
            ResolvedPidRouteState::PendingSpawn { home } => ResolvedRoutePhase::PendingSpawn {
                home: u16::try_from(home).map_err(|_| PidMigrationError::HomeOutOfRange)?,
            },
            ResolvedPidRouteState::Active { home } => ResolvedRoutePhase::Active {
                home: u16::try_from(home).map_err(|_| PidMigrationError::HomeOutOfRange)?,
            },
            ResolvedPidRouteState::Moving {
                source,
                destination,
                source_phase,
            } => ResolvedRoutePhase::Moving {
                source: u16::try_from(source).map_err(|_| PidMigrationError::HomeOutOfRange)?,
                destination: u16::try_from(destination)
                    .map_err(|_| PidMigrationError::HomeOutOfRange)?,
                source_phase: source_phase.into(),
            },
        };
        let mut route = self.route;
        route.generation = self.key.directory_generation;
        route.epoch = self.key.route_epoch;
        route.phase = phase;
        Ok((self.key.pid, route))
    }

    /// Exact route identity selected by the arrival cell.
    #[must_use]
    pub const fn key(&self) -> &ExactRouteKey {
        &self.key
    }

    /// Whether this route observation matches one captured release target.
    ///
    /// The arrival-cell owner performs the exact private-cell comparison so
    /// directory callers never inspect or expose its backing pointer.
    pub(crate) fn matches_captured_target(&self, target: &CapturedPidTarget) -> bool {
        self.key.pid == *target.pid()
            && self.key.directory_generation == target.generation()
            && self.route.matches_captured_target(target)
    }

    /// Exhaustive visible phase selected by the arrival cell.
    #[must_use]
    pub const fn state(&self) -> ResolvedPidRouteState {
        self.state
    }

    /// Observe the exact current route's existing arrival prefix without
    /// installing ingress or taking its move-only owner claim.
    ///
    /// # Errors
    ///
    /// Rejects a stale generation, epoch, or publication phase.
    #[doc(hidden)]
    pub fn has_staged_arrival(&self) -> Result<bool, PidMigrationError> {
        self.route.has_staged_arrival()
    }

    /// Re-prove this observation against its own arrival cell, without a
    /// directory lookup.
    ///
    /// # Errors
    ///
    /// Rejects a stale generation, epoch, or publication phase, invalid packed
    /// state, or a cell that is no longer live.
    #[doc(hidden)]
    pub fn revalidate_current(&self) -> Result<(), PidMigrationError> {
        self.route.revalidate_current()
    }

    /// Lazily install or retrieve the selected ingress for this still-current route.
    ///
    /// # Errors
    ///
    /// Rejects a stale generation or epoch, invalid packed state, missing route,
    /// or a route whose current phase no longer admits this arrival owner.
    pub fn open_arrival_ingress(&self) -> Result<Arc<crate::ArrivalIngress>, PidMigrationError> {
        self.route.open_arrival_ingress()
    }

    pub(crate) fn same_arrival_ingress(&self, ingress: &Arc<crate::ArrivalIngress>) -> bool {
        self.route.same_arrival_ingress(ingress)
    }

    pub(crate) fn same_arrival_cell(&self, other: &Self) -> bool {
        self.route.same_cell(&other.route)
    }
}

impl std::fmt::Debug for ResolvedPidRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("ResolvedPidRoute");
        debug.field("key", &self.key).field("state", &self.state);

        debug.finish()
    }
}

impl PartialEq for ResolvedPidRoute {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.state == other.state && self.route.same_cell(&other.route)
    }
}

impl Eq for ResolvedPidRoute {}

#[doc(hidden)]
pub use crate::live_set::{PidActivationError, PidMigrationError, PidRouteUpdateError};

/// Process-private precursor for one exact route movement.
#[doc(hidden)]
#[must_use = "a begun migration must be activated, restored, or abandoned"]
pub struct PidMigration {
    owner: Arc<PidDirectory>,
    pid: Pid,
    migration: StartedRouteMigration,
    active: bool,
    fence: Option<crate::inbox::ArrivalOwnerTransferFence>,
}

impl PidMigration {
    /// Qualify the original directory retained by this movement capability.
    ///
    /// This compares owner identity only. It does not resolve a route, publish
    /// a phase, or grant access to the moved process or its arrival claim.
    #[doc(hidden)]
    #[must_use]
    pub fn belongs_to_directory(&self, directory: &PidDirectory) -> bool {
        core::ptr::eq(self.owner.as_ref(), directory)
    }

    /// Restamp the moved resident claim after exact route publication.
    ///
    /// Call only after destination seating or source restoration, before
    /// admitting its next Action. Refusal retains the original fence and claim.
    ///
    /// # Errors
    /// Returns refusal for unpublished movement, a stale route, or a mismatched claim.
    #[doc(hidden)]
    pub fn finish_arrival_transfer(
        &mut self,
        owner: Option<&mut crate::inbox::ArrivalOwnerClaim>,
        claim: &mut ResidentGenerationClaim,
    ) -> Result<(), PidMigrationError> {
        if self.active {
            return Err(PidMigrationError::NotActive);
        }
        let route = self.owner.resolve_route(&self.pid)?;
        if route.key().directory_generation() != self.generation()
            || route.key().route_epoch() != self.epoch()
            || !claim.matches_resident(&self.owner, &self.pid)
            || claim.route_epoch() != self.epoch()
        {
            return Err(PidMigrationError::StaleGeneration);
        }
        let home = match route.state() {
            ResolvedPidRouteState::PendingSpawn { home }
            | ResolvedPidRouteState::Active { home } => home,
            ResolvedPidRouteState::Moving { .. } => return Err(PidMigrationError::NotActive),
        };
        if let Some(fence) = &mut self.fence {
            fence
                .finish(route, owner)
                .map_err(|()| PidMigrationError::NotActive)?;
        }
        self.fence.take();
        claim.cell.restamp(self.migration.epoch, home);
        Ok(())
    }
    /// Exact PID being moved.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// Exact directory generation retained by this movement.
    #[must_use]
    pub fn generation(&self) -> DirectoryGeneration {
        self.migration.generation
    }

    /// Epoch published when this movement entered `Moving`.
    #[must_use]
    pub fn epoch(&self) -> RouteEpoch {
        self.migration.epoch
    }

    /// Validated source scheduler home.
    #[must_use]
    pub fn source(&self) -> usize {
        usize::from(self.migration.source)
    }

    /// Validated destination scheduler home.
    #[must_use]
    pub fn destination(&self) -> usize {
        usize::from(self.migration.destination)
    }

    /// Prepare the exact phase-preserving `Moving -> destination` transition
    /// while pinning its shard.
    ///
    /// The destination must seat the resident privately before consuming the
    /// returned token. Dropping the token leaves this capability active and
    /// the route in `Moving`. Source restoration requires the joined body and
    /// movement guard; dropping an unpaired guard leaves `Moving` fail-closed.
    ///
    /// # Errors
    ///
    /// Returns [`PidMigrationError`] if another terminal transition already
    /// removed or changed the exact movement.
    pub fn prepare_activation(
        &mut self,
    ) -> Result<PreparedPidMigrationActivation<'_>, PidMigrationError> {
        let inner = self
            .owner
            .live_set
            .prepare_route_migration_activation(&self.pid, &self.migration);
        #[cfg(feature = "test-observability")]
        if matches!(inner, Err(PidMigrationError::CorruptState)) {
            self.owner.migration_counters.mark_inconclusive();
        }
        let inner = inner?;
        Ok(PreparedPidMigrationActivation {
            inner,
            active: &mut self.active,
            owner: &self.owner,
            pid: &self.pid,
            expected: &self.migration,
            #[cfg(feature = "test-observability")]
            counters: &self.owner.migration_counters,
        })
    }

    /// Prepare exact restoration to the source while pinning its shard.
    ///
    /// The source must retain or reseat the resident privately before
    /// consuming the returned token. Publication changes only the matching
    /// `Moving(e)` route to its exact source phase and retains the incremented
    /// epoch. Dropping the prepared token leaves this movement active.
    ///
    /// # Errors
    ///
    /// Returns [`PidMigrationError`] if another terminal transition already
    /// removed or changed the exact movement.
    pub fn prepare_source_restoration(
        &mut self,
    ) -> Result<PreparedPidMigrationRestoration<'_>, PidMigrationError> {
        let inner = self
            .owner
            .live_set
            .prepare_route_migration_restoration(&self.pid, &self.migration);
        #[cfg(feature = "test-observability")]
        if matches!(inner, Err(PidMigrationError::CorruptState)) {
            self.owner.migration_counters.mark_inconclusive();
        }
        let inner = inner?;
        Ok(PreparedPidMigrationRestoration {
            inner,
            active: &mut self.active,
            owner: &self.owner,
            pid: &self.pid,
            expected: &self.migration,
            #[cfg(feature = "test-observability")]
            counters: &self.owner.migration_counters,
        })
    }
}

impl std::fmt::Debug for PidMigration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PidMigration")
            .field("pid", &self.pid)
            .field("generation", &self.migration.generation)
            .field("epoch", &self.migration.epoch)
            .field("source", &self.migration.source)
            .field("destination", &self.migration.destination)
            .field("source_phase", &self.migration.source_phase)
            .finish_non_exhaustive()
    }
}

impl Drop for PidMigration {
    fn drop(&mut self) {
        // An unpaired guard cannot reseat its body. Keep Moving fail-closed;
        // normal refusal and shutdown paths carry the flight and restore it
        // explicitly before releasing their original source placeholder.
        #[cfg(feature = "test-observability")]
        if self.active {
            self.owner.migration_counters.record_abandonment();
        }
    }
}

/// Exact activation tail for a begun route movement.
#[doc(hidden)]
#[must_use = "a prepared migration remains Moving until published"]
pub struct PreparedPidMigrationActivation<'a> {
    inner: PreparedRouteMigrationActivation<'a>,
    active: &'a mut bool,
    owner: &'a PidDirectory,
    pid: &'a Pid,
    expected: &'a StartedRouteMigration,
    #[cfg(feature = "test-observability")]
    counters: &'a PidMigrationCounters,
}

impl PreparedPidMigrationActivation<'_> {
    /// Exact original PID pinned by this destination publication guard.
    pub fn pid(&self) -> &Pid {
        self.pid
    }

    /// Non-reusable directory generation pinned by this guard.
    pub fn generation(&self) -> DirectoryGeneration {
        self.expected.generation
    }

    /// Incremented route epoch pinned by this guard.
    pub fn epoch(&self) -> RouteEpoch {
        self.expected.epoch
    }

    /// Actual destination home qualified by this guard.
    pub fn destination(&self) -> usize {
        usize::from(self.expected.destination)
    }

    /// Qualify the exact target seat without reacquiring the pinned shard.
    /// This is private seating input, not an Active route or execution grant.
    pub fn matches_destination_seat(
        &self,
        directory: &PidDirectory,
        pid: &Pid,
        generation: DirectoryGeneration,
        epoch: RouteEpoch,
        home: usize,
    ) -> bool {
        core::ptr::eq(self.owner, directory)
            && pid.same_exact_local_identity(self.pid)
            && generation == self.expected.generation
            && epoch == self.expected.epoch
            && home == usize::from(self.expected.destination)
    }

    /// Publish the exact source phase at the destination route.
    ///
    /// # Panics
    /// Panics if the locked, prepared route violates its validated cell contract.
    pub fn publish(self) {
        self.inner.publish();
        *self.active = false;
        #[cfg(feature = "test-observability")]
        self.counters.record_destination_activation();
    }
}

/// Exact source-restoration tail for a begun route movement.
#[doc(hidden)]
#[must_use = "a prepared migration remains Moving until restored"]
pub struct PreparedPidMigrationRestoration<'a> {
    inner: PreparedRouteMigrationRestoration<'a>,
    active: &'a mut bool,
    owner: &'a PidDirectory,
    pid: &'a Pid,
    expected: &'a StartedRouteMigration,
    #[cfg(feature = "test-observability")]
    counters: &'a PidMigrationCounters,
}

impl PreparedPidMigrationRestoration<'_> {
    /// Incremented route epoch retained by exact source restoration.
    pub fn epoch(&self) -> RouteEpoch {
        self.expected.epoch
    }

    /// Qualify the original source seat without reacquiring the pinned shard.
    pub fn matches_source_seat(
        &self,
        directory: &PidDirectory,
        pid: &Pid,
        generation: DirectoryGeneration,
        epoch: RouteEpoch,
        home: usize,
    ) -> bool {
        core::ptr::eq(self.owner, directory)
            && pid.same_exact_local_identity(self.pid)
            && generation == self.expected.generation
            && epoch == self.expected.epoch
            && home == usize::from(self.expected.source)
    }

    /// Publish the exact source phase at the retained source route.
    ///
    /// # Panics
    /// Panics if the locked, prepared route violates its validated cell contract.
    pub fn publish(self) {
        self.inner.publish();
        *self.active = false;
        #[cfg(feature = "test-observability")]
        self.counters.record_source_restoration();
    }
}

#[cfg(feature = "test-observability")]
#[derive(Default)]
struct PidMigrationCounters {
    saturated: std::sync::atomic::AtomicBool,
    inconclusive: std::sync::atomic::AtomicBool,
    attempts: std::sync::atomic::AtomicU64,
    begins: std::sync::atomic::AtomicU64,
    declines: std::sync::atomic::AtomicU64,
    destination_activations: std::sync::atomic::AtomicU64,
    source_restorations: std::sync::atomic::AtomicU64,
    abandonments: std::sync::atomic::AtomicU64,
}

#[cfg(feature = "test-observability")]
impl PidMigrationCounters {
    fn record_attempt(&self) {
        self.increment(&self.attempts);
    }

    fn record_begin(&self) {
        self.increment(&self.begins);
    }

    fn record_decline(&self) {
        self.increment(&self.declines);
    }

    fn record_destination_activation(&self) {
        self.increment(&self.destination_activations);
    }

    fn record_source_restoration(&self) {
        self.increment(&self.source_restorations);
    }

    fn record_abandonment(&self) {
        self.increment(&self.abandonments);
        self.mark_inconclusive();
    }

    fn mark_inconclusive(&self) {
        use std::sync::atomic::Ordering;
        self.inconclusive.store(true, Ordering::Relaxed);
    }

    fn increment(&self, counter: &std::sync::atomic::AtomicU64) {
        use std::sync::atomic::Ordering;
        let mut current = counter.load(Ordering::Relaxed);
        loop {
            if current == u64::MAX {
                self.saturated.store(true, Ordering::Relaxed);
                self.mark_inconclusive();
                return;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(observed) => current = observed,
            }
        }
    }

    fn snapshot(&self) -> PidMigrationObservation {
        use std::sync::atomic::Ordering;
        PidMigrationObservation {
            saturated: self.saturated.load(Ordering::Relaxed),
            inconclusive: self.inconclusive.load(Ordering::Relaxed),
            attempts: self.attempts.load(Ordering::Relaxed),
            begins: self.begins.load(Ordering::Relaxed),
            declines: self.declines.load(Ordering::Relaxed),
            destination_activations: self.destination_activations.load(Ordering::Relaxed),
            source_restorations: self.source_restorations.load(Ordering::Relaxed),
            abandonments: self.abandonments.load(Ordering::Relaxed),
        }
    }
}

/// VM-shared route-movement counters sampled after movement workers stop.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PidMigrationObservation {
    saturated: bool,
    inconclusive: bool,
    attempts: u64,
    begins: u64,
    declines: u64,
    destination_activations: u64,
    source_restorations: u64,
    abandonments: u64,
}

#[cfg(feature = "test-observability")]
impl PidMigrationObservation {
    pub const fn attempts(self) -> u64 {
        self.attempts
    }
    pub const fn begins(self) -> u64 {
        self.begins
    }
    pub const fn declines(self) -> u64 {
        self.declines
    }
    pub const fn destination_activations(self) -> u64 {
        self.destination_activations
    }
    pub const fn source_restorations(self) -> u64 {
        self.source_restorations
    }
    pub const fn abandonments(self) -> u64 {
        self.abandonments
    }
    pub const fn is_saturated(self) -> bool {
        self.saturated
    }
    pub const fn is_inconclusive(self) -> bool {
        self.inconclusive || self.saturated
    }
    pub const fn begun_outcomes_conserve(self) -> Option<bool> {
        if self.is_inconclusive() {
            return None;
        }
        let Some(outcomes) = self
            .destination_activations
            .checked_add(self.source_restorations)
        else {
            return None;
        };
        match outcomes.checked_add(self.abandonments) {
            Some(outcomes) => Some(self.begins == outcomes),
            None => None,
        }
    }
    pub const fn conservation_holds(self) -> Option<bool> {
        if self.is_inconclusive() {
            return None;
        }
        let Some(attempt_outcomes) = self.begins.checked_add(self.declines) else {
            return None;
        };
        let Some(move_outcomes) = self
            .destination_activations
            .checked_add(self.source_restorations)
        else {
            return None;
        };
        let Some(move_outcomes) = move_outcomes.checked_add(self.abandonments) else {
            return None;
        };
        Some(self.attempts == attempt_outcomes && self.begins == move_outcomes)
    }
}

/// Load-tolerant lifecycle counters plus a stopped-worker directory scan.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PidLifecycleObservation {
    saturated: bool,
    inconclusive: bool,
    reservations: u64,
    publications: u64,
    rollbacks: u64,
    close_begins: u64,
    close_claims: u64,
    dead_publications: u64,
    reclamations: u64,
    lookup_pin_acquisitions: u64,
    generation_reads: u64,
    lookup_pin_releases: u64,
    generation_exhaustions: u64,
    route_exhaustions: u64,
    reserved_entries: u64,
    pending_spawn_entries: u64,
    active_entries: u64,
    moving_entries: u64,
    closing_entries: u64,
    dead_entries: u64,
    dead_cell_pins: u64,
    admitted_processes: u32,
    arrival_cell_bytes: usize,
    publication_entry_bytes: usize,
}

#[cfg(feature = "test-observability")]
impl PidLifecycleObservation {
    fn from_inner(inner: LifecycleObservation, admitted_processes: u32) -> Self {
        Self {
            saturated: inner.saturated,
            inconclusive: inner.inconclusive,
            reservations: inner.reservations,
            publications: inner.publications,
            rollbacks: inner.rollbacks,
            close_begins: inner.close_begins,
            close_claims: inner.close_claims,
            dead_publications: inner.dead_publications,
            reclamations: inner.reclamations,
            lookup_pin_acquisitions: inner.lookup_pin_acquisitions,
            generation_reads: inner.generation_reads,
            lookup_pin_releases: inner.lookup_pin_releases,
            generation_exhaustions: inner.generation_exhaustions,
            route_exhaustions: inner.route_exhaustions,
            reserved_entries: inner.reserved_entries,
            pending_spawn_entries: inner.pending_spawn_entries,
            active_entries: inner.active_entries,
            moving_entries: inner.moving_entries,
            closing_entries: inner.closing_entries,
            dead_entries: inner.dead_entries,
            dead_cell_pins: inner.dead_cell_pins,
            admitted_processes,
            arrival_cell_bytes: inner.arrival_cell_bytes,
            publication_entry_bytes: inner.publication_entry_bytes,
        }
    }

    pub const fn reservations(self) -> u64 {
        self.reservations
    }
    pub const fn publications(self) -> u64 {
        self.publications
    }
    pub const fn rollbacks(self) -> u64 {
        self.rollbacks
    }
    pub const fn close_begins(self) -> u64 {
        self.close_begins
    }
    pub const fn close_claims(self) -> u64 {
        self.close_claims
    }
    pub const fn dead_publications(self) -> u64 {
        self.dead_publications
    }
    pub const fn reclamations(self) -> u64 {
        self.reclamations
    }
    pub const fn lookup_pin_acquisitions(self) -> u64 {
        self.lookup_pin_acquisitions
    }
    /// Directory generation lookups, including unsuccessful observations.
    pub const fn generation_reads(self) -> u64 {
        self.generation_reads
    }
    pub const fn lookup_pin_releases(self) -> u64 {
        self.lookup_pin_releases
    }
    pub const fn generation_exhaustions(self) -> u64 {
        self.generation_exhaustions
    }
    pub const fn route_exhaustions(self) -> u64 {
        self.route_exhaustions
    }
    pub const fn reserved_entries(self) -> u64 {
        self.reserved_entries
    }
    pub const fn pending_spawn_entries(self) -> u64 {
        self.pending_spawn_entries
    }
    pub const fn active_entries(self) -> u64 {
        self.active_entries
    }
    pub const fn moving_entries(self) -> u64 {
        self.moving_entries
    }
    pub const fn closing_entries(self) -> u64 {
        self.closing_entries
    }
    pub const fn dead_entries(self) -> u64 {
        self.dead_entries
    }
    pub const fn dead_cell_pins(self) -> u64 {
        self.dead_cell_pins
    }
    pub const fn admitted_processes(self) -> u32 {
        self.admitted_processes
    }
    pub const fn arrival_cell_bytes(self) -> usize {
        self.arrival_cell_bytes
    }
    pub const fn publication_entry_bytes(self) -> usize {
        self.publication_entry_bytes
    }
    pub const fn is_saturated(self) -> bool {
        self.saturated
    }
    pub const fn is_inconclusive(self) -> bool {
        self.inconclusive || self.saturated
    }

    pub const fn outstanding_lookup_pins(self) -> Option<u64> {
        self.lookup_pin_acquisitions
            .checked_sub(self.lookup_pin_releases)
    }

    pub const fn conservation_holds(self) -> Option<bool> {
        if self.is_inconclusive() {
            return None;
        }
        let reservation_outcomes = match self.publications.checked_add(self.rollbacks) {
            Some(value) => value,
            None => return None,
        };
        let reservation_outcomes = match reservation_outcomes.checked_add(self.reserved_entries) {
            Some(value) => value,
            None => return None,
        };
        let published_live = match self.pending_spawn_entries.checked_add(self.active_entries) {
            Some(value) => value,
            None => return None,
        };
        let published_live = match published_live.checked_add(self.moving_entries) {
            Some(value) => value,
            None => return None,
        };
        let publication_outcomes = match self.close_begins.checked_add(published_live) {
            Some(value) => value,
            None => return None,
        };
        let close_outcomes = match self.dead_publications.checked_add(self.closing_entries) {
            Some(value) => value,
            None => return None,
        };
        let dead_outcomes = match self.reclamations.checked_add(self.dead_entries) {
            Some(value) => value,
            None => return None,
        };
        let admitted_entries = match self.reserved_entries.checked_add(published_live) {
            Some(value) => value,
            None => return None,
        };
        let admitted_entries = match admitted_entries.checked_add(self.closing_entries) {
            Some(value) => value,
            None => return None,
        };
        Some(
            self.reservations == reservation_outcomes
                && self.publications == publication_outcomes
                && self.close_begins == close_outcomes
                && self.dead_publications == dead_outcomes
                && self.admitted_processes as u64 == admitted_entries
                && self.lookup_pin_acquisitions >= self.lookup_pin_releases,
        )
    }
}

/// Failure before a process-bound PID becomes published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PidReserveError {
    /// The VM-wide `+P` process limit has no free slot.
    ProcessLimit,
    /// The process PID identity space has been exhausted.
    IdentityExhausted,
    /// An existing PID does not belong to this directory's VM.
    ForeignPid,
    /// The PID generation could not reserve its publication record.
    Publication,
    /// An exact reversible lifecycle control conserves this original request.
    Lifecycle(TraceLifecycleRefusal),
    /// A supplied permit belongs to another VM's publication coordinator.
    LifecycleAuthority,
}

/// Original already-admitted birth permit returned without source withdrawal.
#[doc(hidden)]
pub struct PidLifecycleReserveFailure {
    /// Exact admission failure; Busy is never a process limit.
    pub error: PidReserveError,
    /// Same lexical birth admission, retained for retry or postlease retirement.
    pub permit: TraceLifecyclePermit,
}

/// Move-only publication authority for one exact pending-spawn generation.
#[doc(hidden)]
#[must_use = "a pending-spawn activation must be published or abandoned"]
pub struct PendingSpawnActivation<'a> {
    inner: PreparedPendingSpawnActivation<'a>,
    pid: Pid,
}

impl PendingSpawnActivation<'_> {
    /// Prove a Store resident is the pending route pinned by this token.
    ///
    /// The token already holds the exact PID shard for publication. Reading
    /// that shard again would deadlock the owner thread during child heap
    /// import, so the Store checks this pinned cell directly instead.
    #[doc(hidden)]
    pub fn validates_pending_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        route_epoch: Option<RouteEpoch>,
        home: usize,
    ) -> bool {
        &self.pid == pid
            && self
                .inner
                .validates_pending_route(generation, route_epoch, home)
    }

    /// Publish the validated cell as active.
    #[doc(hidden)]
    pub fn publish(self) {
        self.inner.publish();
    }
}

/// Move-only private ownership of one PID, `+P` slot, and directory slot.
#[doc(hidden)]
#[must_use = "dropping a fresh PID reservation publishes nothing and restores +P"]
pub struct FreshPidReservation {
    owner: Arc<PidDirectory>,
    pid: Pid,
    admission: Option<ProcessAdmissionReservation>,
    publication: Option<PreparedProcessPublication>,
    lifecycle: Option<TraceLifecyclePermit>,
    #[cfg(any(test, feature = "test-observability"))]
    generation_claim: Option<ResidentGenerationClaim>,
}

impl FreshPidReservation {
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    pub(crate) fn belongs_to(&self, owner: &Arc<PidDirectory>) -> bool {
        Arc::ptr_eq(&self.owner, owner)
    }

    pub(crate) fn directory_handle(&self) -> Arc<PidDirectory> {
        Arc::clone(&self.owner)
    }

    pub(crate) fn prepare_publication(
        &mut self,
        route: Option<crate::live_set::DirectoryEntry>,
        phase: PublicationPhase,
    ) -> Result<DirectoryGeneration, PidReserveError> {
        assert!(
            self.publication.is_some(),
            "a PID reservation retains its private directory generation"
        );
        self.publication
            .as_mut()
            .expect("a fresh PID reservation owns its publication")
            .configure(route, phase)
            .map_err(|_| PidReserveError::Publication)
    }

    pub(crate) fn generation(&self) -> Option<DirectoryGeneration> {
        self.publication
            .as_ref()
            .map(PreparedProcessPublication::generation)
    }

    pub(crate) fn mailbox_mode_cell(&self, mode: u8) -> crate::live_set::MailboxModeCell {
        self.publication
            .as_ref()
            .expect("a fresh PID reservation owns its publication")
            .mailbox_mode_cell(mode)
    }

    /// Attempt the prepared directory publication without consuming rollback
    /// authority on failure.
    ///
    /// A false result leaves the private directory cell and `+P` reservation
    /// armed. The caller can first roll back any concrete resident and
    /// attachment seats, then let this reservation remove the private cell and
    /// restore `+P`.
    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) fn try_publish(&mut self) -> bool {
        self.try_publish_with(&mut || {}).unwrap_or(false)
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) fn try_publish_with(&mut self, commit: &mut impl FnMut()) -> Option<bool> {
        let mut claim = None;
        let result = self.try_publish_if_then(&mut || true, &mut |minted| {
            claim = Some(minted);
            commit();
        });
        if let Some(claim) = claim {
            assert!(self.generation_claim.replace(claim).is_none());
        }
        result
    }

    pub(crate) fn try_publish_if_with_claim(
        &mut self,
        ready: &mut impl FnMut() -> bool,
        commit: &mut impl FnMut(ResidentGenerationClaim),
    ) -> bool {
        self.try_publish_if_then(ready, commit).unwrap_or(false)
    }

    /// Publish and hand the generation authority to the concrete resident in
    /// the original lifecycle admission closure.
    pub(crate) fn try_publish_with_claim(
        &mut self,
        commit: &mut impl FnMut(ResidentGenerationClaim),
    ) -> Option<bool> {
        self.try_publish_if_then(&mut || true, commit)
    }

    #[cfg(test)]
    pub(crate) fn take_published_generation_claim(&mut self) -> Option<ResidentGenerationClaim> {
        self.generation_claim.take()
    }

    fn try_publish_if_then(
        &mut self,
        ready: &mut impl FnMut() -> bool,
        commit: &mut impl FnMut(ResidentGenerationClaim),
    ) -> Option<bool> {
        let admission = &mut self.admission;
        let publication = &mut self.publication;
        let mut publish = || {
            if admission.is_none() {
                return false;
            }
            let Some(publication) = publication.as_mut() else {
                return false;
            };
            if !publication.try_publish_if(ready) {
                return false;
            }
            admission
                .take()
                .expect("publication retains its +P reservation")
                .commit();
            let cell = publication
                .take_generation_claim()
                .expect("a published generation mints one owner claim");
            commit(ResidentGenerationClaim { cell });
            true
        };
        match self.lifecycle.as_ref() {
            Some(permit) => permit.with_publication(publish),
            None => Some(publish()),
        }
    }

    /// Transfer the same birth permit after PID publication into its existing
    /// source/reply carrier. Cross-home birth retains it through target final
    /// ACK token/flag publication, never through a child user opcode.
    #[doc(hidden)]
    pub fn take_published_lifecycle_permit(&mut self) -> Option<TraceLifecyclePermit> {
        if self.admission.is_some() {
            return None;
        }
        self.lifecycle.take()
    }

    /// Roll back this private birth before returning its original admission.
    /// The private directory/+P owners are restored before the permit can be
    /// released or handed back to the existing source-bearing retry carrier.
    #[doc(hidden)]
    pub fn rollback_with_lifecycle(mut self) -> Option<TraceLifecyclePermit> {
        assert!(
            self.admission.is_some(),
            "only a private birth may roll back"
        );
        let permit = self.lifecycle.take();
        drop(self);
        permit
    }

    /// Publish the prepared directory generation and transfer `+P` ownership
    /// to the live directory entry.
    #[cfg(test)]
    pub(crate) fn publish(mut self) {
        let _ = self.try_publish();
    }
}

impl std::fmt::Debug for FreshPidReservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FreshPidReservation")
            .field("pid", &self.pid)
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use proptest::prelude::*;

    use crate::pid_route::classify_re_resolution;

    fn directory(limit: u32) -> Arc<PidDirectory> {
        let domain = VmIdentityDomain::new();
        PidDirectory::new(domain, Arc::new(PidGenerator::new()), limit)
    }

    fn publish_routed(
        directory: &Arc<PidDirectory>,
        home: usize,
        phase: PublicationPhase,
    ) -> (Pid, DirectoryGeneration, ResidentGenerationClaim) {
        directory.enable_inbox_routes();
        let mut reservation = directory.reserve_fresh().expect("fresh reservation");
        let pid = reservation.pid().clone();
        let generation = reservation
            .prepare_publication(Some(home), phase)
            .expect("routed publication");
        assert!(reservation.try_publish());
        let claim = reservation
            .take_published_generation_claim()
            .expect("routed publication mints a generation claim");
        (pid, generation, claim)
    }

    #[test]
    fn route_re_resolution_tracks_current_superseded_and_dead_states() {
        let directory = directory(4);
        let (pid, _, _) = publish_routed(&directory, 2, PublicationPhase::Active);
        let observed = directory.resolve_route(&pid).expect("active route");
        assert_eq!(
            directory.re_resolve_route(&observed),
            crate::PidRouteRelation::Current
        );

        assert!(directory.remove(&pid));
        assert_eq!(
            directory.re_resolve_route(&observed),
            crate::PidRouteRelation::NotLive
        );
    }

    #[test]
    fn pending_spawn_activation_is_valid_same_epoch_supersession() {
        let directory = directory(1);
        let (pid, generation, mut claim) =
            publish_routed(&directory, 3, PublicationPhase::PendingSpawn);
        let pending = directory.resolve_route(&pid).expect("pending route");
        directory
            .prepare_pending_spawn_activation(&mut claim, &pid, generation)
            .expect("exact pending generation")
            .publish();

        let active = directory.resolve_route(&pid).expect("active route");
        assert_eq!(
            active.key().route_epoch(),
            pending.key().route_epoch(),
            "pending activation does not advance the route epoch"
        );
        assert_eq!(
            directory.re_resolve_route(&pending),
            crate::PidRouteRelation::Superseded { current: active }
        );
    }

    #[test]
    fn route_relation_exhaustively_fails_closed_on_invalid_observations() {
        let directory = directory(2);
        let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let observed = directory.resolve_route(&pid).expect("active route");

        let (other_pid, other_generation, _) =
            publish_routed(&directory, 1, PublicationPhase::Active);
        let mut stale_producer = directory.resolve_route(&other_pid).unwrap();
        stale_producer.key = observed.key.clone();
        stale_producer.state = observed.state;
        assert_eq!(
            classify_re_resolution(&observed, Ok(stale_producer)),
            crate::PidRouteRelation::StaleProducer
        );

        let mut stale_generation = observed.clone();
        stale_generation.key.directory_generation = other_generation;
        assert_ne!(other_pid, pid);
        assert_eq!(
            classify_re_resolution(&observed, Ok(stale_generation)),
            crate::PidRouteRelation::StaleGeneration
        );

        let old = observed.clone();
        let mut corrupt = old.clone();
        corrupt.state = ResolvedPidRouteState::Active { home: 9 };
        assert_eq!(
            classify_re_resolution(&old, Ok(corrupt)),
            crate::PidRouteRelation::CorruptTransition
        );

        let mut moving = old.clone();
        moving.state = ResolvedPidRouteState::Moving {
            source: 0,
            destination: 1,
            source_phase: ResolvedPidRouteSourcePhase::Active,
        };
        assert_eq!(
            classify_re_resolution(&old, Ok(moving)),
            crate::PidRouteRelation::UnexpectedMoving
        );

        assert_eq!(
            classify_re_resolution(&old, Err(PidMigrationError::NotLive)),
            crate::PidRouteRelation::NotLive
        );
        assert_eq!(
            classify_re_resolution(&old, Err(PidMigrationError::CorruptState)),
            crate::PidRouteRelation::CorruptTransition
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(64))]

        #[test]
        fn same_epoch_phase_relation_is_closed(
            observed_active in proptest::arbitrary::any::<bool>(),
            current_active in proptest::arbitrary::any::<bool>(),
            observed_home in proptest::arbitrary::any::<u16>(),
            current_home in proptest::arbitrary::any::<u16>(),
        ) {
            let directory = directory(1);
            let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
            let base = directory.resolve_route(&pid).unwrap();
            let mut observed = base.clone();
            observed.state = if observed_active {
                ResolvedPidRouteState::Active {
                    home: usize::from(observed_home),
                }
            } else {
                ResolvedPidRouteState::PendingSpawn {
                    home: usize::from(observed_home),
                }
            };
            let mut current = base;
            current.state = if current_active {
                ResolvedPidRouteState::Active {
                    home: usize::from(current_home),
                }
            } else {
                ResolvedPidRouteState::PendingSpawn {
                    home: usize::from(current_home),
                }
            };

            let expected = if observed.state == current.state {
                crate::PidRouteRelation::Current
            } else if !observed_active && current_active && observed_home == current_home {
                crate::PidRouteRelation::Superseded {
                    current: current.clone()
                }
            } else {
                crate::PidRouteRelation::CorruptTransition
            };
            prop_assert_eq!(classify_re_resolution(&observed, Ok(current)), expected);
        }
    }

    #[test]
    fn pending_spawn_source_restoration_preserves_phase_and_epoch() {
        let directory = directory(1);
        let (pid, _, _) = publish_routed(&directory, 3, PublicationPhase::PendingSpawn);
        let mut migration = directory
            .begin_migration(directory.resolve_route(&pid).unwrap(), 8)
            .unwrap();
        migration.prepare_source_restoration().unwrap().publish();
        drop(migration);

        let restored = directory.resolve_route(&pid).unwrap();
        assert_eq!(restored.key().route_epoch().get(), 2);
        assert_eq!(
            restored.state(),
            ResolvedPidRouteState::PendingSpawn { home: 3 }
        );
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit
        );
    }

    #[test]
    fn pending_spawn_guard_drop_keeps_movement_fail_closed() {
        let directory = directory(1);
        let (pid, _, _) = publish_routed(&directory, 4, PublicationPhase::PendingSpawn);
        let migration = directory
            .begin_migration(directory.resolve_route(&pid).unwrap(), 9)
            .unwrap();
        drop(migration);

        assert_eq!(
            directory.resolve_route(&pid).unwrap_err(),
            PidMigrationError::NotActive
        );
        assert!(directory.live_set.contains(&pid));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit
        );
    }

    #[test]
    fn prepared_activation_revalidates_every_exact_movement_field() {
        let directory = directory(2);
        let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let resolved = directory.resolve_route(&pid).unwrap();
        let mut migration = directory.begin_migration(resolved, 1).unwrap();

        let exact_pid = migration.pid.clone();
        migration.pid = VmIdentityDomain::new().mint_pid(1, 0).unwrap();
        assert_eq!(
            migration.prepare_activation().err(),
            Some(PidMigrationError::ForeignPid)
        );
        migration.pid = exact_pid;

        let exact_generation = migration.migration.generation;
        let (_, other_generation, _) = publish_routed(&directory, 4, PublicationPhase::Active);
        migration.migration.generation = other_generation;
        assert_eq!(
            migration.prepare_activation().err(),
            Some(PidMigrationError::StaleGeneration)
        );
        migration.migration.generation = exact_generation;

        let exact_epoch = migration.migration.epoch;
        migration.migration.epoch = RouteEpoch::INITIAL;
        assert_eq!(
            migration.prepare_activation().err(),
            Some(PidMigrationError::StaleEpoch)
        );
        migration.migration.epoch = exact_epoch;

        let exact_source = migration.migration.source;
        migration.migration.source = 9;
        assert_eq!(
            migration.prepare_activation().err(),
            Some(PidMigrationError::StaleSource)
        );
        migration.migration.source = exact_source;

        let exact_destination = migration.migration.destination;
        migration.migration.destination = 9;
        assert_eq!(
            migration.prepare_activation().err(),
            Some(PidMigrationError::StaleDestination)
        );
        migration.migration.destination = exact_destination;

        let exact_source_phase = migration.migration.source_phase;
        migration.migration.source_phase = PublicationPhase::PendingSpawn;
        assert_eq!(
            migration.prepare_activation().err(),
            Some(PidMigrationError::CorruptState)
        );
        migration.migration.source_phase = exact_source_phase;

        migration.prepare_activation().unwrap().publish();
        assert_eq!(
            directory.resolve_route(&pid).unwrap().state(),
            ResolvedPidRouteState::Active { home: 1 }
        );
    }

    #[test]
    fn movement_declines_stale_foreign_and_invalid_inputs_without_mutation() {
        let directory = directory(2);
        let (pid, generation, _) = publish_routed(&directory, 3, PublicationPhase::Active);
        let (other_pid, other_generation, _) =
            publish_routed(&directory, 8, PublicationPhase::Active);
        let resolved = directory.resolve_route(&pid).expect("active route");
        let cell = directory.live_set.arrival_cell_identity(&pid).unwrap();

        let foreign = VmIdentityDomain::new().mint_pid(1, 0).expect("foreign pid");
        let mut wrong_vm = resolved.clone();
        wrong_vm.key.pid = foreign;
        assert_eq!(
            directory.begin_migration(wrong_vm, 4).unwrap_err(),
            PidMigrationError::ForeignPid
        );

        let mut wrong_pid = resolved.clone();
        wrong_pid.key.pid = other_pid;
        assert_eq!(
            directory.begin_migration(wrong_pid, 4).unwrap_err(),
            PidMigrationError::StaleGeneration
        );

        let mut wrong_generation = resolved.clone();
        wrong_generation.key.directory_generation = other_generation;
        assert_ne!(generation, other_generation);
        assert_eq!(
            directory.begin_migration(wrong_generation, 4).unwrap_err(),
            PidMigrationError::StaleGeneration
        );

        let mut wrong_source = resolved.clone();
        wrong_source.state = ResolvedPidRouteState::Active { home: 9 };
        assert_eq!(
            directory.begin_migration(wrong_source, 4).unwrap_err(),
            PidMigrationError::StaleSource
        );

        assert_eq!(
            directory.begin_migration(resolved.clone(), 3).unwrap_err(),
            PidMigrationError::SameDestination
        );
        assert_eq!(
            directory
                .begin_migration(resolved.clone(), usize::from(u16::MAX) + 1)
                .unwrap_err(),
            PidMigrationError::HomeOutOfRange
        );
        assert_eq!(directory.resolve_route(&pid).unwrap(), resolved);
        assert_eq!(directory.live_set.arrival_cell_identity(&pid), Some(cell));

        let mut migration = directory
            .begin_migration(resolved.clone(), 4)
            .expect("valid movement");
        migration.prepare_activation().unwrap().publish();
        assert_eq!(
            directory.begin_migration(resolved, 5).unwrap_err(),
            PidMigrationError::StaleEpoch,
            "an old active observation cannot authorize a later movement"
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn corrupt_moving_abandonment_makes_counter_evidence_sticky_inconclusive() {
        let directory = directory(1);
        let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let migration = directory
            .begin_migration(directory.resolve_route(&pid).unwrap(), 1)
            .unwrap();
        directory.live_set.set_arrival_control_raw(&pid, 0);

        drop(migration);
        let counters = directory.migration_observation();
        assert_eq!(counters.attempts(), 1);
        assert_eq!(counters.begins(), 1);
        assert_eq!(counters.destination_activations(), 0);
        assert_eq!(counters.source_restorations(), 0);
        assert_eq!(counters.abandonments(), 1);
        assert!(counters.is_inconclusive());
        assert_eq!(counters.begun_outcomes_conserve(), None);
        assert_eq!(counters.conservation_holds(), None);

        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit,
            "inconclusive cleanup fails closed without releasing +P"
        );
        assert!(directory.migration_observation().is_inconclusive());
    }

    #[test]
    fn corrupt_private_publication_fails_closed_and_restores_admission() {
        let directory = directory(1);
        let mut reservation = directory.reserve_fresh().unwrap();
        let pid = reservation.pid().clone();
        reservation
            .prepare_publication(None, PublicationPhase::Active)
            .unwrap();
        directory.live_set.set_arrival_control_raw(&pid, 0);

        reservation.publish();
        assert!(!directory.live_set.contains(&pid));
        assert!(
            directory.reserve_fresh().is_ok(),
            "failed-closed publication removes its private cell and restores +P"
        );
    }

    #[test]
    fn exhausted_route_epoch_closes_before_cleanup_and_never_wraps() {
        let directory = directory(1);
        let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        directory.live_set.set_route_epoch(&pid, RouteEpoch::MAX);
        let terminal = directory
            .resolve_route(&pid)
            .expect("terminal epoch observation");
        assert_eq!(terminal.key().route_epoch(), RouteEpoch::MAX);

        assert_eq!(
            directory.begin_migration(terminal.clone(), 1).unwrap_err(),
            PidMigrationError::RouteEpochExhausted
        );
        assert!(!directory.live_set.contains(&pid));
        assert_eq!(
            directory.resolve_route(&pid).unwrap_err(),
            PidMigrationError::NotLive
        );
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit,
            "epoch exhaustion cannot release +P before resident cleanup"
        );
        #[cfg(feature = "test-observability")]
        assert_eq!(directory.lifecycle_observation().route_exhaustions(), 1);
        assert!(directory.remove(&pid), "cleanup claims terminal Closing");
        assert!(
            directory.reserve_fresh().is_ok(),
            "cleanup releases +P even while the old route pin retains Dead"
        );
        drop(terminal);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn generation_read_counter_observes_success_and_absence() {
        let directory = directory(2);
        let (pid, generation, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let before = directory.lifecycle_observation().generation_reads();
        assert_eq!(directory.directory_generation(&pid), Some(generation));
        assert_eq!(
            directory.lifecycle_observation().generation_reads(),
            before + 1
        );
        assert!(directory.begin_close(&pid).unwrap().finish());
        let before = directory.lifecycle_observation().generation_reads();
        assert!(directory.directory_generation(&pid).is_none());
        assert_eq!(
            directory.lifecycle_observation().generation_reads(),
            before + 1
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn lifecycle_counters_conserve_admission_pins_and_reclamation() {
        let directory = directory(2);
        drop(directory.reserve_fresh().unwrap());
        let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let first_pin = directory.resolve_route(&pid).unwrap();
        let second_pin = first_pin.clone();
        assert!(directory.begin_close(&pid).unwrap().finish());

        let pinned = directory.lifecycle_observation();
        assert_eq!(pinned.reservations(), 2);
        assert_eq!(pinned.publications(), 1);
        assert_eq!(pinned.rollbacks(), 1);
        assert_eq!(pinned.close_begins(), 1);
        assert_eq!(pinned.close_claims(), 1);
        assert_eq!(pinned.dead_publications(), 1);
        assert_eq!(pinned.reclamations(), 0);
        assert_eq!(pinned.lookup_pin_acquisitions(), 2);
        assert_eq!(pinned.lookup_pin_releases(), 0);
        assert_eq!(pinned.outstanding_lookup_pins(), Some(2));
        assert_eq!(pinned.dead_entries(), 1);
        assert_eq!(pinned.dead_cell_pins(), 2);
        assert_eq!(pinned.admitted_processes(), 0);
        if cfg!(all(target_os = "linux", target_pointer_width = "64")) {
            assert_eq!(pinned.arrival_cell_bytes(), 80);
            assert_eq!(pinned.publication_entry_bytes(), 16);
        } else {
            assert!(pinned.arrival_cell_bytes() <= 128);
            assert!(pinned.publication_entry_bytes() <= 32);
        }
        assert_eq!(pinned.conservation_holds(), Some(true));

        drop(second_pin);
        drop(first_pin);
        let reclaimed = directory.lifecycle_observation();
        assert_eq!(reclaimed.lookup_pin_releases(), 2);
        assert_eq!(reclaimed.outstanding_lookup_pins(), Some(0));
        assert_eq!(reclaimed.dead_entries(), 0);
        assert_eq!(reclaimed.reclamations(), 1);
        assert_eq!(reclaimed.conservation_holds(), Some(true));
        assert!(!reclaimed.is_saturated());
        assert!(!reclaimed.is_inconclusive());
    }

    #[test]
    fn dropped_movement_guard_cannot_publish_an_ownerless_active_route() {
        let directory = directory(1);
        let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let resolved = directory.resolve_route(&pid).unwrap();
        let migration = directory
            .begin_migration(resolved, 1)
            .expect("movement begins");
        drop(migration);

        assert!(directory.live_set.contains(&pid));
        assert_eq!(
            directory.resolve_route(&pid).unwrap_err(),
            PidMigrationError::NotActive
        );
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit,
            "abandonment cannot release the resident's +P slot"
        );
        assert!(directory.remove(&pid));
        assert!(directory.reserve_fresh().is_ok());
    }

    #[test]
    fn same_scheduler_routes_do_not_resolve_cross_scheduler_authority() {
        let single = directory(1);
        let mut reservation = single.reserve_fresh().unwrap();
        let pid = reservation.pid().clone();
        reservation
            .prepare_publication(None, PublicationPhase::Active)
            .unwrap();
        reservation.publish();
        assert_eq!(
            single.resolve_route(&pid).unwrap_err(),
            PidMigrationError::RoutesDisabled
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn movement_counters_reconcile_every_begin_outcome() {
        let directory = directory(3);
        let (activated_pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let activated_route = directory.resolve_route(&activated_pid).unwrap();
        assert_eq!(
            directory
                .begin_migration(activated_route.clone(), 0)
                .unwrap_err(),
            PidMigrationError::SameDestination
        );
        let mut activated = directory.begin_migration(activated_route, 1).unwrap();
        activated.prepare_activation().unwrap().publish();

        let (restored_pid, _, _) = publish_routed(&directory, 4, PublicationPhase::Active);
        let mut restored = directory
            .begin_migration(directory.resolve_route(&restored_pid).unwrap(), 5)
            .unwrap();
        restored.prepare_source_restoration().unwrap().publish();

        let (abandoned_pid, _, _) = publish_routed(&directory, 2, PublicationPhase::Active);
        drop(
            directory
                .begin_migration(directory.resolve_route(&abandoned_pid).unwrap(), 3)
                .unwrap(),
        );

        let counters = directory.migration_observation();
        assert_eq!(counters.attempts(), 4);
        assert_eq!(counters.begins(), 3);
        assert_eq!(counters.declines(), 1);
        assert_eq!(counters.destination_activations(), 1);
        assert_eq!(counters.source_restorations(), 1);
        assert_eq!(counters.abandonments(), 1);
        assert!(counters.is_inconclusive());
        assert_eq!(counters.begun_outcomes_conserve(), None);
        assert_eq!(counters.conservation_holds(), None);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn saturated_movement_counters_are_sticky_and_refuse_conservation() {
        use std::sync::atomic::Ordering;

        let counters = PidMigrationCounters::default();
        counters.begins.store(u64::MAX, Ordering::Relaxed);
        counters.record_begin();
        let saturated = counters.snapshot();
        assert!(saturated.is_saturated());
        assert!(saturated.is_inconclusive());
        assert_eq!(saturated.begins(), u64::MAX);
        assert_eq!(saturated.begun_outcomes_conserve(), None);
        assert_eq!(saturated.conservation_holds(), None);

        counters.begins.store(0, Ordering::Relaxed);
        assert!(
            counters.snapshot().is_saturated(),
            "once an event is unrepresentable, later values remain inconclusive"
        );

        let overflow = PidMigrationObservation {
            saturated: false,
            begins: u64::MAX,
            destination_activations: u64::MAX,
            abandonments: 1,
            ..PidMigrationObservation::default()
        };
        assert_eq!(overflow.begun_outcomes_conserve(), None);
        assert_eq!(overflow.conservation_holds(), None);
    }

    #[test]
    fn abandoned_fresh_reservation_restores_admission_without_publication() {
        let directory = directory(1);
        let control = Arc::new(TraceLifecycleControl::new(1));
        let mut owners = control.try_set_owners(1).expect("actual standalone owner");
        directory.bind_trace_lifecycle(&control);
        let first = directory.reserve_fresh().expect("first reservation");
        let first_pid = first.pid().clone();

        assert!(!directory.live_set.contains(&first_pid));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit
        );

        let control_reservation = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("control request"));
        let request = control.request().expect("exact pause coordinate");
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::Lifecycle(TraceLifecycleRefusal::Busy)
        );
        assert!(
            !owners[0].acknowledge(&request),
            "the private original still owes publication or rollback"
        );
        drop(first);
        assert!(owners[0].acknowledge(&request));
        let exclusive = control_reservation
            .try_exclusive()
            .unwrap_or_else(|_| panic!("rollback restored admission"));
        assert!(!directory.live_set.contains(&first_pid));
        exclusive.release();
        let mut replacement = directory
            .reserve_fresh()
            .expect("dropping the candidate restores its +P slot");
        assert_ne!(replacement.pid(), &first_pid, "abandoned PIDs are burned");
        let pid = replacement.pid().clone();
        let generation = replacement
            .prepare_publication(None, PublicationPhase::Active)
            .expect("same private publication");
        assert!(replacement.try_publish());
        let generation_claim = replacement
            .take_published_generation_claim()
            .expect("replacement publication mints one resident claim");
        drop(replacement);
        let blocked = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("close exclusion"));
        let generation_claim = match directory.claim_resident_close(generation_claim, &pid) {
            Err((PidReserveError::Lifecycle(TraceLifecycleRefusal::Busy), claim)) => claim,
            _ => panic!("busy lifecycle admission retains the original claim"),
        };
        assert_eq!(
            directory.directory_generation(&pid),
            Some(generation),
            "refused close preserves the original live publication"
        );
        drop(blocked);
        let closing = directory
            .claim_resident_close(generation_claim, &pid)
            .unwrap_or_else(|_| panic!("ordinary close is admitted"));
        let exclusion = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("accepted close drains"));
        let request = control.request().expect("exact close boundary");
        assert!(
            !owners[0].acknowledge(&request),
            "Closing retains the original admission"
        );
        assert!(closing.finish(), "same exact owner publishes Dead once");
        assert!(owners[0].acknowledge(&request));
        exclusion
            .try_exclusive()
            .unwrap_or_else(|_| panic!("physical close completed"))
            .release();
        assert!(!directory.live_set.contains(&pid));
    }

    #[test]
    fn publication_joins_visibility_and_process_admission() {
        let directory = directory(1);
        let mut reservation = directory.reserve_fresh().expect("fresh reservation");
        let pid = reservation.pid().clone();
        let generation = reservation
            .prepare_publication(None, PublicationPhase::Active)
            .expect("publication record");

        assert_eq!(reservation.generation(), Some(generation));
        assert!(!directory.live_set.contains(&pid));
        reservation.publish();
        assert!(directory.live_set.contains(&pid));
        assert_eq!(directory.live_set.generation(&pid), Some(generation));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit
        );

        assert!(directory.remove(&pid));
        assert!(directory.reserve_fresh().is_ok());
    }

    #[test]
    fn pending_spawn_activates_in_place_without_changing_generation() {
        let directory = directory(2);
        let mut reservation = directory.reserve_fresh().expect("fresh reservation");
        let pid = reservation.pid().clone();
        let generation = reservation
            .prepare_publication(None, PublicationPhase::PendingSpawn)
            .expect("pending publication");
        assert!(reservation.try_publish());
        let mut claim = reservation
            .take_published_generation_claim()
            .expect("pending publication mints a generation claim");

        let mut other = directory.reserve_fresh().expect("second reservation");
        let other_pid = other.pid().clone();
        let other_generation = other
            .prepare_publication(None, PublicationPhase::Active)
            .expect("second publication");
        other.publish();

        assert!(directory.live_set.contains(&pid));
        assert_eq!(
            directory
                .prepare_pending_spawn_activation(&mut claim, &pid, other_generation)
                .err(),
            Some(PidActivationError::StaleGeneration)
        );
        let activation = directory
            .prepare_pending_spawn_activation(&mut claim, &pid, generation)
            .expect("the exact pending generation prepares activation");
        activation.publish();
        assert_eq!(directory.live_set.generation(&pid), Some(generation));
        assert_eq!(
            directory
                .prepare_pending_spawn_activation(&mut claim, &pid, generation)
                .err(),
            Some(PidActivationError::NotPendingSpawn),
            "activation is exact and one-shot rather than idempotent by pid"
        );
        assert!(directory.remove(&pid));
        assert!(directory.remove(&other_pid));
    }

    #[test]
    fn existing_reservation_rejects_foreign_pid_authority() {
        let directory = directory(1);
        let foreign = VmIdentityDomain::new()
            .mint_pid(1, 0)
            .expect("foreign test PID");

        assert_eq!(
            directory.reserve_existing(foreign).unwrap_err(),
            PidReserveError::ForeignPid
        );
        assert!(directory.reserve_fresh().is_ok());
    }
}
