//! Joined fresh-PID allocation, admission, and publication authority.
//!
//! A [`PidDirectory`] is shared by every scheduler and host adapter in one VM.
//! It is the only production owner which may combine a process-bound PID with
//! a `+P` reservation and a stable publication generation. Identity-only PID
//! minting remains available through the contained generator for source-erased
//! host probes, but it cannot publish a process.

use std::sync::Arc;

use dreamvm_term::{Pid, VmIdentityDomain};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::inbox::InboxProducer;
use crate::inbox_directory::InboxDirectory;
#[cfg(feature = "test-observability")]
use crate::live_set::LifecycleObservation;
#[cfg(feature = "test-observability")]
use crate::live_set::RouteMigrationAbandonment;
use crate::live_set::{
    ClosingProcessPublication, DirectoryGeneration, PendingSpawnActivationError,
    PreparedInitialRoute, PreparedPendingSpawnActivation, PreparedProcessPublication,
    PreparedRouteMigrationActivation, PreparedRouteMigrationRestoration, PublicationPhase,
    ResolvedRoute, ResolvedRoutePhase, RouteEpoch, RouteMigrationError, RouteUpdateError,
    SharedLiveSet, StartedRouteMigration, new_shared,
};
use crate::pid_gen::{PidAllocationError, PidGenerator};
use crate::process_limit::{ProcessAdmission, ProcessAdmissionReservation};

/// One VM's joined process-birth authority.
#[doc(hidden)]
pub struct PidDirectory {
    identity_domain: VmIdentityDomain,
    pid_gen: Arc<PidGenerator>,
    admission: Arc<ProcessAdmission>,
    live_set: SharedLiveSet,
    #[cfg(feature = "test-observability")]
    migration_counters: PidMigrationCounters,
}

/// Infallible final directory half of one scheduler-set route adoption.
#[doc(hidden)]
#[must_use = "an initial route remains absent until its resident adopts it"]
pub struct PreparedRuntimeInitialRoute<'a> {
    prepared: PreparedInitialRoute<'a>,
}

impl PreparedRuntimeInitialRoute<'_> {
    /// Publish the directory route after the resident slot adopted its epoch.
    #[doc(hidden)]
    pub fn publish(self) {
        self.prepared.publish();
    }
}

