//! VM-wide live-pid view used by cross-scheduler liveness queries.
//!
//! Each scheduler owns only its resident process records, but
//! `erlang:is_process_alive/1` asks about the whole VM. Sibling
//! [`crate::ProcessTable`] values therefore share one [`LiveSet`]. In a
//! multi-scheduler VM the liveness view and [`crate::inbox_directory::InboxDirectory`]
//! are facades over the same publication shards. Fresh publication and exit
//! change membership and routing under one shard lock. Migration changes only
//! the route while retaining membership.
//!
//! The workload is read-heavy, so the set is split across independent
//! `RwLock` shards selected by local pid id. A lookup or lifecycle update locks
//! only one shard. A lookup racing exit observes either side of the serialized
//! update; callers must not use this boolean as a synchronization barrier.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockWriteGuard, Weak};

use dreamvm_term::{Pid, VmIdentityDomain};

use crate::inbox::InboxProducer;

/// Shard count for the node-global live-pid set.
///
/// Sixteen is a power of two (the shard index is a bitmask, no modulo) and
/// spreads a 32-CPU node's probes across enough independent locks that the
/// per-shard read-side atomic rarely bounces under the realistic any-pid probe
/// mix. The local-pid `id` counter increments by one per spawn, so `id & MASK`
/// distributes consecutive pids round-robin across the shards.
const NUM_SHARDS: usize = 16;
const SHARD_MASK: usize = NUM_SHARDS - 1;

/// Pick the shard that owns `pid`. Local pids have monotonically-increasing
/// `id` values (the `PidGenerator` issues `id = 1, 2, 3, ...`), so the low bits
/// spread them evenly across the shards.
fn shard_of_key(key: LocalLivePidKey) -> usize {
    (key.id as usize) & SHARD_MASK
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LocalLivePidKey {
    id: u32,
    serial: u32,
}

pub(crate) type DirectoryEntry = (usize, Arc<InboxProducer>);

/// Non-reusable authority for one publication lifetime.
///
/// Zero is reserved as the exhausted-generation sentinel. A directory burns a
/// generation for every private reservation, including reservations that are
/// later abandoned, so an old handle can never name a later process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DirectoryGeneration(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PublicationPhase {
    PendingSpawn,
    Active,
}

#[derive(Debug)]
enum ArrivalPhase {
    Reserved,
    PendingSpawn,
    Active,
    Dead,
}

struct ArrivalState {
    phase: ArrivalPhase,
    route: Option<DirectoryEntry>,
}

/// Stable cross-thread identity for one directory generation.
///
/// The production arrival queues and wake protocol are later C3 packets. This
/// cell deliberately owns only the lifecycle and current fresh-route
/// projection needed to retire the split live and route maps without claiming
/// those later authorities.
struct ArrivalCell {
    generation: DirectoryGeneration,
    state: RwLock<ArrivalState>,
}

#[derive(Default)]
struct PublicationShard {
    /// One physical record per reserved or published PID generation.
    ///
    /// Liveness and routing are projections of the stable arrival cell. There
    /// is no parallel membership set or route table.
    entries: HashMap<LocalLivePidKey, Arc<ArrivalCell>>,
}

impl PublicationShard {
    fn assert_detached_root_contract(&self) {
        let Self { entries } = self;
        let _: &HashMap<LocalLivePidKey, Arc<ArrivalCell>> = entries;
        let _: fn(&LocalLivePidKey) = LocalLivePidKey::assert_gc_field_contract;
        let _: fn(&InboxProducer) = InboxProducer::assert_detached_root_contract;
    }
}

struct ProcessPublication {
    domain: VmIdentityDomain,
    shards: [RwLock<PublicationShard>; NUM_SHARDS],
    next_generation: AtomicU64,
    routes_enabled: AtomicBool,
    native_resource_domain: OnceLock<Arc<dreamvm_resources::NativeResourceDomain>>,
    #[cfg(test)]
    fail_next_reservation: std::sync::atomic::AtomicBool,
}

