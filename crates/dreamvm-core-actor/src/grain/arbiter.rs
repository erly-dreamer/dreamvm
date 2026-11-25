//! Single-activation arbiter shard, quorum lease fence, activation backpressure, and stateless worker pool.

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_word::RawWord;

use super::directory::{GrainDirectory, GrainResidence};
use super::storage::{GrainStorageAdapter, LoadedGrainRecord};
use super::types::{
    DEFAULT_MAX_CONCURRENT_ACTIVATIONS, DurabilityMode, GrainEpoch, GrainError, GrainKey,
    GrainOptions, PartitionPolicy,
};

#[derive(Debug)]
struct SemaphoreState {
    in_flight: u32,
    queued_keys: VecDeque<GrainKey>,
}

/// Bounded per-node concurrent activation limiter preventing reactivation storms.
#[derive(Debug)]
pub struct ActivationSemaphore {
    limit: u32,
    state: Mutex<SemaphoreState>,
}

/// RAII permit releasing one slot in [`ActivationSemaphore`] when dropped.
#[derive(Debug)]
pub struct ActivationPermit<'a> {
    sem: &'a ActivationSemaphore,
}

impl Drop for ActivationPermit<'_> {
    fn drop(&mut self) {
        let mut guard = self.sem.state.lock().expect("activation sem lock poisoned");
        guard.in_flight = guard.in_flight.saturating_sub(1);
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
            state: Mutex::new(SemaphoreState {
                in_flight: 0,
                queued_keys: VecDeque::new(),
            }),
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
        self.state
            .lock()
            .expect("activation sem lock poisoned")
            .in_flight
    }

    /// Current queued waiter count.
    #[must_use]
    pub fn queued_len(&self) -> usize {
        self.state
            .lock()
            .expect("activation sem lock poisoned")
            .queued_keys
            .len()
    }

    /// Attempt to acquire an activation slot immediately, returning `Err(ActivationQueueFull)` if full.
    pub fn try_acquire(&self) -> Result<ActivationPermit<'_>, GrainError> {
        let mut guard = self.state.lock().expect("activation sem lock poisoned");
        if guard.in_flight >= self.limit {
            return Err(GrainError::ActivationQueueFull);
        }
        guard.in_flight += 1;
        Ok(ActivationPermit { sem: self })
    }

    /// Try to acquire a slot; if saturated, record `key` in the bounded wakeup backlog.
    pub fn try_acquire_or_enqueue(
        &self,
        key: &GrainKey,
        max_queue: usize,
    ) -> Result<ActivationPermit<'_>, GrainError> {
        let mut guard = self.state.lock().expect("activation sem lock poisoned");
        if guard.in_flight < self.limit {
            guard.in_flight += 1;
            return Ok(ActivationPermit { sem: self });
        }
        if guard.queued_keys.len() < max_queue && !guard.queued_keys.contains(key) {
            guard.queued_keys.push_back(key.clone());
        }
        Err(GrainError::ActivationQueueFull)
    }

    /// Pop the next queued grain key once capacity frees up.
    pub fn pop_queued(&self) -> Option<GrainKey> {
        self.state
            .lock()
            .expect("activation sem lock poisoned")
            .queued_keys
            .pop_front()
    }
}

/// Majority-quorum membership and time-bounded lease guard for `PartitionPolicy::Consistency`.
#[derive(Debug)]
pub struct QuorumLease {
    configured_voters: AtomicU32,
    live_voters: AtomicU32,
    last_renewed_ms: AtomicU64,
}

impl QuorumLease {
    /// Construct a quorum lease initialized as renewed at `now_ms`.
    #[must_use]
    pub fn new(configured_voters: u32, live_voters: u32, now_ms: u64) -> Self {
        Self {
            configured_voters: AtomicU32::new(configured_voters.max(1)),
            live_voters: AtomicU32::new(live_voters),
            last_renewed_ms: AtomicU64::new(now_ms),
        }
    }

    /// Single-node local quorum (always holds majority).
    #[must_use]
    pub fn single_node(now_ms: u64) -> Self {
        Self::new(1, 1, now_ms)
    }

    /// Update cluster voter counts (e.g., on membership change or partition).
    pub fn set_voters(&self, configured_voters: u32, live_voters: u32) {
        self.configured_voters
            .store(configured_voters.max(1), Ordering::Release);
        self.live_voters.store(live_voters, Ordering::Release);
    }

    /// Renew lease timestamp after confirmed majority contact at `now_ms`.
    pub fn renew(&self, live_voters: u32, now_ms: u64) {
        self.live_voters.store(live_voters, Ordering::Release);
        self.last_renewed_ms.store(now_ms, Ordering::Release);
    }

