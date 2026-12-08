//! 64-way cache-padded sharded [`GrainSlotTable`]: single authority for grain residence,
//! activation/purge reservations, minority branch state, passivation stubs, migration state,
//! and O(1) per-type active resident counts.
//!
//! Async callers wait on `Activating`/`Purging`/`MigratingIn` slots via `tokio::sync::oneshot`
//! and BEAM BIF callers wait via non-blocking mailbox callbacks, eliminating `Condvar::wait` on
//! Tokio workers and BEAM scheduler threads.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};

#[cfg(all(feature = "beam-core", feature = "tokio"))]
use dreamvm_core_actor::grain::ChainId;
use dreamvm_core_actor::grain::GrainError;
use dreamvm_core_actor::grain::{BranchId, BranchMeta, BranchRecord, GrainEpoch, GrainKey};
use erly_symbols::Atom;

#[cfg(feature = "tokio")]
use super::AsyncGrainHandle;
use super::GrainEnvelope;
use super::PassivationOutcome;
use super::SyncInstanceDriver;
#[cfg(all(feature = "cluster", feature = "tokio"))]
use super::abort_envelope;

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

    #[cfg(all(feature = "cluster", feature = "tokio", feature = "test-observability"))]
    pub(crate) fn is_consistency_policy(&self) -> bool {
        use dreamvm_core_actor::grain::PartitionPolicy;
        match self {
            Self::Sync { driver } => {
                let (opts, _) = driver.started_with();
                matches!(opts.partition, PartitionPolicy::Consistency { .. })
            }
            #[cfg(feature = "tokio")]
            Self::Async(h) => matches!(h.options.partition, PartitionPolicy::Consistency { .. }),
            #[cfg(feature = "beam-core")]
            Self::Beam(a) => matches!(a.options.partition, PartitionPolicy::Consistency { .. }),
        }
    }

    pub(crate) fn is_idle_at(&self, now_mono_ms: u64) -> bool {
        match self {
            Self::Sync { driver } => {
                let (opts, _) = driver.started_with();
                driver.is_idle() && super::is_idle(opts, driver.last_active_mono_ms(), now_mono_ms)
            }
            #[cfg(feature = "tokio")]
            Self::Async(h) => {
                h.in_flight_turns
                    .load(core::sync::atomic::Ordering::Acquire)
                    == 0
                    && super::is_idle(
                        *h.options,
                        h.last_active_mono_ms
                            .load(core::sync::atomic::Ordering::Acquire),
                        now_mono_ms,
                    )
            }
            #[cfg(feature = "beam-core")]
            Self::Beam(a) => a.is_idle_at(now_mono_ms),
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

/// Work released by a finished slot transition. Drop it after all outer locks.
#[must_use]
#[derive(Default)]
pub(crate) struct SlotWaiters {
    waiters: Vec<SlotWaiter>,
    settled: Option<PassivationWaiters>,
    ready: Option<Box<ReadyPassivations>>,
}

struct ReadyPassivations {
    epoch: GrainEpoch,
    handle: ResidentHandle,
    requests: Vec<(u64, OnResident)>,
}

impl SlotWaiters {
    fn new(waiters: Vec<SlotWaiter>) -> Self {
        Self {
            waiters,
            settled: None,
            ready: None,
        }
    }
}

impl Drop for SlotWaiters {
    fn drop(&mut self) {
        drop(self.settled.take());
        if let Some(ready) = self.ready.take() {
            for (id, request) in ready.requests {
                request(ready.epoch, &ready.handle, id);
            }
        }
        for waiter in self.waiters.drain(..) {
            waiter.wake();
        }
    }
}

/// Settlement value delivered to passivation waiters.
pub(crate) type PassivationResult = Result<PassivationOutcome, GrainError>;

/// Waiter for a specific grain's passivation, settled with the actual outcome.
pub(crate) enum PassivationWaiter {
    #[cfg(feature = "tokio")]
    Async(tokio::sync::oneshot::Sender<PassivationResult>),
    Sync(Arc<(Mutex<Option<PassivationResult>>, Condvar)>),
    #[cfg(feature = "beam-core")]
    Callback(Box<dyn FnOnce(PassivationResult) + Send>),
}

impl PassivationWaiter {
    pub(crate) fn settle(self, outcome: PassivationResult) {
        match self {
            #[cfg(feature = "tokio")]
            Self::Async(tx) => {
                let _ = tx.send(outcome);
            }
            Self::Sync(pair) => {
                let (lock, cvar) = &*pair;
                let mut slot = lock.lock().unwrap_or_else(PoisonError::into_inner);
                *slot = Some(outcome);
                cvar.notify_all();
            }
            #[cfg(feature = "beam-core")]
            Self::Callback(f) => f(outcome),
        }
    }
}

/// Passivation waiters settled when this drops: hold it past every lock.
#[must_use]
pub(crate) struct PassivationWaiters(Vec<PassivationWaiterEntry>, PassivationResult);

impl Drop for PassivationWaiters {
    fn drop(&mut self) {
        let settled_epoch = match &self.1 {
            Ok(PassivationOutcome::Passivated { epoch })
            | Ok(PassivationOutcome::Evicted { epoch }) => Some(*epoch),
            _ => None,
        };
        for entry in self.0.drain(..) {
            debug_assert!(
                entry.epoch.0 == 0 || settled_epoch.is_none_or(|se| se == entry.epoch),
                "waiter observed epoch {} but slot settled at {:?}",
                entry.epoch.0,
                settled_epoch,
            );
            entry.waiter.settle(self.1.clone());
        }
    }
}

const MAX_PASSIVATION_WAITERS_PER_SLOT: usize = 1024;

/// Entry in the per-slot passivation waiter list, tagged with the epoch it observed and a
/// unique ID for cancellation.
pub(crate) type OnResident = Box<dyn FnOnce(GrainEpoch, &ResidentHandle, u64) + Send>;

struct PassivationWaiterEntry {
    pub(crate) epoch: GrainEpoch,
    pub(crate) waiter_id: u64,
    waiter: PassivationWaiter,
    on_resident: Option<OnResident>,
}

/// What a slot held before a resident replaced it. Drop it with no lock held: that wakes
/// whoever waits for the slot, and a replaced handle or buffered mail may own callbacks.
#[cfg(all(feature = "cluster", feature = "tokio"))]
#[must_use]
pub(crate) struct ReplacedSlot(GrainSlotState);

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl Drop for ReplacedSlot {
    fn drop(&mut self) {
        drop(SlotWaiters::new(self.0.take_waiters()));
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

/// Mail that reached a node a grain is moving from or to, in arrival order.
#[cfg(all(feature = "cluster", feature = "tokio"))]
pub(crate) struct MoveQueue {
    held: VecDeque<GrainEnvelope>,
    /// What the grain that moved here left when it stopped: older than `held`.
    returned: Vec<GrainEnvelope>,
    /// Most requests it holds, as a running grain's mailbox would.
    capacity: usize,
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl MoveQueue {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            held: VecDeque::new(),
            returned: Vec::new(),
            capacity: capacity.max(1),
        }
    }

    fn into_mail(mut self) -> Vec<GrainEnvelope> {
        self.returned.extend(self.held);
        self.returned
    }
}

/// What [`MoveInClaim::publish_or_take`] did.
#[cfg(all(feature = "cluster", feature = "tokio"))]
pub(crate) enum MoveIn {
    /// The grain is the slot's resident.
    Opened(SlotWaiters),
    /// Mail held here, taken for the grain. More may arrive.
    Held(Vec<GrainEnvelope>),
    /// The grain stopped, or the slot was taken away. Mail held here stays.
    Stopped,
}

/// Explicit per-key slot lifecycle state machine.
pub(crate) enum GrainSlotState {
    Cold,
    Activating {
        claim_id: u64,
        /// The grain stays on this node, whatever the ring says: its callers wait here.
        #[cfg_attr(not(all(feature = "cluster", feature = "tokio")), allow(dead_code))]
        stays: bool,
        waiters: Vec<SlotWaiter>,
        /// Casts accepted for the activation, ahead of every call that waits for it. Only a
        /// claim made by a cast keeps them.
        casts: Option<CastQueue>,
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
        epoch: GrainEpoch,
        destination: Option<erly_symbols::NodeName>,
        queue: MoveQueue,
    },
    /// A grain is moving here. It takes the mail its old node forwards, and opens to the
    /// mail held here once that node says there is no more.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    MigratingIn {
        claim_id: u64,
        /// The lowest epoch the grain runs at here.
        epoch: GrainEpoch,
        waiters: Vec<SlotWaiter>,
        queue: MoveQueue,
    },
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    Moved,
    Purging {
        epoch: GrainEpoch,
        holders: usize,
        waiters: Vec<SlotWaiter>,
    },
}

/// Casts that reached an activating grain, in arrival order.
pub(crate) struct CastQueue {
    queue: VecDeque<GrainEnvelope>,
    /// Most casts it holds, as the running grain's mailbox would.
    #[cfg(all(feature = "beam-core", feature = "tokio"))]
    capacity: usize,
    /// Casts already drained into the actor during publication, still charged against `capacity`.
    #[cfg(all(feature = "beam-core", feature = "tokio"))]
    drained: usize,
}

impl GrainSlotState {
    fn activating(claim_id: u64, stays: bool, waiters: Vec<SlotWaiter>) -> Self {
        Self::Activating {
            claim_id,
            stays,
            waiters,
            casts: None,
        }
    }

    fn take_waiters(&mut self) -> Vec<SlotWaiter> {
        match self {
            Self::Activating { waiters, .. } | Self::Purging { waiters, .. } => {
                core::mem::take(waiters)
            }
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            Self::MigratingIn { waiters, .. } => core::mem::take(waiters),
            _ => Vec::new(),
        }
    }

    /// The casts that reached an activating slot, which it no longer holds.
    fn take_casts(&mut self) -> Vec<GrainEnvelope> {
        match self {
            Self::Activating {
                casts: Some(casts), ..
            } => {
                let batch: Vec<GrainEnvelope> = casts.queue.drain(..).collect();
                #[cfg(all(feature = "beam-core", feature = "tokio"))]
                {
                    casts.drained += batch.len();
                }
                batch
            }
            _ => Vec::new(),
        }
    }

    #[cfg(all(feature = "cluster", feature = "tokio"))]
    const fn is_move_in(&self, claim: u64) -> bool {
        matches!(self, Self::MigratingIn { claim_id, .. } if *claim_id == claim)
    }
}

struct GrainSlotEntry {
    state: GrainSlotState,
    branch: Option<SlotBranchState>,
    passivation_waiters: Vec<PassivationWaiterEntry>,
}

impl GrainSlotEntry {
    fn new(state: GrainSlotState) -> Self {
        Self {
            state,
            branch: None,
            passivation_waiters: Vec::new(),
        }
    }

    fn cold() -> Self {
        Self::new(GrainSlotState::Cold)
    }

    fn is_empty(&self) -> bool {
        matches!(self.state, GrainSlotState::Cold)
            && self.branch.is_none()
            && self.passivation_waiters.is_empty()
    }

    fn passivation_transition(&mut self, next: &GrainSlotState) -> SlotWaiters {
        let mut released = SlotWaiters::default();
        match next {
            GrainSlotState::Cold => {
                released.settled =
                    Some(self.take_passivation_waiters(Ok(PassivationOutcome::AlreadyCold)));
            }
            GrainSlotState::Resident { epoch, handle, .. } => {
                let ready: Vec<_> = self
                    .passivation_waiters
                    .iter_mut()
                    .filter_map(|entry| {
                        entry.epoch = *epoch;
                        Some((entry.waiter_id, entry.on_resident.take()?))
                    })
                    .collect();
                if !ready.is_empty() {
                    released.ready = Some(Box::new(ReadyPassivations {
                        epoch: *epoch,
                        handle: handle.clone(),
                        requests: ready,
                    }));
                }
            }
            _ => {}
        }
        released
    }

    fn take_passivation_waiters(&mut self, outcome: PassivationResult) -> PassivationWaiters {
        PassivationWaiters(core::mem::take(&mut self.passivation_waiters), outcome)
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

/// Outcome of [`GrainSlotTable::observe_or_attach_passivation_waiter`].
pub(crate) enum ObserveOrAttach {
    /// No resident; grain is already cold. The waiter is returned unused.
    AlreadyCold(PassivationWaiter),
    /// Waiter attached to the slot. `handle` is `Some` for a live `Resident` the caller
    /// should dispatch passivation to, or `None` for an `Activating`, `Purging`, or
    /// `MigratingOut` grain (the waiter is settled when the lifecycle completes).
    Attached {
        waiter_id: u64,
        epoch: GrainEpoch,
        handle: Option<ResidentHandle>,
    },
    /// Too many passivation waiters on this slot. The waiter is returned unused.
    QueueFull(PassivationWaiter),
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
}

impl SlotActivationClaim {
    /// Have this node's callers wait for the activation, which takes older mail first, rather
    /// than look for the grain elsewhere.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn keep_callers(&self) {
        let mut shard = self
            .table
            .shard_for(&self.key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(GrainSlotState::Activating {
            claim_id, stays, ..
        }) = shard.entries.get_mut(&self.key).map(|e| &mut e.state)
            && *claim_id == self.claim_id
        {
            *stays = true;
        }
    }

    /// Publish `handle` at `epoch` as the slot's `Resident` and return the waiters to wake
    /// once the caller holds no lock. Casts that reached the activating slot go to `queue`
    /// first, in arrival order, and the slot opens only once none is left, so no caller
    /// that waited gets ahead of a cast accepted before it. A stopped `handle`, or a claim a
    /// moved-in grain or the host's shutdown replaced, publishes nothing and returns `false`.
    pub(crate) fn publish(
        mut self,
        epoch: GrainEpoch,
        handle: ResidentHandle,
        mut queue: impl FnMut(Vec<GrainEnvelope>),
    ) -> (bool, SlotWaiters) {
        self.published = true;
        let mut resident = handle.is_live().then(|| GrainSlotState::Resident {
            epoch,
            handle,
            _active: self.table.count_active(&self.key.grain_type),
        });
        loop {
            match self
                .table
                .finish_activation_claim(&self.key, self.claim_id, resident.take())
            {
                Finished::Done(published, waiters) => return (published, waiters),
                Finished::Casts(casts, held) => {
                    queue(casts);
                    resident = Some(held);
                }
            }
        }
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

/// Claim on a slot a grain is moving into. [`Self::publish_or_take`] opens it; dropped
/// before that, it frees the slot and refuses the mail held there.
#[cfg(all(feature = "cluster", feature = "tokio"))]
pub(crate) struct MoveInClaim {
    table: Arc<GrainSlotTable>,
    key: GrainKey,
    claim_id: u64,
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl MoveInClaim {
    /// Make `handle` the resident once no mail is held here: until then, queue the mail
    /// returned on the grain and call this again. A handle that `stopped` is not published.
    pub(crate) fn publish_or_take(
        &self,
        epoch: GrainEpoch,
        handle: &ResidentHandle,
        stopped: bool,
    ) -> MoveIn {
        loop {
            if stopped || !handle.is_live() || !self.is_held() {
                return MoveIn::Stopped;
            }
            let held = self.table.take_held_mail(&self.key);
            if !held.is_empty() {
                return MoveIn::Held(held);
            }
            let resident = GrainSlotState::Resident {
                epoch,
                handle: handle.clone(),
                _active: self.table.count_active(&self.key.grain_type),
            };
            if let Some((mut replaced, mut released)) = self.replace(resident, true) {
                released.waiters = replaced.take_waiters();
                return MoveIn::Opened(released);
            }
        }
    }

    /// Free the slot, and return the mail held there and whoever waits for it.
    pub(crate) fn abandon(&self) -> (Vec<GrainEnvelope>, SlotWaiters) {
        match self.replace(GrainSlotState::Cold, false) {
            Some((GrainSlotState::MigratingIn { waiters, queue, .. }, mut released)) => {
                released.waiters = waiters;
                (queue.into_mail(), released)
            }
            _ => (Vec::new(), SlotWaiters::default()),
        }
    }

    /// Claim the slot for the successor of a moved grain that stopped. Also returns the mail
    /// the grain left and, behind it, the mail held here.
    pub(crate) fn succeed(
        &self,
    ) -> Option<(SlotActivationClaim, Vec<GrainEnvelope>, Vec<GrainEnvelope>)> {
        let mut shard = self
            .table
            .shard_for(&self.key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let state = &mut shard.entries.get_mut(&self.key)?.state;
        if !state.is_move_in(self.claim_id) {
            return None;
        }
        let activating = GrainSlotState::activating(self.claim_id, true, state.take_waiters());
        let GrainSlotState::MigratingIn { queue, .. } = core::mem::replace(state, activating)
        else {
            unreachable!("the state was MigratingIn");
        };
        drop(shard);
        let claim = SlotActivationClaim {
            table: Arc::clone(&self.table),
            key: self.key.clone(),
            claim_id: self.claim_id,
            published: false,
        };
        Some((claim, queue.returned, queue.held.into()))
    }

    fn is_held(&self) -> bool {
        self.table
            .shard_for(&self.key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .get(&self.key)
            .is_some_and(|entry| entry.state.is_move_in(self.claim_id))
    }

    /// Put `next` in the slot if this claim still holds it and, with `if_empty`, no mail is
    /// held there.
    fn replace(
        &self,
        next: GrainSlotState,
        if_empty: bool,
    ) -> Option<(GrainSlotState, SlotWaiters)> {
        let mut shard = self
            .table
            .shard_for(&self.key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let held = shard.entries.get_mut(&self.key).filter(|entry| {
            matches!(
                &entry.state,
                GrainSlotState::MigratingIn { claim_id, queue, .. }
                    if *claim_id == self.claim_id
                        && !(if_empty && !(queue.held.is_empty() && queue.returned.is_empty()))
            )
        });
        let Some(entry) = held else {
            // Unlocked before `next` drops: its handle may own callbacks.
            drop(shard);
            return None;
        };
        let released = entry.passivation_transition(&next);
        let replaced = core::mem::replace(&mut entry.state, next);
        if entry.is_empty() {
            shard.entries.remove(&self.key);
        }
        Some((replaced, released))
    }
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
impl Drop for MoveInClaim {
    fn drop(&mut self) {
        let (mail, waiters) = self.abandon();
        drop(waiters);
        drop(mail);
    }
}

/// Exclusive hold on a cold key while its stored records are rewritten. A wake or purge of
/// the key waits until the guard drops.
pub(crate) struct RewriteSlotGuard {
    _claim: SlotActivationClaim,
}

/// What [`GrainSlotTable::finish_activation_claim`] did.
enum Finished {
    /// The claim is over: whether a resident was published, and who waited for it.
    Done(bool, SlotWaiters),
    /// Casts reached the slot meanwhile and must go to the activation first: the resident
    /// stays unpublished, and the slot stays claimed.
    Casts(Vec<GrainEnvelope>, GrainSlotState),
}

/// What [`GrainSlotTable::cast_or_claim`] did.
#[cfg(all(feature = "beam-core", feature = "tokio"))]
pub(crate) enum CastProbe {
    /// The cast is the first of the activation the caller now owns the claim for.
    Claimed(SlotActivationClaim),
    /// The cast is behind the casts of the activation that is starting.
    Queued,
    /// The activation that is starting holds as many casts as its grain's mailbox would.
    Full,
    /// The slot is neither idle nor starting for casts: the cast goes the way any caller
    /// takes, and this is its payload.
    Elsewhere(Vec<u8>),
}

/// 64-way cache-padded sharded table unifying grain residence, reservations, stubs,
/// migration state, branch records, and atomic per-type active counts.
pub(crate) struct GrainSlotTable {
    shards: Box<[CachePadded<Mutex<SlotShard>>]>,
    next_claim_id: AtomicU64,
    next_waiter_id: AtomicU64,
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
            next_waiter_id: AtomicU64::new(1),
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
    /// claims the slot directly. Passivation waiters of a retired resident are returned to the
    /// caller so they settle after the shard lock drops.
    ///
    /// If the slot is busy (`Activating`, `Purging`, `MigratingIn`), invokes `make_waiter()`
    /// under the shard lock, enqueues it, and returns [`SlotProbe::Waiting`].
    pub(crate) fn probe_or_claim<F, W>(
        self: &Arc<Self>,
        key: &GrainKey,
        should_retire: F,
        make_waiter: W,
    ) -> (SlotProbe, Option<ResidentHandle>, PassivationWaiters)
    where
        F: FnOnce(&ResidentHandle) -> bool,
        W: FnOnce() -> SlotWaiter,
    {
        let empty_pw = || PassivationWaiters(Vec::new(), Ok(PassivationOutcome::AlreadyCold));
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard
            .entries
            .entry(key.clone())
            .or_insert_with(GrainSlotEntry::cold);
        let mut retired = None;
        let mut settled_pw = None;
        match &mut entry.state {
            GrainSlotState::Resident { handle, .. } => {
                if handle.is_live() && !should_retire(handle) {
                    return (SlotProbe::Resident(handle.clone()), None, empty_pw());
                }
                let epoch = match &entry.state {
                    GrainSlotState::Resident { epoch, .. } => *epoch,
                    _ => GrainEpoch(0),
                };
                settled_pw =
                    Some(entry.take_passivation_waiters(Ok(PassivationOutcome::Evicted { epoch })));
                let old = core::mem::replace(&mut entry.state, GrainSlotState::Cold);
                if let GrainSlotState::Resident { handle, .. } = old {
                    retired = Some(handle);
                }
            }
            GrainSlotState::Activating { waiters, .. }
            | GrainSlotState::Purging { waiters, .. } => {
                waiters.push(make_waiter());
                return (SlotProbe::Waiting, None, empty_pw());
            }
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainSlotState::MigratingIn { waiters, .. } => {
                waiters.push(make_waiter());
                return (SlotProbe::Waiting, None, empty_pw());
            }
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainSlotState::MigratingOut { .. } => {
                return (SlotProbe::MigratingOut, None, empty_pw());
            }
            GrainSlotState::Cold => {}
            #[cfg(feature = "beam-core")]
            GrainSlotState::Passivating { .. } => {}
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainSlotState::Moved => {}
        }

        let claim_id = self.next_claim_id.fetch_add(1, Ordering::Relaxed);
        entry.state = GrainSlotState::activating(claim_id, false, Vec::new());
        let claim = SlotActivationClaim {
            table: Arc::clone(self),
            key: key.clone(),
            claim_id,
            published: false,
        };
        drop(shard);
        (
            SlotProbe::Claimed(claim),
            retired,
            settled_pw.unwrap_or_else(empty_pw),
        )
    }

    /// Send a cast to the activation of `key` that is starting, or claim the slot for one that
    /// starts with the cast ahead of all other mail. A claim made here keeps up to `capacity`
    /// casts for the activation, which [`SlotActivationClaim::publish`] queues before any
    /// caller that waits for it. A slot in any other state returns the payload.
    #[cfg(all(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn cast_or_claim(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
        capacity: usize,
    ) -> CastProbe {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let capacity = capacity.max(1);
        match shard.entries.get_mut(key).map(|entry| &mut entry.state) {
            Some(GrainSlotState::Activating {
                casts: Some(casts), ..
            }) => {
                if casts.queue.len() + casts.drained >= casts.capacity {
                    return CastProbe::Full;
                }
                casts
                    .queue
                    .push_back(GrainEnvelope::Cast { chain_id, payload });
                return CastProbe::Queued;
            }
            None | Some(GrainSlotState::Cold | GrainSlotState::Passivating { .. }) => {}
            Some(_) => return CastProbe::Elsewhere(payload),
        }
        let claim_id = self.next_claim_id.fetch_add(1, Ordering::Relaxed);
        shard
            .entries
            .entry(key.clone())
            .or_insert_with(GrainSlotEntry::cold)
            .state = GrainSlotState::Activating {
            claim_id,
            stays: false,
            waiters: Vec::new(),
            casts: Some(CastQueue {
                queue: VecDeque::from([GrainEnvelope::Cast { chain_id, payload }]),
                capacity,
                drained: 0,
            }),
        };
        drop(shard);
        CastProbe::Claimed(SlotActivationClaim {
            table: Arc::clone(self),
            key: key.clone(),
            claim_id,
            published: false,
        })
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
        let activating = GrainSlotState::activating(claim_id, false, Vec::new());
        // Dropped after the shard unlocks: a stopped activation's handle may own callbacks.
        let mut stopped = None;
        let mut settled = None;
        match shard.entries.get_mut(key) {
            None => {
                shard
                    .entries
                    .insert(key.clone(), GrainSlotEntry::new(activating));
            }
            Some(entry) => {
                match &entry.state {
                    GrainSlotState::Cold => {}
                    #[cfg(feature = "beam-core")]
                    GrainSlotState::Passivating { .. } => {}
                    GrainSlotState::Resident { epoch, handle, .. } if !handle.is_live() => {
                        let outcome = PassivationOutcome::Evicted { epoch: *epoch };
                        settled = Some(entry.take_passivation_waiters(Ok(outcome)));
                    }
                    _ => return None,
                }
                stopped = Some(core::mem::replace(&mut entry.state, activating));
            }
        }
        drop(shard);
        drop(stopped);
        drop(settled);
        Some(RewriteSlotGuard {
            _claim: SlotActivationClaim {
                table: Arc::clone(self),
                key: key.clone(),
                claim_id,
                published: false,
            },
        })
    }

    /// End the activation that `claim_id` holds: `resident` replaces it, or the slot goes
    /// cold. A `resident` waits while casts that reached the slot are unqueued.
    fn finish_activation_claim(
        &self,
        key: &GrainKey,
        claim_id: u64,
        resident: Option<GrainSlotState>,
    ) -> Finished {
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
            return Finished::Done(false, SlotWaiters::default());
        };
        let resident = match resident {
            Some(resident) => {
                let casts = entry.state.take_casts();
                if !casts.is_empty() {
                    drop(shard);
                    return Finished::Casts(casts, resident);
                }
                Some(resident)
            }
            None => None,
        };
        let was_published = resident.is_some();
        let next = resident.unwrap_or(GrainSlotState::Cold);
        let mut released = entry.passivation_transition(&next);
        let prev = core::mem::replace(&mut entry.state, next);
        if entry.is_empty() {
            shard.entries.remove(key);
        }
        drop(shard);
        // A grain that did not start loses the casts it was to start with, as it loses any
        // mail it was to start with.
        if let GrainSlotState::Activating { waiters, .. } = prev {
            released.waiters = waiters;
        }
        Finished::Done(was_published, released)
    }

    /// Claim `key` for the successor of its resident if `predicate(epoch, &handle)` returns
    /// `true`. No other activation starts in between, so the successor gets the mail its
    /// predecessor leaves before any other.
    #[cfg(any(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn succeed_resident(
        self: &Arc<Self>,
        key: &GrainKey,
        predicate: impl FnOnce(GrainEpoch, &ResidentHandle) -> bool,
        settlement: impl FnOnce(GrainEpoch) -> PassivationResult,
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
        let epoch = match &entry.state {
            GrainSlotState::Resident { epoch, .. } => *epoch,
            _ => GrainEpoch(0),
        };
        let pw = entry.take_passivation_waiters(settlement(epoch));
        let activating = GrainSlotState::activating(claim_id, false, Vec::new());
        let stopped = core::mem::replace(&mut entry.state, activating);
        // Unlocked before `stopped` drops: its handle may own callbacks.
        drop(shard);
        drop(pw);
        drop(stopped);
        Some(SlotActivationClaim {
            table: Arc::clone(self),
            key: key.clone(),
            claim_id,
            published: false,
        })
    }

    /// [`Self::succeed_resident`] for an activation at `epoch` that stopped and left `mail`.
    /// While a move of `key` here holds the slot, `mail` goes there instead: ahead of the
    /// mail held there if the stopped activation is the one that moved.
    #[cfg(any(feature = "beam-core", feature = "tokio"))]
    pub(crate) fn succeed_or_return(
        self: &Arc<Self>,
        key: &GrainKey,
        epoch: GrainEpoch,
        mail: &mut Vec<GrainEnvelope>,
        predicate: impl Fn(&ResidentHandle) -> bool,
    ) -> Option<SlotActivationClaim> {
        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            let mut shard = self
                .shard_for(key)
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(GrainSlotState::MigratingIn {
                epoch: moved,
                queue,
                ..
            }) = shard.entries.get_mut(key).map(|entry| &mut entry.state)
            {
                if epoch >= *moved {
                    queue.returned.append(mail);
                } else {
                    queue.held.extend(mail.drain(..));
                }
                return None;
            }
        }
        #[cfg(not(all(feature = "cluster", feature = "tokio")))]
        let _ = (epoch, mail);
        // A grain that moved here stopped as its slot opened, if it is the resident now.
        self.succeed_resident(
            key,
            |_, handle| predicate(handle),
            |epoch| Ok(PassivationOutcome::Passivated { epoch }),
        )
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
    #[cfg(any(
        feature = "beam-core",
        feature = "cluster",
        all(test, feature = "tokio")
    ))]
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
    ///
    /// Passivation waiters are preserved on the slot entry and settled with
    /// [`PassivationOutcome::Evicted`] only when the last purge holder calls [`Self::end_purge`].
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
            .or_insert_with(GrainSlotEntry::cold);
        match &mut entry.state {
            GrainSlotState::Activating { waiters, .. } => {
                waiters.push(make_waiter());
                PurgeProbe::Waiting
            }
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainSlotState::MigratingIn { waiters, .. } => {
                waiters.push(make_waiter());
                PurgeProbe::Waiting
            }
            GrainSlotState::Purging { holders, .. } => {
                *holders += 1;
                PurgeProbe::Acquired(None)
            }
            _ => {
                let epoch = match &entry.state {
                    GrainSlotState::Resident { epoch, .. } => *epoch,
                    #[cfg(all(feature = "cluster", feature = "tokio"))]
                    GrainSlotState::MigratingOut { epoch, .. } => *epoch,
                    _ => GrainEpoch(0),
                };
                let prev = core::mem::replace(
                    &mut entry.state,
                    GrainSlotState::Purging {
                        epoch,
                        holders: 1,
                        waiters: Vec::new(),
                    },
                );
                // Unlocked before `prev` drops: mail held for a move may own callbacks.
                drop(shard);
                let removed = match prev {
                    GrainSlotState::Resident { epoch, handle, .. } => Some((epoch, handle)),
                    _ => None,
                };
                PurgeProbe::Acquired(removed)
            }
        }
    }

    /// Release one purge holder on `key`. When the last holder finishes, transitions `Purging`
    /// back to `Cold`, settles passivation waiters with [`PassivationOutcome::Evicted`], and
    /// wakes all slot waiters.
    pub(crate) fn end_purge(&self, key: &GrainKey) {
        let (slot_waiters, pw) = {
            let mut shard = self
                .shard_for(key)
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = shard.entries.get_mut(key) else {
                return;
            };
            let (finished, epoch) = match &mut entry.state {
                GrainSlotState::Purging { epoch, holders, .. } => {
                    *holders = holders.saturating_sub(1);
                    (*holders == 0, *epoch)
                }
                _ => (false, GrainEpoch(0)),
            };
            if !finished {
                return;
            }
            let pw = entry.take_passivation_waiters(Ok(PassivationOutcome::Evicted { epoch }));
            let prev = core::mem::replace(&mut entry.state, GrainSlotState::Cold);
            if entry.is_empty() {
                shard.entries.remove(key);
            }
            let slot_w = match prev {
                GrainSlotState::Purging { waiters, .. } => waiters,
                _ => Vec::new(),
            };
            (slot_w, pw)
        };
        drop(pw);
        for w in slot_waiters {
            w.wake();
        }
    }

    /// Make `handle` the resident of `key` whatever its slot holds, as for a grain that
    /// resumes after a failed move. Passivation waiters are preserved (not settled) when
    /// `install_resident` reinstalls the same activation after a migration rollback.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn install_resident(
        &self,
        key: &GrainKey,
        epoch: GrainEpoch,
        handle: ResidentHandle,
    ) -> ReplacedSlot {
        let resident = GrainSlotState::Resident {
            epoch,
            handle,
            _active: self.count_active(&key.grain_type),
        };
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard
            .entries
            .entry(key.clone())
            .or_insert_with(GrainSlotEntry::cold);
        let prev_epoch = match &entry.state {
            GrainSlotState::Resident { epoch, .. } | GrainSlotState::MigratingOut { epoch, .. } => {
                *epoch
            }
            _ => GrainEpoch(0),
        };
        let released = if prev_epoch == epoch {
            entry.passivation_transition(&resident)
        } else {
            SlotWaiters {
                settled: Some(
                    entry.take_passivation_waiters(Ok(PassivationOutcome::Migrated {
                        epoch: prev_epoch,
                        destination: None,
                    })),
                ),
                waiters: Vec::new(),
                ready: None,
            }
        };
        let replaced = ReplacedSlot(core::mem::replace(&mut entry.state, resident));
        drop(shard);
        drop(released);
        replaced
    }

    /// Remove the resident for `key` if `predicate(epoch, &handle)` returns `true`, settling
    /// passivation waiters with `settlement(epoch)`.
    pub(crate) fn remove_resident_if<F>(
        &self,
        key: &GrainKey,
        predicate: F,
        settlement: impl FnOnce(GrainEpoch) -> PassivationResult,
    ) -> Option<(ResidentHandle, PassivationWaiters)>
    where
        F: FnOnce(GrainEpoch, &ResidentHandle) -> bool,
    {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard.entries.get_mut(key)?;
        let (should_remove, epoch) = match &entry.state {
            GrainSlotState::Resident { epoch, handle, .. } if predicate(*epoch, handle) => {
                (true, *epoch)
            }
            _ => (false, GrainEpoch(0)),
        };
        if !should_remove {
            return None;
        }
        let waiters = entry.take_passivation_waiters(settlement(epoch));
        let prev = core::mem::replace(&mut entry.state, GrainSlotState::Cold);
        if entry.is_empty() {
            shard.entries.remove(key);
        }
        match prev {
            GrainSlotState::Resident { handle, .. } => Some((handle, waiters)),
            _ => None,
        }
    }

    /// Attach to the observed activation, or to an exact captured epoch for a batch.
    /// A force request during activation or migration runs when the resident is published.
    pub(crate) fn observe_or_attach_passivation_waiter(
        &self,
        key: &GrainKey,
        waiter: PassivationWaiter,
        expected_epoch: Option<GrainEpoch>,
        on_resident: Option<OnResident>,
    ) -> ObserveOrAttach {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = shard.entries.get_mut(key) else {
            return ObserveOrAttach::AlreadyCold(waiter);
        };
        let (epoch, handle, deferred) = match &entry.state {
            GrainSlotState::Resident { epoch, handle, .. } => (*epoch, Some(handle), false),
            GrainSlotState::Purging { epoch, .. } => (*epoch, None, false),
            GrainSlotState::Activating { .. } => (GrainEpoch(0), None, true),
            #[cfg(all(feature = "cluster", feature = "tokio"))]
            GrainSlotState::MigratingIn { epoch, .. }
            | GrainSlotState::MigratingOut { epoch, .. } => (*epoch, None, true),
            _ => return ObserveOrAttach::AlreadyCold(waiter),
        };
        if expected_epoch.is_some_and(|expected| expected != epoch) {
            return ObserveOrAttach::AlreadyCold(waiter);
        }
        if entry.passivation_waiters.len() >= MAX_PASSIVATION_WAITERS_PER_SLOT {
            return ObserveOrAttach::QueueFull(waiter);
        }
        let waiter_id = self.next_waiter_id.fetch_add(1, Ordering::Relaxed);
        entry.passivation_waiters.push(PassivationWaiterEntry {
            epoch,
            waiter_id,
            waiter,
            on_resident: on_resident.filter(|_| deferred),
        });
        ObserveOrAttach::Attached {
            waiter_id,
            epoch,
            handle: handle.cloned(),
        }
    }

    /// Remove a previously registered passivation waiter by its ID, returning it unsettled.
    /// Returns `None` if the waiter was already settled or the slot is gone.
    pub(crate) fn unregister_passivation_waiter(
        &self,
        key: &GrainKey,
        waiter_id: u64,
    ) -> Option<PassivationWaiter> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard.entries.get_mut(key)?;
        let pos = entry
            .passivation_waiters
            .iter()
            .position(|e| e.waiter_id == waiter_id)?;
        let removed = entry.passivation_waiters.swap_remove(pos);
        if entry.is_empty() {
            shard.entries.remove(key);
        }
        drop(shard);
        Some(removed.waiter)
    }

    /// Number of passivation waiters registered for `key`.
    #[cfg(test)]
    pub(crate) fn passivation_waiter_count(&self, key: &GrainKey) -> usize {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        shard
            .entries
            .get(key)
            .map_or(0, |e| e.passivation_waiters.len())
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
            .or_insert_with(GrainSlotEntry::cold);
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
                shard.entries.retain(|_, entry| {
                    match &entry.state {
                        #[cfg(feature = "beam-core")]
                        GrainSlotState::Passivating { expires_at_ms } => {
                            if *expires_at_ms <= now_epoch_ms {
                                entry.state = GrainSlotState::Cold;
                                return !entry.is_empty();
                            }
                            count += 1;
                        }
                        #[cfg(all(feature = "cluster", feature = "tokio"))]
                        GrainSlotState::MigratingOut { .. } => count += 1,
                        _ => {}
                    }
                    true
                });
            }
            count
        }
    }

    /// Hold the slot of `key` for a grain moving here to run at `epoch` or above, replacing
    /// an older resident or a starting activation, whose waiters wait for the moved grain
    /// instead. Returns `None` if a newer activation runs here, the key is being purged, or
    /// another move of it is in progress. Drop the replaced slot with no lock held.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn claim_for_move_in(
        self: &Arc<Self>,
        key: &GrainKey,
        epoch: GrainEpoch,
        queue: MoveQueue,
    ) -> Option<(MoveInClaim, ReplacedSlot)> {
        let claim_id = self.next_claim_id.fetch_add(1, Ordering::Relaxed);
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard
            .entries
            .entry(key.clone())
            .or_insert_with(GrainSlotEntry::cold);
        match &entry.state {
            GrainSlotState::Resident {
                epoch: running,
                handle,
                ..
            } if *running >= epoch && handle.is_live() => return None,
            GrainSlotState::Purging { .. }
            | GrainSlotState::MigratingOut { .. }
            | GrainSlotState::MigratingIn { .. } => return None,
            _ => {}
        }
        let pw = entry.take_passivation_waiters(Ok(PassivationOutcome::Migrated {
            epoch: match &entry.state {
                GrainSlotState::Resident { epoch: e, .. } => *e,
                _ => GrainEpoch(0),
            },
            destination: None,
        }));
        let waiters = entry.state.take_waiters();
        let replaced = core::mem::replace(
            &mut entry.state,
            GrainSlotState::MigratingIn {
                claim_id,
                epoch,
                waiters,
                queue,
            },
        );
        drop(shard);
        drop(pw);
        let claim = MoveInClaim {
            table: Arc::clone(self),
            key: key.clone(),
            claim_id,
        };
        Some((claim, ReplacedSlot(replaced)))
    }

    /// Hold the mail that reaches `key` from now on in `queue`, for its grain's new node,
    /// unless its resident is no longer the `moving` one. Drop the replaced slot with no
    /// lock held. Passivation waiters are preserved and settled with
    /// [`PassivationOutcome::Migrated`] only when the migration commits via
    /// [`Self::finish_moving_out`].
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn start_moving_out(
        &self,
        key: &GrainKey,
        queue: MoveQueue,
        destination: Option<erly_symbols::NodeName>,
        moving: impl FnOnce(&ResidentHandle) -> bool,
    ) -> Option<ReplacedSlot> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = shard.entries.get_mut(key)?;
        match &entry.state {
            GrainSlotState::Resident { handle, .. } if moving(handle) => {}
            _ => return None,
        }
        let epoch = match &entry.state {
            GrainSlotState::Resident { epoch, .. } => *epoch,
            _ => GrainEpoch(0),
        };
        let replaced = ReplacedSlot(core::mem::replace(
            &mut entry.state,
            GrainSlotState::MigratingOut {
                epoch,
                destination,
                queue,
            },
        ));
        drop(shard);
        Some(replaced)
    }

    /// Hold `env` behind a move of `key` in progress here. A queue that is full answers `env` with [`GrainError::ActivationQueueFull`] and
    /// returns it; without a move, `env` comes back.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn queue_behind_move(
        &self,
        key: &GrainKey,
        env: GrainEnvelope,
    ) -> Result<Result<(), GrainError>, GrainEnvelope> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let queue = match shard.entries.get_mut(key).map(|entry| &mut entry.state) {
            Some(
                GrainSlotState::MigratingOut { queue, .. }
                | GrainSlotState::MigratingIn { queue, .. },
            ) => queue,
            _ => return Err(env),
        };
        if env.is_request() && queue.held.len() >= queue.capacity {
            drop(shard);
            let full = GrainError::ActivationQueueFull;
            abort_envelope(env, &full);
            return Ok(Err(full));
        }
        queue.held.push_back(env);
        Ok(Ok(()))
    }

    /// Take the mail held behind a move of `key`. More may arrive.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn take_held_mail(&self, key: &GrainKey) -> Vec<GrainEnvelope> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match shard.entries.get_mut(key).map(|entry| &mut entry.state) {
            Some(
                GrainSlotState::MigratingOut { queue, .. }
                | GrainSlotState::MigratingIn { queue, .. },
            ) => queue.held.drain(..).collect(),
            _ => Vec::new(),
        }
    }

    /// End the move of `key` to another node and return the last mail held for it: later
    /// mail goes there directly. Passivation waiters are settled with
    /// [`PassivationOutcome::Migrated`].
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn finish_moving_out(&self, key: &GrainKey) -> Vec<GrainEnvelope> {
        let mut shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = shard.entries.get_mut(key) else {
            return Vec::new();
        };
        if !matches!(entry.state, GrainSlotState::MigratingOut { .. }) {
            return Vec::new();
        }
        let (epoch, destination) = match &entry.state {
            GrainSlotState::MigratingOut {
                epoch, destination, ..
            } => (*epoch, destination.clone()),
            _ => (GrainEpoch(0), None),
        };
        let pw =
            entry.take_passivation_waiters(Ok(PassivationOutcome::Migrated { epoch, destination }));
        let mail = match core::mem::replace(&mut entry.state, GrainSlotState::Moved) {
            GrainSlotState::MigratingOut { queue, .. } => queue.into_mail(),
            _ => Vec::new(),
        };
        drop(shard);
        drop(pw);
        mail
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

    /// Whether a move of `key` from or to this node holds its mail.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn holds_mail(&self, key: &GrainKey) -> bool {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        matches!(
            shard.entries.get(key).map(|e| &e.state),
            Some(GrainSlotState::MigratingOut { .. } | GrainSlotState::MigratingIn { .. })
        )
    }

    /// Whether the main copy of `key` runs here at `epoch`, or a move of `key` here is still
    /// in progress.
    #[cfg(feature = "tokio")]
    pub(crate) fn runs_at(&self, key: &GrainKey, epoch: GrainEpoch) -> bool {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match shard.entries.get(key).map(|entry| &entry.state) {
            Some(GrainSlotState::Resident {
                epoch: running,
                handle,
                ..
            }) => *running == epoch && handle.branch().is_none() && handle.is_live(),
            #[cfg(feature = "cluster")]
            Some(GrainSlotState::MigratingIn { .. }) => true,
            _ => false,
        }
    }

    /// Whether the next activation of `key` is starting here to take over its mail, as
    /// [`SlotActivationClaim::keep_callers`] says.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn keeps_callers(&self, key: &GrainKey) -> bool {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        matches!(
            shard.entries.get(key).map(|e| &e.state),
            Some(GrainSlotState::Activating { stays: true, .. })
        )
    }

    /// Returns `true` while a grain is moving here.
    #[cfg(all(feature = "cluster", feature = "tokio"))]
    pub(crate) fn is_moving_in(&self, key: &GrainKey) -> bool {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        matches!(
            shard.entries.get(key).map(|e| &e.state),
            Some(GrainSlotState::MigratingIn { .. })
        )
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
            .or_insert_with(GrainSlotEntry::cold);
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

    #[cfg(all(feature = "cluster", feature = "tokio", feature = "test-observability"))]
    pub(crate) fn contains_epoch(&self, key: &GrainKey, epoch: GrainEpoch) -> bool {
        let shard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        shard
            .entries
            .get(key)
            .is_some_and(|entry| match &entry.state {
                GrainSlotState::Resident { epoch: current, .. }
                | GrainSlotState::Purging { epoch: current, .. }
                | GrainSlotState::MigratingIn { epoch: current, .. }
                | GrainSlotState::MigratingOut { epoch: current, .. } => *current == epoch,
                _ => false,
            })
    }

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
    /// Passivation waiters are settled with `Shutdown` after the shard lock drops.
    pub(crate) fn drain_all_residents(&self) -> Vec<(GrainKey, GrainEpoch, ResidentHandle)> {
        let mut drained = Vec::new();
        let mut all_pw = Vec::new();
        for stripe in &self.shards {
            let mut shard = stripe.0.lock().unwrap_or_else(PoisonError::into_inner);
            let mut to_remove = Vec::new();
            for (k, entry) in &mut shard.entries {
                if matches!(entry.state, GrainSlotState::Resident { .. }) {
                    let pw = entry.take_passivation_waiters(Ok(PassivationOutcome::Shutdown));
                    let prev = core::mem::replace(&mut entry.state, GrainSlotState::Cold);
                    if let GrainSlotState::Resident { epoch, handle, .. } = prev {
                        drained.push((k.clone(), epoch, handle));
                    }
                    all_pw.push(pw);
                    if entry.is_empty() {
                        to_remove.push(k.clone());
                    }
                }
            }
            for k in to_remove {
                shard.entries.remove(&k);
            }
            drop(shard);
        }
        drop(all_pw);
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
            for (_, mut entry) in cleared {
                drop(entry.take_passivation_waiters(Ok(PassivationOutcome::Shutdown)));
                drop(SlotWaiters::new(entry.state.take_waiters()));
            }
        }
    }
}

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use core::sync::atomic::{AtomicU32, AtomicU64};
    use std::sync::{Arc, Condvar, Mutex};

    use dreamvm_core_actor::grain::{GrainEpoch, GrainKey, GrainOptions};

    use super::{GrainSlotTable, ResidentHandle, SlotProbe, SlotWaiter};
    use crate::grain_host::{AsyncGrainHandle, GrainError};

    #[test]
    fn publishing_closed_async_handle_leaves_slot_cold_and_count_zero() {
        let table = GrainSlotTable::new();
        let key = GrainKey::from_static("test_grain", "k1");

        let (probe, retired, _pw) = table.probe_or_claim(
            &key,
            |_| false,
            || panic!("unclaimed slot must not register a waiter"),
        );
        assert!(retired.is_none());
        let SlotProbe::Claimed(claim) = probe else {
            panic!("expected Claimed slot");
        };

        let mut wait_rx = None;
        let (waiting_probe, _, _pw) = table.probe_or_claim(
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
            pid: None,
            epoch: GrainEpoch(1),
            branch: None,
            activation: 1,
            registration: 1,
            options: Arc::new(GrainOptions::single()),
            mail,
            sweeping: Arc::default(),
            last_active_mono_ms: Arc::new(AtomicU64::new(0)),
            turns_completed: Arc::new(AtomicU64::new(0)),
            in_flight_turns: Arc::new(AtomicU32::new(0)),
            finished: Arc::new((Mutex::new(true), Condvar::new())),
            wake_error: Arc::new(Mutex::new(Some(GrainError::NewerSchema {
                stored: 2,
                code: 1,
            }))),
        };

        let (published, waiters) =
            claim.publish(GrainEpoch(1), ResidentHandle::Async(handle), |_| {});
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

        let (next_probe, _, _pw) = table.probe_or_claim(
            &key,
            |_| false,
            || panic!("cold slot must be claimable immediately"),
        );
        assert!(matches!(next_probe, SlotProbe::Claimed(_)));
    }
}