impl ProcessPublication {
    fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            shards: core::array::from_fn(|_| RwLock::new(PublicationShard::default())),
            next_generation: AtomicU64::new(1),
            routes_enabled: AtomicBool::new(false),
            native_resource_domain: OnceLock::new(),
            #[cfg(test)]
            fail_next_reservation: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn assert_detached_root_contract(&self) {
        let Self {
            domain,
            shards,
            next_generation,
            routes_enabled,
            native_resource_domain,
            #[cfg(test)]
            fail_next_reservation,
        } = self;
        let _: &VmIdentityDomain = domain;
        let _: &[RwLock<PublicationShard>; NUM_SHARDS] = shards;
        let _: &AtomicU64 = next_generation;
        let _: &AtomicBool = routes_enabled;
        let _: &OnceLock<Arc<dreamvm_resources::NativeResourceDomain>> = native_resource_domain;
        #[cfg(test)]
        let _: &std::sync::atomic::AtomicBool = fail_next_reservation;
        let _: fn(&PublicationShard) = PublicationShard::assert_detached_root_contract;
    }

    fn local_key(&self, pid: &Pid) -> Option<LocalLivePidKey> {
        LocalLivePidKey::for_domain(pid, &self.domain)
    }

    fn enable_routes(&self) {
        self.routes_enabled.store(true, Ordering::Release);
    }

