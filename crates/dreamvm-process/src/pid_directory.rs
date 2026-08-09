//! Joined fresh-PID allocation, admission, and publication authority.
//!
//! A [`PidDirectory`] is shared by every scheduler and host adapter in one VM.
//! It is the only production owner which may combine a process-bound PID with
//! a `+P` reservation and a stable publication generation. Identity-only PID
//! minting remains available through the contained generator for source-erased
//! host probes, but it cannot publish a process.

use std::sync::Arc;

use dreamvm_term::{Pid, VmIdentityDomain};

use crate::inbox::InboxProducer;
use crate::inbox_directory::InboxDirectory;
use crate::live_set::{
    DirectoryGeneration, PendingSpawnActivationError, PreparedPendingSpawnActivation,
    PreparedProcessPublication, PreparedRouteHomeUpdate, PublicationPhase, RouteUpdateError,
    SharedLiveSet, new_shared,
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
        })
    }

    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            identity_domain,
            pid_gen,
            admission,
            live_set,
        } = self;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Arc<PidGenerator> = pid_gen;
        let _: &Arc<ProcessAdmission> = admission;
        let _: &SharedLiveSet = live_set;
        let _: fn(&PidGenerator) = PidGenerator::assert_gc_field_contract;
        let _: fn(&ProcessAdmission) = ProcessAdmission::assert_gc_field_contract;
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

    /// Fill the initial route of one already-live directory generation once.
    ///
    /// This transition exists only for residents created before scheduler-set
    /// assembly enables cross-scheduler routing. It cannot create liveness,
    /// accept a stale generation, or overwrite an existing route.
    ///
    /// # Errors
    ///
    /// Returns [`PidRouteUpdateError`] when routing is disabled or the PID,
    /// generation, lifecycle phase, or empty-route precondition does not match.
    #[doc(hidden)]
    pub fn seed_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<(), PidRouteUpdateError> {
        self.live_set
            .seed_initial_route(pid, generation, home, producer)
            .map_err(Into::into)
    }

    pub(crate) fn prepare_route_home_update(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        producer: &Arc<InboxProducer>,
    ) -> Result<PreparedRouteHomeUpdate<'_>, PidRouteUpdateError> {
        self.live_set
            .prepare_route_home_update(pid, generation, producer)
            .map_err(Into::into)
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

    pub(crate) fn set_limit(&self, limit: u32) {
        self.admission.set_limit(limit);
    }

    pub(crate) fn limit(&self) -> u32 {
        self.admission.limit()
    }

    #[cfg(feature = "fault-inject")]
    pub(crate) fn admitted_count(&self) -> u32 {
        self.admission.count()
    }

    pub(crate) fn remove(&self, pid: &Pid) -> bool {
        if self.live_set.remove(pid) {
            self.admission.release();
            true
        } else {
            false
        }
    }

    pub(crate) fn remove_for_vm_halt(&self, pid: &Pid) -> bool {
        if self.live_set.remove_for_vm_halt(pid) {
            self.admission.release();
            true
        } else {
            false
        }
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
            .map(|inner| PendingSpawnActivation { inner })
            .map_err(Into::into)
    }

    pub(crate) fn retain_migration(self: &Arc<Self>, pid: &Pid) -> Option<MigrationPidReservation> {
        let generation = self.live_set.generation(pid)?;
        Some(MigrationPidReservation {
            owner: Arc::clone(self),
            pid: pid.clone(),
            generation,
            active: true,
        })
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
    /// A migration update found no route on the live record.
    MissingRoute,
    /// The one-shot initial route was already filled.
    RouteAlreadyPresent,
    /// The supplied directory generation no longer names the live record.
    StaleGeneration,
    /// A migration update supplied a different producer from the stable one.
    StaleProducer,
    /// Cross-scheduler routes have not been enabled for this VM.
    RoutesDisabled,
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
}

impl From<PendingSpawnActivationError> for PidActivationError {
    fn from(value: PendingSpawnActivationError) -> Self {
        match value {
            PendingSpawnActivationError::ForeignPid => Self::ForeignPid,
            PendingSpawnActivationError::NotLive => Self::NotLive,
            PendingSpawnActivationError::StaleGeneration => Self::StaleGeneration,
            PendingSpawnActivationError::NotPendingSpawn => Self::NotPendingSpawn,
        }
    }
}