#[cfg(test)]
mod passivation_claim_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn abandoned_grain_claims_settle_waiters_and_remove_cold_entries() {
        let table = GrainSlotTable::new();
        let key = GrainKey::from_static("test_grain", "abandoned");
        let (probe, _, _retired) = table.probe_or_claim(&key, |_| false, || unreachable!());
        let SlotProbe::Claimed(activation) = probe else {
            panic!("activation claim");
        };
        let wait = || {
            let pair = Arc::new((Mutex::new(None), Condvar::new()));
            assert!(matches!(
                table.observe_or_attach_passivation_waiter(
                    &key,
                    PassivationWaiter::Sync(Arc::clone(&pair)),
                    None,
                    None
                ),
                ObserveOrAttach::Attached { handle: None, .. }
            ));
            pair
        };
        let assert_cold = |pair: &super::super::BlockingPassivation| {
            assert_eq!(
                super::super::GrainHost::wait_blocking_passivation(
                    pair,
                    std::time::Instant::now() + Duration::from_secs(1)
                ),
                Ok(PassivationOutcome::AlreadyCold)
            );
            let shard = table.shard_for(&key).lock().expect("shard");
            assert!(!shard.entries.contains_key(&key));
        };

        let attached = wait();
        drop(activation);
        assert_cold(&attached);

        #[cfg(all(feature = "cluster", feature = "tokio"))]
        {
            let (migration, replaced) = table
                .claim_for_move_in(&key, GrainEpoch(5), MoveQueue::new(1))
                .expect("migration claim");
            drop(replaced);
            let attached = wait();
            drop(migration);
            assert_cold(&attached);
        }
    }
}
