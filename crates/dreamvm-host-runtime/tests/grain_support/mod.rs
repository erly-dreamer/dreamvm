//! A grain store that runs a test's hook around each operation that writes or fences, and
//! the faults and records the turn-commit tests share.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_core_actor::grain::{
    BranchRecord, CancelReceipt, FaultOp, GrainKey, GrainStorageAdapter, JournalRecord,
    ListKeysPage, LoadedGrainRecord, ReminderId, ReminderRecord, ReminderSchedule,
    RewriteLoadOutcome, SnapshotRecord, StaleEpoch, StorageError, StoreId,
};
use erly_symbols::Atom;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum At {
    Before,
    /// After the operation succeeded.
    After,
}

pub struct StoreCall<'a> {
    pub at: At,
    pub op: FaultOp,
    /// The records an append writes.
    pub records: &'a [JournalRecord],
}

impl StoreCall<'_> {
    pub fn is(&self, at: At, op: FaultOp) -> bool {
        (self.at, self.op) == (at, op)
    }
}

type Hook = Arc<dyn Fn(&StoreCall<'_>) -> Result<(), StorageError> + Send + Sync>;

/// A store whose hook sees each write before and after it happens. An error from the hook
/// replaces the operation's result, so one returned before it also prevents the write.
pub struct HookedStore<S> {
    pub inner: S,
    hook: Mutex<Option<Hook>>,
    epoch_read_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// The error of a write the store refuses because another activation owns the grain.
pub fn stale_epoch() -> StorageError {
    StorageError::StaleEpoch(StaleEpoch {
        attempted_epoch: 1,
        current_epoch: 2,
    })
}

impl<S: GrainStorageAdapter> HookedStore<S> {
    pub fn new(inner: S) -> Arc<Self> {
        Arc::new(Self {
            inner,
            hook: Mutex::new(None),
            epoch_read_hook: Mutex::new(None),
        })
    }

    /// Run `hook` before each read of a grain's fence, which is not a write.
    #[allow(dead_code)] // One of the two test binaries reads it.
    pub fn hook_epoch_reads(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.epoch_read_hook.lock().unwrap() = Some(Arc::new(hook));
    }

    pub fn hook(
        &self,
        hook: impl Fn(&StoreCall<'_>) -> Result<(), StorageError> + Send + Sync + 'static,
    ) {
        *self.hook.lock().unwrap() = Some(Arc::new(hook));
    }

    pub fn unhook(&self) {
        *self.hook.lock().unwrap() = None;
    }

    fn at(&self, at: At, op: FaultOp, records: &[JournalRecord]) -> Result<(), StorageError> {
        // The hook runs unlocked, so it may block or use the store.
        let hook = self.hook.lock().unwrap().clone();
        hook.map_or(Ok(()), |hook| hook(&StoreCall { at, op, records }))
    }

    fn around<T>(
        &self,
        op: FaultOp,
        records: &[JournalRecord],
        run: impl FnOnce(&S) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        self.at(At::Before, op, records)?;
        let done = run(&self.inner)?;
        self.at(At::After, op, records)?;
        Ok(done)
    }
}

impl<S: GrainStorageAdapter> GrainStorageAdapter for HookedStore<S> {
    fn store_id(&self) -> StoreId {
        self.inner.store_id()
    }

    fn current_epoch(&self, key: &GrainKey) -> Result<u64, StorageError> {
        let hook = self.epoch_read_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook();
        }
        self.inner.current_epoch(key)
    }

    fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError> {
        self.around(FaultOp::ClaimFence, &[], |s| s.claim_fence(key, epoch))
    }

    fn fence_bump_and_load(
        &self,
        key: &GrainKey,
        min_next_epoch: u64,
    ) -> Result<LoadedGrainRecord, StorageError> {
        self.around(FaultOp::FenceBumpAndLoad, &[], |s| {
            s.fence_bump_and_load(key, min_next_epoch)
        })
    }

    fn fence_bump_and_load_if_rewrite_needed(
        &self,
        key: &GrainKey,
        target_schema: u32,
        min_next_epoch: u64,
    ) -> Result<RewriteLoadOutcome, StorageError> {
        self.inner
            .fence_bump_and_load_if_rewrite_needed(key, target_schema, min_next_epoch)
    }

    fn fence_bump_and_snapshot_if_epoch(
        &self,
        key: &GrainKey,
        expected_from_epoch: u64,
        new_epoch: u64,
        prune_through: u64,
        snapshot: &SnapshotRecord,
    ) -> Result<(), StorageError> {
        self.around(FaultOp::FenceAndSnapshot, &[], |s| {
            s.fence_bump_and_snapshot_if_epoch(
                key,
                expected_from_epoch,
                new_epoch,
                prune_through,
                snapshot,
            )
        })
    }

    fn put_snapshot(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) -> Result<(), StorageError> {
        self.around(FaultOp::PutSnapshot, &[], |s| {
            s.put_snapshot(key, epoch, snapshot, prune_journal_through)
        })
    }

    fn replace_snapshot_and_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) -> Result<(), StorageError> {
        self.around(FaultOp::ReplaceSnapshotAndJournal, journal, |s| {
            s.replace_snapshot_and_journal(key, epoch, snapshot, journal)
        })
    }

    fn append_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        records: &[JournalRecord],
    ) -> Result<(), StorageError> {
        self.around(FaultOp::AppendJournal, records, |s| {
            s.append_journal(key, epoch, records)
        })
    }

    fn put_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder: &ReminderRecord,
    ) -> Result<(), StorageError> {
        self.around(FaultOp::PutReminder, &[], |s| {
            s.put_reminder(key, epoch, reminder)
        })
    }

    fn ack_or_advance_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder_id: ReminderId,
        expected_due_epoch_ms: u64,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError> {
        self.around(FaultOp::AckReminder, &[], |s| {
            s.ack_or_advance_reminder(key, epoch, reminder_id, expected_due_epoch_ms, next_due_ms)
        })
    }

    fn cancel_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder_id: ReminderId,
        receipt: Option<&CancelReceipt<'_>>,
    ) -> Result<bool, StorageError> {
        self.around(FaultOp::AckReminder, &[], |s| {
            s.cancel_reminder(key, epoch, reminder_id, receipt)
        })
    }

    fn list_shard_reminders(
        &self,
        shard_idx: usize,
        shard_count: usize,
    ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError> {
        self.inner.list_shard_reminders(shard_idx, shard_count)
    }

    fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError> {
        self.around(FaultOp::PutBranch, &[], |s| s.put_branch(key, branch))
    }

    fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError> {
        self.inner.list_branches(key)
    }

    fn merge_branches(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<(&SnapshotRecord, u64)>,
        merged: &[BranchRecord],
    ) -> Result<(), StorageError> {
        self.around(FaultOp::MergeBranches, &[], |s| {
            s.merge_branches(key, epoch, snapshot, merged)
        })
    }

    fn has_state(&self, key: &GrainKey) -> Result<bool, StorageError> {
        self.inner.has_state(key)
    }

    fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError> {
        self.around(FaultOp::PurgeGrain, &[], |s| s.purge_grain(key))
    }

    fn list_keys_by_type(
        &self,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<ListKeysPage, StorageError> {
        self.inner.list_keys_by_type(grain_type, cursor, limit)
    }
}

pub fn crashed() -> StorageError {
    StorageError::Io("the node has crashed".into())
}

/// Make `store` stop working once it has written a snapshot, as a crash there does.
pub fn crash_after_snapshot<S: GrainStorageAdapter>(store: &HookedStore<S>) {
    crash_after(store, FaultOp::PutSnapshot);
}

/// Make `store` stop working once it has done `op`.
pub fn crash_after<S: GrainStorageAdapter>(store: &HookedStore<S>, op: FaultOp) {
    let down = AtomicBool::new(false);
    store.hook(move |call| {
        if down.load(Ordering::SeqCst) {
            return Err(crashed());
        }
        if call.is(At::After, op) {
            down.store(true, Ordering::SeqCst);
        }
        Ok(())
    });
}

pub fn one_shot(id: u128, due_epoch_ms: u64) -> ReminderRecord {
    ReminderRecord {
        reminder_id: ReminderId(id),
        name: "tick".into(),
        schedule: ReminderSchedule::OneShot { due_epoch_ms },
        payload: Vec::new(),
    }
}

/// Store `reminder` for `key` as an earlier activation would have.
pub fn seed_reminder(store: &dyn GrainStorageAdapter, key: &GrainKey, reminder: &ReminderRecord) {
    let epoch = store.fence_bump_and_load(key, 1).expect("fence").epoch;
    store.put_reminder(key, epoch, reminder).expect("reminder");
}

pub fn stored_reminders(store: &dyn GrainStorageAdapter) -> Vec<ReminderRecord> {
    let listed = store.list_shard_reminders(0, 1).expect("list");
    listed.into_iter().map(|(_, reminder)| reminder).collect()
}

/// Fence the next snapshot write.
pub fn fence_next_snapshot<S: GrainStorageAdapter>(store: &HookedStore<S>) {
    let fenced = AtomicBool::new(false);
    store.hook(move |call| {
        if call.is(At::Before, FaultOp::PutSnapshot) && !fenced.swap(true, Ordering::SeqCst) {
            return Err(stale_epoch());
        }
        Ok(())
    });
}

/// Refuse a commit as too large, then fail the abort record that should replace it.
pub fn fail_oversized_fallback<S: GrainStorageAdapter>(store: &HookedStore<S>) {
    store.hook(|call| {
        if !call.is(At::Before, FaultOp::AppendJournal) {
            return Ok(());
        }
        match call.records.last() {
            Some(JournalRecord::TurnCommit { .. }) => {
                Err(StorageError::RecordTooLarge { len: 9, max: 8 })
            }
            Some(JournalRecord::TurnAbort { .. }) => Err(StorageError::Io("disk full".into())),
            _ => Ok(()),
        }
    });
}