    /// Returns `true` when `configured_voters <= 1` or `live_voters * 2 > configured_voters`.
    #[must_use]
    pub fn has_quorum(&self) -> bool {
        let configured = self.configured_voters.load(Ordering::Acquire);
        let live = self.live_voters.load(Ordering::Acquire);
        configured <= 1 || live.saturating_mul(2) > configured
    }

    /// Returns `true` if quorum holds and `now_ms - last_renewed_ms <= lease_ttl`.
    #[must_use]
    pub fn is_lease_valid(&self, lease_ttl: Duration, now_ms: u64) -> bool {
        let configured = self.configured_voters.load(Ordering::Acquire);
        if configured <= 1 {
            return true;
        }
        if !self.has_quorum() {
            return false;
        }
        let ttl_ms = u64::try_from(lease_ttl.as_millis()).unwrap_or(u64::MAX);
        let last = self.last_renewed_ms.load(Ordering::Acquire);
        now_ms.saturating_sub(last) <= ttl_ms
    }

    /// Enforce `PartitionPolicy` at `now_ms`, returning `MinorityPartition` or `LeaseExpired`.
    pub fn check_policy(&self, policy: PartitionPolicy, now_ms: u64) -> Result<(), GrainError> {
        match policy {
            PartitionPolicy::Availability => Ok(()),
            PartitionPolicy::Consistency { lease_ttl } => {
                let configured = self.configured_voters.load(Ordering::Acquire);
                if configured <= 1 {
                    return Ok(());
                }
                if !self.has_quorum() {
                    return Err(GrainError::MinorityPartition);
                }
                let ttl_ms = u64::try_from(lease_ttl.as_millis()).unwrap_or(u64::MAX);
                let last = self.last_renewed_ms.load(Ordering::Acquire);
                if now_ms.saturating_sub(last) > ttl_ms {
                    return Err(GrainError::LeaseExpired);
                }
                Ok(())
            }
        }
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
            .expect("worker pool lock poisoned")
            .len()
    }

    /// Returns `true` when no workers have been spawned yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Ensure at least `desired.min(max_local_workers)` workers exist and select one round-robin.
    pub fn select_or_spawn<F>(&self, desired: u32, mut spawn_worker: F) -> RawWord
    where
        F: FnMut(usize) -> RawWord,
    {
        let cap = self.max_local_workers.min(desired.max(1)) as usize;
        let mut workers = self.workers.lock().expect("worker pool lock poisoned");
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
            .expect("worker pool lock poisoned")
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

/// Local shard arbiter serializing single-activation wakes, volatile/durable epoch minting,
/// quorum lease checks, and activation backpressure.
#[derive(Debug)]
pub struct ArbiterShard {
    ring_view_epoch: AtomicU32,
    arbiter_seq: AtomicU32,
    quorum: Arc<QuorumLease>,
    semaphore: Arc<ActivationSemaphore>,
    directory: Arc<GrainDirectory>,
}

impl ArbiterShard {
    /// Construct a new arbiter shard sharing `directory`, `quorum`, and `semaphore`.
    #[must_use]
    pub fn new(
        ring_view_epoch: u32,
        directory: Arc<GrainDirectory>,
        quorum: Arc<QuorumLease>,
        semaphore: Arc<ActivationSemaphore>,
    ) -> Self {
        Self {
            ring_view_epoch: AtomicU32::new(ring_view_epoch),
            arbiter_seq: AtomicU32::new(0),
            quorum,
            semaphore,
            directory,
        }
    }

    /// Current cluster membership view epoch (`(NodeName, creation)` generation).
    #[must_use]
    pub fn ring_view_epoch(&self) -> u32 {
        self.ring_view_epoch.load(Ordering::Acquire)
    }

    /// Advance `ring_view_epoch` when membership view changes or a node rejoins under a new `creation`.
    pub fn set_ring_view_epoch(&self, view_epoch: u32) {
        self.ring_view_epoch.store(view_epoch, Ordering::Release);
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
    /// The store and PID allocator run under the key's directory stripe. Keep
    /// their operations independent of this directory.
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

        if let Some(existing) = self.directory.lookup(key) {
            return Ok(ArbiterActivationResult {
                residence: existing,
                loaded: None,
                was_existing: true,
            });
        }

        let _permit = self.semaphore.try_acquire_or_enqueue(key, 4096)?;

        let (residence, activation) = self.directory.locate_or_insert(key, || {
            let view = self.ring_view_epoch.load(Ordering::Acquire);
            let seq = self
                .arbiter_seq
                .fetch_add(1, Ordering::AcqRel)
                .saturating_add(1);
            let min_epoch = GrainEpoch::volatile(view, seq);

            let (epoch, loaded) = match options.durability {
                DurabilityMode::None => (min_epoch, None),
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
            Ok::<_, GrainError>((residence, loaded))
        })?;

        Ok(ArbiterActivationResult {
            residence,
            was_existing: activation.is_none(),
            loaded: activation.flatten(),
        })
    }
}