    fn prepare_fresh(
        self: &Arc<Self>,
        pid: &Pid,
    ) -> Result<PreparedProcessPublication, PublicationReservationError> {
        let key = self
            .local_key(pid)
            .expect("process publication only accepts its VM's exact local pids");
        let mut guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.entries.contains_key(&key) {
            return Err(PublicationReservationError::AlreadyLive);
        }
        #[cfg(test)]
        if self
            .fail_next_reservation
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(PublicationReservationError::Capacity);
        }
        guard
            .entries
            .try_reserve(1)
            .map_err(|_| PublicationReservationError::Capacity)?;
        let generation = self.next_generation()?;
        let cell = Arc::new(ArrivalCell {
            generation,
            state: RwLock::new(ArrivalState {
                phase: ArrivalPhase::Reserved,
                route: None,
            }),
        });
        let replaced = guard.entries.insert(key, Arc::clone(&cell));
        debug_assert!(replaced.is_none());
        Ok(PreparedProcessPublication {
            owner: Arc::clone(self),
            key,
            cell,
            phase: None,
            published: false,
        })
    }

    fn remove(
        &self,
        pid: &Pid,
        generation: Option<DirectoryGeneration>,
        notify_resources: bool,
    ) -> bool {
        let Some(key) = self.local_key(pid) else {
            return false;
        };
        let mut guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let live_removed = guard.entries.get(&key).is_some_and(|cell| {
            if generation.is_some_and(|generation| generation != cell.generation) {
                return false;
            }
            let mut state = cell
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(state.phase, ArrivalPhase::Reserved | ArrivalPhase::Dead) {
                return false;
            }
            state.phase = ArrivalPhase::Dead;
            state.route = None;
            true
        });
        if live_removed {
            guard.entries.remove(&key);
        }
        drop(guard);
        if live_removed
            && notify_resources
            && let Some(domain) = self.native_resource_domain.get()
        {
            domain.process_exited(pid);
        }
        live_removed
    }

    fn contains(&self, pid: &Pid) -> bool {
        let Some(key) = self.local_key(pid) else {
            return false;
        };
        self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(&key)
            .is_some_and(|cell| {
                let state = cell
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                matches!(
                    state.phase,
                    ArrivalPhase::PendingSpawn | ArrivalPhase::Active
                )
            })
    }

    fn generation(&self, pid: &Pid) -> Option<DirectoryGeneration> {
        let key = self.local_key(pid)?;
        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard.entries.get(&key)?;
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(
            state.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
        )
        .then_some(cell.generation)
    }

    fn prepare_pending_spawn_activation(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> Result<PreparedPendingSpawnActivation<'_>, PendingSpawnActivationError> {
        let key = self
            .local_key(pid)
            .ok_or(PendingSpawnActivationError::ForeignPid)?;
        // Retain the exact shard through publication. Exit, migration, and a
        // stale generation therefore cannot replace or remove the cell between
        // validation and the scheduler's private task seating.
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard
            .entries
            .get(&key)
            .cloned()
            .ok_or(PendingSpawnActivationError::NotLive)?;
        if cell.generation != generation {
            return Err(PendingSpawnActivationError::StaleGeneration);
        }
        {
            let state = cell
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !matches!(state.phase, ArrivalPhase::PendingSpawn) {
                return Err(PendingSpawnActivationError::NotPendingSpawn);
            }
        }
        Ok(PreparedPendingSpawnActivation { guard, key, cell })
    }

    fn route(&self, pid: &Pid) -> Option<DirectoryEntry> {
        let key = self.local_key(pid)?;
        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard.entries.get(&key)?;
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(
            state.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
        )
        .then(|| state.route.clone())
        .flatten()
    }

    fn seed_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<(), RouteUpdateError> {
        let key = self.local_key(pid).ok_or(RouteUpdateError::ForeignPid)?;
        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.routes_enabled.load(Ordering::Acquire) {
            return Err(RouteUpdateError::RoutesDisabled);
        }
        let cell = guard.entries.get(&key).ok_or(RouteUpdateError::NotLive)?;
        if cell.generation != generation {
            return Err(RouteUpdateError::StaleGeneration);
        }
        let mut state = cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(
            state.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
        ) {
            return Err(RouteUpdateError::NotLive);
        }
        if state.route.is_some() {
            return Err(RouteUpdateError::RouteAlreadyPresent);
        }
        state.route = Some((home, producer));
        Ok(())
    }

    fn prepare_route_home_update(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        producer: &Arc<InboxProducer>,
    ) -> Result<PreparedRouteHomeUpdate<'_>, RouteUpdateError> {
        let key = self.local_key(pid).ok_or(RouteUpdateError::ForeignPid)?;
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.routes_enabled.load(Ordering::Acquire) {
            return Err(RouteUpdateError::RoutesDisabled);
        }
        let cell = guard
            .entries
            .get(&key)
            .cloned()
            .ok_or(RouteUpdateError::NotLive)?;
        if cell.generation != generation {
            return Err(RouteUpdateError::StaleGeneration);
        }
        {
            let state = cell
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !matches!(
                state.phase,
                ArrivalPhase::PendingSpawn | ArrivalPhase::Active
            ) {
                return Err(RouteUpdateError::NotLive);
            }
            let Some((_, current_producer)) = state.route.as_ref() else {
                return Err(RouteUpdateError::MissingRoute);
            };
            if !Arc::ptr_eq(current_producer, producer) {
                return Err(RouteUpdateError::StaleProducer);
            }
        }
        Ok(PreparedRouteHomeUpdate { guard, key, cell })
    }

    #[cfg(test)]
    fn publication_presence(&self, pid: &Pid) -> (bool, bool) {
        let Some(key) = self.local_key(pid) else {
            return (false, false);
        };
        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(cell) = guard.entries.get(&key) else {
            return (false, false);
        };
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let live = matches!(
            state.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
        );
        (live, live && state.route.is_some())
    }

    fn next_generation(&self) -> Result<DirectoryGeneration, PublicationReservationError> {
        let mut current = self.next_generation.load(Ordering::Acquire);
        loop {
            if current == 0 {
                return Err(PublicationReservationError::GenerationExhausted);
            }
            let next = if current == u64::MAX { 0 } else { current + 1 };
            match self.next_generation.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(DirectoryGeneration(current)),
                Err(observed) => current = observed,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PublicationReservationError {
    AlreadyLive,
    RoutesDisabled,
    Capacity,
    GenerationExhausted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RouteUpdateError {
    ForeignPid,
    NotLive,
    MissingRoute,
    RouteAlreadyPresent,
    StaleGeneration,
    StaleProducer,
    RoutesDisabled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PendingSpawnActivationError {
    ForeignPid,
    NotLive,
    StaleGeneration,
    NotPendingSpawn,
}

/// A fallible fresh-process publication whose visible tail is infallible.
///
/// The reservation installs a private stable cell while the caller finishes
/// local installation. Dropping it removes that exact generation.
/// [`Self::publish`] changes the cell to its visible phase under the cell lock,
/// so a lookup sees either the private or complete published state.
#[must_use = "dropping a prepared process publication leaves the pid unpublished"]
pub(crate) struct PreparedProcessPublication {
    owner: Arc<ProcessPublication>,
    key: LocalLivePidKey,
    cell: Arc<ArrivalCell>,
    phase: Option<PublicationPhase>,
    published: bool,
}

/// A validated migration-home update which retains the exact publication
/// shard until the destination finishes seating the resident.
pub(crate) struct PreparedRouteHomeUpdate<'a> {
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
    cell: Arc<ArrivalCell>,
}

/// A generation-bound `PendingSpawn -> Active` publication.
///
/// The write guard pins the exact directory cell while the scheduler seats the
/// execution task privately. Publishing is then an infallible phase flip. The
/// scheduler can make queue membership and its Chase-Lev token visible only
/// after this token has been consumed.
#[must_use = "a prepared pending spawn remains PendingSpawn until published"]
pub(crate) struct PreparedPendingSpawnActivation<'a> {
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
    cell: Arc<ArrivalCell>,
}

impl PreparedRouteHomeUpdate<'_> {
    pub(crate) fn publish(self, home: usize) {
        let current = self
            .guard
            .entries
            .get(&self.key)
            .expect("a prepared migration route remains present while locked");
        assert!(Arc::ptr_eq(current, &self.cell));
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (current_home, _) = state
            .route
            .as_mut()
            .expect("a prepared migration route remains present while locked");
        *current_home = home;
    }
}

impl PreparedPendingSpawnActivation<'_> {
    pub(crate) fn publish(self) {
        let current = self
            .guard
            .entries
            .get(&self.key)
            .expect("a prepared pending spawn remains present while locked");
        assert!(Arc::ptr_eq(current, &self.cell));
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(matches!(state.phase, ArrivalPhase::PendingSpawn));
        state.phase = ArrivalPhase::Active;
    }
}

