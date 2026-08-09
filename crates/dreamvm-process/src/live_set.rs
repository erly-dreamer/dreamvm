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

fn checked_route_home(home: usize) -> Result<u16, RouteUpdateError> {
    u16::try_from(home).map_err(|_| RouteUpdateError::HomeOutOfRange)
}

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

/// First route epoch published for a fresh PID-directory generation.
///
/// Route epochs are observations, not admission or resident authority. They
/// advance before a movement becomes visible and terminalize before wrapping,
/// so an earlier observation can never become current again.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RouteEpoch(u32);

impl RouteEpoch {
    /// Epoch assigned to a fresh directory generation.
    pub const INITIAL: Self = Self(1);

    #[cfg(test)]
    pub(crate) const MAX: Self = Self(u32::MAX);

    /// Return the numeric epoch for diagnostics and protocol tests.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }

    fn checked_next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }

    fn checked(value: u32) -> Result<Self, ArrivalStateError> {
        (value != 0)
            .then_some(Self(value))
            .ok_or(ArrivalStateError::InvalidEpoch)
    }
}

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

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrivalPhase {
    Reserved = 0,
    PendingSpawn = 1,
    Active = 2,
    Moving = 3,
    Dead = 4,
}

/// Private packed control word for the stable arrival cell.
///
/// Bits 0..=31 carry the nonwrapping route epoch, bits 32..=47 carry a
/// checked scheduler home, bits 48..=55 carry [`ArrivalPhase`], and bit 56
/// records whether a route is present. Keeping these orthogonal lets scheduler
/// index `u16::MAX` remain valid while a single-scheduler cell has no route.
#[derive(Clone, Copy)]
struct ArrivalControl(u64);

impl ArrivalControl {
    const HOME_SHIFT: u32 = 32;
    const PHASE_SHIFT: u32 = 48;
    const ROUTE_PRESENT: u64 = 1 << 56;
    const EPOCH_MASK: u64 = u32::MAX as u64;
    const HOME_MASK: u64 = (u16::MAX as u64) << Self::HOME_SHIFT;
    const PHASE_MASK: u64 = (u8::MAX as u64) << Self::PHASE_SHIFT;
    const KNOWN_MASK: u64 =
        Self::EPOCH_MASK | Self::HOME_MASK | Self::PHASE_MASK | Self::ROUTE_PRESENT;

    const fn reserved() -> Self {
        Self(RouteEpoch::INITIAL.0 as u64)
    }

    fn decode(self) -> Result<DecodedControl, ArrivalStateError> {
        if self.0 & !Self::KNOWN_MASK != 0 {
            return Err(ArrivalStateError::ReservedBits);
        }
        let epoch = RouteEpoch::checked((self.0 & Self::EPOCH_MASK) as u32)?;
        let phase = match ((self.0 & Self::PHASE_MASK) >> Self::PHASE_SHIFT) as u8 {
            0 => ArrivalPhase::Reserved,
            1 => ArrivalPhase::PendingSpawn,
            2 => ArrivalPhase::Active,
            3 => ArrivalPhase::Moving,
            4 => ArrivalPhase::Dead,
            _ => return Err(ArrivalStateError::InvalidPhase),
        };
        let raw_home = ((self.0 & Self::HOME_MASK) >> Self::HOME_SHIFT) as u16;
        let home = if self.0 & Self::ROUTE_PRESENT != 0 {
            Some(raw_home)
        } else {
            if raw_home != 0 {
                return Err(ArrivalStateError::HomeWithoutRoute);
            }
            None
        };
        Ok(DecodedControl { phase, epoch, home })
    }

    fn with_phase(mut self, phase: ArrivalPhase) -> Self {
        self.0 = (self.0 & !Self::PHASE_MASK) | ((phase as u64) << Self::PHASE_SHIFT);
        self
    }

    fn with_epoch(mut self, epoch: RouteEpoch) -> Self {
        self.0 = (self.0 & !Self::EPOCH_MASK) | u64::from(epoch.0);
        self
    }

    fn with_route(mut self, home: u16) -> Self {
        self.0 = (self.0 & !Self::HOME_MASK)
            | (u64::from(home) << Self::HOME_SHIFT)
            | Self::ROUTE_PRESENT;
        self
    }

