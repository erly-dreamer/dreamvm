//! Single-activation arbiter shard, quorum lease fence, activation backpressure, and stateless worker pool.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use dreamvm_core_word::RawWord;

use super::directory::{GrainDirectory, GrainResidence};
use super::storage::{GrainStorageAdapter, LoadedGrainRecord};
use super::types::{
    ActivationMode, DEFAULT_MAX_CONCURRENT_ACTIVATIONS, DurabilityMode, GrainEpoch, GrainError,
    GrainKey, GrainOptions, PartitionPolicy, StorageError,
};

/// Bounded per-node concurrent activation limiter preventing reactivation storms.
#[derive(Debug)]
pub struct ActivationSemaphore {
    limit: u32,
    in_flight: Mutex<u32>,
}

/// RAII permit releasing one slot in [`ActivationSemaphore`] when dropped.
#[derive(Debug)]
pub struct ActivationPermit<'a> {
    sem: &'a ActivationSemaphore,
}

impl Drop for ActivationPermit<'_> {
    fn drop(&mut self) {
        let mut in_flight = self
            .sem
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *in_flight -= 1;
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
            in_flight: Mutex::new(0),
        }
    }

    /// Configured concurrency limit.
    #[must_use]
    pub const fn limit(&self) -> u32 {
        self.limit
    }

    /// Current in-flight activation count.
    #[must_use]
    pub fn in_flight(&self) -> u32 {
        *self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Attempt to acquire an activation slot immediately.
    pub fn try_acquire(&self) -> Result<ActivationPermit<'_>, GrainError> {
        self.try_acquire_with_limit(self.limit)
    }

    fn try_acquire_with_limit(&self, limit: u32) -> Result<ActivationPermit<'_>, GrainError> {
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *in_flight >= self.limit.min(limit.max(1)) {
            return Err(GrainError::ActivationQueueFull);
        }
        *in_flight += 1;
        Ok(ActivationPermit { sem: self })
    }
}

#[derive(Debug)]
struct LeaseState {
    configured_voters: u32,
    live_voters: u32,
    last_renewed_ms: u64,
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
                last_renewed_ms: now_ms,
            }),
        }
    }

    /// Single-node local quorum (always holds majority).
    #[must_use]
    pub fn single_node(now_ms: u64) -> Self {
        Self::new(1, 1, now_ms)
    }

    /// Publish the voter counts together, retaining the last renewal timestamp.
    pub fn set_voters(&self, configured_voters: u32, live_voters: u32) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.configured_voters = configured_voters.max(1);
        state.live_voters = live_voters;
    }

    /// Publish live voters and the renewal timestamp after confirmed majority contact.
    pub fn renew(&self, live_voters: u32, now_ms: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.live_voters = live_voters;
        state.last_renewed_ms = now_ms;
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

    /// Enforce `PartitionPolicy` at `now_ms`, returning `MinorityPartition` or `LeaseExpired`.
    pub fn check_policy(&self, policy: PartitionPolicy, now_ms: u64) -> Result<(), GrainError> {
        let PartitionPolicy::Consistency { lease_ttl } = policy else {
            return Ok(());
        };
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.configured_voters <= 1 {
            return Ok(());
        }
        if !state.has_quorum() {
            return Err(GrainError::MinorityPartition);
        }
        let elapsed = now_ms.checked_sub(state.last_renewed_ms);
        if elapsed.is_none_or(|ms| u128::from(ms) > lease_ttl.as_millis()) {
            return Err(GrainError::LeaseExpired);
        }
        Ok(())
    }
}

/// Local-first worker pool for `ActivationMode::StatelessWorker`, bypassing the arbiter ring,
/// epochs, and `GrainDirectory`.
#[derive(Debug)]
pub struct StatelessWorkerPool {
    max_local_workers: u32,
    workers: Mutex<Vec<RawWord>>,
    rr_cursor: AtomicUsize,
}

impl StatelessWorkerPool {
    /// Construct an empty pool capped at `max_local_workers`.
    #[must_use]
    pub fn new(max_local_workers: u32) -> Self {
        Self {
            max_local_workers: max_local_workers.max(1),
            workers: Mutex::new(Vec::new()),
            rr_cursor: AtomicUsize::new(0),
        }
    }

    /// Maximum local workers allowed in this pool.
    #[must_use]
    pub const fn max_local_workers(&self) -> u32 {
        self.max_local_workers
    }

    /// Number of currently spawned local workers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Returns `true` when no workers have been spawned yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Ensure at least `desired.min(max_local_workers)` workers exist and select one round-robin.
    ///
    /// The factory runs with the pool locked and must complete without reentering it.
    pub fn select_or_spawn<F>(&self, desired: u32, mut spawn_worker: F) -> RawWord
    where
        F: FnMut(usize) -> RawWord,
    {
        let cap = self.max_local_workers.min(desired.max(1)) as usize;
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        while workers.len() < cap {
            let idx = workers.len();
            workers.push(spawn_worker(idx));
        }
        let cursor = self.rr_cursor.fetch_add(1, Ordering::Relaxed);
        workers[cursor % workers.len()]
    }

    /// Snapshot all active worker `Pid`s.
    #[must_use]
    pub fn snapshot_workers(&self) -> Vec<RawWord> {
        self.workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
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
#[derive(Debug)]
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
            .ok_or_else(|| StorageError::CorruptData("grain epoch exhausted".into()).into())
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
        let _permit = match options.activation {
            ActivationMode::Single {
                max_concurrent_activations,
            } => self
                .semaphore
                .try_acquire_with_limit(max_concurrent_activations)?,
            ActivationMode::StatelessWorker { .. } => self.semaphore.try_acquire()?,
        };
        let min_epoch = self.mint_min_epoch()?;
        let (epoch, loaded) = match options.durability {
            DurabilityMode::None => (volatile_epoch(store, key, min_epoch), None),
            DurabilityMode::Snapshot | DurabilityMode::Journal => {
                let rec = store.fence_bump_and_load(key, min_epoch.as_u64())?;
                (GrainEpoch(rec.epoch), Some(rec))
            }
        };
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

/// The epoch of an activation without durability: `min_epoch`, with nothing written, unless
/// `store` already fenced `key` there or above, as before a restart. The activation then
/// takes the next fence, so an older activation that wrote there cannot write again. The
/// grain also starts while its store is down; if it then runs below the fence, its first
/// reminder write stops it.
fn volatile_epoch(
    store: &dyn GrainStorageAdapter,
    key: &GrainKey,
    min_epoch: GrainEpoch,
) -> GrainEpoch {
    match store.current_epoch(key) {
        Ok(fence) if fence >= min_epoch.as_u64() => store
            .fence_bump_and_load(key, min_epoch.as_u64())
            .map_or(min_epoch, |fenced| GrainEpoch(fenced.epoch)),
        _ => min_epoch,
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

    #[test]
    fn lease_can_renew_after_a_backwards_clock_step() {
        let quorum = QuorumLease::new(3, 3, 100);
        let ttl = Duration::from_millis(10);
        assert!(!quorum.is_lease_valid(ttl, 99));
        quorum.renew(2, 99);
        assert!(quorum.is_lease_valid(ttl, 99));
        assert!(quorum.is_lease_valid(ttl, 109));
        assert!(!quorum.is_lease_valid(ttl, 110));
    }
}
