//! Bounded deduplication ring and in-flight retry coalescing.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use super::storage::JournalTurnKind;
use super::types::{DEFAULT_DEDUP_CAPACITY, GrainError, RequestId};

/// A deduplication ring key. Calls are keyed by the [`RequestId`] their caller chose and
/// reminder occurrences by an ID the host derives; each kind has its own key space, so a
/// call never stands in for a reminder occurrence or the reverse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DedupKey {
    Call(RequestId),
    Reminder(RequestId),
}

impl DedupKey {
    /// The key a committed turn of `kind` with `request_id` is recorded under. Casts are
    /// not deduplicated.
    #[must_use]
    pub const fn for_turn(kind: JournalTurnKind, request_id: RequestId) -> Option<Self> {
        match kind {
            JournalTurnKind::Call => Some(Self::Call(request_id)),
            JournalTurnKind::Reminder => Some(Self::Reminder(request_id)),
            JournalTurnKind::Cast => None,
        }
    }

    /// The turn kind this key belongs to.
    #[must_use]
    pub const fn kind(self) -> JournalTurnKind {
        match self {
            Self::Call(_) => JournalTurnKind::Call,
            Self::Reminder(_) => JournalTurnKind::Reminder,
        }
    }

    /// The request or occurrence ID within the key's kind.
    #[must_use]
    pub const fn request_id(self) -> RequestId {
        match self {
            Self::Call(id) | Self::Reminder(id) => id,
        }
    }
}

/// One committed entry preserved across snapshots and journal pruning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DedupEntry {
    pub key: DedupKey,
    pub reply_bytes: Arc<[u8]>,
}

/// Entry-count-bounded LRU cache mapping committed [`DedupKey`]s to replies.
/// It retains the full reply bytes for each entry.
///
/// Embedded inside `SnapshotRecord` so journal pruning never drops recent
/// idempotency receipts across passivation or crash recovery.
#[derive(Clone, Debug)]
pub struct RequestDedupRing {
    capacity: usize,
    order: VecDeque<DedupKey>,
    entries: HashMap<DedupKey, Arc<[u8]>>,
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
    pub fn lookup(&mut self, key: DedupKey) -> Option<Arc<[u8]>> {
        let reply = self.entries.get(&key).cloned()?;
        if let Some(pos) = self.order.iter().position(|&k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key);
        }
        Some(reply)
    }

    /// Peek without mutating LRU order.
    #[must_use]
    pub fn peek(&self, key: DedupKey) -> Option<&Arc<[u8]>> {
        self.entries.get(&key)
    }

    /// Record a committed reply under `key`, evicting the oldest entry if full.
    pub fn record(&mut self, key: DedupKey, reply_bytes: Arc<[u8]>) {
        if self.capacity == 0 {
            return;
        }
        if let Some(existing) = self.entries.get_mut(&key) {
            *existing = reply_bytes;
            if let Some(pos) = self.order.iter().position(|&k| k == key) {
                self.order.remove(pos);
                self.order.push_back(key);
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
        self.order.push_back(key);
        self.entries.insert(key, reply_bytes);
    }

    /// Export entries oldest-to-newest for persistence in `SnapshotRecord`.
    #[must_use]
    pub fn snapshot_entries(&self) -> Vec<DedupEntry> {
        self.order
            .iter()
            .filter_map(|key| {
                self.entries.get(key).map(|reply_bytes| DedupEntry {
                    key: *key,
                    reply_bytes: Arc::clone(reply_bytes),
                })
            })
            .collect()
    }

    /// [`Self::snapshot_entries`] as it will read once `pending` is recorded with
    /// `reply_bytes`, without recording it. A compacting commit stores these entries with the
    /// snapshot that prunes the turn's journal records, so the turn's receipt is never only
    /// in memory.
    #[must_use]
    pub fn snapshot_entries_with(
        &self,
        pending: Option<DedupKey>,
        reply_bytes: &[u8],
    ) -> Vec<DedupEntry> {
        let mut entries = self.snapshot_entries();
        let Some(key) = pending.filter(|_| self.capacity > 0) else {
            return entries;
        };
        entries.retain(|entry| entry.key != key);
        if entries.len() >= self.capacity {
            entries.drain(..=entries.len() - self.capacity);
        }
        entries.push(DedupEntry {
            key,
            reply_bytes: Arc::from(reply_bytes),
        });
        entries
    }

    /// Rehydrate a ring from snapshot-persisted entries.
    #[must_use]
    pub fn from_snapshot_entries(capacity: usize, entries: &[DedupEntry]) -> Self {
        let mut ring = Self::new(capacity);
        for entry in entries {
            ring.record(entry.key, Arc::clone(&entry.reply_bytes));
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

/// Most waiters, the primary included, one in-flight [`RequestId`] holds.
pub const MAX_COALESCED_WAITERS: usize = 256;

/// Coalesces concurrent call retries carrying the same in-flight [`RequestId`] onto one turn.
/// A waiter is kept until completion, drain, or a later retry that finds it cancelled, and
/// each request holds at most [`MAX_COALESCED_WAITERS`]. The driver owns the shutdown drain.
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

    /// Check committed cache first, then coalesce against in-flight executions, or admit as
    /// primary. Coalescing first moves the request's waiters that `is_cancelled` reports as
    /// no longer waiting into `pruned`; the turn itself keeps running even when none are
    /// left. Dropping a waiter may run its reply callback, so drop `pruned` after releasing
    /// the locks around this tracker and `ring`.
    ///
    /// # Errors
    ///
    /// Returns `waiter` for the caller to refuse when the request already holds
    /// [`MAX_COALESCED_WAITERS`] live waiters.
    pub fn admit_or_coalesce_with(
        &mut self,
        ring: &mut RequestDedupRing,
        request_id: RequestId,
        waiter: W,
        is_cancelled: impl Fn(&W) -> bool,
        pruned: &mut Vec<W>,
    ) -> Result<DedupAdmission, W> {
        if let Some(reply) = ring.lookup(DedupKey::Call(request_id)) {
            return Ok(DedupAdmission::CachedHit(reply));
        }
        if let Some(waiters) = self.active.get_mut(&request_id) {
            pruned.extend(waiters.extract_if(.., |w| is_cancelled(w)));
            if waiters.len() >= MAX_COALESCED_WAITERS {
                return Err(waiter);
            }
            waiters.push(waiter);
            return Ok(DedupAdmission::CoalescedInFlight);
        }
        self.active.insert(request_id, vec![waiter]);
        Ok(DedupAdmission::ExecutePrimary)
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
            ring.record(DedupKey::Call(request_id), Arc::clone(reply_bytes));
        }
        waiters
    }

    /// Forget a request whose turn never started and return its waiters.
    pub fn withdraw(&mut self, request_id: RequestId) -> Vec<W> {
        self.active.remove(&request_id).unwrap_or_default()
    }

    /// Drain all active requests on zombie kill or shutdown abort without caching outcomes.
    pub fn drain_all(&mut self) -> Vec<(RequestId, Vec<W>)> {
        self.active.drain().collect()
    }
}
