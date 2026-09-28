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

#[cfg(feature = "term-heap-kernel-migration")]
use crate::inbox::ArrivalIngress;
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) type DirectoryEntry = (usize, Arc<InboxProducer>);
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) type DirectoryEntry = usize;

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
    Closing = 4,
    Dead = 5,
}

impl PublicationPhase {
    const fn arrival(self) -> ArrivalPhase {
        match self {
            Self::PendingSpawn => ArrivalPhase::PendingSpawn,
            Self::Active => ArrivalPhase::Active,
        }
    }

    const fn from_arrival(phase: ArrivalPhase) -> Option<Self> {
        match phase {
            ArrivalPhase::PendingSpawn => Some(Self::PendingSpawn),
            ArrivalPhase::Active => Some(Self::Active),
            ArrivalPhase::Reserved
            | ArrivalPhase::Moving
            | ArrivalPhase::Closing
            | ArrivalPhase::Dead => None,
        }
    }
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
            4 => ArrivalPhase::Closing,
            5 => ArrivalPhase::Dead,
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
    /// Original visible phase retained by `Moving`, `Closing`, and `Dead`.
    source_phase: Option<PublicationPhase>,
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
    MissingSourcePhase,
    UnexpectedSourcePhase,
    UnexpectedCloseClaim,
    UnexpectedCleanup,
}

struct ArrivalState {
    control: ArrivalControl,
    /// Valid only while the decoded phase is `Moving`.
    moving_destination: u16,
    /// Exact visible phase from which movement or terminal close began.
    source_phase: Option<PublicationPhase>,
    /// Exactly one cleanup owner may advance `Closing` to `Dead`.
    close_claimed: bool,
    /// Published only with `Dead`, after resident cleanup is complete.
    cleanup_complete: bool,
}

impl ArrivalState {
    fn reserved() -> Self {
        Self {
            control: ArrivalControl::reserved(),
            moving_destination: 0,
            source_phase: None,
            close_claimed: false,
            cleanup_complete: false,
        }
    }

    fn decode(&self, producer_present: bool) -> Result<DecodedArrival, ArrivalStateError> {
        let control = self.control.decode()?;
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
                if self.source_phase.is_none() {
                    return Err(ArrivalStateError::MissingSourcePhase);
                }
                Some(self.moving_destination)
            }
            ArrivalPhase::Reserved => {
                if control.epoch != RouteEpoch::INITIAL || control.home.is_some() {
                    return Err(ArrivalStateError::UnexpectedRoute);
                }
                if producer_present {
                    return Err(ArrivalStateError::ProducerPresence);
                }
                if self.moving_destination != 0 {
                    return Err(ArrivalStateError::UnexpectedDestination);
                }
                if self.source_phase.is_some() {
                    return Err(ArrivalStateError::UnexpectedSourcePhase);
                }
                None
            }
            ArrivalPhase::Closing | ArrivalPhase::Dead => {
                if control.home.is_some() {
                    return Err(ArrivalStateError::UnexpectedRoute);
                }
                if self.moving_destination != 0 {
                    return Err(ArrivalStateError::UnexpectedDestination);
                }
                if self.source_phase.is_none() {
                    return Err(ArrivalStateError::MissingSourcePhase);
                }
                None
            }
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active => {
                if self.moving_destination != 0 {
                    return Err(ArrivalStateError::UnexpectedDestination);
                }
                if self.source_phase.is_some() {
                    return Err(ArrivalStateError::UnexpectedSourcePhase);
                }
                None
            }
        };
        if matches!(
            control.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active | ArrivalPhase::Moving
        ) && control.home.is_some() != producer_present
        {
            return Err(ArrivalStateError::ProducerPresence);
        }
        if !matches!(control.phase, ArrivalPhase::Closing) && self.close_claimed {
            return Err(ArrivalStateError::UnexpectedCloseClaim);
        }
        if matches!(control.phase, ArrivalPhase::Dead) != self.cleanup_complete {
            return Err(ArrivalStateError::UnexpectedCleanup);
        }
        Ok(DecodedArrival {
            phase: control.phase,
            epoch: control.epoch,
            home: control.home,
            destination,
            source_phase: self.source_phase,
        })
    }

    fn install_route(&mut self, home: u16) {
        self.control = self.control.with_route(home);
    }

    fn clear_route(&mut self) {
        self.control = self.control.without_route();
        self.moving_destination = 0;
    }

    fn finish_movement(&mut self, home: u16, phase: PublicationPhase) {
        self.control = self.control.with_route(home).with_phase(phase.arrival());
        self.moving_destination = 0;
        self.source_phase = None;
    }
}

/// Stable cross-thread identity for one directory generation.
///
/// This cell owns the complete process-layer directory lifecycle and coherent
/// route projection. In selected production it also owns the lazily installed
/// `ArrivalIngress` and its accepted, observed, and wake frontiers. Boxed
/// residents and scheduler movement adoption remain separate C3 authorities.
struct ArrivalCell {
    generation: DirectoryGeneration,
    key: LocalLivePidKey,
    owner: Weak<ProcessPublication>,
    /// Installed once with the first route and retained through pinned `Dead`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    producer: OnceLock<Arc<InboxProducer>>,
    /// Installed lazily by the first selected cross-owner arrival.
    #[cfg(feature = "term-heap-kernel-migration")]
    ingress: OnceLock<Arc<ArrivalIngress>>,
    state: RwLock<ArrivalState>,
}

