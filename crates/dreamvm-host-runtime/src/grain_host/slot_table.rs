//! 64-way cache-padded sharded [`GrainSlotTable`]: single authority for grain residence,
//! activation/purge reservations, minority branch state, passivation stubs, migration state,
//! and O(1) per-type active resident counts.
//!
//! Async callers wait on `Activating`/`Purging`/`MigratingIn` slots via `tokio::sync::oneshot`
//! and BEAM BIF callers wait via non-blocking mailbox callbacks, eliminating `Condvar::wait` on
//! Tokio workers and BEAM scheduler threads.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::collections::HashMap;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};

use dreamvm_core_actor::grain::{BranchId, BranchMeta, BranchRecord, GrainEpoch, GrainKey};
use erly_symbols::Atom;

#[cfg(feature = "tokio")]
use super::AsyncGrainHandle;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use super::GrainEnvelope;
use super::SyncInstanceDriver;

/// Number of cache-line-padded shards in [`GrainSlotTable`].
pub(crate) const SLOT_SHARDS: usize = 64;

#[repr(align(128))]
pub(crate) struct CachePadded<T>(pub(crate) T);

/// Live local activation handle stored inside [`GrainSlotState::Resident`].
#[derive(Clone)]
pub(crate) enum ResidentHandle {
    Sync {
        driver: Arc<dyn SyncInstanceDriver>,
    },
    #[cfg(feature = "tokio")]
    Async(AsyncGrainHandle),
    #[cfg(feature = "beam-core")]
    Beam(Arc<crate::grain_beam::BeamGrainActor>),
}

impl ResidentHandle {
    pub(crate) fn is_live(&self) -> bool {
        match self {
            Self::Sync { .. } => true,
            #[cfg(feature = "tokio")]
            Self::Async(h) => !h.mail.is_closed(),
            #[cfg(feature = "beam-core")]
            Self::Beam(_) => true,
        }
    }

    pub(crate) fn branch(&self) -> Option<BranchId> {
        match self {
            Self::Sync { driver } => driver.branch(),
            #[cfg(feature = "tokio")]
            Self::Async(h) => h.branch,
            #[cfg(feature = "beam-core")]
            Self::Beam(a) => a.branch,
        }
    }
}

/// Non-blocking or blocking waiter registered on an in-progress slot transition.
pub(crate) enum SlotWaiter {
    #[cfg(feature = "tokio")]
    Async(tokio::sync::oneshot::Sender<()>),
    Sync(Arc<(Mutex<bool>, Condvar)>),
}

impl SlotWaiter {
    fn wake(self) {
        match self {
            #[cfg(feature = "tokio")]
            Self::Async(tx) => {
                let _ = tx.send(());
            }
            Self::Sync(pair) => {
                let (lock, cvar) = &*pair;
                let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
                *done = true;
                cvar.notify_all();
            }
        }
    }
}

/// Waiters of a finished slot transition, woken when this drops: hold it past every lock.
#[must_use]
pub(crate) struct SlotWaiters(Vec<SlotWaiter>);

impl Drop for SlotWaiters {
    fn drop(&mut self) {
        for waiter in self.0.drain(..) {
            waiter.wake();
        }
    }
}

/// Counts one resident, in total and for its type, until dropped. Its counters are resolved
/// before a slot shard is locked, so no registry lock nests inside one.
pub(crate) struct ActiveResident {
    total: Arc<AtomicUsize>,
    by_type: Arc<AtomicUsize>,
}

