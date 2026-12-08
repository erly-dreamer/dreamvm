//! Single-activation arbiter shard, quorum lease fence, activation backpressure, and stateless worker pool.

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use dreamvm_core_word::RawWord;
use erly_symbols::Atom;

use super::directory::{GrainDirectory, GrainResidence};
use super::storage::{GrainStorageAdapter, LoadedGrainRecord};
use super::types::{
    ActivationMode, DEFAULT_MAX_CONCURRENT_ACTIVATIONS, DurabilityMode, GrainEpoch, GrainError,
    GrainKey, GrainOptions, MIN_LEASE_TTL, PartitionPolicy, StorageError,
};

/// In-flight wakes, counted together so one admission checks both limits at once.
#[derive(Debug, Default)]
struct InFlightActivations {
    total: u32,
    by_type: HashMap<Atom, u32>,
}

/// Bounded per-node concurrent activation limiter preventing reactivation storms.
#[derive(Debug)]
pub struct ActivationSemaphore {
    limit: u32,
    in_flight: Mutex<InFlightActivations>,
}

/// RAII permit for one wake, which its owner holds until the grain is ready. Dropping it
/// releases the wake's node-wide slot and the slot of its grain type.
#[derive(Debug)]
pub struct OwnedActivationPermit {
    sem: Arc<ActivationSemaphore>,
    grain_type: Option<Atom>,
}

impl Drop for OwnedActivationPermit {
    fn drop(&mut self) {
        let mut in_flight = self.sem.lock();
        in_flight.total -= 1;
        if let Some(grain_type) = &self.grain_type
            && let Some(count) = in_flight.by_type.get_mut(grain_type)
        {
            *count -= 1;
            if *count == 0 {
                in_flight.by_type.remove(grain_type);
            }
        }
    }
}

impl Default for ActivationSemaphore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CONCURRENT_ACTIVATIONS)
    }
}

