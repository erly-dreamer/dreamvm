//! Turn primitives shared by the synchronous and async Rust grain lanes: state borrows,
//! effects whose operation runs with no lock held, and what a turn's commit records.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_core_actor::grain::{
    CancelReceipt, DedupKey, DurabilityMode, GrainEpoch, GrainError, GrainKey, GrainOptions,
    GrainStorageAdapter, JournalRecord, JournalReplayCursor, JournalTurnKind, LiveEffect,
    ReminderId, RequestDedupRing, RequestId, SnapshotPayloadKind, SnapshotRecord, StorageError,
    filter_should_journal,
};

use super::{GrainHost, mint_128_token};

pub(crate) fn read_lock<T: ?Sized>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn write_lock<T: ?Sized>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

std::thread_local! {
    /// Addresses of the grain states borrowed on this thread, innermost last.
    static ACTIVE_STATE_BORROWS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// Addresses of the contexts whose effect operation is running on this thread,
    /// innermost last.
    static RUNNING_EFFECTS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// Marks one grain's state as borrowed on this thread until dropped.
pub(super) struct StateBorrow(());

impl Drop for StateBorrow {
    fn drop(&mut self) {
        ACTIVE_STATE_BORROWS.with(|borrows| {
            borrows.borrow_mut().pop();
        });
    }
}

/// Lock a grain's state for a `state` or `update` closure. The guard unlocks before the
/// borrow mark is removed.
///
/// # Panics
///
/// Panics when this thread is already inside such a closure of the same activation, which
/// would otherwise wait on itself forever.
pub(super) fn borrow_state<S>(state: &Arc<Mutex<S>>) -> (MutexGuard<'_, S>, StateBorrow) {
    let addr = Arc::as_ptr(state).cast::<()>() as usize;
    let nested = ACTIVE_STATE_BORROWS.with(|borrows| borrows.borrow().contains(&addr));
    assert!(
        !nested,
        "grain state reentrancy: `ctx.state`, `ctx.update` and `ctx.persist` cannot be called \
         from inside a `ctx.state` or `ctx.update` closure of the same grain"
    );
    let guard = lock(state);
    ACTIVE_STATE_BORROWS.with(|borrows| borrows.borrow_mut().push(addr));
    (guard, StateBorrow(()))
}

/// Marks a context's effect operation as running on this thread until dropped. An effect
/// started inside another's operation is part of it: it runs in place and records nothing,
/// as replay returns the outer effect's result without running its operation.
pub(super) struct EffectScope(());

impl EffectScope {
    /// The mark of `ctx`, which stays at its address while one of its effects borrows it.
    pub(super) fn of<C>(ctx: &C) -> usize {
        core::ptr::from_ref(ctx).cast::<()>() as usize
    }

    pub(super) fn is_running(ctx: usize) -> bool {
        RUNNING_EFFECTS.with(|running| running.borrow().contains(&ctx))
    }

    /// Refuse work of `ctx` that a journaled effect cannot contain: replay skips the effect
    /// and would lose it, and a retry of the effect would repeat it.
    pub(super) fn refuse_nested(options: GrainOptions, ctx: usize) -> Result<(), GrainError> {
        if options.durability == DurabilityMode::Journal && Self::is_running(ctx) {
            return Err(GrainError::NestedInEffect);
        }
        Ok(())
    }

    pub(super) fn enter(ctx: usize) -> Self {
        RUNNING_EFFECTS.with(|running| running.borrow_mut().push(ctx));
        Self(())
    }
}

impl Drop for EffectScope {
    fn drop(&mut self) {
        RUNNING_EFFECTS.with(|running| {
            running.borrow_mut().pop();
        });
    }
}

/// Whether a refused append may still have written its records. Only these two refusals
/// promise that it did not.
pub(super) const fn append_is_ambiguous(err: &GrainError) -> bool {
    !matches!(
        err,
        GrainError::StaleEpoch(_)
            | GrainError::Storage(
                StorageError::StaleEpoch(_) | StorageError::RecordTooLarge { .. }
            )
    )
}

pub(super) const fn is_too_large(err: &GrainError) -> bool {
    matches!(
        err,
        GrainError::Storage(StorageError::RecordTooLarge { .. })
    )
}

/// Owns a live effect while no lock is held: through its operation, and inside the storage
/// worker that writes its result.
///
/// Dropping it unfinished cancels the effect. Once the result's write has begun the journal
/// may hold it, so dropping it then poisons the cursor and reports the abandoned write
/// instead. An async turn gets the guard back from the worker only by waiting for the write,
/// so a turn dropped mid-write leaves the guard to be dropped with the unread result.
pub(crate) struct OwnedLiveEffectGuard {
    cursor: Arc<Mutex<JournalReplayCursor>>,
    effect: Option<LiveEffect>,
    maybe_stored: bool,
    /// The effect's operation wrote the result itself.
    written: bool,
    on_abandoned: Option<Box<dyn FnOnce() + Send>>,
}

impl OwnedLiveEffectGuard {
    /// Take over `effect`, which `cursor` just started. Nesting is tracked by
    /// [`EffectScope`], so an effect started elsewhere while this one runs is refused.
    pub(crate) fn new(
        cursor: Arc<Mutex<JournalReplayCursor>>,
        effect: LiveEffect,
        on_abandoned: Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        lock(&cursor).exit_effect_callback();
        Self {
            cursor,
            effect: Some(effect),
            maybe_stored: false,
            written: false,
            on_abandoned,
        }
    }

    pub(super) fn journaled(&self) -> bool {
        self.effect.as_ref().is_some_and(LiveEffect::journaled)
    }

    /// The effect's operation writes to storage from here on, so dropping the effect before
    /// its result is written leaves that write without a record.
    #[cfg(feature = "tokio")]
    pub(super) fn begin_storage_operation(&mut self) {
        self.maybe_stored = true;
    }

    /// Cancel a reminder as this effect's operation. `results` are the effect's results for
    /// an absent and a removed reminder. When the effect is journaled, `cancel` stores the
    /// result with the deletion, so a resumed turn never finds its own cancellation done.
    ///
    /// After an error, [`Self::write`] records that error in the same place, which the store
    /// refuses if the cancellation happened after all.
    pub(crate) fn cancel_reminder(
        &mut self,
        results: [&[u8]; 2],
        cancel: impl FnOnce(Option<&CancelReceipt<'_>>) -> Result<bool, GrainError>,
    ) -> Result<bool, GrainError> {
        let receipts = results.map(|result| self.effect.as_ref()?.completion(result));
        let [Some(absent), Some(removed)] = receipts else {
            return cancel(None);
        };
        self.maybe_stored = true;
        let receipt = |found: bool| if found { &removed } else { &absent }.clone();
        let cancelled = cancel(Some(&receipt));
        self.written = cancelled.is_ok();
        self.maybe_stored = self.written;
        cancelled
    }

    /// Write the effect's result, if its turn is journaled and the operation has not.
    pub(super) fn write(
        &mut self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        epoch: GrainEpoch,
        result_bytes: &[u8],
    ) -> Result<(), GrainError> {
        if self.written {
            return Ok(());
        }
        let Some(record) = self
            .effect
            .as_ref()
            .and_then(|effect| effect.completion(result_bytes))
        else {
            return Ok(());
        };
        self.maybe_stored = true;
        let written = store
            .append_journal(key, epoch.as_u64(), &[record])
            .map_err(GrainError::from);
        self.maybe_stored = written.as_ref().err().is_none_or(append_is_ambiguous);
        written
    }

    /// Commit the effect's ordinal once its result is written.
    pub(crate) fn finish(mut self) -> Result<(), GrainError> {
        match self.effect.take() {
            Some(effect) => lock(&self.cursor).finish_live_effect(effect),
            None => Ok(()),
        }
    }
}

impl Drop for OwnedLiveEffectGuard {
    fn drop(&mut self) {
        let Some(effect) = self.effect.take() else {
            return;
        };
        if self.maybe_stored {
            lock(&self.cursor).poison_abandoned_write(effect);
            if let Some(report) = self.on_abandoned.take() {
                report();
            }
        } else {
            lock(&self.cursor).cancel_live_effect(effect);
        }
    }
}

/// Names the reminders a turn schedules.
///
/// A turn that runs again, because a crash interrupted it or its caller or reminder retried
/// it, schedules them under the same IDs. It then replaces what the first run stored, and
/// never leaves a second timer.
#[derive(Default)]
pub(crate) struct ReminderIds {
    /// What stays the same when the turn runs again; `None` for a turn that never does.
    turn: Option<RepeatableTurn>,
    scheduled: u64,
}

enum RepeatableTurn {
    Request(RequestId),
    Journaled(u64),
}

impl ReminderIds {
    /// Set in the IDs of a journaled turn without a request, and clear in those of a request,
    /// so that neither can replace the other's reminders.
    const JOURNALED: u128 = 1 << 127;

    /// The IDs of a turn with `request_id`, or else of the serial turn journaled at
    /// `journaled_seq`.
    pub(crate) fn for_turn(request_id: Option<RequestId>, journaled_seq: Option<u64>) -> Self {
        let turn = request_id
            .map(RepeatableTurn::Request)
            .or(journaled_seq.map(RepeatableTurn::Journaled));
        Self { turn, scheduled: 0 }
    }

    /// The ID of the next reminder the turn schedules, whether live or replayed.
    pub(crate) fn next(&mut self, host: &GrainHost, key: &GrainKey) -> ReminderId {
        let nth = self.scheduled;
        self.scheduled += 1;
        let grain = key.stable_hash();
        match self.turn {
            Some(RepeatableTurn::Request(RequestId(id))) => {
                let token = mint_128_token(grain ^ (id >> 64) as u64, id as u64, nth);
                ReminderId((token & !Self::JOURNALED).max(1))
            }
            Some(RepeatableTurn::Journaled(seq)) => {
                ReminderId(mint_128_token(grain, seq, nth) | Self::JOURNALED)
            }
            None => host.mint_reminder_id(key),
        }
    }
}

/// What a turn's commit journals and deduplicates it by.
#[derive(Clone)]
pub(super) struct TurnRecord {
    pub(super) kind: JournalTurnKind,
    pub(super) request_id: Option<RequestId>,
    /// The request as the journal holds it; empty for a turn that is not journaled.
    pub(super) payload: Vec<u8>,
    pub(super) journaled: bool,
}

impl TurnRecord {
    /// A typed in-process turn, which is never journaled or deduplicated.
    pub(super) const fn local(kind: JournalTurnKind) -> Self {
        Self {
            kind,
            request_id: None,
            payload: Vec::new(),
            journaled: false,
        }
    }

    pub(super) fn new(
        options: GrainOptions,
        kind: JournalTurnKind,
        request_id: Option<RequestId>,
        payload: impl FnOnce() -> Result<Vec<u8>, GrainError>,
    ) -> Result<Self, GrainError> {
        let journaled = filter_should_journal(options.durability, options.journal_filter, kind);
        Ok(Self {
            kind,
            request_id,
            payload: if journaled { payload()? } else { Vec::new() },
            journaled,
        })
    }

    pub(super) fn dedup_key(&self) -> Option<DedupKey> {
        self.request_id
            .and_then(|id| DedupKey::for_turn(self.kind, id))
    }

    pub(super) fn start(&self, turn_seq: u64, schema: u32) -> JournalRecord {
        JournalRecord::TurnStart {
            turn_seq,
            schema,
            request_id: self.request_id,
            kind: self.kind,
            payload: self.payload.clone(),
        }
    }
}

/// The main copy's snapshot after turn `last_turn_seq`, with the receipt of the `pending`
/// turn it covers. The snapshot prunes that turn's journal records, so it must hold the
/// receipt before the live ring does.
pub(crate) fn snapshot_with_receipt(
    epoch: GrainEpoch,
    last_turn_seq: u64,
    schema: u32,
    (payload_kind, bytes): (SnapshotPayloadKind, Vec<u8>),
    ring: &Mutex<RequestDedupRing>,
    (pending, reply_bytes): (Option<DedupKey>, &[u8]),
) -> SnapshotRecord {
    SnapshotRecord {
        epoch: epoch.as_u64(),
        last_turn_seq,
        schema,
        payload_kind,
        bytes,
        dedup_entries: lock(ring).snapshot_entries_with(pending, reply_bytes),
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_core_word::AtomTable;

    use super::*;

    /// A request whose ID ends in a journaled turn's sequence, whatever its upper bits, never
    /// names that turn's reminders, and each turn names its own again when it runs again.
    #[test]
    fn requests_and_journaled_turns_name_different_reminders() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        let key = GrainKey::from_static("reminder_ids", "k");
        let ids = |request_id, journaled_seq| {
            let mut ids = ReminderIds::for_turn(request_id, journaled_seq);
            [(); 4].map(|()| ids.next(&host, &key))
        };
        for seq in [0, 1, 7, u64::MAX] {
            let journaled = ids(None, Some(seq));
            assert_eq!(journaled, ids(None, Some(seq)));
            for high in [0, 1, u64::MAX] {
                let request = RequestId((u128::from(high) << 64) | u128::from(seq));
                let requested = ids(Some(request), Some(seq));
                assert_eq!(requested, ids(Some(request), None));
                assert!(requested.iter().all(|id| !journaled.contains(id)));
            }
        }
    }
}