    fn without_route(mut self) -> Self {
        self.0 &= !(Self::HOME_MASK | Self::ROUTE_PRESENT);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecodedControl {
    phase: ArrivalPhase,
    epoch: RouteEpoch,
    home: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecodedArrival {
    phase: ArrivalPhase,
    epoch: RouteEpoch,
    home: Option<u16>,
    destination: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrivalStateError {
    ReservedBits,
    InvalidEpoch,
    InvalidPhase,
    HomeWithoutRoute,
    ProducerPresence,
    UnexpectedRoute,
    UnexpectedDestination,
    MissingMovementRoute,
    SameMovementHome,
    InitialMovementEpoch,
}

struct ArrivalState {
    control: ArrivalControl,
    producer: Option<Arc<InboxProducer>>,
    /// Valid only while the decoded phase is `Moving`.
    moving_destination: u16,
}

impl ArrivalState {
    fn reserved() -> Self {
        Self {
            control: ArrivalControl::reserved(),
            producer: None,
            moving_destination: 0,
        }
    }

    fn decode(&self) -> Result<DecodedArrival, ArrivalStateError> {
        let control = self.control.decode()?;
        if control.home.is_some() != self.producer.is_some() {
            return Err(ArrivalStateError::ProducerPresence);
        }
        let destination = match control.phase {
            ArrivalPhase::Moving => {
                let source = control
                    .home
                    .ok_or(ArrivalStateError::MissingMovementRoute)?;
                if source == self.moving_destination {
                    return Err(ArrivalStateError::SameMovementHome);
                }
                if control.epoch == RouteEpoch::INITIAL {
                    return Err(ArrivalStateError::InitialMovementEpoch);
                }
                Some(self.moving_destination)
            }
            ArrivalPhase::Reserved => {
                if control.epoch != RouteEpoch::INITIAL || control.home.is_some() {
                    return Err(ArrivalStateError::UnexpectedRoute);
                }
                if self.moving_destination != 0 {
                    return Err(ArrivalStateError::UnexpectedDestination);
                }
                None
            }
            ArrivalPhase::Dead => {
                if control.home.is_some() {
                    return Err(ArrivalStateError::UnexpectedRoute);
                }
                if self.moving_destination != 0 {
                    return Err(ArrivalStateError::UnexpectedDestination);
                }
                None
            }
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active => {
                if self.moving_destination != 0 {
                    return Err(ArrivalStateError::UnexpectedDestination);
                }
                None
            }
        };
        Ok(DecodedArrival {
            phase: control.phase,
            epoch: control.epoch,
            home: control.home,
            destination,
        })
    }

    fn route(&self, decoded: DecodedArrival) -> Option<DirectoryEntry> {
        Some((
            usize::from(decoded.home?),
            Arc::clone(self.producer.as_ref()?),
        ))
    }

    fn install_route(&mut self, home: u16, producer: Arc<InboxProducer>) {
        self.control = self.control.with_route(home);
        self.producer = Some(producer);
    }

    fn clear_route(&mut self) {
        self.control = self.control.without_route();
        self.producer = None;
        self.moving_destination = 0;
    }
}

/// Stable cross-thread identity for one directory generation.
///
/// The production arrival queues and wake protocol are later C3 packets. This
/// cell deliberately owns only the lifecycle, coherent route projection, and
/// inactive exact-movement precursor needed to retire the split live and route
/// maps without claiming those later authorities.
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
            state: RwLock::new(ArrivalState::reserved()),
        });
        let replaced = guard.entries.insert(key, Arc::clone(&cell));
        debug_assert!(replaced.is_none());
        Ok(PreparedProcessPublication {
            owner: Arc::clone(self),
            key,
            cell,
            phase: None,
            route: None,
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
            let Ok(decoded) = state.decode() else {
                return false;
            };
            if matches!(decoded.phase, ArrivalPhase::Reserved | ArrivalPhase::Dead) {
                return false;
            }
            state.control = state.control.with_phase(ArrivalPhase::Dead);
            state.clear_route();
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
                state.decode().is_ok_and(|decoded| {
                    matches!(
                        decoded.phase,
                        ArrivalPhase::PendingSpawn | ArrivalPhase::Active | ArrivalPhase::Moving
                    )
                })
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
        state.decode().ok().and_then(|decoded| {
            matches!(
                decoded.phase,
                ArrivalPhase::PendingSpawn | ArrivalPhase::Active | ArrivalPhase::Moving
            )
            .then_some(cell.generation)
        })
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
            let decoded = state
                .decode()
                .map_err(|_| PendingSpawnActivationError::CorruptState)?;
            if !matches!(decoded.phase, ArrivalPhase::PendingSpawn) {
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
        let decoded = state.decode().ok()?;
        matches!(
            decoded.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active | ArrivalPhase::Moving
        )
        .then(|| state.route(decoded))
        .flatten()
    }

    fn resolve_route(&self, pid: &Pid) -> Result<ResolvedRoute, RouteMigrationError> {
        let key = self.local_key(pid).ok_or(RouteMigrationError::ForeignPid)?;
        if !self.routes_enabled.load(Ordering::Acquire) {
            return Err(RouteMigrationError::RoutesDisabled);
        }
        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard
            .entries
            .get(&key)
            .ok_or(RouteMigrationError::NotLive)?;
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = state
            .decode()
            .map_err(|_| RouteMigrationError::CorruptState)?;
        let source = decoded.home.ok_or(RouteMigrationError::MissingRoute)?;
        let phase = match decoded.phase {
            ArrivalPhase::PendingSpawn => ResolvedRoutePhase::PendingSpawn { home: source },
            ArrivalPhase::Active => ResolvedRoutePhase::Active { home: source },
            ArrivalPhase::Moving => ResolvedRoutePhase::Moving {
                source,
                destination: decoded
                    .destination
                    .ok_or(RouteMigrationError::CorruptState)?,
            },
            ArrivalPhase::Reserved | ArrivalPhase::Dead => {
                return Err(RouteMigrationError::NotLive);
            }
        };
        let producer = state
            .producer
            .as_ref()
            .ok_or(RouteMigrationError::MissingRoute)?;
        Ok(ResolvedRoute {
            generation: cell.generation,
            epoch: decoded.epoch,
            phase,
            producer: Arc::clone(producer),
        })
    }

    fn begin_route_migration(
        &self,
        pid: &Pid,
        expected: &ResolvedRoute,
        destination: usize,
    ) -> Result<StartedRouteMigration, RouteMigrationError> {
        let key = self.local_key(pid).ok_or(RouteMigrationError::ForeignPid)?;
        if !self.routes_enabled.load(Ordering::Acquire) {
            return Err(RouteMigrationError::RoutesDisabled);
        }
        let destination =
            u16::try_from(destination).map_err(|_| RouteMigrationError::HomeOutOfRange)?;
        let ResolvedRoutePhase::Active { home: source } = expected.phase else {
            return Err(RouteMigrationError::NotActive);
        };
        if source == destination {
            return Err(RouteMigrationError::SameDestination);
        }

        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard
            .entries
            .get(&key)
            .cloned()
            .ok_or(RouteMigrationError::NotLive)?;
        if cell.generation != expected.generation {
            return Err(RouteMigrationError::StaleGeneration);
        }
        let mut state = cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = state
            .decode()
            .map_err(|_| RouteMigrationError::CorruptState)?;
        if !matches!(decoded.phase, ArrivalPhase::Active) {
            return Err(RouteMigrationError::NotActive);
        }
        if decoded.epoch != expected.epoch {
            return Err(RouteMigrationError::StaleEpoch);
        }
        let actual_source = decoded.home.ok_or(RouteMigrationError::MissingRoute)?;
        if actual_source != source {
            return Err(RouteMigrationError::StaleSource);
        }
        let current_producer = state
            .producer
            .as_ref()
            .ok_or(RouteMigrationError::MissingRoute)?;
        if !Arc::ptr_eq(current_producer, &expected.producer) {
            return Err(RouteMigrationError::StaleProducer);
        }
        let epoch = decoded
            .epoch
            .checked_next()
            .ok_or(RouteMigrationError::RouteEpochExhausted)?;

        state.control = state
            .control
            .with_epoch(epoch)
            .with_phase(ArrivalPhase::Moving);
        state.moving_destination = destination;
        drop(state);
        drop(guard);
        Ok(StartedRouteMigration {
            generation: cell.generation,
            epoch,
            source,
            destination,
            producer: Arc::clone(&expected.producer),
        })
    }

    fn prepare_route_migration_activation(
        &self,
        pid: &Pid,
        migration: &StartedRouteMigration,
    ) -> Result<PreparedRouteMigrationActivation<'_>, RouteMigrationError> {
        let key = self.local_key(pid).ok_or(RouteMigrationError::ForeignPid)?;
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard
            .entries
            .get(&key)
            .cloned()
            .ok_or(RouteMigrationError::NotLive)?;
        validate_moving_state(&cell, migration)?;
        Ok(PreparedRouteMigrationActivation {
            guard,
            key,
            cell,
            expected: migration.clone(),
        })
    }

    fn prepare_route_migration_restoration(
        &self,
        pid: &Pid,
        migration: &StartedRouteMigration,
    ) -> Result<PreparedRouteMigrationRestoration<'_>, RouteMigrationError> {
        let key = self.local_key(pid).ok_or(RouteMigrationError::ForeignPid)?;
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard
            .entries
            .get(&key)
            .cloned()
            .ok_or(RouteMigrationError::NotLive)?;
        validate_moving_state(&cell, migration)?;
        Ok(PreparedRouteMigrationRestoration {
            guard,
            key,
            cell,
            expected: migration.clone(),
        })
    }

    fn abandon_route_migration(
        &self,
        pid: &Pid,
        migration: &StartedRouteMigration,
    ) -> RouteMigrationCleanup {
        let Some(key) = self.local_key(pid) else {
            return RouteMigrationCleanup::Inconclusive;
        };
        let mut guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(cell) = guard.entries.get(&key) else {
            return RouteMigrationCleanup::AlreadyTerminal;
        };
        if cell.generation != migration.generation {
            return RouteMigrationCleanup::AlreadyTerminal;
        }
        match validate_moving_state(cell, migration) {
            Ok(()) => {
                let mut state = cell
                    .state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.control = state.control.with_phase(ArrivalPhase::Dead);
                state.clear_route();
                drop(state);
                guard.entries.remove(&key);
            }
            Err(_) => return RouteMigrationCleanup::Inconclusive,
        }
        drop(guard);
        if let Some(domain) = self.native_resource_domain.get() {
            domain.process_exited(pid);
        }
        RouteMigrationCleanup::Won
    }

    fn seed_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<(), RouteUpdateError> {
        let key = self.local_key(pid).ok_or(RouteUpdateError::ForeignPid)?;
        let home = checked_route_home(home)?;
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
        let decoded = state.decode().map_err(|_| RouteUpdateError::CorruptState)?;
        if !matches!(
            decoded.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
        ) {
            return Err(RouteUpdateError::NotLive);
        }
        if decoded.home.is_some() {
            return Err(RouteUpdateError::RouteAlreadyPresent);
        }
        state.install_route(home, producer);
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
        let next_epoch = {
            let state = cell
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let decoded = state.decode().map_err(|_| RouteUpdateError::CorruptState)?;
            if !matches!(decoded.phase, ArrivalPhase::Active) {
                return Err(RouteUpdateError::NotLive);
            }
            let Some(current_producer) = state.producer.as_ref() else {
                return Err(RouteUpdateError::MissingRoute);
            };
            if !Arc::ptr_eq(current_producer, producer) {
                return Err(RouteUpdateError::StaleProducer);
            }
            decoded
                .epoch
                .checked_next()
                .ok_or(RouteUpdateError::RouteEpochExhausted)?
        };
        Ok(PreparedRouteHomeUpdate {
            guard,
            key,
            cell,
            next_epoch,
        })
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
        let Ok(decoded) = state.decode() else {
            return (false, false);
        };
        let live = matches!(
            decoded.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active | ArrivalPhase::Moving
        );
        (live, live && decoded.home.is_some())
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
    HomeOutOfRange,
    Capacity,
    GenerationExhausted,
    CorruptState,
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
    HomeOutOfRange,
    RouteEpochExhausted,
    CorruptState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResolvedRoutePhase {
    PendingSpawn { home: u16 },
    Active { home: u16 },
    Moving { source: u16, destination: u16 },
}

#[derive(Clone)]
pub(crate) struct ResolvedRoute {
    pub(crate) generation: DirectoryGeneration,
    pub(crate) epoch: RouteEpoch,
    pub(crate) phase: ResolvedRoutePhase,
    pub(crate) producer: Arc<InboxProducer>,
}

#[derive(Clone)]
pub(crate) struct StartedRouteMigration {
    pub(crate) generation: DirectoryGeneration,
    pub(crate) epoch: RouteEpoch,
    pub(crate) source: u16,
    pub(crate) destination: u16,
    pub(crate) producer: Arc<InboxProducer>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RouteMigrationCleanup {
    Won,
    AlreadyTerminal,
    Inconclusive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RouteMigrationError {
    ForeignPid,
    RoutesDisabled,
    NotLive,
    MissingRoute,
    NotActive,
    StaleGeneration,
    StaleEpoch,
    StaleSource,
    StaleProducer,
    StaleDestination,
    SameDestination,
    HomeOutOfRange,
    RouteEpochExhausted,
    CorruptState,
}

fn validate_moving_state(
    cell: &ArrivalCell,
    migration: &StartedRouteMigration,
) -> Result<(), RouteMigrationError> {
    if cell.generation != migration.generation {
        return Err(RouteMigrationError::StaleGeneration);
    }
    let state = cell
        .state
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let decoded = state
        .decode()
        .map_err(|_| RouteMigrationError::CorruptState)?;
    if !matches!(decoded.phase, ArrivalPhase::Moving) {
        return Err(RouteMigrationError::NotActive);
    }
    if decoded.epoch != migration.epoch {
        return Err(RouteMigrationError::StaleEpoch);
    }
    if decoded.home != Some(migration.source) {
        return Err(RouteMigrationError::StaleSource);
    }
    if decoded.destination != Some(migration.destination) {
        return Err(RouteMigrationError::StaleDestination);
    }
    let Some(producer) = state.producer.as_ref() else {
        return Err(RouteMigrationError::MissingRoute);
    };
    if !Arc::ptr_eq(producer, &migration.producer) {
        return Err(RouteMigrationError::StaleProducer);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PendingSpawnActivationError {
    ForeignPid,
    NotLive,
    StaleGeneration,
    NotPendingSpawn,
    CorruptState,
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
    route: Option<(u16, Arc<InboxProducer>)>,
    published: bool,
}

/// A validated migration-home update which retains the exact publication
/// shard until the destination finishes seating the resident.
pub(crate) struct PreparedRouteHomeUpdate<'a> {
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
    cell: Arc<ArrivalCell>,
    next_epoch: RouteEpoch,
}

/// An exact `Moving -> Active` transition pinned under the PID shard.
#[must_use = "a prepared migration remains Moving until published"]
pub(crate) struct PreparedRouteMigrationActivation<'a> {
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
    cell: Arc<ArrivalCell>,
    expected: StartedRouteMigration,
}

/// An exact `Moving -> Active(source)` transition pinned under the PID shard.
#[must_use = "a prepared migration remains Moving until restored"]
pub(crate) struct PreparedRouteMigrationRestoration<'a> {
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
    cell: Arc<ArrivalCell>,
    expected: StartedRouteMigration,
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
        let home = checked_route_home(home)
            .expect("a scheduler home passed to the route adapter must fit in u16");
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
        state.control = state.control.with_route(home).with_epoch(self.next_epoch);
    }
}

impl PreparedRouteMigrationActivation<'_> {
    pub(crate) fn publish(self) {
        let current = self
            .guard
            .entries
            .get(&self.key)
            .expect("a prepared moving route remains present while locked");
        assert!(Arc::ptr_eq(current, &self.cell));
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.control = state
            .control
            .with_route(self.expected.destination)
            .with_phase(ArrivalPhase::Active);
        state.moving_destination = 0;
    }
}

impl PreparedRouteMigrationRestoration<'_> {
    pub(crate) fn publish(self) {
        let current = self
            .guard
            .entries
            .get(&self.key)
            .expect("a prepared moving route remains present while locked");
        assert!(Arc::ptr_eq(current, &self.cell));
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.control = state
            .control
            .with_route(self.expected.source)
            .with_phase(ArrivalPhase::Active);
        state.moving_destination = 0;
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
        state.control = state.control.with_phase(ArrivalPhase::Active);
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
        let route = route
            .map(|(home, producer)| checked_route_home(home).map(|home| (home, producer)))
            .transpose()
            .map_err(|_| PublicationReservationError::HomeOutOfRange)?;
        let state = self
            .cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = state
            .decode()
            .map_err(|_| PublicationReservationError::CorruptState)?;
        if !matches!(decoded.phase, ArrivalPhase::Reserved) {
            return Err(PublicationReservationError::CorruptState);
        }
        drop(state);
        self.route = route;
        self.phase = Some(phase);
        Ok(self.generation())
    }

    #[cfg(test)]
    pub(crate) fn publish(mut self) {
        let _ = self.try_publish();
    }

    pub(crate) fn try_publish(&mut self) -> bool {
        let guard = self.owner.shards[shard_of_key(self.key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(current) = guard.entries.get(&self.key) else {
            return false;
        };
        if !Arc::ptr_eq(current, &self.cell) {
            return false;
        }
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Ok(decoded) = state.decode() else {
            return false;
        };
        if !matches!(decoded.phase, ArrivalPhase::Reserved) {
            return false;
        }
        let Some(phase) = self.phase else {
            return false;
        };
        let phase = match phase {
            PublicationPhase::PendingSpawn => ArrivalPhase::PendingSpawn,
            PublicationPhase::Active => ArrivalPhase::Active,
        };
        if let Some((home, producer)) = self.route.take() {
            state.install_route(home, producer);
        }
        state.control = state.control.with_phase(phase);
        self.published = true;
        true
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
            Arc::ptr_eq(current, &self.cell) && current.generation == self.cell.generation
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

    pub(crate) fn resolve_route(&self, pid: &Pid) -> Result<ResolvedRoute, RouteMigrationError> {
        self.publication.resolve_route(pid)
    }

    pub(crate) fn begin_route_migration(
        &self,
        pid: &Pid,
        expected: &ResolvedRoute,
        destination: usize,
    ) -> Result<StartedRouteMigration, RouteMigrationError> {
        self.publication
            .begin_route_migration(pid, expected, destination)
    }

    pub(crate) fn prepare_route_migration_activation(
        &self,
        pid: &Pid,
        migration: &StartedRouteMigration,
    ) -> Result<PreparedRouteMigrationActivation<'_>, RouteMigrationError> {
        self.publication
            .prepare_route_migration_activation(pid, migration)
    }

    pub(crate) fn prepare_route_migration_restoration(
        &self,
        pid: &Pid,
        migration: &StartedRouteMigration,
    ) -> Result<PreparedRouteMigrationRestoration<'_>, RouteMigrationError> {
        self.publication
            .prepare_route_migration_restoration(pid, migration)
    }

    pub(crate) fn abandon_route_migration(
        &self,
        pid: &Pid,
        migration: &StartedRouteMigration,
    ) -> RouteMigrationCleanup {
        self.publication.abandon_route_migration(pid, migration)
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
                        state.decode().is_ok_and(|decoded| {
                            matches!(
                                decoded.phase,
                                ArrivalPhase::PendingSpawn
                                    | ArrivalPhase::Active
                                    | ArrivalPhase::Moving
                            ) && decoded.home.is_some()
                        })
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
                state
                    .decode()
                    .is_ok_and(|decoded| {
                        matches!(
                            decoded.phase,
                            ArrivalPhase::PendingSpawn
                                | ArrivalPhase::Active
                                | ArrivalPhase::Moving
                        )
                    })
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
                        cell.state
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .decode()
                            .is_ok_and(|decoded| {
                                matches!(
                                    decoded.phase,
                                    ArrivalPhase::PendingSpawn
                                        | ArrivalPhase::Active
                                        | ArrivalPhase::Moving
                                )
                            })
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
                    !cell
                        .state
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .decode()
                        .is_ok_and(|decoded| {
                            matches!(
                                decoded.phase,
                                ArrivalPhase::PendingSpawn
                                    | ArrivalPhase::Active
                                    | ArrivalPhase::Moving
                            )
                        })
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
    pub(crate) fn set_route_epoch(&self, pid: &Pid, epoch: RouteEpoch) {
        let key = self
            .publication
            .local_key(pid)
            .expect("an epoch test requires an exact local pid");
        let guard = self.publication.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard
            .entries
            .get(&key)
            .expect("an epoch test requires a live pid");
        let mut state = cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.control = state.control.with_epoch(epoch);
    }

    #[cfg(test)]
    pub(crate) fn arrival_cell_identity(&self, pid: &Pid) -> Option<usize> {
        let key = self.publication.local_key(pid)?;
        let guard = self.publication.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .get(&key)
            .map(|cell| Arc::as_ptr(cell) as usize)
    }

    #[cfg(test)]
    pub(crate) fn set_arrival_control_raw(&self, pid: &Pid, raw: u64) {
        let key = self
            .publication
            .local_key(pid)
            .expect("a corruption test requires an exact local pid");
        let guard = self.publication.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard
            .entries
            .get(&key)
            .expect("a corruption test requires a live pid");
        cell.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .control = ArrivalControl(raw);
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

    fn decoded_state(
        phase: ArrivalPhase,
        epoch: u32,
        route: Option<(u16, Arc<InboxProducer>)>,
        destination: u16,
    ) -> ArrivalState {
        let mut state = ArrivalState::reserved();
        state.control = state
            .control
            .with_phase(phase)
            .with_epoch(RouteEpoch(epoch));
        if let Some((home, producer)) = route {
            state.install_route(home, producer);
        }
        state.moving_destination = destination;
        state
    }

    #[test]
    fn packed_arrival_decode_is_total_and_rejects_every_reserved_encoding() {
        let producer = crate::inbox::Inbox::new().producer();
        let valid = decoded_state(
            ArrivalPhase::Active,
            1,
            Some((u16::MAX, Arc::clone(&producer))),
            0,
        );
        assert_eq!(
            valid.decode().unwrap(),
            DecodedArrival {
                phase: ArrivalPhase::Active,
                epoch: RouteEpoch::INITIAL,
                home: Some(u16::MAX),
                destination: None,
            }
        );
        let moving = decoded_state(ArrivalPhase::Moving, 2, Some((u16::MAX, producer)), 0);
        assert_eq!(moving.decode().unwrap().home, Some(u16::MAX));
        assert_eq!(moving.decode().unwrap().destination, Some(0));

        for phase in 5_u64..=u64::from(u8::MAX) {
            let mut corrupt = valid.control.0 & !ArrivalControl::PHASE_MASK;
            corrupt |= phase << ArrivalControl::PHASE_SHIFT;
            let state = ArrivalState {
                control: ArrivalControl(corrupt),
                producer: valid.producer.clone(),
                moving_destination: 0,
            };
            assert_eq!(state.decode(), Err(ArrivalStateError::InvalidPhase));
        }
        for bit in 57..=63 {
            let state = ArrivalState {
                control: ArrivalControl(valid.control.0 | (1_u64 << bit)),
                producer: valid.producer.clone(),
                moving_destination: 0,
            };
            assert_eq!(state.decode(), Err(ArrivalStateError::ReservedBits));
        }
        let zero_epoch = ArrivalState {
            control: ArrivalControl(valid.control.0 & !ArrivalControl::EPOCH_MASK),
            producer: valid.producer.clone(),
            moving_destination: 0,
        };
        assert_eq!(zero_epoch.decode(), Err(ArrivalStateError::InvalidEpoch));
    }

    #[test]
    fn packed_arrival_decode_rejects_invalid_field_combinations() {
        let producer = crate::inbox::Inbox::new().producer();
        let valid = decoded_state(ArrivalPhase::Active, 1, Some((7, Arc::clone(&producer))), 0);

        let home_without_route = ArrivalState {
            control: ArrivalControl(valid.control.0 & !ArrivalControl::ROUTE_PRESENT),
            producer: None,
            moving_destination: 0,
        };
        assert_eq!(
            home_without_route.decode(),
            Err(ArrivalStateError::HomeWithoutRoute)
        );
        let missing_producer = ArrivalState {
            control: valid.control,
            producer: None,
            moving_destination: 0,
        };
        assert_eq!(
            missing_producer.decode(),
            Err(ArrivalStateError::ProducerPresence)
        );
        let producer_without_route = ArrivalState {
            control: valid.control.without_route(),
            producer: Some(Arc::clone(&producer)),
            moving_destination: 0,
        };
        assert_eq!(
            producer_without_route.decode(),
            Err(ArrivalStateError::ProducerPresence)
        );
        let unexpected_destination = ArrivalState {
            moving_destination: 9,
            ..valid
        };
        assert_eq!(
            unexpected_destination.decode(),
            Err(ArrivalStateError::UnexpectedDestination)
        );
        let missing_movement_route = decoded_state(ArrivalPhase::Moving, 2, None, 9);
        assert_eq!(
            missing_movement_route.decode(),
            Err(ArrivalStateError::MissingMovementRoute)
        );
        let same_home = decoded_state(ArrivalPhase::Moving, 2, Some((9, Arc::clone(&producer))), 9);
        assert_eq!(same_home.decode(), Err(ArrivalStateError::SameMovementHome));
        let initial_moving =
            decoded_state(ArrivalPhase::Moving, 1, Some((8, Arc::clone(&producer))), 9);
        assert_eq!(
            initial_moving.decode(),
            Err(ArrivalStateError::InitialMovementEpoch)
        );
        let reserved_route = decoded_state(
            ArrivalPhase::Reserved,
            1,
            Some((1, Arc::clone(&producer))),
            0,
        );
        assert_eq!(
            reserved_route.decode(),
            Err(ArrivalStateError::UnexpectedRoute)
        );
        let dead_route = decoded_state(ArrivalPhase::Dead, 2, Some((1, producer)), 0);
        assert_eq!(dead_route.decode(), Err(ArrivalStateError::UnexpectedRoute));
    }

    #[test]
    fn corrupt_arrival_state_fails_closed_across_observation_and_mutation() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        set.enable_routes();
        let target = pid(&domain, 91, 0);
        let producer = crate::inbox::Inbox::new().producer();
        let prepared = set
            .prepare_publication(
                &target,
                Some((0, Arc::clone(&producer))),
                PublicationPhase::Active,
            )
            .unwrap();
        let generation = prepared.generation();
        prepared.publish();
        set.set_arrival_control_raw(&target, 0);

        assert!(!set.contains(&target));
        assert_eq!(set.generation(&target), None);
        assert!(set.route(&target).is_none());
        assert_eq!(set.len(), 0);
        assert_eq!(set.route_len(), 0);
        assert!(set.snapshot().is_empty());
        assert!(matches!(
            set.resolve_route(&target),
            Err(RouteMigrationError::CorruptState)
        ));
        assert_eq!(
            set.seed_initial_route(&target, generation, 1, Arc::clone(&producer)),
            Err(RouteUpdateError::CorruptState)
        );
        assert_eq!(
            set.prepare_route_home_update(&target, generation, &producer)
                .err(),
            Some(RouteUpdateError::CorruptState)
        );
        assert_eq!(
            set.prepare_pending_spawn_activation(&target, generation)
                .err(),
            Some(PendingSpawnActivationError::CorruptState)
        );
        assert!(!set.remove(&target));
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
        let key = set.publication.local_key(&target).unwrap();
        let guard = set.publication.shards[shard_of_key(key)].read().unwrap();
        let state = guard.entries.get(&key).unwrap().state.read().unwrap();
        let decoded = state.decode().unwrap();
        assert_eq!(decoded.epoch, RouteEpoch::INITIAL);
        assert!(decoded.home.is_none());
        assert!(state.producer.is_none());
    }
}