impl ActivationSemaphore {
    /// Construct a semaphore allowing at most `limit` simultaneous wakes.
    #[must_use]
    pub fn new(limit: u32) -> Self {
        Self {
            limit: limit.max(1),
            in_flight: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, InFlightActivations> {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Configured concurrency limit.
    #[must_use]
    pub const fn limit(&self) -> u32 {
        self.limit
    }

    /// Current in-flight activation count.
    #[must_use]
    pub fn in_flight(&self) -> u32 {
        self.lock().total
    }

    /// Current in-flight activation count of `grain_type`.
    #[must_use]
    pub fn in_flight_for(&self, grain_type: &Atom) -> u32 {
        self.lock().by_type.get(grain_type).copied().unwrap_or(0)
    }

    /// Attempt to acquire a node-wide activation slot immediately.
    pub fn try_acquire(self: &Arc<Self>) -> Result<OwnedActivationPermit, GrainError> {
        let mut in_flight = self.lock();
        if in_flight.total >= self.limit {
            return Err(GrainError::ActivationQueueFull);
        }
        in_flight.total += 1;
        drop(in_flight);
        Ok(OwnedActivationPermit {
            sem: Arc::clone(self),
            grain_type: None,
        })
    }

    /// Attempt to acquire a slot for a wake of `grain_type`: one node-wide slot and, for a
    /// single activation, one of the type's `max_concurrent_activations`.
    pub fn try_acquire_for(
        self: &Arc<Self>,
        grain_type: &Atom,
        activation: ActivationMode,
    ) -> Result<OwnedActivationPermit, GrainError> {
        let ActivationMode::Single {
            max_concurrent_activations,
        } = activation
        else {
            return self.try_acquire();
        };
        let mut in_flight = self.lock();
        let of_type = in_flight.by_type.get(grain_type).copied().unwrap_or(0);
        if in_flight.total >= self.limit || of_type >= max_concurrent_activations.max(1) {
            return Err(GrainError::ActivationQueueFull);
        }
        in_flight.total += 1;
        in_flight.by_type.insert(grain_type.clone(), of_type + 1);
        drop(in_flight);
        Ok(OwnedActivationPermit {
            sem: Arc::clone(self),
            grain_type: Some(grain_type.clone()),
        })
    }
}

fn epoch_exhausted() -> GrainError {
    StorageError::CorruptData("grain epoch exhausted".into()).into()
}

#[derive(Debug)]
struct LeaseState {
    configured_voters: u32,
    live_voters: u32,
    /// `None` once the majority was lost, until the next renewal.
    last_renewed_ms: Option<u64>,
    /// When `true`, `renew` calls are ignored. Used by test hooks to hold
    /// lease expiry against in-flight heartbeats.
    renewals_paused: bool,
}

impl LeaseState {
    fn has_quorum(&self) -> bool {
        self.configured_voters <= 1 || self.live_voters > self.configured_voters / 2
    }
}

/// Majority-quorum membership and time-bounded lease guard for `PartitionPolicy::Consistency`.
#[derive(Debug)]
pub struct QuorumLease {
    state: Mutex<LeaseState>,
}

impl QuorumLease {
    /// Construct a quorum lease initialized as renewed at `now_ms`.
    #[must_use]
    pub fn new(configured_voters: u32, live_voters: u32, now_ms: u64) -> Self {
        Self {
            state: Mutex::new(LeaseState {
                configured_voters: configured_voters.max(1),
                live_voters,
                last_renewed_ms: Some(now_ms),
                renewals_paused: false,
            }),
        }
    }

    /// Single-node local quorum (always holds majority).
    #[must_use]
    pub fn single_node(now_ms: u64) -> Self {
        Self::new(1, 1, now_ms)
    }

    /// Publish the voter counts together. The lease keeps its last renewal, but losing the
    /// majority ends it: voters coming back do not restore it without a renewal.
    pub fn set_voters(&self, configured_voters: u32, live_voters: u32) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.configured_voters = configured_voters.max(1);
        state.live_voters = live_voters;
        if !state.has_quorum() {
            state.last_renewed_ms = None;
        }
    }

    /// Publish live voters and the renewal timestamp after confirmed majority contact.
    /// No-op when renewals are paused (test-only lease-expiry hold).
    pub fn renew(&self, live_voters: u32, now_ms: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.renewals_paused {
            return;
        }
        state.live_voters = live_voters;
        state.last_renewed_ms = Some(now_ms);
    }

    /// Whether the lease's current voter counts have a majority.
    #[must_use]
    pub fn has_quorum(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .has_quorum()
    }

    /// Whether the current majority and renewal timestamp admit a consistency turn.
    #[must_use]
    pub fn is_lease_valid(&self, lease_ttl: Duration, now_ms: u64) -> bool {
        self.check_policy(PartitionPolicy::Consistency { lease_ttl }, now_ms)
            .is_ok()
    }

    /// Atomically pause renewals and expire the lease under one lock acquisition.
    /// Future `renew` calls are silently ignored until
    /// [`resume_renewals`](Self::resume_renewals) is called.
    pub fn pause_and_expire_lease(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.renewals_paused = true;
        state.last_renewed_ms = None;
    }

    /// Whether renewals are currently paused by [`pause_and_expire_lease`](Self::pause_and_expire_lease).
    #[must_use]
    pub fn is_renewals_paused(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .renewals_paused
    }

    /// Resume renewals paused by [`pause_and_expire_lease`](Self::pause_and_expire_lease).
    /// Only clears the paused flag; does not fabricate voters or renew the lease.
    pub fn resume_renewals(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .renewals_paused = false;
    }

    /// Enforce `PartitionPolicy` at `now_ms`, returning `MinorityPartition` or `LeaseExpired`.
    pub fn check_policy(&self, policy: PartitionPolicy, now_ms: u64) -> Result<(), GrainError> {
        let PartitionPolicy::Consistency { lease_ttl } = policy else {
            return Ok(());
        };
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // Even a 1-voter cluster must respect an explicitly paused/expired lease.
        if state.configured_voters <= 1 && !state.renewals_paused && state.last_renewed_ms.is_some()
        {
            return Ok(());
        }
        if state.configured_voters > 1 && !state.has_quorum() {
            return Err(GrainError::MinorityPartition);
        }
        let elapsed = state
            .last_renewed_ms
            .and_then(|renewed| now_ms.checked_sub(renewed));
        if elapsed.is_none_or(|ms| u128::from(ms) > lease_ttl.max(MIN_LEASE_TTL).as_millis()) {
            return Err(GrainError::LeaseExpired);
        }
        Ok(())
    }
}

#[derive(Debug)]
struct PoolState<W> {
    workers: Vec<W>,
    /// Places taken by workers still being built.
    building: usize,
    next: usize,
    closed: bool,
}

/// Local-first worker pool for one key of an `ActivationMode::StatelessWorker` grain type,
/// bypassing the arbiter ring, epochs, and `GrainDirectory`.
#[derive(Debug)]
pub struct StatelessWorkerPool<W> {
    max_local_workers: usize,
    state: Mutex<PoolState<W>>,
    /// Signalled when a worker finished building, or the pool closed.
    changed: Condvar,
}

/// A place reserved for a worker being built, given back when building fails or unwinds.
struct BuildingWorker<'a, W> {
    pool: &'a StatelessWorkerPool<W>,
}

impl<W> Drop for BuildingWorker<'_, W> {
    fn drop(&mut self) {
        self.pool.lock().building -= 1;
        self.pool.changed.notify_all();
    }
}

