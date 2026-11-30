//! Cache-line-padded 64-stripe in-memory [`GrainStorageAdapter`] with fault injection.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use erly_symbols::Atom;

use super::storage::{
    BranchRecord, GrainRecordState, GrainStorageAdapter, JournalRecord, ListKeysPage,
    LoadedGrainRecord, ReminderRecord, SnapshotRecord, StoreId,
};
use super::types::{GrainKey, ReminderId, StorageError};

pub const IN_MEMORY_SHARDS: usize = 64;

#[repr(align(128))]
#[derive(Debug, Default)]
pub(crate) struct CachePadded<T>(pub T);

/// Storage operation kind targeted by [`MemFaultInjector`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultOp {
    FenceBumpAndLoad,
    PutSnapshot,
    ReplaceSnapshotAndJournal,
    AppendJournal,
    PutReminder,
    AckReminder,
    PutBranch,
    MergeBranches,
    PurgeGrain,
}

/// Fault action triggered when a matching operation executes on [`InMemoryGrainStore`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaultAction {
    FailIo(String),
    Delay(Duration),
    /// Simulate a lost write. Fence bumps return `InjectedFault` because the
    /// store cannot issue an unpersisted fence. Acknowledgements still check
    /// ownership and reminder state to determine their result.
    DropWrite,
}

#[derive(Clone, Debug)]
struct FaultRule {
    op: Option<FaultOp>,
    key_filter: Option<GrainKey>,
    remaining: usize,
    action: FaultAction,
}

/// Deterministic fault-injection controller for [`InMemoryGrainStore`].
#[derive(Debug, Default)]
pub struct MemFaultInjector {
    rules: Mutex<Vec<FaultRule>>,
}

impl MemFaultInjector {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Arm a fault for the next `count` matching operations.
    pub fn inject(
        &self,
        op: Option<FaultOp>,
        key_filter: Option<GrainKey>,
        count: usize,
        action: FaultAction,
    ) {
        if count == 0 {
            return;
        }
        let mut rules = self.rules.lock().expect("fault injector lock poisoned");
        rules.push(FaultRule {
            op,
            key_filter,
            remaining: count,
            action,
        });
    }

    /// Clear all armed faults.
    pub fn clear(&self) {
        self.rules
            .lock()
            .expect("fault injector lock poisoned")
            .clear();
    }

    fn take_action(&self, op: FaultOp, key: &GrainKey) -> Option<FaultAction> {
        let mut rules = self.rules.lock().expect("fault injector lock poisoned");
        for idx in 0..rules.len() {
            let matches_op = rules[idx].op.is_none_or(|target| target == op);
            let matches_key = rules[idx]
                .key_filter
                .as_ref()
                .is_none_or(|target| target == key);
            if matches_op && matches_key && rules[idx].remaining > 0 {
                rules[idx].remaining -= 1;
                let action = rules[idx].action.clone();
                if rules[idx].remaining == 0 {
                    rules.remove(idx);
                }
                return Some(action);
            }
        }
        None
    }
}

#[derive(Debug, Default)]
struct MemShard {
    records: BTreeMap<GrainKey, GrainRecordState>,
}

/// `64`-stripe `128 B` cache-padded in-memory [`GrainStorageAdapter`] with fault injection.
#[derive(Debug)]
pub struct InMemoryGrainStore {
    shards: Box<[CachePadded<Mutex<MemShard>>]>,
    faults: MemFaultInjector,
    id: StoreId,
}

impl Default for InMemoryGrainStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryGrainStore {
    /// Construct a `64`-stripe in-memory grain store.
    #[must_use]
    pub fn new() -> Self {
        let shards: Vec<_> = (0..IN_MEMORY_SHARDS)
            .map(|_| CachePadded(Mutex::new(MemShard::default())))
            .collect();
        Self {
            shards: shards.into_boxed_slice(),
            faults: MemFaultInjector::new(),
            id: StoreId::process_local(),
        }
    }

    /// Access the fault-injection controller for deterministic unit and `SimCluster` tests.
    #[must_use]
    pub fn faults(&self) -> &MemFaultInjector {
        &self.faults
    }

    /// Inspect current `max_epoch` for `key` (returns `0` if never bumped).
    #[must_use]
    pub fn current_epoch(&self, key: &GrainKey) -> u64 {
        let idx = key.shard_index(self.shards.len());
        let shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        shard.records.get(key).map_or(0, |rec| rec.max_epoch)
    }

    fn apply_fault(&self, op: FaultOp, key: &GrainKey) -> Result<bool, StorageError> {
        match self.faults.take_action(op, key) {
            Some(FaultAction::FailIo(msg)) => Err(StorageError::InjectedFault(msg)),
            Some(FaultAction::Delay(dur)) => {
                std::thread::sleep(dur);
                Ok(false)
            }
            Some(FaultAction::DropWrite) => Ok(true),
            None => Ok(false),
        }
    }
}

impl GrainStorageAdapter for InMemoryGrainStore {
    /// Each in-memory store has its own process-local ID: nodes share it only by sharing the
    /// store.
    fn store_id(&self) -> StoreId {
        self.id
    }

