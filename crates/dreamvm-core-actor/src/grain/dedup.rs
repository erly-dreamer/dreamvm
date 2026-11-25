//! Bounded `RequestId` deduplication ring and in-flight retry coalescing.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

use super::types::{DEFAULT_DEDUP_CAPACITY, GrainError, RequestId};

/// One committed `RequestId` entry preserved across snapshots and journal pruning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DedupEntry {
    pub request_id: RequestId,
    pub reply_bytes: Arc<[u8]>,
}

/// Entry-count-bounded LRU cache mapping committed [`RequestId`]s to replies.
/// It retains the full reply bytes for each entry.
///
/// Embedded inside `SnapshotRecord` so journal pruning never drops recent
/// idempotency receipts across passivation or crash recovery.
#[derive(Clone, Debug)]
pub struct RequestDedupRing {
    capacity: usize,
    order: VecDeque<RequestId>,
    entries: HashMap<RequestId, Arc<[u8]>>,
}

impl Default for RequestDedupRing {
    fn default() -> Self {
        Self::new(DEFAULT_DEDUP_CAPACITY)
    }
}

impl RequestDedupRing {
    /// Construct a ring retaining up to `capacity` committed request replies.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::with_capacity(capacity.min(1024)),
            entries: HashMap::with_capacity(capacity.min(1024)),
        }
    }

    /// Configured maximum entry count.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of currently cached request replies.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no committed requests are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up a previously committed reply and promote it to most-recently-used.
    pub fn lookup(&mut self, request_id: RequestId) -> Option<Arc<[u8]>> {
        let reply = self.entries.get(&request_id).cloned()?;
        if let Some(pos) = self.order.iter().position(|&id| id == request_id) {
            self.order.remove(pos);
            self.order.push_back(request_id);
        }
        Some(reply)
    }

    /// Peek without mutating LRU order.
    #[must_use]
    pub fn peek(&self, request_id: RequestId) -> Option<&Arc<[u8]>> {
        self.entries.get(&request_id)
    }

    /// Record a committed reply for `request_id`, evicting the oldest entry if full.
    pub fn record(&mut self, request_id: RequestId, reply_bytes: Arc<[u8]>) {
        if self.capacity == 0 {
            return;
        }
        if let Some(existing) = self.entries.get_mut(&request_id) {
            *existing = reply_bytes;
            if let Some(pos) = self.order.iter().position(|&id| id == request_id) {
                self.order.remove(pos);
                self.order.push_back(request_id);
            }
            return;
        }
        while self.entries.len() >= self.capacity {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
            } else {
                break;
            }
        }
        self.order.push_back(request_id);
        self.entries.insert(request_id, reply_bytes);
    }

    /// Export entries oldest-to-newest for persistence in `SnapshotRecord`.
    #[must_use]
    pub fn snapshot_entries(&self) -> Vec<DedupEntry> {
        self.order
            .iter()
            .filter_map(|id| {
                self.entries.get(id).map(|reply_bytes| DedupEntry {
                    request_id: *id,
                    reply_bytes: Arc::clone(reply_bytes),
                })
            })
            .collect()
    }

    /// Rehydrate a ring from snapshot-persisted entries.
    #[must_use]
    pub fn from_snapshot_entries(capacity: usize, entries: &[DedupEntry]) -> Self {
        let mut ring = Self::new(capacity);
        for entry in entries {
            ring.record(entry.request_id, Arc::clone(&entry.reply_bytes));
        }
        ring
    }
}

/// Admission outcome when submitting a request carrying an explicit [`RequestId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DedupAdmission {
    /// Request already committed; return cached reply immediately without running handler.
    CachedHit(Arc<[u8]>),
    /// Duplicate retry joined an already in-flight execution; do not start a second turn.
    CoalescedInFlight,
    /// First caller for this `RequestId`; execute the turn and invoke [`InFlightDedup::complete`].
    ExecutePrimary,
}

/// Coalesces concurrent retries carrying the same in-flight [`RequestId`] onto one turn.
/// Each enrolled waiter is retained until completion or drain, even if its
/// caller stops waiting. The driver owns admission limits and shutdown drain.
#[derive(Debug)]
pub struct InFlightDedup<W> {
    active: HashMap<RequestId, Vec<W>>,
}

impl<W> Default for InFlightDedup<W> {
    fn default() -> Self {
        Self::new()
    }
}

impl<W> InFlightDedup<W> {
    /// Construct an empty in-flight deduplication tracker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: HashMap::new(),
        }
    }

    /// Number of distinct `RequestId`s currently executing.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Check committed cache first, then coalesce against in-flight executions, or admit as primary.
    pub fn admit_or_coalesce(
        &mut self,
        ring: &mut RequestDedupRing,
        request_id: RequestId,
        waiter: W,
    ) -> DedupAdmission {
        if let Some(reply) = ring.lookup(request_id) {
            return DedupAdmission::CachedHit(reply);
        }
        if let Some(waiters) = self.active.get_mut(&request_id) {
            waiters.push(waiter);
            return DedupAdmission::CoalescedInFlight;
        }
        self.active.insert(request_id, vec![waiter]);
        DedupAdmission::ExecutePrimary
    }

    /// Complete an admitted primary and return its waiters. Cache a successful
    /// outcome only while the primary is still enrolled.
    pub fn complete(
        &mut self,
        ring: &mut RequestDedupRing,
        request_id: RequestId,
        outcome: &Result<Arc<[u8]>, GrainError>,
    ) -> Vec<W> {
        let Some(waiters) = self.active.remove(&request_id) else {
            return Vec::new();
        };
        if let Ok(reply_bytes) = outcome {
            ring.record(request_id, Arc::clone(reply_bytes));
        }
        waiters
    }

    /// Drain all active requests on zombie kill or shutdown abort without caching outcomes.
    pub fn drain_all(&mut self) -> Vec<(RequestId, Vec<W>)> {
        self.active.drain().collect()
    }
}

type WaiterSlot = (Mutex<Option<Result<Arc<[u8]>, GrainError>>>, Condvar);

/// Synchronous blocking waiter slot for callers awaiting coalesced `RequestId` completion
/// without requiring Tokio.
#[derive(Clone, Debug)]
pub struct SyncDedupWaiter {
    inner: Arc<WaiterSlot>,
}

impl Default for SyncDedupWaiter {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncDedupWaiter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(None), Condvar::new())),
        }
    }

    /// Resolve this waiter once with the turn outcome.
    pub fn resolve(&self, outcome: Result<Arc<[u8]>, GrainError>) {
        let (lock, cvar) = &*self.inner;
        let mut slot = lock.lock().expect("dedup waiter mutex poisoned");
        if slot.is_none() {
            *slot = Some(outcome);
            cvar.notify_all();
        }
    }

    /// Block until resolved. The owner must resolve the waiter on completion or shutdown.
    pub fn wait(&self) -> Result<Arc<[u8]>, GrainError> {
        let (lock, cvar) = &*self.inner;
        let mut slot = lock.lock().expect("dedup waiter mutex poisoned");
        while slot.is_none() {
            slot = cvar.wait(slot).expect("dedup waiter condvar poisoned");
        }
        slot.clone().expect("checked is_some")
    }
}