impl PreparedProcessPublication {
    pub(crate) fn generation(&self) -> DirectoryGeneration {
        self.cell.generation
    }

    pub(crate) fn configure(
        &mut self,
        route: Option<DirectoryEntry>,
        phase: PublicationPhase,
    ) -> Result<DirectoryGeneration, PublicationReservationError> {
        assert!(
            self.phase.is_none(),
            "one directory reservation can be configured only once"
        );
        if route.is_some() && !self.owner.routes_enabled.load(Ordering::Acquire) {
            return Err(PublicationReservationError::RoutesDisabled);
        }
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(matches!(state.phase, ArrivalPhase::Reserved));
        state.route = route;
        self.phase = Some(phase);
        Ok(self.generation())
    }

    pub(crate) fn publish(mut self) {
        let guard = self.owner.shards[shard_of_key(self.key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = guard
            .entries
            .get(&self.key)
            .expect("a prepared directory reservation remains present");
        assert!(Arc::ptr_eq(current, &self.cell));
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(matches!(state.phase, ArrivalPhase::Reserved));
        state.phase = match self
            .phase
            .expect("a directory reservation is configured before publication")
        {
            PublicationPhase::PendingSpawn => ArrivalPhase::PendingSpawn,
            PublicationPhase::Active => ArrivalPhase::Active,
        };
        self.published = true;
    }
}

impl Drop for PreparedProcessPublication {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        let mut guard = self.owner.shards[shard_of_key(self.key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let should_remove = guard.entries.get(&self.key).is_some_and(|current| {
            Arc::ptr_eq(current, &self.cell)
                && current.generation == self.cell.generation
                && matches!(
                    current
                        .state
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .phase,
                    ArrivalPhase::Reserved
                )
        });
        if should_remove {
            guard.entries.remove(&self.key);
        }
    }
}

impl LocalLivePidKey {
    fn assert_gc_field_contract(&self) {
        let Self { id, serial } = self;
        let _: &u32 = id;
        let _: &u32 = serial;
    }

    fn for_domain(pid: &Pid, domain: &VmIdentityDomain) -> Option<Self> {
        let (id, serial) = pid.local_parts(domain)?;
        Some(Self { id, serial })
    }
}

/// The shared handle every sibling `ProcessTable` holds. Cloning it is a cheap
/// `Arc::clone`; all clones observe one another's writes through the per-shard
/// locks. There is no outer lock: reads and writes go straight to the owning
/// shard's `RwLock`.
pub type SharedLiveSet = Arc<LiveSet>;

/// Create a fresh, empty shared live-pid set.
///
/// `PidDirectory::new` calls this once. Sibling process tables share that joined
/// directory root rather than replacing the liveness handle after construction.
pub fn new_shared(domain: VmIdentityDomain) -> SharedLiveSet {
    Arc::new(LiveSet::new(domain))
}

/// The node-global set of live (created, not-yet-exited) local-node pids,
/// sharded into `NUM_SHARDS` independent stable-key buckets.
pub struct LiveSet {
    publication: Arc<ProcessPublication>,
}

impl LiveSet {
    /// Compile-time ownership contract for the shared liveness index.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self { publication } = self;
        let _: &Arc<ProcessPublication> = publication;
        let _: fn(&ProcessPublication) = ProcessPublication::assert_detached_root_contract;
    }

    /// Create a fresh, empty live-pid set.
    pub fn new(domain: VmIdentityDomain) -> Self {
        Self {
            publication: Arc::new(ProcessPublication::new(domain)),
        }
    }

    pub(crate) fn enable_routes(&self) {
        self.publication.enable_routes();
    }

    #[cfg(test)]
    pub(crate) fn prepare_publication(
        &self,
        pid: &Pid,
        route: Option<DirectoryEntry>,
        phase: PublicationPhase,
    ) -> Result<PreparedProcessPublication, PublicationReservationError> {
        let mut publication = self.reserve_publication(pid)?;
        publication.configure(route, phase)?;
        Ok(publication)
    }

    pub(crate) fn reserve_publication(
        &self,
        pid: &Pid,
    ) -> Result<PreparedProcessPublication, PublicationReservationError> {
        self.publication.prepare_fresh(pid)
    }

    pub(crate) fn route(&self, pid: &Pid) -> Option<DirectoryEntry> {
        self.publication.route(pid)
    }

    pub(crate) fn seed_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<(), RouteUpdateError> {
        self.publication
            .seed_initial_route(pid, generation, home, producer)
    }

    pub(crate) fn prepare_route_home_update(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        producer: &Arc<InboxProducer>,
    ) -> Result<PreparedRouteHomeUpdate<'_>, RouteUpdateError> {
        self.publication
            .prepare_route_home_update(pid, generation, producer)
    }

    pub(crate) fn route_len(&self) -> usize {
        self.publication
            .shards
            .iter()
            .map(|shard| {
                let guard = shard
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .entries
                    .values()
                    .filter(|cell| {
                        let state = cell
                            .state
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        matches!(
                            state.phase,
                            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
                        ) && state.route.is_some()
                    })
                    .count()
            })
            .sum()
    }

    /// Record that `pid` has exited. Called from the process-reap paths.
    /// Returns whether the pid was present (test/introspection helper). Locks
    /// only `pid`'s shard.
    pub(crate) fn remove(&self, pid: &Pid) -> bool {
        self.publication.remove(pid, None, true)
    }

    /// Remove a pid during VM halt without dispatching resource callbacks.
    ///
    /// `erlang:halt` bypasses ordinary process-exit signaling. Resource-domain
    /// shutdown subsequently cancels the still-active monitors.
    pub(crate) fn remove_for_vm_halt(&self, pid: &Pid) -> bool {
        self.publication.remove(pid, None, false)
    }

    pub(crate) fn remove_generation(&self, pid: &Pid, generation: DirectoryGeneration) -> bool {
        self.publication.remove(pid, Some(generation), true)
    }

    pub(crate) fn generation(&self, pid: &Pid) -> Option<DirectoryGeneration> {
        self.publication.generation(pid)
    }

    /// Whether `pid` names a live process on the node. Locks only `pid`'s shard
    /// (read), so concurrent probes for pids in different shards do not contend.
    pub fn contains(&self, pid: &Pid) -> bool {
        self.publication.contains(pid)
    }

    pub(crate) fn prepare_pending_spawn_activation(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> Result<PreparedPendingSpawnActivation<'_>, PendingSpawnActivationError> {
        self.publication
            .prepare_pending_spawn_activation(pid, generation)
    }

    /// Take a consistent node-wide snapshot of the live pids.
    ///
    /// The read guards are acquired in shard order and held together while the
    /// set is copied. Spawn and exit update one shard at a time, so the result
    /// describes the set at the instant the final guard is acquired, matching
    /// OTP `processes/0`'s consistent-snapshot contract. A process may still
    /// spawn or exit after the copy; node-wide fan-out users such as old-code
    /// scans and `memsup` must tolerate that later lifecycle race. Migration
    /// does not affect membership.
    ///
    /// # Panics
    ///
    /// Panics if [`VmIdentityDomain::mint_pid`] rejects re-minting a stored
    /// key, which happens only when the domain has already been
    /// terminalized at final VM teardown (`VmIdentityError::Terminal`) --
    /// every key stored here was minted successfully by this same domain, so
    /// the pid-number-range check cannot fail. A snapshot taken during
    /// ordinary VM operation, before the owning identity domain's final
    /// handle is dropped, cannot hit this.
    pub fn snapshot(&self) -> Vec<Pid> {
        let guards: Vec<_> = self
            .publication
            .shards
            .iter()
            .map(|shard| {
                shard
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            })
            .collect();
        let mut pids = Vec::with_capacity(guards.iter().map(|shard| shard.entries.len()).sum());
        for shard in guards {
            pids.extend(shard.entries.iter().filter_map(|(key, cell)| {
                let state = cell
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                matches!(
                    state.phase,
                    ArrivalPhase::PendingSpawn | ArrivalPhase::Active
                )
                .then(|| {
                    self.publication
                        .domain
                        .mint_pid(key.id, key.serial)
                        .expect("live-set entries were minted by this VM")
                })
            }));
        }
        pids.sort_by_key(|pid| (pid.id(), pid.serial()));
        pids
    }

    /// Number of live pids tracked (test/introspection helper). Sums across all
    /// shards, locking each read-side in turn.
    pub fn len(&self) -> usize {
        self.publication
            .shards
            .iter()
            .map(|s| {
                s.read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .entries
                    .values()
                    .filter(|cell| {
                        matches!(
                            cell.state
                                .read()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .phase,
                            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
                        )
                    })
                    .count()
            })
            .sum()
    }

    /// Whether the set holds no live pids.
    pub fn is_empty(&self) -> bool {
        self.publication.shards.iter().all(|s| {
            s.read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entries
                .values()
                .all(|cell| {
                    !matches!(
                        cell.state
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .phase,
                        ArrivalPhase::PendingSpawn | ArrivalPhase::Active
                    )
                })
        })
    }

    #[cfg(test)]
    pub(crate) fn publication_presence(&self, pid: &Pid) -> (bool, bool) {
        self.publication.publication_presence(pid)
    }

    #[cfg(test)]
    pub(crate) fn fail_next_publication_reservation(&self) {
        self.publication
            .fail_next_reservation
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn poison_publication_shard(&self, pid: &Pid) -> ! {
        let key = self
            .publication
            .local_key(pid)
            .expect("a poison test requires an exact local pid");
        let _guard = self.publication.shards[shard_of_key(key)].write().unwrap();
        panic!("contained panic while holding a process-publication shard");
    }

    #[doc(hidden)]
    /// The shard count (test/introspection helper for the sharding invariant).
    pub const NUM_SHARDS: usize = NUM_SHARDS;
}

impl std::fmt::Debug for LiveSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSet")
            .field("live", &self.len())
            .field("routes", &self.route_len())
            .field("shards", &NUM_SHARDS)
            .finish()
    }
}