impl ArrivalCell {
    fn decode(&self, state: &ArrivalState) -> Result<DecodedArrival, ArrivalStateError> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let producer_present = self.producer.get().is_some();
        #[cfg(feature = "term-heap-kernel-migration")]
        let producer_present = state.control.decode()?.home.is_some();
        state.decode(producer_present)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn producer(&self) -> Option<&Arc<InboxProducer>> {
        self.producer.get()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn install_producer(&self, producer: Arc<InboxProducer>) -> Result<(), ArrivalStateError> {
        self.producer
            .set(producer)
            .map_err(|_| ArrivalStateError::ProducerPresence)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn ingress(&self) -> Option<&Arc<ArrivalIngress>> {
        self.ingress.get()
    }
}

impl Drop for ArrivalCell {
    fn drop(&mut self) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let mut guard = owner.shards[shard_of_key(self.key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let should_reclaim = guard.entries.get(&self.key).is_some_and(|entry| {
            matches!(
                entry,
                PublicationEntry::Dead(dead)
                    if dead.generation == self.generation
                        && std::ptr::eq(dead.cell.as_ptr(), self as *const ArrivalCell)
            )
        });
        if should_reclaim {
            guard.entries.remove(&self.key);
            #[cfg(feature = "test-observability")]
            owner
                .lifecycle_counters
                .increment(&owner.lifecycle_counters.reclamations);
        }
    }
}

struct DeadPublication {
    generation: DirectoryGeneration,
    cell: Weak<ArrivalCell>,
}

enum PublicationEntry {
    Live(Arc<ArrivalCell>),
    Dead(DeadPublication),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClosingSealState {
    Closing { claimed: bool },
    Dead,
}

impl PublicationEntry {
    fn live(&self) -> Option<&Arc<ArrivalCell>> {
        match self {
            Self::Live(cell) => Some(cell),
            Self::Dead(_) => None,
        }
    }
}

#[derive(Default)]
struct PublicationShard {
    /// One physical record per reserved or published PID generation.
    ///
    /// Liveness and routing are projections of the stable arrival cell. There
    /// is no parallel membership set or route table.
    entries: HashMap<LocalLivePidKey, PublicationEntry>,
}

impl PublicationShard {
    fn assert_detached_root_contract(&self) {
        let Self { entries } = self;
        let _: &HashMap<LocalLivePidKey, PublicationEntry> = entries;
        let _: fn(&LocalLivePidKey) = LocalLivePidKey::assert_gc_field_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&InboxProducer) = InboxProducer::assert_detached_root_contract;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: fn(&ArrivalIngress) = ArrivalIngress::assert_detached_root_contract;
    }
}

#[cfg(feature = "test-observability")]
#[derive(Default)]
struct LifecycleCounters {
    saturated: AtomicBool,
    inconclusive: AtomicBool,
    reservations: AtomicU64,
    publications: AtomicU64,
    rollbacks: AtomicU64,
    close_begins: AtomicU64,
    close_claims: AtomicU64,
    dead_publications: AtomicU64,
    reclamations: AtomicU64,
    lookup_pin_acquisitions: AtomicU64,
    lookup_pin_releases: AtomicU64,
    generation_exhaustions: AtomicU64,
    route_exhaustions: AtomicU64,
}

#[cfg(feature = "test-observability")]
impl LifecycleCounters {
    fn increment(&self, counter: &AtomicU64) {
        let mut current = counter.load(Ordering::Relaxed);
        loop {
            if current == u64::MAX {
                self.saturated.store(true, Ordering::Relaxed);
                self.inconclusive.store(true, Ordering::Relaxed);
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

    fn mark_inconclusive(&self) {
        self.inconclusive.store(true, Ordering::Relaxed);
    }
}

#[cfg(feature = "test-observability")]
pub(crate) struct LifecycleObservation {
    pub(crate) saturated: bool,
    pub(crate) inconclusive: bool,
    pub(crate) reservations: u64,
    pub(crate) publications: u64,
    pub(crate) rollbacks: u64,
    pub(crate) close_begins: u64,
    pub(crate) close_claims: u64,
    pub(crate) dead_publications: u64,
    pub(crate) reclamations: u64,
    pub(crate) lookup_pin_acquisitions: u64,
    pub(crate) lookup_pin_releases: u64,
    pub(crate) generation_exhaustions: u64,
    pub(crate) route_exhaustions: u64,
    pub(crate) reserved_entries: u64,
    pub(crate) pending_spawn_entries: u64,
    pub(crate) active_entries: u64,
    pub(crate) moving_entries: u64,
    pub(crate) closing_entries: u64,
    pub(crate) dead_entries: u64,
    pub(crate) dead_cell_pins: u64,
    pub(crate) arrival_cell_bytes: usize,
    pub(crate) publication_entry_bytes: usize,
}

struct ProcessPublication {
    domain: VmIdentityDomain,
    shards: [RwLock<PublicationShard>; NUM_SHARDS],
    next_generation: AtomicU64,
    routes_enabled: AtomicBool,
    native_resource_domain: OnceLock<Arc<dreamvm_resources::NativeResourceDomain>>,
    #[cfg(feature = "test-observability")]
    lifecycle_counters: LifecycleCounters,
    #[cfg(test)]
    fail_next_reservation: std::sync::atomic::AtomicBool,
    /// One-shot fault after the initial-route producer is installed but before
    /// the matching route state becomes visible. The retry test proves that
    /// this otherwise unreachable interruption remains exact and recoverable.
    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    fail_after_initial_route_producer: std::sync::atomic::AtomicBool,
    /// One-shot lock-order probe run after `Closing` publication and before
    /// producer sealing. Tests use this to re-enter the same PID shard while a
    /// prepared NIF send is retained; production carries no hook or layout
    /// cost.
    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    before_producer_seal: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl ProcessPublication {
    fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            shards: core::array::from_fn(|_| RwLock::new(PublicationShard::default())),
            next_generation: AtomicU64::new(1),
            routes_enabled: AtomicBool::new(false),
            native_resource_domain: OnceLock::new(),
            #[cfg(feature = "test-observability")]
            lifecycle_counters: LifecycleCounters::default(),
            #[cfg(test)]
            fail_next_reservation: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
            fail_after_initial_route_producer: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
            before_producer_seal: std::sync::Mutex::new(None),
        }
    }

    fn assert_detached_root_contract(&self) {
        let Self {
            domain,
            shards,
            next_generation,
            routes_enabled,
            native_resource_domain,
            #[cfg(feature = "test-observability")]
            lifecycle_counters,
            #[cfg(test)]
            fail_next_reservation,
            #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
            fail_after_initial_route_producer,
            #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
            before_producer_seal,
        } = self;
        let _: &VmIdentityDomain = domain;
        let _: &[RwLock<PublicationShard>; NUM_SHARDS] = shards;
        let _: &AtomicU64 = next_generation;
        let _: &AtomicBool = routes_enabled;
        let _: &OnceLock<Arc<dreamvm_resources::NativeResourceDomain>> = native_resource_domain;
        #[cfg(feature = "test-observability")]
        let _: &LifecycleCounters = lifecycle_counters;
        #[cfg(test)]
        let _: &std::sync::atomic::AtomicBool = fail_next_reservation;
        #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
        let _: &std::sync::atomic::AtomicBool = fail_after_initial_route_producer;
        #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
        let _: &std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> = before_producer_seal;
        let _: fn(&PublicationShard) = PublicationShard::assert_detached_root_contract;
    }

    /// Seal the producer without holding a PID shard or arrival-cell lock,
    /// then revalidate the exact terminal generation.
    ///
    /// An admitted NIF send may route its trace through this same shard before
    /// releasing its producer reservation. Holding either directory lock while
    /// waiting for that reservation would form a lock cycle. `Closing` removes
    /// new route visibility first; the stable cell pins the producer while the
    /// drain runs outside the directory, and the second read proves which exact
    /// terminal state won the race.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn seal_closing_producer(
        &self,
        key: LocalLivePidKey,
        cell: &Arc<ArrivalCell>,
        source_phase: PublicationPhase,
        producer: Option<Arc<InboxProducer>>,
    ) -> Option<ClosingSealState> {
        #[cfg(test)]
        {
            let probe = self
                .before_producer_seal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(probe) = probe {
                probe();
            }
        }

        if let Some(producer) = producer {
            producer.close_admission();
        }

        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.entries.get(&key)? {
            PublicationEntry::Live(current) if Arc::ptr_eq(current, cell) => {
                let state = cell
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let decoded = cell.decode(&state).ok()?;
                (matches!(decoded.phase, ArrivalPhase::Closing)
                    && decoded.source_phase == Some(source_phase))
                .then_some(ClosingSealState::Closing {
                    claimed: state.close_claimed,
                })
            }
            PublicationEntry::Dead(dead)
                if dead.generation == cell.generation
                    && std::ptr::eq(dead.cell.as_ptr(), Arc::as_ptr(cell)) =>
            {
                let state = cell
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let decoded = cell.decode(&state).ok()?;
                (matches!(decoded.phase, ArrivalPhase::Dead)
                    && decoded.source_phase == Some(source_phase))
                .then_some(ClosingSealState::Dead)
            }
            PublicationEntry::Live(_) | PublicationEntry::Dead(_) => None,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn seal_closing_ingress(
        &self,
        key: LocalLivePidKey,
        cell: &Arc<ArrivalCell>,
        source_phase: PublicationPhase,
        ingress: Option<Arc<ArrivalIngress>>,
    ) -> Option<ClosingSealState> {
        if let Some(ingress) = ingress {
            ingress.close_admission();
        }
        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.entries.get(&key)? {
            PublicationEntry::Live(current) if Arc::ptr_eq(current, cell) => {
                let state = cell
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let decoded = cell.decode(&state).ok()?;
                (matches!(decoded.phase, ArrivalPhase::Closing)
                    && decoded.source_phase == Some(source_phase))
                .then_some(ClosingSealState::Closing {
                    claimed: state.close_claimed,
                })
            }
            PublicationEntry::Dead(dead)
                if dead.generation == cell.generation
                    && std::ptr::eq(dead.cell.as_ptr(), Arc::as_ptr(cell)) =>
            {
                let state = cell
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let decoded = cell.decode(&state).ok()?;
                (matches!(decoded.phase, ArrivalPhase::Dead)
                    && decoded.source_phase == Some(source_phase))
                .then_some(ClosingSealState::Dead)
            }
            PublicationEntry::Live(_) | PublicationEntry::Dead(_) => None,
        }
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
            key,
            owner: Arc::downgrade(self),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            producer: OnceLock::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            ingress: OnceLock::new(),
            state: RwLock::new(ArrivalState::reserved()),
        });
        let replaced = guard
            .entries
            .insert(key, PublicationEntry::Live(Arc::clone(&cell)));
        debug_assert!(replaced.is_none());
        #[cfg(feature = "test-observability")]
        self.lifecycle_counters
            .increment(&self.lifecycle_counters.reservations);
        Ok(PreparedProcessPublication {
            owner: Arc::clone(self),
            key,
            cell,
            phase: None,
            route: None,
            published: false,
        })
    }

    fn begin_close(
        self: &Arc<Self>,
        pid: &Pid,
        generation: Option<DirectoryGeneration>,
        notify_resources: bool,
    ) -> Option<ClosingProcessPublication> {
        let key = self.local_key(pid)?;
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard
            .entries
            .get(&key)
            .and_then(PublicationEntry::live)
            .cloned()?;
        if generation.is_some_and(|generation| generation != cell.generation) {
            return None;
        }
        let mut state = cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = cell.decode(&state).ok()?;
        let (newly_closing, source_phase) = match decoded.phase {
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active | ArrivalPhase::Moving => {
                let source_phase = PublicationPhase::from_arrival(decoded.phase)
                    .or(decoded.source_phase)
                    .expect("every visible or moving route retains its source phase");
                state.control = state.control.with_phase(ArrivalPhase::Closing);
                state.source_phase = Some(source_phase);
                state.clear_route();
                state.close_claimed = true;
                (true, source_phase)
            }
            ArrivalPhase::Closing if !state.close_claimed => {
                state.close_claimed = true;
                (
                    false,
                    decoded
                        .source_phase
                        .expect("Closing retains its exact visible source phase"),
                )
            }
            ArrivalPhase::Reserved | ArrivalPhase::Closing | ArrivalPhase::Dead => return None,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let producer = cell.producer().cloned();
        #[cfg(feature = "term-heap-kernel-migration")]
        let ingress = cell.ingress().cloned();
        drop(state);
        drop(guard);
        let closing = ClosingProcessPublication {
            owner: Arc::clone(self),
            key,
            cell,
            completed: false,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let seal = self.seal_closing_producer(key, &closing.cell, source_phase, producer);
        #[cfg(feature = "term-heap-kernel-migration")]
        let seal = self.seal_closing_ingress(key, &closing.cell, source_phase, ingress);
        if seal != Some(ClosingSealState::Closing { claimed: true }) {
            return None;
        }
        #[cfg(feature = "test-observability")]
        {
            if newly_closing {
                self.lifecycle_counters
                    .increment(&self.lifecycle_counters.close_begins);
            }
            self.lifecycle_counters
                .increment(&self.lifecycle_counters.close_claims);
        }
        if newly_closing
            && notify_resources
            && let Some(domain) = self.native_resource_domain.get()
        {
            domain.process_exited(pid);
        }
        Some(closing)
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
            .and_then(PublicationEntry::live)
            .is_some_and(|cell| {
                let state = cell
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cell.decode(&state).is_ok_and(|decoded| {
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
        let cell = guard.entries.get(&key)?.live()?;
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cell.decode(&state).ok().and_then(|decoded| {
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
            .and_then(PublicationEntry::live)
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
            let decoded = cell
                .decode(&state)
                .map_err(|_| PendingSpawnActivationError::CorruptState)?;
            if !matches!(decoded.phase, ArrivalPhase::PendingSpawn) {
                return Err(PendingSpawnActivationError::NotPendingSpawn);
            }
        }
        Ok(PreparedPendingSpawnActivation { guard, key, cell })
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
            .and_then(PublicationEntry::live)
            .cloned()
            .ok_or(RouteMigrationError::NotLive)?;
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = cell
            .decode(&state)
            .map_err(|_| RouteMigrationError::CorruptState)?;
        let phase = match decoded.phase {
            ArrivalPhase::PendingSpawn => ResolvedRoutePhase::PendingSpawn {
                home: decoded.home.ok_or(RouteMigrationError::MissingRoute)?,
            },
            ArrivalPhase::Active => ResolvedRoutePhase::Active {
                home: decoded.home.ok_or(RouteMigrationError::MissingRoute)?,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            ArrivalPhase::Moving => ResolvedRoutePhase::Moving {
                source: decoded.home.ok_or(RouteMigrationError::MissingRoute)?,
                destination: decoded
                    .destination
                    .ok_or(RouteMigrationError::CorruptState)?,
                source_phase: decoded
                    .source_phase
                    .ok_or(RouteMigrationError::CorruptState)?,
            },
            #[cfg(feature = "term-heap-kernel-migration")]
            ArrivalPhase::Moving => return Err(RouteMigrationError::NotActive),
            ArrivalPhase::Reserved | ArrivalPhase::Closing | ArrivalPhase::Dead => {
                return Err(RouteMigrationError::NotLive);
            }
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        cell.producer().ok_or(RouteMigrationError::MissingRoute)?;
        drop(state);
        #[cfg(feature = "test-observability")]
        self.lifecycle_counters
            .increment(&self.lifecycle_counters.lookup_pin_acquisitions);
        Ok(ResolvedRoute {
            generation: cell.generation,
            epoch: decoded.epoch,
            phase,
            cell,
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
        let (source_phase, source) = match expected.phase {
            ResolvedRoutePhase::PendingSpawn { home } => (PublicationPhase::PendingSpawn, home),
            ResolvedRoutePhase::Active { home } => (PublicationPhase::Active, home),
            ResolvedRoutePhase::Moving { .. } => return Err(RouteMigrationError::NotActive),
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
            .and_then(PublicationEntry::live)
            .cloned()
            .ok_or(RouteMigrationError::NotLive)?;
        if cell.generation != expected.generation || !Arc::ptr_eq(&cell, &expected.cell) {
            return Err(RouteMigrationError::StaleGeneration);
        }
        let mut state = cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(feature = "term-heap-kernel-migration")]
        if cell.ingress().is_some() {
            return Err(RouteMigrationError::ArrivalIngressInstalled);
        }
        let decoded = cell
            .decode(&state)
            .map_err(|_| RouteMigrationError::CorruptState)?;
        if PublicationPhase::from_arrival(decoded.phase) != Some(source_phase) {
            return Err(RouteMigrationError::NotActive);
        }
        if decoded.epoch != expected.epoch {
            return Err(RouteMigrationError::StaleEpoch);
        }
        let actual_source = decoded.home.ok_or(RouteMigrationError::MissingRoute)?;
        if actual_source != source {
            return Err(RouteMigrationError::StaleSource);
        }
        let Some(epoch) = decoded.epoch.checked_next() else {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let producer = Arc::clone(cell.producer().ok_or(RouteMigrationError::MissingRoute)?);
            #[cfg(feature = "term-heap-kernel-migration")]
            let ingress = cell.ingress().cloned();
            state.control = state.control.with_phase(ArrivalPhase::Closing);
            state.source_phase = Some(source_phase);
            state.clear_route();
            state.close_claimed = false;
            drop(state);
            drop(guard);
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let seal = self.seal_closing_producer(key, &cell, source_phase, Some(producer));
            #[cfg(feature = "term-heap-kernel-migration")]
            let seal = self.seal_closing_ingress(key, &cell, source_phase, ingress);
            match seal {
                Some(ClosingSealState::Closing { claimed: _ }) | Some(ClosingSealState::Dead) => {}
                None => return Err(RouteMigrationError::CorruptState),
            }
            #[cfg(feature = "test-observability")]
            {
                self.lifecycle_counters
                    .increment(&self.lifecycle_counters.route_exhaustions);
                self.lifecycle_counters
                    .increment(&self.lifecycle_counters.close_begins);
            }
            if let Some(domain) = self.native_resource_domain.get() {
                domain.process_exited(pid);
            }
            return Err(RouteMigrationError::RouteEpochExhausted);
        };

        state.control = state
            .control
            .with_epoch(epoch)
            .with_phase(ArrivalPhase::Moving);
        state.moving_destination = destination;
        state.source_phase = Some(source_phase);
        drop(state);
        drop(guard);
        Ok(StartedRouteMigration {
            generation: cell.generation,
            epoch,
            source,
            destination,
            source_phase,
            cell: Arc::clone(&expected.cell),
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
            .and_then(PublicationEntry::live)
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
            .and_then(PublicationEntry::live)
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
    ) -> RouteMigrationAbandonment {
        let Some(key) = self.local_key(pid) else {
            return RouteMigrationAbandonment::Inconclusive;
        };
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(cell) = guard
            .entries
            .get(&key)
            .and_then(PublicationEntry::live)
            .cloned()
        else {
            return RouteMigrationAbandonment::AlreadySettled;
        };
        if cell.generation != migration.generation {
            return RouteMigrationAbandonment::AlreadySettled;
        }
        match validate_moving_state(&cell, migration) {
            Ok(()) => {
                let mut state = cell
                    .state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.finish_movement(migration.source, migration.source_phase);
            }
            Err(RouteMigrationError::NotActive | RouteMigrationError::NotLive) => {
                return RouteMigrationAbandonment::AlreadySettled;
            }
            Err(_) => return RouteMigrationAbandonment::Inconclusive,
        }
        drop(guard);
        RouteMigrationAbandonment::RestoredSource
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn prepare_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<PreparedInitialRoute<'_>, RouteUpdateError> {
        let key = self.local_key(pid).ok_or(RouteUpdateError::ForeignPid)?;
        let home = checked_route_home(home)?;
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.routes_enabled.load(Ordering::Acquire) {
            return Err(RouteUpdateError::RoutesDisabled);
        }
        let cell = guard
            .entries
            .get(&key)
            .and_then(PublicationEntry::live)
            .cloned()
            .ok_or(RouteUpdateError::NotLive)?;
        if cell.generation != generation {
            return Err(RouteUpdateError::StaleGeneration);
        }
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // An interrupted first attempt may have installed this exact producer
        // before making the route visible. Decode the still-route-less state
        // against its pre-install shape, then accept only the same producer as
        // an idempotent retry. A different producer remains stale authority.
        let decoded = cell
            .decode(&state)
            .or_else(|_| state.decode(false))
            .map_err(|_| RouteUpdateError::CorruptState)?;
        if !matches!(
            decoded.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
        ) {
            return Err(RouteUpdateError::NotLive);
        }
        if decoded.home.is_some() {
            return Err(RouteUpdateError::RouteAlreadyPresent);
        }
        if let Some(existing) = cell.producer()
            && !Arc::ptr_eq(existing, &producer)
        {
            return Err(RouteUpdateError::StaleProducer);
        }
        drop(state);
        Ok(PreparedInitialRoute {
            cell,
            guard,
            key,
            home,
            producer,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
    ) -> Result<PreparedInitialRoute<'_>, RouteUpdateError> {
        let key = self.local_key(pid).ok_or(RouteUpdateError::ForeignPid)?;
        let home = checked_route_home(home)?;
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.routes_enabled.load(Ordering::Acquire) {
            return Err(RouteUpdateError::RoutesDisabled);
        }
        let cell = guard
            .entries
            .get(&key)
            .and_then(PublicationEntry::live)
            .cloned()
            .ok_or(RouteUpdateError::NotLive)?;
        if cell.generation != generation {
            return Err(RouteUpdateError::StaleGeneration);
        }
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = cell
            .decode(&state)
            .map_err(|_| RouteUpdateError::CorruptState)?;
        if !matches!(
            decoded.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active
        ) {
            return Err(RouteUpdateError::NotLive);
        }
        if decoded.home.is_some() {
            return Err(RouteUpdateError::RouteAlreadyPresent);
        }
        drop(state);
        Ok(PreparedInitialRoute {
            cell,
            guard,
            key,
            home,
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
        let Some(cell) = guard.entries.get(&key).and_then(PublicationEntry::live) else {
            return (false, false);
        };
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Ok(decoded) = cell.decode(&state) else {
            return (false, false);
        };
        let live = matches!(
            decoded.phase,
            ArrivalPhase::PendingSpawn | ArrivalPhase::Active | ArrivalPhase::Moving
        );
        (live, live && decoded.home.is_some())
    }

    #[cfg(feature = "test-observability")]
    fn lifecycle_observation(&self) -> LifecycleObservation {
        let mut reserved_entries = 0_u64;
        let mut pending_spawn_entries = 0_u64;
        let mut active_entries = 0_u64;
        let mut moving_entries = 0_u64;
        let mut closing_entries = 0_u64;
        let mut dead_entries = 0_u64;
        let mut dead_cell_pins = 0_u64;
        let mut scan_inconclusive = false;
        fn increment(counter: &mut u64, by: u64, inconclusive: &mut bool) {
            if let Some(next) = counter.checked_add(by) {
                *counter = next;
            } else {
                *inconclusive = true;
            }
        }
        for shard in &self.shards {
            let guard = shard
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for entry in guard.entries.values() {
                match entry {
                    PublicationEntry::Live(cell) => {
                        let state = cell
                            .state
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        match cell.decode(&state).map(|decoded| decoded.phase) {
                            Ok(ArrivalPhase::Reserved) => {
                                increment(&mut reserved_entries, 1, &mut scan_inconclusive);
                            }
                            Ok(ArrivalPhase::PendingSpawn) => {
                                increment(&mut pending_spawn_entries, 1, &mut scan_inconclusive);
                            }
                            Ok(ArrivalPhase::Active) => {
                                increment(&mut active_entries, 1, &mut scan_inconclusive);
                            }
                            Ok(ArrivalPhase::Moving) => {
                                increment(&mut moving_entries, 1, &mut scan_inconclusive);
                            }
                            Ok(ArrivalPhase::Closing) => {
                                increment(&mut closing_entries, 1, &mut scan_inconclusive);
                            }
                            Ok(ArrivalPhase::Dead) | Err(_) => scan_inconclusive = true,
                        }
                    }
                    PublicationEntry::Dead(dead) => {
                        increment(&mut dead_entries, 1, &mut scan_inconclusive);
                        match u64::try_from(dead.cell.strong_count()) {
                            Ok(pins) => {
                                increment(&mut dead_cell_pins, pins, &mut scan_inconclusive);
                            }
                            Err(_) => scan_inconclusive = true,
                        }
                    }
                }
            }
        }
        if scan_inconclusive {
            self.lifecycle_counters.mark_inconclusive();
        }
        let counters = &self.lifecycle_counters;
        LifecycleObservation {
            saturated: counters.saturated.load(Ordering::Relaxed),
            inconclusive: counters.inconclusive.load(Ordering::Relaxed) || scan_inconclusive,
            reservations: counters.reservations.load(Ordering::Relaxed),
            publications: counters.publications.load(Ordering::Relaxed),
            rollbacks: counters.rollbacks.load(Ordering::Relaxed),
            close_begins: counters.close_begins.load(Ordering::Relaxed),
            close_claims: counters.close_claims.load(Ordering::Relaxed),
            dead_publications: counters.dead_publications.load(Ordering::Relaxed),
            reclamations: counters.reclamations.load(Ordering::Relaxed),
            lookup_pin_acquisitions: counters.lookup_pin_acquisitions.load(Ordering::Relaxed),
            lookup_pin_releases: counters.lookup_pin_releases.load(Ordering::Relaxed),
            generation_exhaustions: counters.generation_exhaustions.load(Ordering::Relaxed),
            route_exhaustions: counters.route_exhaustions.load(Ordering::Relaxed),
            reserved_entries,
            pending_spawn_entries,
            active_entries,
            moving_entries,
            closing_entries,
            dead_entries,
            dead_cell_pins,
            arrival_cell_bytes: std::mem::size_of::<ArrivalCell>(),
            publication_entry_bytes: std::mem::size_of::<PublicationEntry>(),
        }
    }

    fn next_generation(&self) -> Result<DirectoryGeneration, PublicationReservationError> {
        let mut current = self.next_generation.load(Ordering::Acquire);
        loop {
            if current == 0 {
                #[cfg(feature = "test-observability")]
                self.lifecycle_counters
                    .increment(&self.lifecycle_counters.generation_exhaustions);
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

/// Exclusive cleanup ownership for one exact `Closing` generation.
///
/// The token retains a strong cell reference while it replaces the live map
/// entry with a weak `Dead` tombstone. That ordering is load-bearing: the
/// cell's terminal `Drop` may reacquire this shard, so the map's strong
/// reference must never be the last one released under the shard lock.
pub(crate) struct ClosingProcessPublication {
    owner: Arc<ProcessPublication>,
    key: LocalLivePidKey,
    cell: Arc<ArrivalCell>,
    completed: bool,
}

impl ClosingProcessPublication {
    pub(crate) fn matches(&self, pid: &Pid, generation: DirectoryGeneration) -> bool {
        self.owner.local_key(pid) == Some(self.key) && self.cell.generation == generation
    }

    /// Publish cleanup completion and leave only a weak directory tombstone.
    ///
    /// The caller remains responsible for releasing `+P` exactly once before
    /// dropping this token and thereby permitting final cell reclamation.
    pub(crate) fn publish_dead(&mut self) -> bool {
        let mut guard = self.owner.shards[shard_of_key(self.key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let exact_live = guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
            .is_some_and(|current| Arc::ptr_eq(current, &self.cell));
        if !exact_live {
            return false;
        }
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Ok(decoded) = self.cell.decode(&state) else {
            return false;
        };
        if !matches!(decoded.phase, ArrivalPhase::Closing) || !state.close_claimed {
            return false;
        }
        state.close_claimed = false;
        state.cleanup_complete = true;
        state.control = state.control.with_phase(ArrivalPhase::Dead);
        drop(state);
        let replaced = guard.entries.insert(
            self.key,
            PublicationEntry::Dead(DeadPublication {
                generation: self.cell.generation,
                cell: Arc::downgrade(&self.cell),
            }),
        );
        debug_assert!(matches!(replaced, Some(PublicationEntry::Live(_))));
        self.completed = true;
        #[cfg(feature = "test-observability")]
        self.owner
            .lifecycle_counters
            .increment(&self.owner.lifecycle_counters.dead_publications);
        true
    }
}

impl Drop for ClosingProcessPublication {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let guard = self.owner.shards[shard_of_key(self.key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(current) = guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
        else {
            return;
        };
        if !Arc::ptr_eq(current, &self.cell) {
            return;
        }
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self
            .cell
            .decode(&state)
            .is_ok_and(|decoded| matches!(decoded.phase, ArrivalPhase::Closing))
        {
            state.close_claimed = false;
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
    RouteAlreadyPresent,
    StaleGeneration,
    StaleProducer,
    RoutesDisabled,
    HomeOutOfRange,
    CorruptState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResolvedRoutePhase {
    PendingSpawn {
        home: u16,
    },
    Active {
        home: u16,
    },
    Moving {
        source: u16,
        destination: u16,
        source_phase: PublicationPhase,
    },
}

pub(crate) struct ResolvedRoute {
    pub(crate) generation: DirectoryGeneration,
    pub(crate) epoch: RouteEpoch,
    pub(crate) phase: ResolvedRoutePhase,
    cell: Arc<ArrivalCell>,
}

impl Clone for ResolvedRoute {
    fn clone(&self) -> Self {
        #[cfg(feature = "test-observability")]
        if let Some(owner) = self.cell.owner.upgrade() {
            owner
                .lifecycle_counters
                .increment(&owner.lifecycle_counters.lookup_pin_acquisitions);
        }
        Self {
            generation: self.generation,
            epoch: self.epoch,
            phase: self.phase,
            cell: Arc::clone(&self.cell),
        }
    }
}

impl Drop for ResolvedRoute {
    fn drop(&mut self) {
        #[cfg(feature = "test-observability")]
        if let Some(owner) = self.cell.owner.upgrade() {
            owner
                .lifecycle_counters
                .increment(&owner.lifecycle_counters.lookup_pin_releases);
        }
    }
}

impl ResolvedRoute {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn producer(&self) -> &Arc<InboxProducer> {
        self.cell
            .producer()
            .expect("a resolved route retains its installed producer")
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn open_arrival_ingress(&self) -> Result<Arc<ArrivalIngress>, RouteMigrationError> {
        let state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.cell.generation != self.generation {
            return Err(RouteMigrationError::StaleGeneration);
        }
        let decoded = self
            .cell
            .decode(&state)
            .map_err(|_| RouteMigrationError::CorruptState)?;
        if decoded.epoch != self.epoch {
            return Err(RouteMigrationError::StaleEpoch);
        }
        let current_phase = match decoded.phase {
            ArrivalPhase::PendingSpawn => ResolvedRoutePhase::PendingSpawn {
                home: decoded.home.ok_or(RouteMigrationError::MissingRoute)?,
            },
            ArrivalPhase::Active => ResolvedRoutePhase::Active {
                home: decoded.home.ok_or(RouteMigrationError::MissingRoute)?,
            },
            ArrivalPhase::Moving => return Err(RouteMigrationError::NotActive),
            ArrivalPhase::Reserved | ArrivalPhase::Closing | ArrivalPhase::Dead => {
                return Err(RouteMigrationError::NotLive);
            }
        };
        if current_phase != self.phase {
            return Err(RouteMigrationError::NotActive);
        }
        if let Some(ingress) = self.cell.ingress() {
            return Ok(Arc::clone(ingress));
        }
        let ingress = ArrivalIngress::new(false);
        self.cell
            .ingress
            .set(Arc::clone(&ingress))
            .map_err(|_| RouteMigrationError::CorruptState)?;
        drop(state);
        Ok(ingress)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn same_arrival_ingress(&self, ingress: &Arc<ArrivalIngress>) -> bool {
        self.cell
            .ingress()
            .is_some_and(|current| Arc::ptr_eq(current, ingress))
    }

    pub(crate) fn same_cell(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.cell, &other.cell)
    }
}

#[derive(Clone)]
pub(crate) struct StartedRouteMigration {
    pub(crate) generation: DirectoryGeneration,
    pub(crate) epoch: RouteEpoch,
    pub(crate) source: u16,
    pub(crate) destination: u16,
    pub(crate) source_phase: PublicationPhase,
    cell: Arc<ArrivalCell>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RouteMigrationAbandonment {
    RestoredSource,
    AlreadySettled,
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
    StaleDestination,
    SameDestination,
    HomeOutOfRange,
    RouteEpochExhausted,
    #[cfg(feature = "term-heap-kernel-migration")]
    ArrivalIngressInstalled,
    CorruptState,
}

fn validate_moving_state(
    cell: &Arc<ArrivalCell>,
    migration: &StartedRouteMigration,
) -> Result<(), RouteMigrationError> {
    if cell.generation != migration.generation {
        return Err(RouteMigrationError::StaleGeneration);
    }
    let state = cell
        .state
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !Arc::ptr_eq(cell, &migration.cell) {
        return Err(RouteMigrationError::StaleGeneration);
    }
    let decoded = cell
        .decode(&state)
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
    if decoded.source_phase != Some(migration.source_phase) {
        return Err(RouteMigrationError::CorruptState);
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    cell.producer().ok_or(RouteMigrationError::MissingRoute)?;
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    route: Option<(u16, Arc<InboxProducer>)>,
    #[cfg(feature = "term-heap-kernel-migration")]
    route: Option<u16>,
    published: bool,
}

/// Capacity-free initial route publication pinned to one live directory row.
pub(crate) struct PreparedInitialRoute<'a> {
    cell: Arc<ArrivalCell>,
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
    home: u16,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    producer: Arc<InboxProducer>,
}

/// An exact phase-preserving `Moving -> destination` transition.
#[must_use = "a prepared migration remains Moving until published"]
pub(crate) struct PreparedRouteMigrationActivation<'a> {
    cell: Arc<ArrivalCell>,
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
    expected: StartedRouteMigration,
}

/// An exact phase-preserving `Moving -> source` transition.
#[must_use = "a prepared migration remains Moving until restored"]
pub(crate) struct PreparedRouteMigrationRestoration<'a> {
    cell: Arc<ArrivalCell>,
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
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
    cell: Arc<ArrivalCell>,
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
}

impl PreparedInitialRoute<'_> {
    pub(crate) fn publish(self) {
        let current = self
            .guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
            .expect("a prepared initial route remains present while locked");
        assert!(Arc::ptr_eq(current, &self.cell));
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let decoded = state
            .decode(false)
            .expect("a prepared initial route remains structurally valid");
        #[cfg(feature = "term-heap-kernel-migration")]
        let decoded = self
            .cell
            .decode(&state)
            .expect("a prepared initial route remains structurally valid");
        assert!(decoded.home.is_none());
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let Some(existing) = self.cell.producer() {
            assert!(
                Arc::ptr_eq(existing, &self.producer),
                "a prepared initial route retains its exact producer"
            );
        } else {
            self.cell
                .install_producer(self.producer)
                .expect("a prepared initial route exclusively installs its producer");
        }
        #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
        if self.cell.owner.upgrade().is_some_and(|owner| {
            owner
                .fail_after_initial_route_producer
                .swap(false, Ordering::AcqRel)
        }) {
            panic!("injected initial-route interruption after producer install");
        }
        state.install_route(self.home);
    }
}

impl PreparedRouteMigrationActivation<'_> {
    pub(crate) fn publish(self) {
        let current = self
            .guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
            .expect("a prepared moving route remains present while locked");
        assert!(Arc::ptr_eq(current, &self.cell));
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.finish_movement(self.expected.destination, self.expected.source_phase);
    }
}

impl PreparedRouteMigrationRestoration<'_> {
    pub(crate) fn publish(self) {
        let current = self
            .guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
            .expect("a prepared moving route remains present while locked");
        assert!(Arc::ptr_eq(current, &self.cell));
        let mut state = self
            .cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.finish_movement(self.expected.source, self.expected.source_phase);
    }
}

impl PreparedPendingSpawnActivation<'_> {
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn validates_pending_route(
        &self,
        generation: DirectoryGeneration,
        route_epoch: Option<RouteEpoch>,
        home: usize,
    ) -> bool {
        let Some(current) = self
            .guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
        else {
            return false;
        };
        if !Arc::ptr_eq(current, &self.cell) || self.cell.generation != generation {
            return false;
        }
        let state = self
            .cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Ok(decoded) = self.cell.decode(&state) else {
            return false;
        };
        decoded.phase == ArrivalPhase::PendingSpawn
            && match (route_epoch, decoded.home) {
                (Some(epoch), Some(route_home)) => {
                    decoded.epoch == epoch && usize::from(route_home) == home
                }
                (None, None) => true,
                _ => false,
            }
    }

    pub(crate) fn publish(self) {
        let current = self
            .guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let route = route
            .map(|(home, producer)| checked_route_home(home).map(|home| (home, producer)))
            .transpose()
            .map_err(|_| PublicationReservationError::HomeOutOfRange)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let route = route
            .map(checked_route_home)
            .transpose()
            .map_err(|_| PublicationReservationError::HomeOutOfRange)?;
        let state = self
            .cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = self
            .cell
            .decode(&state)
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
        let Some(current) = guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
        else {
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
        let Ok(decoded) = self.cell.decode(&state) else {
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let Some((home, producer)) = self.route.take() {
            if self.cell.install_producer(producer).is_err() {
                return false;
            }
            state.install_route(home);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(home) = self.route.take() {
            state.install_route(home);
        }
        state.control = state.control.with_phase(phase);
        self.published = true;
        #[cfg(feature = "test-observability")]
        self.owner
            .lifecycle_counters
            .increment(&self.owner.lifecycle_counters.publications);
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
        let should_remove = guard
            .entries
            .get(&self.key)
            .and_then(PublicationEntry::live)
            .is_some_and(|current| {
                Arc::ptr_eq(current, &self.cell) && current.generation == self.cell.generation
            });
        if should_remove {
            guard.entries.remove(&self.key);
            #[cfg(feature = "test-observability")]
            self.owner
                .lifecycle_counters
                .increment(&self.owner.lifecycle_counters.rollbacks);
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
    ) -> RouteMigrationAbandonment {
        self.publication.abandon_route_migration(pid, migration)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn prepare_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<PreparedInitialRoute<'_>, RouteUpdateError> {
        self.publication
            .prepare_initial_route(pid, generation, home, producer)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_initial_route(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
    ) -> Result<PreparedInitialRoute<'_>, RouteUpdateError> {
        self.publication
            .prepare_initial_route(pid, generation, home)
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
                    .filter_map(PublicationEntry::live)
                    .filter(|cell| {
                        let state = cell
                            .state
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        cell.decode(&state).is_ok_and(|decoded| {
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

    pub(crate) fn begin_close(
        &self,
        pid: &Pid,
        generation: Option<DirectoryGeneration>,
        notify_resources: bool,
    ) -> Option<ClosingProcessPublication> {
        self.publication
            .begin_close(pid, generation, notify_resources)
    }

    /// Complete an immediate close used by unit-level lifecycle callers.
    /// Process-table exit uses [`Self::begin_close`] and publishes `Dead` only
    /// after removing the resident record.
    #[cfg(test)]
    pub(crate) fn remove(&self, pid: &Pid) -> bool {
        let Some(mut closing) = self.begin_close(pid, None, true) else {
            return false;
        };
        closing.publish_dead()
    }

    pub(crate) fn generation(&self, pid: &Pid) -> Option<DirectoryGeneration> {
        self.publication.generation(pid)
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn lifecycle_observation(&self) -> LifecycleObservation {
        self.publication.lifecycle_observation()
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
            pids.extend(shard.entries.iter().filter_map(|(key, entry)| {
                let cell = entry.live()?;
                let state = cell
                    .state
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cell.decode(&state)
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
                    .filter_map(PublicationEntry::live)
                    .filter(|cell| {
                        let state = cell
                            .state
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        cell.decode(&state).is_ok_and(|decoded| {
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
                .filter_map(PublicationEntry::live)
                .all(|cell| {
                    let state = cell
                        .state
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    !cell.decode(&state).is_ok_and(|decoded| {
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

    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn set_before_producer_seal_probe(&self, probe: impl FnOnce() + Send + 'static) {
        let mut slot = self
            .publication
            .before_producer_seal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(slot.replace(Box::new(probe)).is_none());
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
            .and_then(PublicationEntry::live)
            .expect("an epoch test requires a live pid");
        let mut state = cell
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.control = state.control.with_epoch(epoch);
    }

    #[cfg(test)]
    pub(crate) fn closing_source_phase(&self, pid: &Pid) -> Option<PublicationPhase> {
        let key = self.publication.local_key(pid)?;
        let guard = self.publication.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cell = guard.entries.get(&key).and_then(PublicationEntry::live)?;
        let state = cell
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decoded = cell.decode(&state).ok()?;
        if matches!(decoded.phase, ArrivalPhase::Closing) {
            decoded.source_phase
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn set_next_directory_generation(&self, generation: u64) {
        self.publication
            .next_generation
            .store(generation, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn dead_tombstone(&self, pid: &Pid) -> Option<(DirectoryGeneration, usize)> {
        let key = self.publication.local_key(pid)?;
        let guard = self.publication.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.entries.get(&key)? {
            PublicationEntry::Live(_) => None,
            PublicationEntry::Dead(dead) => Some((dead.generation, dead.cell.strong_count())),
        }
    }

    #[cfg(test)]
    pub(crate) fn directory_entry_exists(&self, pid: &Pid) -> bool {
        let Some(key) = self.publication.local_key(pid) else {
            return false;
        };
        self.publication.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .contains_key(&key)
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
            .and_then(PublicationEntry::live)
            .map(|cell| Arc::as_ptr(cell) as usize)
    }

    #[cfg(any(test, feature = "test-observability"))]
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
            .and_then(PublicationEntry::live)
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
        let cell_bytes = std::mem::size_of::<ArrivalCell>();
        let cell_alignment = std::mem::align_of::<ArrivalCell>();
        let entry_bytes = std::mem::size_of::<PublicationEntry>();
        let entry_alignment = std::mem::align_of::<PublicationEntry>();
        if cfg!(all(target_os = "linux", target_pointer_width = "64")) {
            assert_eq!(
                cell_bytes, 72,
                "update the documented production measurement"
            );
            assert_eq!(cell_alignment, 8);
            assert_eq!(
                entry_bytes, 16,
                "update the documented map-value measurement"
            );
            assert_eq!(entry_alignment, 8);
        } else {
            // The selected shadow layout is 128 bytes. This is only a broad
            // portability guard; the complete density packet measures Arc
            // control blocks, hash buckets, and RSS rather than this value
            // alone.
            assert!(cell_bytes <= 128);
            assert!(entry_bytes <= 32);
        }
    }

    fn decoded_state(
        phase: ArrivalPhase,
        epoch: u32,
        home: Option<u16>,
        destination: u16,
    ) -> ArrivalState {
        let mut state = ArrivalState::reserved();
        state.control = state
            .control
            .with_phase(phase)
            .with_epoch(RouteEpoch(epoch));
        if let Some(home) = home {
            state.install_route(home);
        }
        state.moving_destination = destination;
        state.source_phase = match phase {
            ArrivalPhase::Moving | ArrivalPhase::Closing | ArrivalPhase::Dead => {
                Some(PublicationPhase::Active)
            }
            ArrivalPhase::Reserved | ArrivalPhase::PendingSpawn | ArrivalPhase::Active => None,
        };
        state
    }

    #[test]
    fn packed_arrival_decode_is_total_and_rejects_every_reserved_encoding() {
        let valid = decoded_state(ArrivalPhase::Active, 1, Some(u16::MAX), 0);
        assert_eq!(
            valid.decode(true).unwrap(),
            DecodedArrival {
                phase: ArrivalPhase::Active,
                epoch: RouteEpoch::INITIAL,
                home: Some(u16::MAX),
                destination: None,
                source_phase: None,
            }
        );
        let moving = decoded_state(ArrivalPhase::Moving, 2, Some(u16::MAX), 0);
        assert_eq!(moving.decode(true).unwrap().home, Some(u16::MAX));
        assert_eq!(moving.decode(true).unwrap().destination, Some(0));

        for phase in 6_u64..=u64::from(u8::MAX) {
            let mut corrupt = valid.control.0 & !ArrivalControl::PHASE_MASK;
            corrupt |= phase << ArrivalControl::PHASE_SHIFT;
            let state = ArrivalState {
                control: ArrivalControl(corrupt),
                moving_destination: 0,
                source_phase: None,
                close_claimed: false,
                cleanup_complete: false,
            };
            assert_eq!(state.decode(true), Err(ArrivalStateError::InvalidPhase));
        }
        for bit in 57..=63 {
            let state = ArrivalState {
                control: ArrivalControl(valid.control.0 | (1_u64 << bit)),
                moving_destination: 0,
                source_phase: None,
                close_claimed: false,
                cleanup_complete: false,
            };
            assert_eq!(state.decode(true), Err(ArrivalStateError::ReservedBits));
        }
        let zero_epoch = ArrivalState {
            control: ArrivalControl(valid.control.0 & !ArrivalControl::EPOCH_MASK),
            moving_destination: 0,
            source_phase: None,
            close_claimed: false,
            cleanup_complete: false,
        };
        assert_eq!(
            zero_epoch.decode(true),
            Err(ArrivalStateError::InvalidEpoch)
        );
    }

    #[test]
    fn packed_arrival_decode_rejects_invalid_field_combinations() {
        let valid = decoded_state(ArrivalPhase::Active, 1, Some(7), 0);

        let home_without_route = ArrivalState {
            control: ArrivalControl(valid.control.0 & !ArrivalControl::ROUTE_PRESENT),
            moving_destination: 0,
            source_phase: None,
            close_claimed: false,
            cleanup_complete: false,
        };
        assert_eq!(
            home_without_route.decode(false),
            Err(ArrivalStateError::HomeWithoutRoute)
        );
        let missing_producer = ArrivalState {
            control: valid.control,
            moving_destination: 0,
            source_phase: None,
            close_claimed: false,
            cleanup_complete: false,
        };
        assert_eq!(
            missing_producer.decode(false),
            Err(ArrivalStateError::ProducerPresence)
        );
        let producer_without_route = ArrivalState {
            control: valid.control.without_route(),
            moving_destination: 0,
            source_phase: None,
            close_claimed: false,
            cleanup_complete: false,
        };
        assert_eq!(
            producer_without_route.decode(true),
            Err(ArrivalStateError::ProducerPresence)
        );
        let unexpected_destination = ArrivalState {
            moving_destination: 9,
            ..valid
        };
        assert_eq!(
            unexpected_destination.decode(true),
            Err(ArrivalStateError::UnexpectedDestination)
        );
        let missing_movement_route = decoded_state(ArrivalPhase::Moving, 2, None, 9);
        assert_eq!(
            missing_movement_route.decode(false),
            Err(ArrivalStateError::MissingMovementRoute)
        );
        let same_home = decoded_state(ArrivalPhase::Moving, 2, Some(9), 9);
        assert_eq!(
            same_home.decode(true),
            Err(ArrivalStateError::SameMovementHome)
        );
        let initial_moving = decoded_state(ArrivalPhase::Moving, 1, Some(8), 9);
        assert_eq!(
            initial_moving.decode(true),
            Err(ArrivalStateError::InitialMovementEpoch)
        );
        let mut missing_movement_source = decoded_state(ArrivalPhase::Moving, 2, Some(8), 9);
        missing_movement_source.source_phase = None;
        assert_eq!(
            missing_movement_source.decode(true),
            Err(ArrivalStateError::MissingSourcePhase)
        );
        let mut missing_closing_source = decoded_state(ArrivalPhase::Closing, 2, None, 0);
        missing_closing_source.source_phase = None;
        assert_eq!(
            missing_closing_source.decode(true),
            Err(ArrivalStateError::MissingSourcePhase)
        );
        let mut unexpected_active_source = valid;
        unexpected_active_source.source_phase = Some(PublicationPhase::Active);
        assert_eq!(
            unexpected_active_source.decode(true),
            Err(ArrivalStateError::UnexpectedSourcePhase)
        );
        let reserved_route = decoded_state(ArrivalPhase::Reserved, 1, Some(1), 0);
        assert_eq!(
            reserved_route.decode(true),
            Err(ArrivalStateError::UnexpectedRoute)
        );
        let dead_route = decoded_state(ArrivalPhase::Dead, 2, Some(1), 0);
        assert_eq!(
            dead_route.decode(true),
            Err(ArrivalStateError::UnexpectedRoute)
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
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
        assert!(set.resolve_route(&target).is_err());
        assert_eq!(set.len(), 0);
        assert_eq!(set.route_len(), 0);
        assert!(set.snapshot().is_empty());
        assert!(matches!(
            set.resolve_route(&target),
            Err(RouteMigrationError::CorruptState)
        ));
        assert_eq!(
            set.prepare_initial_route(&target, generation, 1, Arc::clone(&producer))
                .map(PreparedInitialRoute::publish),
            Err(RouteUpdateError::CorruptState)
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
        let cell = guard.entries.get(&key).unwrap().live().unwrap();
        let state = cell.state.read().unwrap();
        let decoded = cell.decode(&state).unwrap();
        assert_eq!(decoded.epoch, RouteEpoch::INITIAL);
        assert!(decoded.home.is_none());
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert!(cell.producer().is_none());
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(cell.ingress().is_none());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn interrupted_initial_route_retries_only_with_the_exact_producer() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        let target = pid(&domain, 300, 0);
        let prepared = set
            .prepare_publication(&target, None, PublicationPhase::Active)
            .expect("route-less publication preflights");
        let generation = prepared.generation();
        prepared.publish();
        set.enable_routes();
        let producer = crate::inbox::Inbox::new().producer();
        let prepared = set
            .prepare_initial_route(&target, generation, 2, Arc::clone(&producer))
            .expect("the first initial route preflights");
        set.publication
            .fail_after_initial_route_producer
            .store(true, Ordering::Release);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            prepared.publish();
        }));
        assert!(panic.is_err());

        let mismatched = crate::inbox::Inbox::new().producer();
        assert!(matches!(
            set.prepare_initial_route(&target, generation, 2, mismatched),
            Err(RouteUpdateError::StaleProducer)
        ));
        set.prepare_initial_route(&target, generation, 2, Arc::clone(&producer))
            .expect("the exact producer retries after interruption")
            .publish();
        let route = set
            .resolve_route(&target)
            .expect("the retry publishes the route");
        assert!(matches!(
            route.phase,
            ResolvedRoutePhase::Active { home: 2 }
        ));
        assert!(Arc::ptr_eq(route.producer(), &producer));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn zero_pin_close_reclaims_after_releasing_the_shard() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        set.enable_routes();
        let target = pid(&domain, 301, 0);
        let prepared = set
            .prepare_publication(
                &target,
                Some((0, crate::inbox::Inbox::new().producer())),
                PublicationPhase::Active,
            )
            .unwrap();
        prepared.publish();

        let mut closing = set
            .begin_close(&target, None, false)
            .expect("the live generation owns one close");
        assert!(!set.contains(&target));
        assert!(closing.publish_dead());
        assert_eq!(set.dead_tombstone(&target).map(|(_, pins)| pins), Some(1));
        drop(closing);

        assert!(
            !set.directory_entry_exists(&target),
            "the close token remains strong until after the shard guard drops"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn lookup_pin_keeps_dead_storage_until_its_cross_thread_drop() {
        let domain = VmIdentityDomain::new();
        let set = Arc::new(LiveSet::new(domain.clone()));
        set.enable_routes();
        let target = pid(&domain, 302, 0);
        set.prepare_publication(
            &target,
            Some((0, crate::inbox::Inbox::new().producer())),
            PublicationPhase::Active,
        )
        .unwrap()
        .publish();

        let (pinned_tx, pinned_rx) = std::sync::mpsc::sync_channel(0);
        let release = Arc::new(std::sync::Barrier::new(2));
        let reader_set = Arc::clone(&set);
        let reader_target = target.clone();
        let reader_release = Arc::clone(&release);
        let reader = std::thread::spawn(move || {
            let route = reader_set
                .resolve_route(&reader_target)
                .expect("lookup wins before close");
            pinned_tx.send(()).unwrap();
            reader_release.wait();
            drop(route);
        });
        pinned_rx.recv().unwrap();

        let mut closing = set.begin_close(&target, None, false).unwrap();
        assert!(closing.publish_dead());
        drop(closing);
        assert_eq!(set.dead_tombstone(&target).map(|(_, pins)| pins), Some(1));
        assert!(matches!(
            set.resolve_route(&target),
            Err(RouteMigrationError::NotLive)
        ));

        release.wait();
        reader.join().unwrap();
        assert!(!set.directory_entry_exists(&target));
    }

    #[test]
    fn closing_owner_drop_reopens_claim_without_publishing_dead() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        let target = pid(&domain, 303, 0);
        publish(&set, target.clone());

        let first = set.begin_close(&target, None, false).unwrap();
        assert!(set.begin_close(&target, None, false).is_none());
        drop(first);
        let mut replacement = set
            .begin_close(&target, None, false)
            .expect("dropping cleanup ownership leaves Closing claimable");
        assert!(replacement.publish_dead());
        drop(replacement);
        assert!(!set.directory_entry_exists(&target));
    }

    #[test]
    fn directory_generation_terminalizes_instead_of_wrapping() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        set.set_next_directory_generation(u64::MAX);
        let final_pid = pid(&domain, 304, 0);
        let final_generation = set.reserve_publication(&final_pid).unwrap();
        assert_eq!(final_generation.generation(), DirectoryGeneration(u64::MAX));
        drop(final_generation);

        assert!(matches!(
            set.reserve_publication(&pid(&domain, 305, 0)),
            Err(PublicationReservationError::GenerationExhausted)
        ));
        #[cfg(feature = "test-observability")]
        assert_eq!(set.lifecycle_observation().generation_exhaustions, 1);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn saturated_lifecycle_counter_makes_evidence_sticky_inconclusive() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        set.publication
            .lifecycle_counters
            .reservations
            .store(u64::MAX, Ordering::Relaxed);
        let reservation = set
            .reserve_publication(&pid(&domain, 307, 0))
            .expect("physical reservation still succeeds");

        let saturated = set.lifecycle_observation();
        assert!(saturated.saturated);
        assert!(saturated.inconclusive);
        assert_eq!(saturated.reservations, u64::MAX);
        drop(reservation);
        let later = set.lifecycle_observation();
        assert!(later.saturated);
        assert!(later.inconclusive);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn pinned_dead_cell_can_outlive_its_vm_owner() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        set.enable_routes();
        let target = pid(&domain, 306, 0);
        set.prepare_publication(
            &target,
            Some((0, crate::inbox::Inbox::new().producer())),
            PublicationPhase::Active,
        )
        .unwrap()
        .publish();
        let route = set.resolve_route(&target).unwrap();
        let producer = Arc::clone(route.producer());
        let mut closing = set.begin_close(&target, None, false).unwrap();
        assert!(closing.publish_dead());
        drop(closing);

        drop(set);
        assert!(Arc::ptr_eq(route.producer(), &producer));
        drop(route);
    }
}