impl Drop for ActiveResident {
    fn drop(&mut self) {
        self.total.fetch_sub(1, Ordering::Relaxed);
        self.by_type.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Minority-partition branch state owned per key inside [`GrainSlotTable`].
pub(crate) struct SlotBranchState {
    pub(crate) partition_gen: u64,
    pub(crate) record: BranchRecord,
    pub(crate) writes: Arc<Mutex<()>>,
}

/// Explicit per-key slot lifecycle state machine.
pub(crate) enum GrainSlotState {
    Cold,
    Activating {
        claim_id: u64,
        waiters: Vec<SlotWaiter>,
    },
    Resident {
        epoch: GrainEpoch,
        handle: ResidentHandle,
        _active: ActiveResident,
    },
    #[cfg(feature = "beam-core")]
    Passivating {
        expires_at_ms: u64,
    },
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    MigratingOut {
        forward_buf: VecDeque<GrainEnvelope>,
    },
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    Moved,
    Purging {
        holders: usize,
        waiters: Vec<SlotWaiter>,
    },
}

struct GrainSlotEntry {
    state: GrainSlotState,
    branch: Option<SlotBranchState>,
}

impl GrainSlotEntry {
    fn is_empty(&self) -> bool {
        matches!(self.state, GrainSlotState::Cold) && self.branch.is_none()
    }
}

struct SlotShard {
    entries: HashMap<GrainKey, GrainSlotEntry>,
}

impl SlotShard {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }
}

/// Outcome of inspecting or claiming a slot for activation without blocking the caller thread.
pub(crate) enum SlotProbe {
    /// Already resident locally.
    Resident(ResidentHandle),
    /// Caller now owns the exclusive `Activating` claim for this key.
    Claimed(SlotActivationClaim),
    /// Key is currently `Activating` or `Purging`; caller registered a waiter.
    Waiting,
    /// Key is actively `MigratingOut`; caller should buffer or route via handoff target.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    MigratingOut,
}

/// Outcome of attempting to start a purge on a key without blocking.
pub(crate) enum PurgeProbe {
    /// Purge reservation acquired; contains the removed local resident (if any) and its epoch.
    Acquired(Option<(GrainEpoch, ResidentHandle)>),
    /// An activation or inbound migration is in flight; waiter registered.
    Waiting,
}

/// RAII claim on `GrainSlotState::Activating`. Dropping without calling [`Self::publish`]
/// transitions the slot back to `Cold` and wakes all waiting callers.
pub(crate) struct SlotActivationClaim {
    table: Arc<GrainSlotTable>,
    key: GrainKey,
    claim_id: u64,
    published: bool,
    /// Whether this activation replaces one that just stopped, to run the mail it left.
    succeeds: bool,
}

impl SlotActivationClaim {
    pub(crate) const fn succeeds(&self) -> bool {
        self.succeeds
    }

    /// Publish `handle` at `epoch` as the slot's `Resident` and return the waiters to wake
    /// once the caller holds no lock. A stopped `handle`, or a claim a moved-in grain or the
    /// host's shutdown replaced, publishes nothing and returns `false`.
    pub(crate) fn publish(
        mut self,
        epoch: GrainEpoch,
        handle: ResidentHandle,
    ) -> (bool, SlotWaiters) {
        self.published = true;
        self.table
            .finish_activation_claim(&self.key, self.claim_id, Some((epoch, handle)))
    }
}

impl Drop for SlotActivationClaim {
    fn drop(&mut self) {
        if !self.published {
            let _ = self
                .table
                .finish_activation_claim(&self.key, self.claim_id, None);
        }
    }
}

/// Exclusive hold on a cold key while its stored records are rewritten. A wake or purge of
/// the key waits until the guard drops.
pub(crate) struct RewriteSlotGuard {
    _claim: SlotActivationClaim,
}

/// 64-way cache-padded sharded table unifying grain residence, reservations, stubs,
/// migration state, branch records, and atomic per-type active counts.
pub(crate) struct GrainSlotTable {
    shards: Box<[CachePadded<Mutex<SlotShard>>]>,
    next_claim_id: AtomicU64,
    active_total: Arc<AtomicUsize>,
    active_by_type: RwLock<HashMap<Atom, Arc<AtomicUsize>>>,
}

impl GrainSlotTable {
    pub(crate) fn new() -> Arc<Self> {
        let shards: Vec<_> = (0..SLOT_SHARDS)
            .map(|_| CachePadded(Mutex::new(SlotShard::new())))
            .collect();
        Arc::new(Self {
            shards: shards.into_boxed_slice(),
            next_claim_id: AtomicU64::new(1),
            active_total: Arc::default(),
            active_by_type: RwLock::new(HashMap::new()),
        })
    }

    fn shard_for(&self, key: &GrainKey) -> &Mutex<SlotShard> {
        &self.shards[key.shard_index(SLOT_SHARDS)].0
    }