/// Move-only publication authority for one exact pending-spawn generation.
#[doc(hidden)]
#[must_use = "a pending-spawn activation must be published or abandoned"]
pub struct PendingSpawnActivation<'a> {
    inner: PreparedPendingSpawnActivation<'a>,
}

impl PendingSpawnActivation<'_> {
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
            Self::MissingRoute => "the live pid has no cross-scheduler route",
            Self::RouteAlreadyPresent => "the live pid already has a route",
            Self::StaleGeneration => "the supplied directory generation is stale",
            Self::StaleProducer => "the route update supplied a stale inbox producer",
            Self::RoutesDisabled => "cross-scheduler routes are disabled",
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
            RouteUpdateError::MissingRoute => Self::MissingRoute,
            RouteUpdateError::RouteAlreadyPresent => Self::RouteAlreadyPresent,
            RouteUpdateError::StaleGeneration => Self::StaleGeneration,
            RouteUpdateError::StaleProducer => Self::StaleProducer,
            RouteUpdateError::RoutesDisabled => Self::RoutesDisabled,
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

    pub(crate) fn prepare_publication(
        &mut self,
        route: Option<(usize, Arc<InboxProducer>)>,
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

    /// Publish the prepared directory generation and transfer `+P` ownership
    /// to the live directory entry.
    pub(crate) fn publish(mut self) {
        self.publication
            .take()
            .expect("a process reservation is prepared before publication")
            .publish();
        self.admission
            .take()
            .expect("a process reservation owns +P until publication")
            .commit();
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

/// Generation-bound ownership while a process record is between tables.
pub(crate) struct MigrationPidReservation {
    owner: Arc<PidDirectory>,
    pid: Pid,
    generation: DirectoryGeneration,
    active: bool,
}

impl MigrationPidReservation {
    pub(crate) fn belongs_to(&self, owner: &Arc<PidDirectory>) -> bool {
        Arc::ptr_eq(&self.owner, owner)
    }

    pub(crate) fn pid(&self) -> &Pid {
        &self.pid
    }

    pub(crate) fn generation(&self) -> DirectoryGeneration {
        self.generation
    }

    pub(crate) fn commit(mut self) {
        self.active = false;
    }
}

impl Drop for MigrationPidReservation {
    fn drop(&mut self) {
        if self.active {
            let removed = self
                .owner
                .live_set
                .remove_generation(&self.pid, self.generation);
            assert!(
                removed,
                "an abandoned migration must retain its exact live directory generation"
            );
            self.owner.admission.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory(limit: u32) -> Arc<PidDirectory> {
        let domain = VmIdentityDomain::new();
        PidDirectory::new(domain, Arc::new(PidGenerator::new()), limit)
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
            directory.seed_initial_route(&first_pid, second_generation, 7, Arc::clone(&producer),),
            Err(PidRouteUpdateError::StaleGeneration)
        );
        assert!(routes.get(&first_pid).is_none());

        directory
            .seed_initial_route(&first_pid, first_generation, 2, Arc::clone(&producer))
            .expect("the exact live generation accepts its initial route");
        let replacement = crate::inbox::Inbox::new().producer();
        assert_eq!(
            directory.seed_initial_route(&first_pid, first_generation, 9, replacement),
            Err(PidRouteUpdateError::RouteAlreadyPresent)
        );
        let (home, found) = routes.get(&first_pid).expect("initial route remains");
        assert_eq!(home, 2);
        assert!(Arc::ptr_eq(&found, &producer));
    }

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
            directory.seed_initial_route(&pid, generation, 0, Arc::clone(&producer)),
            Err(PidRouteUpdateError::NotLive)
        );

        let foreign = VmIdentityDomain::new()
            .mint_pid(1, 0)
            .expect("foreign test PID");
        assert_eq!(
            directory.seed_initial_route(&foreign, generation, 0, producer),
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