impl dreamvm_resources::NativeResourceProcessLiveness for LiveSet {
    fn is_process_alive(&self, pid: &Pid) -> bool {
        self.contains(pid)
    }

    fn bind_native_resource_domain(&self, domain: Weak<dreamvm_resources::NativeResourceDomain>) {
        let domain = domain
            .upgrade()
            .expect("a VM live set cannot bind a dropped native resource domain");
        if let Err(candidate) = self.publication.native_resource_domain.set(domain) {
            let existing = self
                .publication
                .native_resource_domain
                .get()
                .expect("a successfully bound VM live set must retain its resource domain");
            assert!(
                Arc::ptr_eq(existing, &candidate),
                "one VM live set cannot notify multiple native resource domains"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{NodeIdentityReservation, NodeName};
    use std::collections::HashSet;

    #[test]
    fn production_arrival_cell_layout_stays_in_the_open_density_packet() {
        let bytes = std::mem::size_of::<ArrivalCell>();
        let alignment = std::mem::align_of::<ArrivalCell>();
        if cfg!(all(target_os = "linux", target_pointer_width = "64")) {
            assert_eq!(bytes, 48, "update the documented production measurement");
            assert_eq!(alignment, 8);
        } else {
            // The selected shadow layout is 128 bytes. This is only a broad
            // portability guard; the complete density packet measures Arc
            // control blocks, hash buckets, and RSS rather than this value
            // alone.
            assert!(bytes <= 128);
        }
    }

    fn pid(domain: &VmIdentityDomain, id: u32, serial: u32) -> Pid {
        domain.mint_pid(id, serial).expect("live test domain")
    }

    fn publish(set: &LiveSet, target: Pid) {
        set.prepare_publication(&target, None, PublicationPhase::Active)
            .expect("test publication")
            .publish();
    }

    /// A contained panic that unwound while holding a shard lock must not make
    /// the live set unusable for every later caller.
    ///
    /// The set is consulted by `is_process_alive`, `processes/0`, and the
    /// resource domain, on every scheduler. Resolving a poisoned shard by
    /// panicking would turn one process-level `rust_panic` into a permanent
    /// VM-wide failure on whichever thread arrived next. The critical sections
    /// are plain set operations, so poison carries no information and recovery
    /// is correct; see the "Mutex poisoning" section of
    /// `docs/stewardship/resilience.md`.
    #[test]
    fn a_poisoned_shard_still_serves_membership() {
        let domain = VmIdentityDomain::new();
        let set = Arc::new(LiveSet::new(domain.clone()));
        publish(&set, pid(&domain, 1, 0));

        let poisoner = Arc::clone(&set);
        let target = pid(&domain, 1, 0);
        let panicked =
            std::thread::spawn(move || poisoner.poison_publication_shard(&target)).join();
        assert!(panicked.is_err(), "the helper thread must have panicked");

        assert!(set.contains(&pid(&domain, 1, 0)));
        publish(&set, pid(&domain, 2, 0));
        assert_eq!(set.len(), 2);
        assert!(!set.is_empty());
        assert_eq!(set.snapshot().len(), 2);
        assert!(set.remove(&pid(&domain, 1, 0)));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn membership_snapshot_and_shards_track_exact_local_pids() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        for id in 1..=100 {
            publish(&set, pid(&domain, id, 0));
        }
        assert_eq!(set.len(), 100);
        let expected: HashSet<_> = (1..=100)
            .map(|id| LocalLivePidKey { id, serial: 0 })
            .collect();
        let actual: HashSet<_> = set
            .snapshot()
            .into_iter()
            .map(|pid| {
                LocalLivePidKey::for_domain(&pid, &domain)
                    .expect("snapshot pids retain the live-set domain")
            })
            .collect();
        assert_eq!(actual, expected);
        for shard in &set.publication.shards {
            assert!(!shard.read().unwrap().entries.is_empty());
        }
        for id in 1..=100 {
            assert!(set.remove(&pid(&domain, id, 0)));
        }
        assert!(set.is_empty());
    }

    #[test]
    fn stale_serial_and_foreign_provenance_do_not_match() {
        let domain = VmIdentityDomain::new();
        let foreign_domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        let live = pid(&domain, 1, 0);
        publish(&set, live.clone());

        assert!(!set.contains(&pid(&domain, 1, 7)));
        assert!(!set.contains(&pid(&foreign_domain, 1, 0)));
        assert!(!set.contains(&Pid::external(live.to_erly())));
        assert!(set.contains(&live));
    }

    #[test]
    fn membership_survives_activation_stop_and_restart() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        let process = pid(&domain, 41, 2);
        publish(&set, process.clone());

        let first_token = domain.begin_distribution_incarnation().unwrap();
        let mut first =
            NodeIdentityReservation::exact(NodeName::parse("first@live.test").unwrap(), 7).unwrap();
        domain
            .activate_distribution(&first_token, &mut first)
            .unwrap();
        assert!(set.contains(&process));
        assert_eq!(set.snapshot(), vec![process.clone()]);

        domain.finish_distribution_stop(first_token).unwrap();
        assert!(set.contains(&process));
        assert_eq!(set.snapshot(), vec![process.clone()]);

        let second_token = domain.begin_distribution_incarnation().unwrap();
        let mut second =
            NodeIdentityReservation::exact(NodeName::parse("second@live.test").unwrap(), 8)
                .unwrap();
        domain
            .activate_distribution(&second_token, &mut second)
            .unwrap();
        assert!(set.contains(&process));
        assert_eq!(set.snapshot(), vec![process.clone()]);
        assert!(set.remove(&process));
        domain.finish_distribution_stop(second_token).unwrap();
    }

    #[test]
    fn concurrent_contains_and_remove_stay_defined() {
        let domain = VmIdentityDomain::new();
        let set = Arc::new(LiveSet::new(domain.clone()));
        let target = pid(&domain, 1, 0);
        publish(&set, target.clone());
        let barrier = Arc::new(std::sync::Barrier::new(9));
        let readers: Vec<_> = (0..8)
            .map(|_| {
                let set = Arc::clone(&set);
                let barrier = Arc::clone(&barrier);
                let target = target.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..20_000 {
                        std::hint::black_box(set.contains(&target));
                    }
                })
            })
            .collect();
        barrier.wait();
        set.remove(&target);
        for reader in readers {
            reader.join().unwrap();
        }
        assert!(!set.contains(&target));
    }

    #[test]
    fn single_scheduler_publication_allocates_no_routes() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        let target = pid(&domain, 1, 0);

        set.prepare_publication(&target, None, PublicationPhase::Active)
            .expect("single-scheduler membership reservation")
            .publish();

        assert!(set.contains(&target));
        assert_eq!(set.publication_presence(&target), (true, false));
        assert_eq!(set.route_len(), 0);
        assert!(!set.publication.routes_enabled.load(Ordering::Acquire));
    }
}