    fn type_counter(&self, grain_type: &Atom) -> Arc<AtomicUsize> {
        if let Some(c) = self
            .active_by_type
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
        {
            return Arc::clone(c);
        }
        let mut map = self
            .active_by_type
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            map.entry(grain_type.clone())
                .or_insert_with(|| Arc::new(AtomicUsize::new(0))),
        )
    }

    /// Count one resident of `grain_type`. Call it with no slot shard locked.
    fn count_active(&self, grain_type: &Atom) -> ActiveResident {
        let by_type = self.type_counter(grain_type);
        self.active_total.fetch_add(1, Ordering::Relaxed);
        by_type.fetch_add(1, Ordering::Relaxed);
        ActiveResident {
            total: Arc::clone(&self.active_total),
            by_type,
        }
    }

    /// O(1) total active single-activation grain instances across all types.
    pub(crate) fn active_total(&self) -> usize {
        self.active_total.load(Ordering::Relaxed)
    }

    /// O(1) active single-activation grain instances for `grain_type`.
    #[cfg(feature = "beam-core")]
    pub(crate) fn active_count_for_type(&self, grain_type: &Atom) -> usize {
        self.active_by_type
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(grain_type)
            .map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// Probe `key` for an existing resident or claim it for activation.
    ///
    /// If an existing resident satisfies `should_retire(&handle)`, it is atomically retired
    /// (e.g., closed channel or outdated minority branch after partition heal) and the caller
    /// claims the slot directly.
    ///
    /// If the slot is busy (`Activating`, `Purging`, `MigratingIn`), invokes `make_waiter()`
    /// under the shard lock, enqueues it, and returns [`SlotProbe::Waiting`].
    pub(crate) fn probe_or_claim<F, W>(
        self: &Arc<Self>,
        key: &GrainKey,
        should_retire: F,
        make_waiter: W,
    ) -> (SlotProbe, Option<ResidentHandle>)
    where
        F: FnOnce(&ResidentHandle) -> bool,
        W: FnOnce() -> SlotWaiter,
    {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard
            .entries
            .entry(key.clone())
            .or_insert_with(|| GrainSlotEntry {
                state: GrainSlotState::Cold,
                branch: None,
            });
        let mut retired = None;
        match &mut entry.state {
            GrainSlotState::Resident { handle, .. } => {
                if handle.is_live() && !should_retire(handle) {
                    return (SlotProbe::Resident(handle.clone()), None);
                }
                let old = core::mem::replace(&mut entry.state, GrainSlotState::Cold);
                if let GrainSlotState::Resident { handle, .. } = old {
                    retired = Some(handle);
                }
            }
            GrainSlotState::Activating { waiters, .. }
            | GrainSlotState::Purging { waiters, .. } => {
                waiters.push(make_waiter());
                return (SlotProbe::Waiting, None);
            }
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainSlotState::MigratingOut { .. } => {
                return (SlotProbe::MigratingOut, None);
            }
            GrainSlotState::Cold => {}
            #[cfg(feature = "beam-core")]
            GrainSlotState::Passivating { .. } => {}
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainSlotState::Moved => {}
        }

        let claim_id = self.next_claim_id.fetch_add(1, Ordering::Relaxed);
        entry.state = GrainSlotState::Activating {
            claim_id,
            waiters: Vec::new(),
        };
        (
            SlotProbe::Claimed(SlotActivationClaim {
                table: Arc::clone(self),
                key: key.clone(),
                claim_id,
                published: false,
                succeeds: false,
            }),
            retired,
        )
    }

    /// Hold `key` for a rewrite of its stored records if no activation here owns it. Returns
    /// `None` for a grain that is running, starting, being purged, or moving to or living on
    /// another node: its owner's epoch must not be fenced by a rewrite.
    pub(crate) fn try_claim_cold_for_rewrite(
        self: &Arc<Self>,
        key: &GrainKey,
    ) -> Option<RewriteSlotGuard> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let claim_id = self.next_claim_id.fetch_add(1, Ordering::Relaxed);
        let activating = GrainSlotState::Activating {
            claim_id,
            waiters: Vec::new(),
        };
        // Dropped after the shard unlocks: a stopped activation's handle may own callbacks.
        let mut stopped = None;
        match shard.entries.get_mut(key) {
            None => {
                shard.entries.insert(
                    key.clone(),
                    GrainSlotEntry {
                        state: activating,
                        branch: None,
                    },
                );
            }
            Some(entry) => {
                match &entry.state {
                    GrainSlotState::Cold => {}
                    #[cfg(feature = "beam-core")]
                    GrainSlotState::Passivating { .. } => {}
                    GrainSlotState::Resident { handle, .. } if !handle.is_live() => {}
                    _ => return None,
                }
                stopped = Some(core::mem::replace(&mut entry.state, activating));
            }
        }
        drop(shard);
        drop(stopped);
        Some(RewriteSlotGuard {
            _claim: SlotActivationClaim {
                table: Arc::clone(self),
                key: key.clone(),
                claim_id,
                published: false,
                succeeds: false,
            },
        })
    }