impl<W> StatelessWorkerPool<W> {
    /// Construct an empty pool capped at `max_local_workers`, which is at least one.
    #[must_use]
    pub fn new(max_local_workers: u32) -> Self {
        Self {
            max_local_workers: max_local_workers.max(1) as usize,
            state: Mutex::new(PoolState {
                workers: Vec::new(),
                building: 0,
                next: 0,
                closed: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, PoolState<W>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Remove and return the workers `retired` selects. It runs with the pool locked.
    pub fn remove_workers(&self, mut retired: impl FnMut(&W) -> bool) -> Vec<W> {
        self.lock()
            .workers
            .extract_if(.., |worker| retired(worker))
            .collect()
    }

    /// Whether [`Self::close`] was called.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// Refuse further selections and return the workers for the caller to stop.
    pub fn close(&self) -> Vec<W> {
        let workers = {
            let mut state = self.lock();
            state.closed = true;
            core::mem::take(&mut state.workers)
        };
        self.changed.notify_all();
        workers
    }
}

impl<W: Clone> StatelessWorkerPool<W> {
    /// Select a worker: a new one while the pool is below its cap, then each in turn.
    ///
    /// Workers that `is_live` rejects leave the pool first; it runs with the pool locked.
    /// `build` runs unlocked with its worker's place reserved, so other callers use the
    /// workers already built. It gets the number of places taken, counting its own.
    ///
    /// # Errors
    ///
    /// Returns the error of `build`, which leaves the pool as it was, or
    /// [`GrainError::GrainNotFound`] once the pool is closed.
    pub fn select_or_spawn(
        &self,
        is_live: impl Fn(&W) -> bool,
        build: impl FnOnce(usize) -> Result<W, GrainError>,
    ) -> Result<W, GrainError> {
        // Dropped after the pool unlocks: a dead worker may own callbacks.
        let mut dead = Vec::new();
        let place = {
            let mut state = self.lock();
            loop {
                if state.closed {
                    return Err(GrainError::GrainNotFound);
                }
                dead.extend(state.workers.extract_if(.., |worker| !is_live(worker)));
                let taken = state.workers.len() + state.building;
                if taken < self.max_local_workers {
                    state.building += 1;
                    break taken + 1;
                }
                if !state.workers.is_empty() {
                    let worker = state.workers[state.next % state.workers.len()].clone();
                    state.next = state.next.wrapping_add(1);
                    return Ok(worker);
                }
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        drop(dead);
        let _building = BuildingWorker { pool: self };
        let worker = build(place)?;
        let mut state = self.lock();
        if state.closed {
            return Err(GrainError::GrainNotFound);
        }
        state.workers.push(worker.clone());
        Ok(worker)
    }

    /// Snapshot the workers built so far.
    #[must_use]
    pub fn snapshot_workers(&self) -> Vec<W> {
        self.lock().workers.clone()
    }
}

/// Result of [`ArbiterShard::locate_or_activate`].
#[derive(Clone, Debug)]
pub struct ArbiterActivationResult {
    pub residence: GrainResidence,
    pub loaded: Option<LoadedGrainRecord>,
    pub was_existing: bool,
}

/// One published membership view. Its fields belong together: a reader holding the view
/// never pairs one view's ring with another's epoch.
#[derive(Debug, Default)]
pub struct PublishedClusterView<R = ()> {
    /// Placement ring of this view; `()` for a host without a cluster.
    pub ring: Arc<R>,
    /// Cluster membership view epoch (`(NodeName, creation)` generation).
    pub ring_view_epoch: u32,
    /// Every activation epoch minted under this view is above this one.
    pub volatile_epoch_base: GrainEpoch,
}

impl<R> PublishedClusterView<R> {
    /// The view of `ring` at `ring_view_epoch`.
    #[must_use]
    pub const fn new(ring: Arc<R>, ring_view_epoch: u32) -> Self {
        Self {
            ring,
            ring_view_epoch,
            volatile_epoch_base: GrainEpoch::volatile(ring_view_epoch, 0),
        }
    }
}

/// The view cell arbiter shards share: publishing through one is seen by all.
pub type SharedClusterView<R = ()> = Arc<RwLock<Arc<PublishedClusterView<R>>>>;

/// Local shard arbiter serializing single-activation wakes, volatile/durable epoch minting,
/// quorum lease checks, and activation backpressure. `R` is the cluster's placement ring.
#[derive(Debug)]
pub struct ArbiterShard<R = ()> {
    view: SharedClusterView<R>,
    /// Last minted activation epoch.
    epoch: AtomicU64,
    quorum: Arc<QuorumLease>,
    semaphore: Arc<ActivationSemaphore>,
    directory: Arc<GrainDirectory>,
}

impl ArbiterShard {
    /// Construct a ringless arbiter shard sharing `directory`, `quorum`, and `semaphore`.
    #[must_use]
    pub fn new(
        ring_view_epoch: u32,
        directory: Arc<GrainDirectory>,
        quorum: Arc<QuorumLease>,
        semaphore: Arc<ActivationSemaphore>,
    ) -> Self {
        let view = PublishedClusterView::new(Arc::new(()), ring_view_epoch);
        Self::with_cluster_view(
            Arc::new(RwLock::new(Arc::new(view))),
            directory,
            quorum,
            semaphore,
        )
    }

    /// Advance `ring_view_epoch` when membership view changes or a node rejoins under a new `creation`.
    pub fn set_ring_view_epoch(&self, view_epoch: u32) {
        self.publish_cluster_view(Arc::new(()), view_epoch);
    }
}

impl<R> ArbiterShard<R> {
    /// Construct an arbiter shard reading `view`, sharing `directory`, `quorum`, and
    /// `semaphore`.
    #[must_use]
    pub fn with_cluster_view(
        view: SharedClusterView<R>,
        directory: Arc<GrainDirectory>,
        quorum: Arc<QuorumLease>,
        semaphore: Arc<ActivationSemaphore>,
    ) -> Self {
        Self {
            view,
            epoch: AtomicU64::new(0),
            quorum,
            semaphore,
            directory,
        }
    }

    /// The current membership view, as one coherent snapshot.
    #[must_use]
    pub fn cluster_view(&self) -> Arc<PublishedClusterView<R>> {
        Arc::clone(&self.view.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// The view cell itself, to share with another shard.
    #[must_use]
    pub const fn shared_cluster_view(&self) -> &SharedClusterView<R> {
        &self.view
    }

    /// Publish `ring` as the view at `ring_view_epoch`. Returns `false`, keeping the current
    /// view, when that one is newer. The same epoch may carry a ring with refreshed slots.
    pub fn publish_cluster_view(&self, ring: Arc<R>, ring_view_epoch: u32) -> bool {
        let mut view = self.view.write().unwrap_or_else(PoisonError::into_inner);
        if ring_view_epoch < view.ring_view_epoch {
            return false;
        }
        *view = Arc::new(PublishedClusterView::new(ring, ring_view_epoch));
        true
    }

    /// Current cluster membership view epoch (`(NodeName, creation)` generation).
    #[must_use]
    pub fn ring_view_epoch(&self) -> u32 {
        self.cluster_view().ring_view_epoch
    }

    /// Mint an activation epoch above every earlier one from this shard and above the
    /// current view's base. A volatile activation runs at it; a durable one passes it to the
    /// store as the lowest epoch to fence at.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptData`] when no epoch is left.
    pub fn mint_min_epoch(&self) -> Result<GrainEpoch, GrainError> {
        let base = self.cluster_view().volatile_epoch_base.as_u64();
        let next = |last: u64| last.max(base).checked_add(1);
        self.epoch
            .try_update(Ordering::AcqRel, Ordering::Acquire, next)
            .ok()
            .and_then(next)
            .map(GrainEpoch)
            .ok_or_else(epoch_exhausted)
    }

    /// Shared quorum lease tracker.
    #[must_use]
    pub fn quorum(&self) -> &Arc<QuorumLease> {
        &self.quorum
    }

    /// Shared activation semaphore.
    #[must_use]
    pub fn semaphore(&self) -> &Arc<ActivationSemaphore> {
        &self.semaphore
    }

    /// Shared local residence directory.
    #[must_use]
    pub fn directory(&self) -> &Arc<GrainDirectory> {
        &self.directory
    }

    /// Adopt a live residence discovered via 1-RTT cluster probe without restarting the grain.
    pub fn adopt_from_probe(&self, key: GrainKey, residence: GrainResidence) -> GrainResidence {
        self.directory.insert_or_adopt(key, residence)
    }

    /// Mint the epoch of a new activation of `key` and load its stored record, publishing
    /// nothing: check the quorum, then raise the store's fence. The epoch is above the one
    /// of the residence the directory has for `key`, which stays until the caller replaces
    /// it.
    ///
    /// No lock is held while the store runs. The caller owns the only activation of `key` in
    /// progress here and publishes the residence itself.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] when the partition policy refuses the activation or the store
    /// fails.
    pub fn provision(
        &self,
        key: &GrainKey,
        options: GrainOptions,
        store: &dyn GrainStorageAdapter,
        now_ms: u64,
    ) -> Result<(GrainEpoch, Option<LoadedGrainRecord>), GrainError> {
        self.quorum.check_policy(options.partition, now_ms)?;
        let mut min_epoch = self.mint_min_epoch()?;
        if let Some(known) = self.directory.lookup(key)
            && known.epoch >= min_epoch
        {
            min_epoch = known
                .epoch
                .as_u64()
                .checked_add(1)
                .map(GrainEpoch)
                .ok_or_else(epoch_exhausted)?;
        }
        // A grain without durability takes the store's next fence too, though it loads
        // nothing: the activation it replaces may not have written a reminder yet, and must
        // not once it is replaced. Stateless workers replace nobody.
        Ok(match (options.durability, options.activation) {
            (DurabilityMode::None, ActivationMode::StatelessWorker { .. }) => (min_epoch, None),
            (durability, _) => {
                let rec = store.fence_bump_and_load(key, min_epoch.as_u64())?;
                let epoch = GrainEpoch(rec.epoch);
                (epoch, (durability != DurabilityMode::None).then_some(rec))
            }
        })
    }

    /// Locate an already-resident grain or atomically fence-bump/mint an epoch and activate it.
    ///
    /// The store and PID allocator run with the directory unlocked and `key` reserved:
    /// a concurrent activation of `key` waits for the result, so neither may activate `key`.
    /// Only the caller that provisions `key` takes an activation permit, not one waiting.
    pub fn locate_or_activate<F>(
        &self,
        key: &GrainKey,
        options: GrainOptions,
        store: &dyn GrainStorageAdapter,
        now_ms: u64,
        allocate_pid: F,
    ) -> Result<ArbiterActivationResult, GrainError>
    where
        F: FnOnce(GrainEpoch) -> (RawWord, u32, u32),
    {
        self.quorum.check_policy(options.partition, now_ms)?;

        let existing = |residence| ArbiterActivationResult {
            residence,
            loaded: None,
            was_existing: true,
        };
        let _reservation = match self.directory.lookup_or_reserve(key) {
            Ok(residence) => return Ok(existing(residence)),
            Err(reservation) => reservation,
        };
        // Dropped before the reservation, so a waiter woken by a failure can take the slot.
        let _permit = self
            .semaphore
            .try_acquire_for(&key.grain_type, options.activation)?;
        let (epoch, loaded) = self.provision(key, options, store, now_ms)?;
        let (pid, node_slot, creation) = allocate_pid(epoch);
        let residence = GrainResidence {
            pid,
            node_slot,
            creation,
            epoch,
            schema: options.schema,
        };
        // A probe may have adopted a residence at least as new while the store ran.
        let published = self.directory.insert_or_adopt(key.clone(), residence);
        if published != residence {
            return Ok(existing(published));
        }
        Ok(ArbiterActivationResult {
            residence,
            loaded,
            was_existing: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grain::InMemoryGrainStore;

    #[test]
    fn activation_epoch_carries_without_changing_the_reported_view() {
        let arbiter = ArbiterShard::new(
            5,
            Arc::new(GrainDirectory::new()),
            Arc::new(QuorumLease::single_node(0)),
            Arc::new(ActivationSemaphore::new(1)),
        );
        arbiter.epoch.store(
            GrainEpoch::volatile(5, u32::MAX - 1).as_u64(),
            Ordering::Relaxed,
        );
        let store = InMemoryGrainStore::new();
        let key = GrainKey::from_static("epochs", b"volatile");
        let activate = || {
            arbiter.locate_or_activate(&key, GrainOptions::single(), &store, 0, |_| {
                (RawWord::pid(1, 0), 0, 1)
            })
        };
        assert_eq!(
            activate().unwrap().residence.epoch,
            GrainEpoch::volatile(5, u32::MAX)
        );
        arbiter.directory.invalidate(&key);
        arbiter.set_ring_view_epoch(5);
        assert_eq!(
            activate().unwrap().residence.epoch,
            GrainEpoch::volatile(6, 0)
        );
        assert_eq!(arbiter.ring_view_epoch(), 5);
        arbiter.directory.invalidate(&key);
        arbiter.set_ring_view_epoch(6);
        assert_eq!(arbiter.ring_view_epoch(), 6);
        assert_eq!(
            activate().unwrap().residence.epoch,
            GrainEpoch::volatile(6, 1)
        );
    }

    /// A lease shorter than the renewal period would lapse between two renewals.
    #[test]
    fn a_lease_lasts_at_least_the_minimum() {
        let quorum = QuorumLease::new(3, 2, 1_000);
        let ttl = Duration::from_millis(1);
        let least = u64::try_from(MIN_LEASE_TTL.as_millis()).expect("short");
        assert!(quorum.is_lease_valid(ttl, 1_000 + least));
        assert!(!quorum.is_lease_valid(ttl, 1_001 + least));
    }

    #[test]
    fn lease_can_renew_after_a_backwards_clock_step() {
        let quorum = QuorumLease::new(3, 3, 100);
        let ttl = Duration::from_millis(100);
        assert!(!quorum.is_lease_valid(ttl, 99));
        quorum.renew(2, 99);
        assert!(quorum.is_lease_valid(ttl, 99));
        assert!(quorum.is_lease_valid(ttl, 199));
        assert!(!quorum.is_lease_valid(ttl, 200));
    }
}