    fn fence_bump_and_load(
        &self,
        key: &GrainKey,
        min_next_epoch: u64,
    ) -> Result<LoadedGrainRecord, StorageError> {
        if self.apply_fault(FaultOp::FenceBumpAndLoad, key)? {
            return Err(StorageError::InjectedFault(
                "dropped grain fence bump".into(),
            ));
        }
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let rec = shard.records.entry(key.clone()).or_default();
        let epoch = GrainRecordState::next_epoch(rec.max_epoch, min_next_epoch)?;
        Ok(rec.publish_fence(epoch))
    }

    fn put_snapshot(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) -> Result<(), StorageError> {
        if self.apply_fault(FaultOp::PutSnapshot, key)? {
            return Ok(());
        }
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        rec.check_snapshot_write(epoch, snapshot)?;
        rec.apply_put_snapshot(snapshot, prune_journal_through);
        Ok(())
    }

    fn replace_snapshot_and_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) -> Result<(), StorageError> {
        if self.apply_fault(FaultOp::ReplaceSnapshotAndJournal, key)? {
            return Ok(());
        }
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        rec.check_journal_replace(epoch, snapshot, journal)?;
        rec.apply_journal_replace(snapshot, journal);
        Ok(())
    }

    fn append_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        records: &[JournalRecord],
    ) -> Result<(), StorageError> {
        if self.apply_fault(FaultOp::AppendJournal, key)? {
            return Ok(());
        }
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        rec.check_journal_append(records)?;
        rec.journal.extend_from_slice(records);
        Ok(())
    }

    fn put_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder: &ReminderRecord,
    ) -> Result<(), StorageError> {
        if self.apply_fault(FaultOp::PutReminder, key)? {
            return Ok(());
        }
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        rec.reminders.insert(reminder.reminder_id, reminder.clone());
        Ok(())
    }

    fn ack_or_advance_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder_id: ReminderId,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError> {
        let drop_write = self.apply_fault(FaultOp::AckReminder, key)?;
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        let exists = rec.check_reminder_ack(reminder_id, next_due_ms)?;
        if exists && !drop_write {
            rec.apply_reminder_ack(reminder_id, next_due_ms);
        }
        Ok(exists)
    }

    fn list_shard_reminders(
        &self,
        shard_idx: usize,
        shard_count: usize,
    ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError> {
        if shard_count == 0 || shard_idx >= shard_count {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for stripe in &self.shards {
            let shard = stripe.0.lock().expect("in-memory grain shard poisoned");
            for (key, rec) in &shard.records {
                if key.shard_index(shard_count) == shard_idx {
                    for rem in rec.reminders.values() {
                        out.push((key.clone(), rem.clone()));
                    }
                }
            }
        }
        Ok(out)
    }

    fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError> {
        if self.apply_fault(FaultOp::PutBranch, key)? {
            return Ok(());
        }
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let rec = shard.records.entry(key.clone()).or_default();
        rec.check_branch_put(branch)?;
        rec.branches.insert(branch.branch_id, branch.clone());
        Ok(())
    }

    fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        Ok(shard
            .records
            .get(key)
            .map(|rec| rec.branches.values().cloned().collect())
            .unwrap_or_default())
    }

    fn merge_branches(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<(&SnapshotRecord, u64)>,
        merged: &[BranchRecord],
    ) -> Result<(), StorageError> {
        if self.apply_fault(FaultOp::MergeBranches, key)? {
            return Ok(());
        }
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let rec = match snapshot {
            Some(_) => GrainRecordState::fenced_record(&mut shard.records, key, epoch)?,
            None => shard.records.entry(key.clone()).or_default(),
        };
        rec.check_branch_merge(merged)?;
        if let Some((snap, prune_journal_through)) = snapshot {
            rec.check_snapshot_write(epoch, snap)?;
            rec.apply_put_snapshot(snap, prune_journal_through);
        }
        rec.apply_branch_merge(merged.iter().map(|b| b.branch_id));
        Ok(())
    }

    fn has_state(&self, key: &GrainKey) -> Result<bool, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        Ok(shard
            .records
            .get(key)
            .is_some_and(|rec| rec.snapshot.is_some() || !rec.journal.is_empty()))
    }

    fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError> {
        let drop_write = self.apply_fault(FaultOp::PurgeGrain, key)?;
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx]
            .0
            .lock()
            .expect("in-memory grain shard poisoned");
        let Some(rec) = shard.records.get_mut(key) else {
            return Ok(false);
        };
        if !drop_write {
            let next_epoch = GrainRecordState::next_epoch(rec.max_epoch, 0)?;
            rec.apply_purge(next_epoch);
        }
        Ok(true)
    }

    fn list_keys_by_type(
        &self,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<ListKeysPage, StorageError> {
        if limit == 0 {
            return Ok(ListKeysPage {
                keys: Vec::new(),
                next_cursor: None,
            });
        }
        let mut matching = Vec::new();
        for stripe in &self.shards {
            let shard = stripe.0.lock().expect("in-memory grain shard poisoned");
            for key in shard.records.keys() {
                if &key.grain_type == grain_type {
                    matching.push(key.clone());
                }
            }
        }
        matching.sort();
        let start = usize::try_from(cursor).unwrap_or(matching.len());
        if start >= matching.len() {
            return Ok(ListKeysPage {
                keys: Vec::new(),
                next_cursor: None,
            });
        }
        let end = start.saturating_add(limit).min(matching.len());
        let keys = matching[start..end].to_vec();
        let next_cursor = if end < matching.len() {
            Some(end as u64)
        } else {
            None
        };
        Ok(ListKeysPage { keys, next_cursor })
    }
}