    fn finish_activation_claim(
        &self,
        key: &GrainKey,
        claim_id: u64,
        published: Option<(GrainEpoch, ResidentHandle)>,
    ) -> (bool, SlotWaiters) {
        let resident = published
            .filter(|(_, handle)| handle.is_live())
            .map(|(epoch, handle)| GrainSlotState::Resident {
                epoch,
                handle,
                _active: self.count_active(&key.grain_type),
            });
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = shard.entries.get_mut(key).filter(|entry| {
            matches!(
                entry.state,
                GrainSlotState::Activating { claim_id: id, .. } if id == claim_id
            )
        }) else {
            // Unlocked before `resident` drops: its handle may own callbacks.
            drop(shard);
            return (false, SlotWaiters(Vec::new()));
        };
        let was_published = resident.is_some();
        let prev = core::mem::replace(&mut entry.state, resident.unwrap_or(GrainSlotState::Cold));
        if entry.is_empty() {
            shard.entries.remove(key);
        }
        drop(shard);
        let waiters = match prev {
            GrainSlotState::Activating { waiters, .. } => waiters,
            _ => Vec::new(),
        };
        (was_published, SlotWaiters(waiters))
    }

    /// Claim `key` for the successor of its resident if `predicate(epoch, &handle)` returns
    /// `true`. No other activation starts in between, so the successor gets the mail its
    /// predecessor leaves before any other.
    #[cfg(any(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn succeed_resident(
        self: &Arc<Self>,
        key: &GrainKey,
        predicate: impl FnOnce(GrainEpoch, &ResidentHandle) -> bool,
    ) -> Option<SlotActivationClaim> {
        let claim_id = self.next_claim_id.fetch_add(1, Ordering::Relaxed);
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard.entries.get_mut(key)?;
        let succeeds = matches!(
            &entry.state,
            GrainSlotState::Resident { epoch, handle, .. } if predicate(*epoch, handle)
        );
        if !succeeds {
            return None;
        }
        let activating = GrainSlotState::Activating {
            claim_id,
            waiters: Vec::new(),
        };
        let stopped = core::mem::replace(&mut entry.state, activating);
        // Unlocked before `stopped` drops: its handle may own callbacks.
        drop(shard);
        drop(stopped);
        Some(SlotActivationClaim {
            table: Arc::clone(self),
            key: key.clone(),
            claim_id,
            published: false,
            succeeds: true,
        })
    }

    /// Look up the current resident handle for `key` without claiming or waiting.
    pub(crate) fn lookup_resident(&self, key: &GrainKey) -> Option<(GrainEpoch, ResidentHandle)> {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match shard.entries.get(key).map(|e| &e.state) {
            Some(GrainSlotState::Resident { epoch, handle, .. }) => Some((*epoch, handle.clone())),
            _ => None,
        }
    }

    /// Returns `true` when `key` currently has a live local resident activation.
    #[cfg(any(feature = "beam-core", feature = "cluster", test))]
    pub(crate) fn is_live_resident(&self, key: &GrainKey) -> bool {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        matches!(
            shard.entries.get(key).map(|e| &e.state),
            Some(GrainSlotState::Resident { handle, .. }) if handle.is_live()
        )
    }

    /// Returns `true` when `key` is currently reserved by an active purge.
    #[cfg(all(test, feature = "tokio"))]
    pub(crate) fn is_purging(&self, key: &GrainKey) -> bool {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        matches!(
            shard.entries.get(key).map(|e| &e.state),
            Some(GrainSlotState::Purging { .. })
        )
    }

    /// Try to acquire a purge reservation on `key` (removing any current resident).
    ///
    /// Multiple concurrent purges increment `Purging.holders` without blocking each other;
    /// if an activation is in flight, registers `make_waiter()` and returns [`PurgeProbe::Waiting`].
    pub(crate) fn try_begin_purge<W>(&self, key: &GrainKey, make_waiter: W) -> PurgeProbe
    where
        W: FnOnce() -> SlotWaiter,
    {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard
            .entries
            .entry(key.clone())
            .or_insert_with(|| GrainSlotEntry {
                state: GrainSlotState::Cold,
                branch: None,
            });
        match &mut entry.state {
            GrainSlotState::Activating { waiters, .. } => {
                waiters.push(make_waiter());
                PurgeProbe::Waiting
            }
            GrainSlotState::Purging { holders, .. } => {
                *holders += 1;
                PurgeProbe::Acquired(None)
            }
            _ => {
                let prev = core::mem::replace(
                    &mut entry.state,
                    GrainSlotState::Purging {
                        holders: 1,
                        waiters: Vec::new(),
                    },
                );
                let removed = match prev {
                    GrainSlotState::Resident { epoch, handle, .. } => Some((epoch, handle)),
                    _ => None,
                };
                PurgeProbe::Acquired(removed)
            }
        }
    }

    /// Release one purge holder on `key`. When the last holder finishes, transitions `Purging`
    /// back to `Cold` and wakes all waiting callers.
    pub(crate) fn end_purge(&self, key: &GrainKey) {
        let waiters = {
            let mut shard = self
                .shard_for(key)
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = shard.entries.get_mut(key) else {
                return;
            };
            let finished = match &mut entry.state {
                GrainSlotState::Purging { holders, .. } => {
                    *holders = holders.saturating_sub(1);
                    *holders == 0
                }
                _ => false,
            };
            if !finished {
                return;
            }
            let prev = core::mem::replace(&mut entry.state, GrainSlotState::Cold);
            if entry.is_empty() {
                shard.entries.remove(key);
            }
            match prev {
                GrainSlotState::Purging { waiters, .. } => waiters,
                _ => Vec::new(),
            }
        };
        for w in waiters {
            w.wake();
        }
    }

    /// Install a resident directly (used by inbound handoff completion after `HandoffFlushed`).
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn install_resident(
        &self,
        key: &GrainKey,
        epoch: GrainEpoch,
        handle: ResidentHandle,
    ) -> Option<ResidentHandle> {
        let resident = GrainSlotState::Resident {
            epoch,
            handle,
            _active: self.count_active(&key.grain_type),
        };
        let prev = {
            let mut shard = self
                .shard_for(key)
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = shard
                .entries
                .entry(key.clone())
                .or_insert_with(|| GrainSlotEntry {
                    state: GrainSlotState::Cold,
                    branch: None,
                });
            core::mem::replace(&mut entry.state, resident)
        };
        match prev {
            GrainSlotState::Resident { handle: old, .. } => Some(old),
            GrainSlotState::Activating { waiters, .. }
            | GrainSlotState::Purging { waiters, .. } => {
                drop(SlotWaiters(waiters));
                None
            }
            _ => None,
        }
    }

    /// Remove the resident for `key` if `predicate(epoch, &handle)` returns `true`.
    pub(crate) fn remove_resident_if<F>(
        &self,
        key: &GrainKey,
        predicate: F,
    ) -> Option<ResidentHandle>
    where
        F: FnOnce(GrainEpoch, &ResidentHandle) -> bool,
    {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard.entries.get_mut(key)?;
        let should_remove = matches!(
            &entry.state,
            GrainSlotState::Resident { epoch, handle, .. } if predicate(*epoch, handle)
        );
        if !should_remove {
            return None;
        }
        let prev = core::mem::replace(&mut entry.state, GrainSlotState::Cold);
        if entry.is_empty() {
            shard.entries.remove(key);
        }
        match prev {
            GrainSlotState::Resident { handle, .. } => Some(handle),
            _ => None,
        }
    }

    /// Record a short-lived post-passivation stub window for observability (`forwarder_stubs`).
    #[cfg(feature = "beam-core")]
    pub(crate) fn mark_passivated_stub(&self, key: &GrainKey, expires_at_ms: u64) {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard
            .entries
            .entry(key.clone())
            .or_insert_with(|| GrainSlotEntry {
                state: GrainSlotState::Cold,
                branch: None,
            });
        if matches!(
            entry.state,
            GrainSlotState::Cold | GrainSlotState::Passivating { .. }
        ) {
            entry.state = GrainSlotState::Passivating { expires_at_ms };
        }
    }

    /// Count active passivation/migration forwarding stubs whose window has not expired.
    pub(crate) fn forwarder_stubs_len(&self, now_epoch_ms: u64) -> usize {
        #[cfg(not(any(feature = "beam-core", all(feature = "cluster", feature = "tokio"))))]
        {
            let _ = now_epoch_ms;
            0
        }
        #[cfg(any(feature = "beam-core", all(feature = "cluster", feature = "tokio")))]
        {
            #[cfg(not(feature = "beam-core"))]
            let _ = now_epoch_ms;
            let mut count = 0usize;
            for stripe in &self.shards {
                let mut shard = stripe.0.lock().unwrap_or_else(PoisonError::into_inner);
                #[cfg(feature = "beam-core")]
                let mut expired = Vec::new();
                for (_k, entry) in &mut shard.entries {
                    match &entry.state {
                        #[cfg(feature = "beam-core")]
                        GrainSlotState::Passivating { expires_at_ms } => {
                            if *expires_at_ms > now_epoch_ms {
                                count += 1;
                            } else {
                                entry.state = GrainSlotState::Cold;
                                if entry.is_empty() {
                                    expired.push(_k.clone());
                                }
                            }
                        }
                        #[cfg(all(feature = "cluster", feature = "tokio"))]
                        GrainSlotState::MigratingOut { .. } => {
                            count += 1;
                        }
                        _ => {}
                    }
                }
                #[cfg(feature = "beam-core")]
                for k in expired {
                    shard.entries.remove(&k);
                }
            }
            count
        }
    }

    /// Enter `MigratingOut` for `key` while late arrivals are buffered and drained in FIFO order.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn enter_migrating_out(&self, key: &GrainKey) -> Option<ResidentHandle> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard
            .entries
            .entry(key.clone())
            .or_insert_with(|| GrainSlotEntry {
                state: GrainSlotState::Cold,
                branch: None,
            });
        let prev = core::mem::replace(
            &mut entry.state,
            GrainSlotState::MigratingOut {
                forward_buf: VecDeque::new(),
            },
        );
        match prev {
            GrainSlotState::Resident { handle, .. } => Some(handle),
            _ => None,
        }
    }

    /// Buffer an envelope while `key` is in `MigratingOut`; returns `Err(env)` if not migrating.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn buffer_if_migrating_out(
        &self,
        key: &GrainKey,
        env: GrainEnvelope,
    ) -> Result<(), GrainEnvelope> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = shard.entries.get_mut(key)
            && let GrainSlotState::MigratingOut { forward_buf } = &mut entry.state
        {
            forward_buf.push_back(env);
            return Ok(());
        }
        Err(env)
    }

    /// Pop the next buffered envelope from `MigratingOut` without leaving `MigratingOut`.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn pop_migrating_out_envelope(&self, key: &GrainKey) -> Option<GrainEnvelope> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = shard.entries.get_mut(key)
            && let GrainSlotState::MigratingOut { forward_buf } = &mut entry.state
        {
            return forward_buf.pop_front();
        }
        None
    }

    /// Returns `true` when `key` is currently `MigratingOut` or `Moved` to another cluster node.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn is_migrating_out_or_moved(&self, key: &GrainKey) -> bool {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        matches!(
            shard.entries.get(key).map(|e| &e.state),
            Some(GrainSlotState::MigratingOut { .. } | GrainSlotState::Moved)
        )
    }

    /// Transition `MigratingOut` to `Moved` ONLY if `forward_buf` is empty; returns `true`
    /// when transitioned, or `false` if more envelopes arrived and must be drained first.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn try_finish_migrating_out_to_moved(&self, key: &GrainKey) -> bool {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = shard.entries.get_mut(key) else {
            return true;
        };
        match &entry.state {
            GrainSlotState::MigratingOut { forward_buf } if !forward_buf.is_empty() => false,
            GrainSlotState::MigratingOut { .. } => {
                entry.state = GrainSlotState::Moved;
                true
            }
            _ => true,
        }
    }

    // ========================================================================
    // Unified Minority Branch Authority (Standalone + Clustered)
    // ========================================================================

    /// Ensure an active minority branch exists for `key` in `partition_gen`, creating one
    /// seeded with `origin_epoch` if absent or from an older `partition_gen`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_branch(
        &self,
        key: &GrainKey,
        partition_gen: u64,
        origin_epoch: u64,
        schema: u32,
        now_ms: u64,
        node_name: String,
        creation: u32,
        mint_seq: impl FnOnce() -> u64,
    ) -> BranchId {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard
            .entries
            .entry(key.clone())
            .or_insert_with(|| GrainSlotEntry {
                state: GrainSlotState::Cold,
                branch: None,
            });
        if let Some(existing) = &entry.branch
            && existing.partition_gen == partition_gen
        {
            return existing.record.branch_id;
        }
        let branch_id = BranchId::mint(&node_name, creation, mint_seq());
        entry.branch = Some(SlotBranchState {
            partition_gen,
            record: BranchRecord {
                branch_id,
                origin_epoch,
                schema,
                snapshot: None,
                journal_entries: Vec::new(),
                meta: BranchMeta {
                    branch_id,
                    created_epoch_ms: now_ms,
                    node_name,
                    creation,
                },
            },
            writes: Arc::new(Mutex::new(())),
        });
        branch_id
    }

    /// Whether `branch_id` is `key`'s branch of partition `partition_gen`.
    pub(crate) fn is_current_branch(
        &self,
        key: &GrainKey,
        partition_gen: u64,
        branch_id: BranchId,
    ) -> bool {
        self.shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .get(key)
            .and_then(|entry| entry.branch.as_ref())
            .is_some_and(|b| b.partition_gen == partition_gen && b.record.branch_id == branch_id)
    }

    /// Return the per-key branch write serialization lock and cloned cached record if
    /// `branch_id` is still `key`'s active branch.
    pub(crate) fn get_branch_write_context(
        &self,
        key: &GrainKey,
        branch_id: BranchId,
    ) -> Option<(Arc<Mutex<()>>, BranchRecord)> {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let b = shard.entries.get(key)?.branch.as_ref()?;
        (b.record.branch_id == branch_id).then(|| (Arc::clone(&b.writes), b.record.clone()))
    }

    /// Update the cached `BranchRecord` after a successful `store.put_branch`.
    pub(crate) fn update_cached_branch(&self, key: &GrainKey, record: BranchRecord) {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = shard.entries.get_mut(key)
            && let Some(b) = &mut entry.branch
            && b.record.branch_id == record.branch_id
        {
            b.record = record;
        }
    }

    /// Clear `key`'s active branch if it matches `branch_id`.
    pub(crate) fn clear_branch(&self, key: &GrainKey, branch_id: BranchId) {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = shard.entries.get_mut(key) else {
            return;
        };
        if entry
            .branch
            .as_ref()
            .is_some_and(|b| b.record.branch_id == branch_id)
        {
            entry.branch = None;
            if entry.is_empty() {
                shard.entries.remove(key);
            }
        }
    }

    /// Forget any branch tracked for `key` (used on purge).
    pub(crate) fn forget_branch(&self, key: &GrainKey) {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = shard.entries.get_mut(key) else {
            return;
        };
        entry.branch = None;
        if entry.is_empty() {
            shard.entries.remove(key);
        }
    }

    // ========================================================================
    // Snapshotting & Shutdown Drain
    // ========================================================================

    /// Snapshot all currently resident `(GrainKey, GrainEpoch, ResidentHandle)` tuples.
    pub(crate) fn snapshot_residents(&self) -> Vec<(GrainKey, GrainEpoch, ResidentHandle)> {
        let mut out = Vec::new();
        for stripe in &self.shards {
            let shard = stripe.0.lock().unwrap_or_else(PoisonError::into_inner);
            for (k, entry) in &shard.entries {
                if let GrainSlotState::Resident { epoch, handle, .. } = &entry.state {
                    out.push((k.clone(), *epoch, handle.clone()));
                }
            }
        }
        out
    }

    /// Drain all currently resident handles across all 64 shards (used on VM shutdown).
    pub(crate) fn drain_all_residents(&self) -> Vec<(GrainKey, GrainEpoch, ResidentHandle)> {
        let mut drained = Vec::new();
        for stripe in &self.shards {
            let mut shard = stripe.0.lock().unwrap_or_else(PoisonError::into_inner);
            let mut to_remove = Vec::new();
            for (k, entry) in &mut shard.entries {
                if matches!(entry.state, GrainSlotState::Resident { .. }) {
                    let prev = core::mem::replace(&mut entry.state, GrainSlotState::Cold);
                    if let GrainSlotState::Resident { epoch, handle, .. } = prev {
                        drained.push((k.clone(), epoch, handle));
                    }
                    if entry.is_empty() {
                        to_remove.push(k.clone());
                    }
                }
            }
            for k in to_remove {
                shard.entries.remove(&k);
            }
        }
        drained
    }

    /// Clear all slots, branches, and stubs (used on shutdown teardown).
    pub(crate) fn clear_all(&self) {
        for stripe in &self.shards {
            let cleared = core::mem::take(
                &mut stripe
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entries,
            );
            for (_, entry) in cleared {
                if let GrainSlotState::Activating { waiters, .. }
                | GrainSlotState::Purging { waiters, .. } = entry.state
                {
                    drop(SlotWaiters(waiters));
                }
            }
        }
    }
}

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use core::sync::atomic::AtomicU64;
    use std::sync::{Arc, Condvar, Mutex};

    use dreamvm_core_actor::grain::{GrainEpoch, GrainKey, GrainOptions};

    use super::{GrainSlotTable, ResidentHandle, SlotProbe, SlotWaiter};
    use crate::grain_host::{AsyncGrainHandle, GrainError};

    #[test]
    fn publishing_closed_async_handle_leaves_slot_cold_and_count_zero() {
        let table = GrainSlotTable::new();
        let key = GrainKey::from_static("test_grain", "k1");

        let (probe, retired) = table.probe_or_claim(
            &key,
            |_| false,
            || panic!("unclaimed slot must not register a waiter"),
        );
        assert!(retired.is_none());
        let SlotProbe::Claimed(claim) = probe else {
            panic!("expected Claimed slot");
        };

        let mut wait_rx = None;
        let (waiting_probe, _) = table.probe_or_claim(
            &key,
            |_| false,
            || {
                let (tx, rx) = tokio::sync::oneshot::channel();
                wait_rx = Some(rx);
                SlotWaiter::Async(tx)
            },
        );
        assert!(matches!(waiting_probe, SlotProbe::Waiting));

        let (mail, mut queue, _evictions) = crate::grain_host::mailbox::grain_mailbox(1);
        queue.close();
        let handle = AsyncGrainHandle {
            epoch: GrainEpoch(1),
            branch: None,
            activation: 1,
            registration: 1,
            options: Arc::new(GrainOptions::single()),
            mail,
            sweeping: Arc::default(),
            last_active_mono_ms: Arc::new(AtomicU64::new(0)),
            turns_completed: Arc::new(AtomicU64::new(0)),
            finished: Arc::new((Mutex::new(true), Condvar::new())),
            wake_error: Arc::new(Mutex::new(Some(GrainError::NewerSchema {
                stored: 2,
                code: 1,
            }))),
        };

        let (published, waiters) = claim.publish(GrainEpoch(1), ResidentHandle::Async(handle));
        assert!(!published);
        drop(waiters);

        assert_eq!(table.active_total(), 0);
        #[cfg(feature = "beam-core")]
        assert_eq!(table.active_count_for_type(&key.grain_type), 0);
        assert!(!table.is_live_resident(&key));
        assert!(table.lookup_resident(&key).is_none());
        assert!(
            wait_rx.expect("waiter receiver").try_recv().is_ok(),
            "finishing an activation claim with a closed handle must still wake waiters"
        );

        let (next_probe, _) = table.probe_or_claim(
            &key,
            |_| false,
            || panic!("cold slot must be claimable immediately"),
        );
        assert!(matches!(next_probe, SlotProbe::Claimed(_)));
    }
}