impl PidDirectory {
    pub(crate) fn new(
        identity_domain: VmIdentityDomain,
        pid_gen: Arc<PidGenerator>,
        process_limit: u32,
    ) -> Arc<Self> {
        Arc::new(Self {
            live_set: new_shared(identity_domain.clone()),
            identity_domain,
            pid_gen,
            admission: Arc::new(ProcessAdmission::new(process_limit)),
            #[cfg(feature = "test-observability")]
            migration_counters: PidMigrationCounters::default(),
        })
    }

    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            identity_domain,
            pid_gen,
            admission,
            live_set,
            #[cfg(feature = "test-observability")]
            migration_counters,
        } = self;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Arc<PidGenerator> = pid_gen;
        let _: &Arc<ProcessAdmission> = admission;
        let _: &SharedLiveSet = live_set;
        #[cfg(feature = "test-observability")]
        let _: &PidMigrationCounters = migration_counters;
        let _: fn(&PidGenerator) = PidGenerator::assert_gc_field_contract;
        let _: fn(&ProcessAdmission) = ProcessAdmission::assert_gc_field_contract;
        // Route movement remains an inactive, process-private precursor until
        // a later resident-owner cutover can consume it. Retain compile-time
        // coverage without publishing a capability facade outside this crate.
        let _ = Self::begin_migration;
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
        })
    }

    pub(crate) fn live_set(&self) -> SharedLiveSet {
        Arc::clone(&self.live_set)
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

    /// Return the exact generation of an already-published local PID.
    #[doc(hidden)]
    pub fn directory_generation(&self, pid: &Pid) -> Option<DirectoryGeneration> {
        self.live_set.generation(pid)
    }

    /// Prevalidate one exact already-live row for joined scheduler adoption.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn prepare_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<PreparedRuntimeInitialRoute<'_>, PidRouteUpdateError> {
        self.live_set
            .prepare_initial_route(pid, generation, home, producer)
            .map(|prepared| PreparedRuntimeInitialRoute { prepared })
            .map_err(Into::into)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
    ) -> Result<PreparedRuntimeInitialRoute<'_>, PidRouteUpdateError> {
        self.live_set
            .prepare_initial_route(pid, generation, home)
            .map(|prepared| PreparedRuntimeInitialRoute { prepared })
            .map_err(Into::into)
    }

    /// Fill the initial route of one already-live directory generation once.
    ///
    /// This is the single-step form of [`Self::prepare_initial_route`] for
    /// assembly paths that seat no resident between prevalidation and
    /// publication. It exists only for residents created before scheduler-set
    /// assembly enables cross-scheduler routing, and it cannot create liveness,
    /// accept a stale generation, or overwrite an existing route.
    ///
    /// # Errors
    ///
    /// Returns [`PidRouteUpdateError`] when routing is disabled or the PID,
    /// generation, lifecycle phase, producer, or empty-route precondition does
    /// not match.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn seed_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<(), PidRouteUpdateError> {
        self.prepare_initial_route(pid, generation, home, producer)
            .map(PreparedRuntimeInitialRoute::publish)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn seed_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
    ) -> Result<(), PidRouteUpdateError> {
        self.prepare_initial_route(pid, generation, home)
            .map(PreparedRuntimeInitialRoute::publish)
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
    pub fn resolve_route(&self, pid: &Pid) -> Result<ResolvedPidRoute, PidMigrationError> {
        let result = self
            .live_set
            .resolve_route(pid)
            .map(|route| ResolvedPidRoute::from_route(pid.clone(), route))
            .map_err(Into::into);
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

    /// Begin one exact visible-phase route transition to `Moving(e + 1)`.
    ///
    /// Every field of the complete observational resolution is revalidated
    /// under the PID shard. This process-private precursor is not resident
    /// ownership authority. Abandonment restores the exact source phase.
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
    #[doc(hidden)]
    pub(crate) fn begin_migration(
        self: &Arc<Self>,
        resolved: ResolvedPidRoute,
        destination: usize,
    ) -> Result<PidMigration, PidMigrationError> {
        #[cfg(feature = "test-observability")]
        self.migration_counters.record_attempt();

        let result = match resolved.into_route() {
            Err(error) => Err(error),
            Ok((pid, _resolved)) if pid.local_parts(&self.identity_domain).is_none() => {
                Err(PidMigrationError::ForeignPid)
            }
            Ok((pid, resolved)) => self
                .live_set
                .begin_route_migration(&pid, &resolved, destination)
                .map_err(Into::into)
                .map(|migration| PidMigration {
                    owner: Arc::clone(self),
                    pid,
                    migration,
                    active: true,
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
        result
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

    #[cfg(any(test, feature = "fault-inject"))]
    pub(crate) fn admitted_count(&self) -> u32 {
        self.admission.count()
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
    /// This observer-only constructor lets an owning-crate test exercise an
    /// exact close token without manufacturing a second resident in a
    /// [`ProcessTable`](crate::ProcessTable). Ordinary builds expose no such
    /// direct publication surface.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn publish_observation_fixture(
        self: &Arc<Self>,
    ) -> Result<(Pid, DirectoryGeneration), PidReserveError> {
        let mut reservation = self.reserve_fresh()?;
        let pid = reservation.pid().clone();
        let generation = reservation.prepare_publication(None, PublicationPhase::Active)?;
        reservation.publish();
        Ok((pid, generation))
    }

    pub(crate) fn begin_close(self: &Arc<Self>, pid: &Pid) -> Option<ClosingPid> {
        self.begin_close_exact(pid, None, true)
    }

    pub(crate) fn begin_close_for_vm_halt(self: &Arc<Self>, pid: &Pid) -> Option<ClosingPid> {
        self.begin_close_exact(pid, None, false)
    }

    /// Claim terminal publication for one exact scheduler resident generation.
    #[doc(hidden)]
    pub fn claim_resident_close(
        self: &Arc<Self>,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> Option<ResidentCloseClaim> {
        self.begin_close_exact(pid, Some(generation), true)
            .map(|inner| ResidentCloseClaim { inner })
    }

    /// Claim terminal publication for one exact resident during VM halt.
    ///
    /// This differs from an ordinary close only in suppressing resource
    /// notification from the directory transition. The scheduler still owns
    /// payload destruction and publishes `Dead` through the returned token.
    #[doc(hidden)]
    pub fn claim_resident_close_for_vm_halt(
        self: &Arc<Self>,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> Option<ResidentCloseClaim> {
        self.begin_close_exact(pid, Some(generation), false)
            .map(|inner| ResidentCloseClaim { inner })
    }

    fn begin_close_exact(
        self: &Arc<Self>,
        pid: &Pid,
        generation: Option<DirectoryGeneration>,
        notify_resources: bool,
    ) -> Option<ClosingPid> {
        self.live_set
            .begin_close(pid, generation, notify_resources)
            .map(|inner| ClosingPid {
                owner: Arc::clone(self),
                inner: Some(inner),
            })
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
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> Result<PendingSpawnActivation<'_>, PidActivationError> {
        self.live_set
            .prepare_pending_spawn_activation(pid, generation)
            .map(|inner| PendingSpawnActivation {
                inner,
                pid: pid.clone(),
            })
            .map_err(Into::into)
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

    /// Carry an ungenerationed close authority as the terminal claim.
    ///
    /// The exit walk opens its close under the alias write lock, before it
    /// knows which physical owner completes the cleanup. Wrapping the
    /// authority here lets the owner-agnostic walk hand the same move-only
    /// token to either owner's terminal step.
    pub(crate) fn from_closing(inner: ClosingPid) -> Self {
        Self { inner }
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
    fn from_route(pid: Pid, route: ResolvedRoute) -> Self {
        let state = match route.phase {
            ResolvedRoutePhase::PendingSpawn { home } => ResolvedPidRouteState::PendingSpawn {
                home: usize::from(home),
            },
            ResolvedRoutePhase::Active { home } => ResolvedPidRouteState::Active {
                home: usize::from(home),
            },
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

    /// Exhaustive visible phase selected by the arrival cell.
    #[must_use]
    pub const fn state(&self) -> ResolvedPidRouteState {
        self.state
    }

    /// Stable producer selected by the same coherent arrival-cell read.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[must_use]
    pub fn producer(&self) -> &Arc<InboxProducer> {
        self.route.producer()
    }

    /// Lazily install or retrieve the selected ingress for this still-current route.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn open_arrival_ingress(&self) -> Result<Arc<crate::ArrivalIngress>, PidMigrationError> {
        self.route.open_arrival_ingress().map_err(Into::into)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn same_arrival_ingress(&self, ingress: &Arc<crate::ArrivalIngress>) -> bool {
        self.route.same_arrival_ingress(ingress)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn same_arrival_cell(&self, other: &Self) -> bool {
        self.route.same_cell(&other.route)
    }
}

impl std::fmt::Debug for ResolvedPidRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("ResolvedPidRoute");
        debug.field("key", &self.key).field("state", &self.state);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        debug.field("producer", &Arc::as_ptr(self.route.producer()));
        debug.finish()
    }
}

impl PartialEq for ResolvedPidRoute {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.state == other.state && self.route.same_cell(&other.route)
    }
}

impl Eq for ResolvedPidRoute {}

/// A declined route movement, activation, or restoration.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PidMigrationError {
    /// The requested PID belongs to another VM.
    ForeignPid,
    /// Cross-scheduler routes are not enabled.
    RoutesDisabled,
    /// The exact PID no longer has a live publication.
    NotLive,
    /// The live generation has no cross-scheduler route.
    MissingRoute,
    /// Only a visible pending-spawn or active route can begin movement.
    NotActive,
    /// The directory generation changed after observation.
    StaleGeneration,
    /// The route epoch changed after observation.
    StaleEpoch,
    /// The source home changed after observation.
    StaleSource,
    /// The prepared movement's destination no longer matches.
    StaleDestination,
    /// Source and destination are the same scheduler home.
    SameDestination,
    /// A scheduler home cannot be represented by the checked u16 topology.
    HomeOutOfRange,
    /// The route epoch reached its terminal value and cannot advance.
    RouteEpochExhausted,
    /// Selected movement is excluded once a cross-owner ingress exists.
    #[cfg(feature = "term-heap-kernel-migration")]
    ArrivalIngressInstalled,
    /// The packed route state failed total validation.
    CorruptState,
}

impl From<RouteMigrationError> for PidMigrationError {
    fn from(value: RouteMigrationError) -> Self {
        match value {
            RouteMigrationError::ForeignPid => Self::ForeignPid,
            RouteMigrationError::RoutesDisabled => Self::RoutesDisabled,
            RouteMigrationError::NotLive => Self::NotLive,
            RouteMigrationError::MissingRoute => Self::MissingRoute,
            RouteMigrationError::NotActive => Self::NotActive,
            RouteMigrationError::StaleGeneration => Self::StaleGeneration,
            RouteMigrationError::StaleEpoch => Self::StaleEpoch,
            RouteMigrationError::StaleSource => Self::StaleSource,
            RouteMigrationError::StaleDestination => Self::StaleDestination,
            RouteMigrationError::SameDestination => Self::SameDestination,
            RouteMigrationError::HomeOutOfRange => Self::HomeOutOfRange,
            RouteMigrationError::RouteEpochExhausted => Self::RouteEpochExhausted,
            #[cfg(feature = "term-heap-kernel-migration")]
            RouteMigrationError::ArrivalIngressInstalled => Self::ArrivalIngressInstalled,
            RouteMigrationError::CorruptState => Self::CorruptState,
        }
    }
}

impl std::fmt::Display for PidMigrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::ForeignPid => "the pid belongs to another VM",
            Self::RoutesDisabled => "cross-scheduler routes are disabled",
            Self::NotLive => "the pid has no live directory generation",
            Self::MissingRoute => "the live pid has no cross-scheduler route",
            Self::NotActive => "the exact route is not in a movable visible phase",
            Self::StaleGeneration => "the observed directory generation is stale",
            Self::StaleEpoch => "the observed route epoch is stale",
            Self::StaleSource => "the observed source home is stale",
            Self::StaleDestination => "the movement destination is stale",
            Self::SameDestination => "source and destination homes are identical",
            Self::HomeOutOfRange => "the scheduler home exceeds the u16 route topology",
            Self::RouteEpochExhausted => "the route epoch is exhausted",
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ArrivalIngressInstalled => "selected arrival ingress prevents route movement",
            Self::CorruptState => "the packed route state is invalid",
        };
        f.write_str(message)
    }
}

impl std::error::Error for PidMigrationError {}

/// Process-private precursor for one exact route movement.
#[doc(hidden)]
#[must_use = "a begun migration must be activated, restored, or abandoned"]
pub(crate) struct PidMigration {
    owner: Arc<PidDirectory>,
    pid: Pid,
    migration: StartedRouteMigration,
    active: bool,
}

impl PidMigration {
    /// Exact PID being moved.
    #[must_use]
    pub(crate) fn pid(&self) -> &Pid {
        &self.pid
    }

    /// Exact directory generation retained by this movement.
    #[must_use]
    pub(crate) fn generation(&self) -> DirectoryGeneration {
        self.migration.generation
    }

    /// Epoch published when this movement entered `Moving`.
    #[must_use]
    pub(crate) fn epoch(&self) -> RouteEpoch {
        self.migration.epoch
    }

    /// Validated source scheduler home.
    #[must_use]
    pub(crate) fn source(&self) -> usize {
        usize::from(self.migration.source)
    }

    /// Validated destination scheduler home.
    #[must_use]
    pub(crate) fn destination(&self) -> usize {
        usize::from(self.migration.destination)
    }

    /// Prepare the exact phase-preserving `Moving -> destination` transition
    /// while pinning its shard.
    ///
    /// The destination must seat the resident privately before consuming the
    /// returned token. Dropping the token leaves this capability active and
    /// the route in `Moving`; dropping the precursor restores the exact source
    /// phase and retains process admission.
    ///
    /// # Errors
    ///
    /// Returns [`PidMigrationError`] if another terminal transition already
    /// removed or changed the exact movement.
    pub(crate) fn prepare_activation(
        &mut self,
    ) -> Result<PreparedPidMigrationActivation<'_>, PidMigrationError> {
        let inner = self
            .owner
            .live_set
            .prepare_route_migration_activation(&self.pid, &self.migration)
            .map_err(PidMigrationError::from);
        #[cfg(feature = "test-observability")]
        if matches!(inner, Err(PidMigrationError::CorruptState)) {
            self.owner.migration_counters.mark_inconclusive();
        }
        let inner = inner?;
        Ok(PreparedPidMigrationActivation {
            inner,
            active: &mut self.active,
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
    pub(crate) fn prepare_source_restoration(
        &mut self,
    ) -> Result<PreparedPidMigrationRestoration<'_>, PidMigrationError> {
        let inner = self
            .owner
            .live_set
            .prepare_route_migration_restoration(&self.pid, &self.migration)
            .map_err(PidMigrationError::from);
        #[cfg(feature = "test-observability")]
        if matches!(inner, Err(PidMigrationError::CorruptState)) {
            self.owner.migration_counters.mark_inconclusive();
        }
        let inner = inner?;
        Ok(PreparedPidMigrationRestoration {
            inner,
            active: &mut self.active,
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
        if !self.active {
            return;
        }
        let abandonment = self
            .owner
            .live_set
            .abandon_route_migration(&self.pid, &self.migration);
        #[cfg(not(feature = "test-observability"))]
        let _ = abandonment;
        #[cfg(feature = "test-observability")]
        self.owner
            .migration_counters
            .record_abandonment(abandonment);
    }
}

/// Exact activation tail for a begun route movement.
#[doc(hidden)]
#[must_use = "a prepared migration remains Moving until published"]
pub(crate) struct PreparedPidMigrationActivation<'a> {
    inner: PreparedRouteMigrationActivation<'a>,
    active: &'a mut bool,
    #[cfg(feature = "test-observability")]
    counters: &'a PidMigrationCounters,
}

impl PreparedPidMigrationActivation<'_> {
    /// Publish the exact source phase at the destination route.
    pub(crate) fn publish(self) {
        self.inner.publish();
        *self.active = false;
        #[cfg(feature = "test-observability")]
        self.counters.record_destination_activation();
    }
}

/// Exact source-restoration tail for a begun route movement.
#[doc(hidden)]
#[must_use = "a prepared migration remains Moving until restored"]
pub(crate) struct PreparedPidMigrationRestoration<'a> {
    inner: PreparedRouteMigrationRestoration<'a>,
    active: &'a mut bool,
    #[cfg(feature = "test-observability")]
    counters: &'a PidMigrationCounters,
}

impl PreparedPidMigrationRestoration<'_> {
    /// Publish the exact source phase at the retained source route.
    pub(crate) fn publish(self) {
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
    abandonment_source_restorations: std::sync::atomic::AtomicU64,
    abandonment_already_settled: std::sync::atomic::AtomicU64,
    abandonment_inconclusive: std::sync::atomic::AtomicU64,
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

    fn record_abandonment(&self, abandonment: RouteMigrationAbandonment) {
        self.increment(&self.abandonments);
        match abandonment {
            RouteMigrationAbandonment::RestoredSource => {
                self.increment(&self.abandonment_source_restorations);
            }
            RouteMigrationAbandonment::AlreadySettled => {
                self.increment(&self.abandonment_already_settled);
            }
            RouteMigrationAbandonment::Inconclusive => {
                self.increment(&self.abandonment_inconclusive);
                self.mark_inconclusive();
            }
        }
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
            abandonment_source_restorations: self
                .abandonment_source_restorations
                .load(Ordering::Relaxed),
            abandonment_already_settled: self.abandonment_already_settled.load(Ordering::Relaxed),
            abandonment_inconclusive: self.abandonment_inconclusive.load(Ordering::Relaxed),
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
    abandonment_source_restorations: u64,
    abandonment_already_settled: u64,
    abandonment_inconclusive: u64,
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
    pub const fn abandonment_source_restorations(self) -> u64 {
        self.abandonment_source_restorations
    }
    pub const fn abandonment_already_settled(self) -> u64 {
        self.abandonment_already_settled
    }
    pub const fn abandonment_inconclusive(self) -> u64 {
        self.abandonment_inconclusive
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
        let Some(abandonment_outcomes) = self
            .abandonment_source_restorations
            .checked_add(self.abandonment_already_settled)
        else {
            return None;
        };
        let Some(abandonment_outcomes) =
            abandonment_outcomes.checked_add(self.abandonment_inconclusive)
        else {
            return None;
        };
        Some(
            self.attempts == attempt_outcomes
                && self.begins == move_outcomes
                && self.abandonments == abandonment_outcomes,
        )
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
}

/// Failure to seed or update one exact PID-directory generation's route.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PidRouteUpdateError {
    /// The PID does not belong to this directory's VM identity domain.
    ForeignPid,
    /// The exact local PID has no published directory record.
    NotLive,
    /// The one-shot initial route was already filled.
    RouteAlreadyPresent,
    /// The supplied directory generation no longer names the live record.
    StaleGeneration,
    /// A retry supplied a producer other than the one already installed.
    StaleProducer,
    /// Cross-scheduler routes have not been enabled for this VM.
    RoutesDisabled,
    /// A scheduler home cannot be represented by the checked u16 topology.
    HomeOutOfRange,
    /// The packed route state failed total validation.
    CorruptState,
}

/// Failure to bind activation to one exact pending-spawn directory cell.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PidActivationError {
    /// The PID does not belong to this directory's VM identity domain.
    ForeignPid,
    /// The exact local PID has no published directory record.
    NotLive,
    /// The supplied generation does not name the current record.
    StaleGeneration,
    /// The exact generation is not in `PendingSpawn`.
    NotPendingSpawn,
    /// The packed route state failed total validation.
    CorruptState,
}

impl From<PendingSpawnActivationError> for PidActivationError {
    fn from(value: PendingSpawnActivationError) -> Self {
        match value {
            PendingSpawnActivationError::ForeignPid => Self::ForeignPid,
            PendingSpawnActivationError::NotLive => Self::NotLive,
            PendingSpawnActivationError::StaleGeneration => Self::StaleGeneration,
            PendingSpawnActivationError::NotPendingSpawn => Self::NotPendingSpawn,
            PendingSpawnActivationError::CorruptState => Self::CorruptState,
        }
    }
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

impl std::fmt::Display for PidRouteUpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::ForeignPid => "the pid belongs to a different VM identity domain",
            Self::NotLive => "the pid has no live directory generation",
            Self::RouteAlreadyPresent => "the live pid already has a route",
            Self::StaleGeneration => "the supplied directory generation is stale",
            Self::StaleProducer => "the route update supplied a stale inbox producer",
            Self::RoutesDisabled => "cross-scheduler routes are disabled",
            Self::HomeOutOfRange => "the scheduler home exceeds the u16 route topology",
            Self::CorruptState => "the packed route state is invalid",
        };
        f.write_str(message)
    }
}

impl std::error::Error for PidRouteUpdateError {}

impl From<RouteUpdateError> for PidRouteUpdateError {
    fn from(value: RouteUpdateError) -> Self {
        match value {
            RouteUpdateError::ForeignPid => Self::ForeignPid,
            RouteUpdateError::NotLive => Self::NotLive,
            RouteUpdateError::RouteAlreadyPresent => Self::RouteAlreadyPresent,
            RouteUpdateError::StaleGeneration => Self::StaleGeneration,
            RouteUpdateError::StaleProducer => Self::StaleProducer,
            RouteUpdateError::RoutesDisabled => Self::RoutesDisabled,
            RouteUpdateError::HomeOutOfRange => Self::HomeOutOfRange,
            RouteUpdateError::CorruptState => Self::CorruptState,
        }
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

    /// Attempt the prepared directory publication without consuming rollback
    /// authority on failure.
    ///
    /// A false result leaves the private directory cell and `+P` reservation
    /// armed. The caller can first roll back any concrete resident and
    /// attachment seats, then let this reservation remove the private cell and
    /// restore `+P`.
    pub(crate) fn try_publish(&mut self) -> bool {
        if self.admission.is_none() {
            return false;
        }
        let Some(publication) = self.publication.as_mut() else {
            return false;
        };
        if !publication.try_publish() {
            return false;
        }
        let Some(admission) = self.admission.take() else {
            return false;
        };
        admission.commit();
        true
    }

    /// Publish the prepared directory generation and transfer `+P` ownership
    /// to the live directory entry.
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use dreamvm_term::Term;
    use proptest::prelude::*;

    use crate::pid_route::classify_re_resolution;

    fn directory(limit: u32) -> Arc<PidDirectory> {
        let domain = VmIdentityDomain::new();
        PidDirectory::new(domain, Arc::new(PidGenerator::new()), limit)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn publish_routed(
        directory: &Arc<PidDirectory>,
        home: usize,
        phase: PublicationPhase,
    ) -> (Pid, DirectoryGeneration, Arc<InboxProducer>) {
        directory.enable_inbox_routes();
        let mut reservation = directory.reserve_fresh().expect("fresh reservation");
        let pid = reservation.pid().clone();
        let producer = crate::inbox::Inbox::new().producer();
        let generation = reservation
            .prepare_publication(Some((home, Arc::clone(&producer))), phase)
            .expect("routed publication");
        reservation.publish();
        (pid, generation, producer)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn publish_routed(
        directory: &Arc<PidDirectory>,
        home: usize,
        phase: PublicationPhase,
    ) -> (Pid, DirectoryGeneration, ()) {
        directory.enable_inbox_routes();
        let mut reservation = directory.reserve_fresh().expect("fresh reservation");
        let pid = reservation.pid().clone();
        let generation = reservation
            .prepare_publication(Some(home), phase)
            .expect("routed publication");
        reservation.publish();
        (pid, generation, ())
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
        let (pid, generation, _) = publish_routed(&directory, 3, PublicationPhase::PendingSpawn);
        let pending = directory.resolve_route(&pid).expect("pending route");
        directory
            .prepare_pending_spawn_activation(&pid, generation)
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn route_re_resolution_rejects_replacement_generation_and_moving() {
        let replacement = directory(1);
        let (pid, _, _) = publish_routed(&replacement, 0, PublicationPhase::Active);
        let old = replacement.resolve_route(&pid).expect("old generation");
        let old_generation = old.key().directory_generation();
        assert!(replacement.remove(&pid));
        assert_eq!(
            replacement.reserve_existing(pid.clone()).unwrap_err(),
            PidReserveError::Publication,
            "a pinned Dead generation blocks same-key reuse"
        );
        drop(old);
        let mut reservation = replacement
            .reserve_existing(pid.clone())
            .expect("replacement generation");
        let producer = crate::inbox::Inbox::new().producer();
        reservation
            .prepare_publication(Some((1, producer)), PublicationPhase::Active)
            .expect("replacement route");
        reservation.publish();
        let mut stale = replacement.resolve_route(&pid).expect("replacement route");
        stale.key.directory_generation = old_generation;
        assert_eq!(
            replacement.re_resolve_route(&stale),
            crate::PidRouteRelation::StaleGeneration
        );

        let moving = directory(1);
        let (pid, _, _) = publish_routed(&moving, 0, PublicationPhase::Active);
        let observed = moving.resolve_route(&pid).expect("active route");
        let mut movement = moving
            .begin_migration(observed.clone(), 1)
            .expect("test movement");
        assert_eq!(
            moving.re_resolve_route(&observed),
            crate::PidRouteRelation::UnexpectedMoving
        );
        movement
            .prepare_source_restoration()
            .expect("restore test movement")
            .publish();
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn route_re_resolution_rejects_beam_equal_nonlocal_pid_provenance() {
        let directory = directory(1);
        let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let observed = directory.resolve_route(&pid).expect("active route");

        let foreign_domain = VmIdentityDomain::new();
        let foreign = foreign_domain
            .mint_pid(pid.id(), pid.serial())
            .expect("visible-equal foreign PID");
        assert_eq!(foreign, pid, "BEAM values intentionally compare equal");
        assert!(
            foreign.exact_local_identity_key() != pid.exact_local_identity_key(),
            "independent VM domains retain distinct exact identity keys"
        );
        let mut foreign_route = observed.clone();
        foreign_route.key.pid = foreign;
        assert_eq!(
            directory.re_resolve_route(&foreign_route),
            crate::PidRouteRelation::CorruptTransition
        );
        assert_eq!(
            classify_re_resolution(&observed, Ok(foreign_route.clone())),
            crate::PidRouteRelation::CorruptTransition
        );
        assert_eq!(
            crate::RoutedPidSignal::new(
                foreign_route,
                dreamvm_resources::cross_sched::CrossSchedSignal::Wake {
                    target: pid.clone(),
                },
            )
            .unwrap_err(),
            crate::RoutedPidSignalError::TargetMismatch
        );

        let external = Pid::external(pid.to_erly());
        assert_eq!(external, pid, "the external projection is BEAM-equal");
        assert!(external.exact_local_identity_key().is_none());
        let mut external_route = observed.clone();
        external_route.key.pid = external;
        assert_eq!(
            directory.re_resolve_route(&external_route),
            crate::PidRouteRelation::CorruptTransition
        );
        assert_eq!(
            classify_re_resolution(&observed, Ok(external_route.clone())),
            crate::PidRouteRelation::CorruptTransition
        );
        assert_eq!(
            classify_re_resolution(&external_route, Ok(observed.clone())),
            crate::PidRouteRelation::CorruptTransition
        );
        assert_eq!(
            crate::RoutedPidSignal::new(
                external_route,
                dreamvm_resources::cross_sched::CrossSchedSignal::Wake { target: pid },
            )
            .unwrap_err(),
            crate::RoutedPidSignalError::TargetMismatch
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn exact_movement_advances_epoch_and_preserves_cell_route_and_admission() {
        let directory = directory(1);
        let routes = directory.enable_inbox_routes();
        let (pid, generation, producer) = publish_routed(&directory, 2, PublicationPhase::Active);
        let resolved = directory
            .resolve_route(&pid)
            .expect("active route resolution");
        let cell = directory.live_set.arrival_cell_identity(&pid).unwrap();
        assert_eq!(resolved.key().pid(), &pid);
        assert_eq!(resolved.key().directory_generation(), generation);
        assert_eq!(resolved.key().route_epoch(), RouteEpoch::INITIAL);
        assert_eq!(resolved.state(), ResolvedPidRouteState::Active { home: 2 });
        assert!(Arc::ptr_eq(resolved.producer(), &producer));

        let mut migration = directory
            .begin_migration(resolved, 7)
            .expect("exact active route begins moving");
        assert_eq!(migration.pid(), &pid);
        assert_eq!(migration.generation(), generation);
        assert_eq!(migration.epoch().get(), 2);
        assert_eq!(migration.source(), 2);
        assert_eq!(migration.destination(), 7);
        assert_eq!(
            directory
                .resolve_route(&pid)
                .expect("moving observation")
                .state(),
            ResolvedPidRouteState::Moving {
                source: 2,
                destination: 7,
                source_phase: ResolvedPidRouteSourcePhase::Active,
            }
        );
        let (moving_home, moving_producer) = routes.get(&pid).expect("stable moving route");
        assert_eq!(moving_home, 2);
        assert!(Arc::ptr_eq(&moving_producer, &producer));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit,
            "movement retains the one admitted process"
        );

        migration
            .prepare_activation()
            .expect("exact destination activation prepares")
            .publish();
        drop(migration);
        let active = directory
            .resolve_route(&pid)
            .expect("destination active route");
        assert_eq!(active.key().route_epoch().get(), 2);
        assert_eq!(active.state(), ResolvedPidRouteState::Active { home: 7 });
        assert_eq!(directory.live_set.arrival_cell_identity(&pid), Some(cell));
        let (home, found) = routes.get(&pid).expect("destination route");
        assert_eq!(home, 7);
        assert!(Arc::ptr_eq(&found, &producer));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit,
            "activation neither releases nor duplicates +P"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn exact_source_restoration_retains_incremented_epoch_and_admission() {
        let directory = directory(1);
        let routes = directory.enable_inbox_routes();
        let (pid, generation, producer) = publish_routed(&directory, 6, PublicationPhase::Active);
        let resolved = directory.resolve_route(&pid).unwrap();
        let mut migration = directory.begin_migration(resolved, 9).unwrap();

        migration
            .prepare_source_restoration()
            .expect("exact source restoration prepares")
            .publish();
        drop(migration);

        let restored = directory.resolve_route(&pid).unwrap();
        assert_eq!(restored.key().directory_generation(), generation);
        assert_eq!(restored.key().route_epoch().get(), 2);
        assert_eq!(restored.state(), ResolvedPidRouteState::Active { home: 6 });
        assert!(Arc::ptr_eq(restored.producer(), &producer));
        assert_eq!(routes.get(&pid).unwrap().0, 6);
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit,
            "restoration retains the admitted process"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn pending_spawn_movement_preserves_phase_at_destination() {
        let directory = directory(1);
        let (pid, generation, producer) =
            publish_routed(&directory, 2, PublicationPhase::PendingSpawn);
        let mut migration = directory
            .begin_migration(directory.resolve_route(&pid).unwrap(), 7)
            .expect("pending publication can move before activation");

        assert_eq!(
            directory.resolve_route(&pid).unwrap().state(),
            ResolvedPidRouteState::Moving {
                source: 2,
                destination: 7,
                source_phase: ResolvedPidRouteSourcePhase::PendingSpawn,
            }
        );
        migration.prepare_activation().unwrap().publish();
        drop(migration);

        let destination = directory.resolve_route(&pid).unwrap();
        assert_eq!(destination.key().route_epoch().get(), 2);
        assert_eq!(
            destination.state(),
            ResolvedPidRouteState::PendingSpawn { home: 7 }
        );
        assert!(Arc::ptr_eq(destination.producer(), &producer));
        directory
            .prepare_pending_spawn_activation(&pid, generation)
            .unwrap()
            .publish();
        assert_eq!(
            directory.resolve_route(&pid).unwrap().state(),
            ResolvedPidRouteState::Active { home: 7 }
        );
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
    fn pending_spawn_abandonment_restores_source_without_releasing_admission() {
        let directory = directory(1);
        let (pid, _, _) = publish_routed(&directory, 4, PublicationPhase::PendingSpawn);
        let migration = directory
            .begin_migration(directory.resolve_route(&pid).unwrap(), 9)
            .unwrap();
        drop(migration);

        let restored = directory.resolve_route(&pid).unwrap();
        assert_eq!(restored.key().route_epoch().get(), 2);
        assert_eq!(
            restored.state(),
            ResolvedPidRouteState::PendingSpawn { home: 4 }
        );
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit
        );
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn pending_spawn_route_exhaustion_closes_with_honest_source_phase() {
        let directory = directory(1);
        let (pid, _, producer) = publish_routed(&directory, 0, PublicationPhase::PendingSpawn);
        directory.live_set.set_route_epoch(&pid, RouteEpoch::MAX);
        let pinned = directory.resolve_route(&pid).unwrap();

        assert_eq!(
            directory.begin_migration(pinned.clone(), 1).unwrap_err(),
            PidMigrationError::RouteEpochExhausted
        );
        assert_eq!(
            directory.live_set.closing_source_phase(&pid),
            Some(PublicationPhase::PendingSpawn)
        );
        assert!(producer.reserve_nif_send().is_none());
        assert!(!producer.try_stage_message_token(
            Term::int(1),
            crate::process::MsgToken::Undefined,
            false
        ));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit
        );
        assert!(directory.remove(&pid));
        assert!(directory.reserve_fresh().is_ok());
        drop(pinned);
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn checked_topology_accepts_every_u16_home() {
        let directory = directory(1);
        let (pid, _, producer) =
            publish_routed(&directory, usize::from(u16::MAX), PublicationPhase::Active);
        let resolved = directory.resolve_route(&pid).unwrap();
        assert_eq!(
            resolved.state(),
            ResolvedPidRouteState::Active {
                home: usize::from(u16::MAX)
            }
        );
        assert!(Arc::ptr_eq(resolved.producer(), &producer));
        let mut migration = directory.begin_migration(resolved, 0).unwrap();
        migration.prepare_activation().unwrap().publish();
        assert_eq!(
            directory.resolve_route(&pid).unwrap().state(),
            ResolvedPidRouteState::Active { home: 0 }
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(64))]

        #[test]
        fn exact_resolution_and_terminal_route_preserve_checked_homes(
            source in proptest::arbitrary::any::<u16>(),
            offset in 1_u16..=u16::MAX,
            restore_source in proptest::arbitrary::any::<bool>(),
        ) {
            let destination = source.wrapping_add(offset);
            let directory = directory(1);
            let (pid, generation, producer) = publish_routed(
                &directory,
                usize::from(source),
                PublicationPhase::Active,
            );
            let resolved = directory.resolve_route(&pid).unwrap();
            prop_assert_eq!(resolved.key().directory_generation(), generation);
            prop_assert_eq!(resolved.key().route_epoch(), RouteEpoch::INITIAL);
            prop_assert_eq!(
                resolved.state(),
                ResolvedPidRouteState::Active {
                    home: usize::from(source),
                }
            );
            prop_assert!(Arc::ptr_eq(resolved.producer(), &producer));

            let mut migration = directory
                .begin_migration(resolved, usize::from(destination))
                .unwrap();
            let moving = directory.resolve_route(&pid).unwrap();
            prop_assert_eq!(moving.key().route_epoch().get(), 2);
            prop_assert_eq!(
                moving.state(),
                ResolvedPidRouteState::Moving {
                    source: usize::from(source),
                    destination: usize::from(destination),
                    source_phase: ResolvedPidRouteSourcePhase::Active,
                }
            );
            prop_assert!(Arc::ptr_eq(moving.producer(), &producer));

            let terminal_home = if restore_source {
                migration.prepare_source_restoration().unwrap().publish();
                source
            } else {
                migration.prepare_activation().unwrap().publish();
                destination
            };
            drop(migration);
            let terminal = directory.resolve_route(&pid).unwrap();
            prop_assert_eq!(terminal.key().route_epoch().get(), 2);
            prop_assert_eq!(
                terminal.state(),
                ResolvedPidRouteState::Active {
                    home: usize::from(terminal_home),
                }
            );
            prop_assert!(Arc::ptr_eq(terminal.producer(), &producer));
        }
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn pid_directory_surfaces_corrupt_route_state_as_typed_declines() {
        let directory = directory(1);
        let (pid, generation, producer) = publish_routed(&directory, 0, PublicationPhase::Active);
        let resolved = directory.resolve_route(&pid).unwrap();
        directory.live_set.set_arrival_control_raw(&pid, 0);

        assert_eq!(
            directory.resolve_route(&pid),
            Err(PidMigrationError::CorruptState)
        );
        assert_eq!(
            directory.begin_migration(resolved, 1).unwrap_err(),
            PidMigrationError::CorruptState
        );
        assert_eq!(
            directory
                .prepare_initial_route(&pid, generation, 1, Arc::clone(&producer))
                .map(PreparedRuntimeInitialRoute::publish),
            Err(PidRouteUpdateError::CorruptState)
        );
        assert_eq!(
            directory
                .prepare_pending_spawn_activation(&pid, generation)
                .err(),
            Some(PidActivationError::CorruptState)
        );
        assert!(!directory.remove(&pid));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit,
            "a corrupt cell fails closed without releasing admission"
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
        assert_eq!(counters.abandonment_source_restorations(), 0);
        assert_eq!(counters.abandonment_already_settled(), 0);
        assert_eq!(counters.abandonment_inconclusive(), 1);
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dead_lookup_pin_blocks_key_reuse_without_holding_process_admission() {
        let directory = directory(2);
        let (pid, generation, producer) = publish_routed(&directory, 0, PublicationPhase::Active);
        let pinned = directory.resolve_route(&pid).unwrap();

        let closing = directory.begin_close(&pid).expect("one close owner");
        assert!(directory.begin_close(&pid).is_none());
        assert!(closing.finish());
        assert_eq!(
            directory.live_set.dead_tombstone(&pid),
            Some((generation, 1))
        );
        assert!(Arc::ptr_eq(pinned.producer(), &producer));

        let fresh = directory
            .reserve_fresh()
            .expect("cleanup releases +P before the old pin settles");
        assert_eq!(
            directory.reserve_existing(pid.clone()).unwrap_err(),
            PidReserveError::Publication,
            "same-key reuse waits for reclamation, not process admission"
        );
        drop(pinned);
        assert!(!directory.live_set.directory_entry_exists(&pid));

        let replacement = directory
            .reserve_existing(pid.clone())
            .expect("last-pin reclamation permits a new exact generation");
        assert_ne!(replacement.generation(), Some(generation));
        drop(replacement);
        drop(fresh);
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
            assert_eq!(pinned.arrival_cell_bytes(), 72);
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
    fn abandoned_exact_movement_restores_source_and_retains_admission() {
        let directory = directory(1);
        let (pid, _, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let resolved = directory.resolve_route(&pid).unwrap();
        let migration = directory
            .begin_migration(resolved, 1)
            .expect("movement begins");
        drop(migration);

        assert!(directory.live_set.contains(&pid));
        assert_eq!(
            directory.resolve_route(&pid).unwrap().state(),
            ResolvedPidRouteState::Active { home: 0 }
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
        assert_eq!(counters.abandonment_source_restorations(), 1);
        assert_eq!(counters.abandonment_already_settled(), 0);
        assert_eq!(counters.abandonment_inconclusive(), 0);
        assert!(!counters.is_inconclusive());
        assert_eq!(counters.begun_outcomes_conserve(), Some(true));
        assert_eq!(counters.conservation_holds(), Some(true));
    }

    #[cfg(all(
        feature = "test-observability",
        not(feature = "term-heap-kernel-migration")
    ))]
    #[test]
    fn retained_transfer_reservation_blocks_reuse_and_cannot_release_the_later_generation() {
        let directory = directory(1);
        let routes = directory.enable_inbox_routes();
        let (pid, old_generation, _) = publish_routed(&directory, 0, PublicationPhase::Active);
        let old_route = directory.resolve_route(&pid).unwrap();
        let old_migration = directory.begin_migration(old_route, 1).unwrap();

        assert!(directory.remove(&pid), "exit terminalizes the moving cell");
        assert_eq!(
            directory.reserve_existing(pid.clone()).unwrap_err(),
            PidReserveError::Publication,
            "the retained transfer reservation prevents generation reuse"
        );
        drop(old_migration);
        assert!(!directory.live_set.directory_entry_exists(&pid));

        let mut replacement = directory.reserve_existing(pid.clone()).unwrap();
        let replacement_producer = crate::inbox::Inbox::new().producer();
        let replacement_generation = replacement
            .prepare_publication(
                Some((7, Arc::clone(&replacement_producer))),
                PublicationPhase::Active,
            )
            .unwrap();
        assert_ne!(replacement_generation, old_generation);
        replacement.publish();

        let replacement_route = directory.resolve_route(&pid).unwrap();
        assert_eq!(
            replacement_route.key().directory_generation(),
            replacement_generation
        );
        assert_eq!(replacement_route.key().route_epoch(), RouteEpoch::INITIAL);
        assert_eq!(
            replacement_route.state(),
            ResolvedPidRouteState::Active { home: 7 }
        );
        let (_, found) = routes.get(&pid).expect("replacement route survives");
        assert!(Arc::ptr_eq(&found, &replacement_producer));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit,
            "the old token does not release the replacement's +P slot"
        );

        let counters = directory.migration_observation();
        assert_eq!(counters.begins(), 1);
        assert_eq!(counters.destination_activations(), 0);
        assert_eq!(counters.source_restorations(), 0);
        assert_eq!(counters.abandonments(), 1);
        assert_eq!(counters.abandonment_source_restorations(), 0);
        assert_eq!(counters.abandonment_already_settled(), 1);
        assert_eq!(counters.abandonment_inconclusive(), 0);
        assert_eq!(counters.begun_outcomes_conserve(), Some(true));
        assert_eq!(counters.conservation_holds(), Some(true));

        assert!(directory.remove(&pid));
        assert!(directory.reserve_fresh().is_ok());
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
        let first = directory.reserve_fresh().expect("first reservation");
        let first_pid = first.pid().clone();

        assert!(!directory.live_set.contains(&first_pid));
        assert_eq!(
            directory.reserve_fresh().unwrap_err(),
            PidReserveError::ProcessLimit
        );

        drop(first);
        let replacement = directory
            .reserve_fresh()
            .expect("dropping the candidate restores its +P slot");
        assert_ne!(replacement.pid(), &first_pid, "abandoned PIDs are burned");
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
        reservation.publish();

        let mut other = directory.reserve_fresh().expect("second reservation");
        let other_pid = other.pid().clone();
        let other_generation = other
            .prepare_publication(None, PublicationPhase::Active)
            .expect("second publication");
        other.publish();

        assert!(directory.live_set.contains(&pid));
        assert_eq!(
            directory
                .prepare_pending_spawn_activation(&pid, other_generation)
                .err(),
            Some(PidActivationError::StaleGeneration)
        );
        let activation = directory
            .prepare_pending_spawn_activation(&pid, generation)
            .expect("the exact pending generation prepares activation");
        activation.publish();
        assert_eq!(directory.live_set.generation(&pid), Some(generation));
        assert_eq!(
            directory
                .prepare_pending_spawn_activation(&pid, generation)
                .err(),
            Some(PidActivationError::NotPendingSpawn),
            "activation is exact and one-shot rather than idempotent by pid"
        );
        assert!(directory.remove(&pid));
        assert!(directory.remove(&other_pid));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn initial_route_seed_is_generation_bound_and_one_shot() {
        let directory = directory(2);
        let routes = directory.enable_inbox_routes();

        let mut first = directory.reserve_fresh().expect("first reservation");
        let first_pid = first.pid().clone();
        let first_generation = first
            .prepare_publication(None, PublicationPhase::Active)
            .expect("first publication");
        first.publish();

        let mut second = directory.reserve_fresh().expect("second reservation");
        let second_generation = second
            .prepare_publication(None, PublicationPhase::Active)
            .expect("second publication");
        second.publish();

        let producer = crate::inbox::Inbox::new().producer();
        assert_eq!(
            directory
                .prepare_initial_route(
                    &first_pid,
                    first_generation,
                    usize::from(u16::MAX) + 1,
                    Arc::clone(&producer),
                )
                .map(PreparedRuntimeInitialRoute::publish),
            Err(PidRouteUpdateError::HomeOutOfRange)
        );
        assert!(routes.get(&first_pid).is_none());
        assert_eq!(
            directory
                .prepare_initial_route(&first_pid, second_generation, 7, Arc::clone(&producer),)
                .map(PreparedRuntimeInitialRoute::publish),
            Err(PidRouteUpdateError::StaleGeneration)
        );
        assert!(routes.get(&first_pid).is_none());

        directory
            .prepare_initial_route(&first_pid, first_generation, 2, Arc::clone(&producer))
            .expect("the exact live generation accepts its initial route")
            .publish();
        let replacement = crate::inbox::Inbox::new().producer();
        assert_eq!(
            directory
                .prepare_initial_route(&first_pid, first_generation, 9, replacement)
                .map(PreparedRuntimeInitialRoute::publish),
            Err(PidRouteUpdateError::RouteAlreadyPresent)
        );
        let (home, found) = routes.get(&first_pid).expect("initial route remains");
        assert_eq!(home, 2);
        assert!(Arc::ptr_eq(&found, &producer));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn initial_route_seed_cannot_create_liveness_or_cross_vm_authority() {
        let directory = directory(1);
        let _routes = directory.enable_inbox_routes();
        let mut reservation = directory.reserve_fresh().expect("fresh reservation");
        let pid = reservation.pid().clone();
        let generation = reservation
            .prepare_publication(None, PublicationPhase::Active)
            .expect("private generation");
        let producer = crate::inbox::Inbox::new().producer();

        assert_eq!(
            directory
                .prepare_initial_route(&pid, generation, 0, Arc::clone(&producer))
                .map(PreparedRuntimeInitialRoute::publish),
            Err(PidRouteUpdateError::NotLive)
        );

        let foreign = VmIdentityDomain::new()
            .mint_pid(1, 0)
            .expect("foreign test PID");
        assert_eq!(
            directory
                .prepare_initial_route(&foreign, generation, 0, producer)
                .map(PreparedRuntimeInitialRoute::publish),
            Err(PidRouteUpdateError::ForeignPid)
        );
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
