# Keep a grain's state when its worker stops

A trail counter should remember the last hiker even after its worker goes
idle. In this recipe you'll store the count, stop the worker, and call
the same trail again. You'll also race two writers for the same key and
check what the losing writer can change.

A **grain** is an actor addressed by a type and a key. An **activation**
is the worker currently serving that address. Rust implements the storage
contract for the node, so a BEAM application using `DreamVM.Grain` or
`dreamvm_grain` can use the same backend. If you're choosing an existing
store, `InMemoryGrainStore` keeps records for the lifetime of the store
and `FsWalGrainStore` writes them to disk. Here we'll build a process-local
store so you can inspect every operation that protects the count.

Run `cargo new --lib trail-store`. Use these dependencies in its
`Cargo.toml`, and put the Rust blocks below in order in `src/lib.rs`.

```toml
[dependencies]
dreamvm = "0.1"
```

## Give each key a fence

The first worker gets an **epoch**, a number it must present on every
snapshot or journal write. When the next worker claims the key, it gets a
higher number. A mutex around the table makes the comparison and the write
one operation, even when two host threads reach the same key together.
The public trait is `dreamvm::grain::storage::GrainStorageAdapter`. Each
method takes `&self`, so callers can share one store across threads.

A snapshot holds state through a numbered turn. The journal records what
happens within a turn, including its effects and reply. A failed batch must
leave the whole old history readable. For example, the handoff below checks
the old epoch, installs the new owner's snapshot, prunes covered records,
and advances the fence under the same lock.

```rust
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

use dreamvm::grain::storage::{
    BranchId, BranchRecord, CancelReceipt, GrainStorageAdapter, JournalRecord,
    ListKeysPage, LoadedGrainRecord, ReminderRecord, RewriteLoadOutcome,
    SnapshotRecord, StaleEpoch, StoreId,
};
use dreamvm::grain::{GrainKey, ReminderId, ReminderSchedule, StorageError};
use dreamvm::process::Atom;

#[derive(Default)]
struct Row {
    epoch: u64,
    purged_at: u64,
    snapshot: Option<SnapshotRecord>,
    journal: Vec<JournalRecord>,
    reminders: BTreeMap<ReminderId, ReminderRecord>,
    branches: BTreeMap<BranchId, BranchRecord>,
    sealed: BTreeSet<BranchId>,
}

type Rows = BTreeMap<GrainKey, Row>;
type Stored<T> = Result<T, StorageError>;

pub struct TrailStore {
    id: StoreId,
    rows: Mutex<Rows>,
}

impl Default for TrailStore {
    fn default() -> Self {
        Self { id: StoreId::process_local(), rows: Mutex::default() }
    }
}

fn stale(attempted_epoch: u64, current_epoch: u64) -> StorageError {
    StaleEpoch { attempted_epoch, current_epoch }.into()
}

fn next_epoch(current: u64) -> Stored<u64> {
    current.checked_add(1).ok_or_else(|| StorageError::CorruptData("epoch exhausted".into()))
}

impl TrailStore {
    fn lock(&self) -> Stored<MutexGuard<'_, Rows>> {
        self.rows.lock().map_err(|_| StorageError::Io("store lock poisoned".into()))
    }

    fn fenced<T>(&self, key: &GrainKey, epoch: u64, write: impl FnOnce(&mut Row) -> Stored<T>)
        -> Stored<T>
    {
        let mut rows = self.lock()?;
        let row = rows.get_mut(key).ok_or_else(|| stale(epoch, 0))?;
        if epoch == 0 || row.epoch != epoch {
            return Err(stale(epoch, row.epoch));
        }
        write(row)
    }
}

impl Row {
    fn bump(&mut self, minimum: u64) -> Stored<LoadedGrainRecord> {
        self.epoch = next_epoch(self.epoch)?.max(minimum);
        Ok(LoadedGrainRecord {
            epoch: self.epoch,
            snapshot: self.snapshot.clone(),
            journal: self.journal.clone(),
            reminders: self.reminders.values().cloned().collect(),
        })
    }

    fn check_snapshot(&self, epoch: u64, snap: &SnapshotRecord, prune: u64) -> Stored<()> {
        if snap.epoch != epoch || prune > snap.last_turn_seq
            || self.snapshot.as_ref().is_some_and(|old| old.last_turn_seq > snap.last_turn_seq)
        {
            return Err(StorageError::CorruptData("invalid snapshot epoch or sequence".into()));
        }
        Ok(())
    }

    fn save(&mut self, epoch: u64, snap: &SnapshotRecord, prune: u64) -> Stored<()> {
        self.check_snapshot(epoch, snap, prune)?;
        self.snapshot = Some(snap.clone());
        self.journal.retain(|record| record.turn_seq() > prune);
        Ok(())
    }

    fn tail(&self) -> Option<(u64, u32)> {
        self.journal.last().map(|r| (r.turn_seq(), r.step_order()))
            .or_else(|| self.snapshot.as_ref().map(|s| (s.last_turn_seq, u32::MAX)))
    }
}

fn check_order(mut tail: Option<(u64, u32)>, records: &[JournalRecord]) -> Stored<()> {
    for record in records {
        if matches!(record, JournalRecord::EffectCompletion { effect_idx, .. } if *effect_idx >= u32::MAX - 1) {
            return Err(StorageError::CorruptData("reserved journal position".into()));
        }
        let pos = (record.turn_seq(), record.step_order());
        if let Some((last_seq, last_step)) = tail && pos <= (last_seq, last_step) {
            return Err(StorageError::NonMonotonicJournal {
                last_seq, last_step, attempted_seq: pos.0, attempted_step: pos.1,
            });
        }
        tail = Some(pos);
    }
    Ok(())
}

impl GrainStorageAdapter for TrailStore {
    fn store_id(&self) -> StoreId { self.id }

    fn is_blocking_io(&self) -> bool { false }

    fn current_epoch(&self, key: &GrainKey) -> Stored<u64> {
        Ok(self.lock()?.get(key).map_or(0, |row| row.epoch))
    }

    fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Stored<()> {
        let mut rows = self.lock()?;
        let current = rows.get(key).map_or(0, |row| row.epoch);
        if epoch == 0 || epoch < current {
            return Err(stale(epoch, current));
        }
        rows.entry(key.clone()).or_default().epoch = epoch;
        Ok(())
    }

    fn fence_bump_and_load(&self, key: &GrainKey, minimum: u64) -> Stored<LoadedGrainRecord> {
        self.lock()?.entry(key.clone()).or_default().bump(minimum)
    }

    fn fence_bump_and_load_if_rewrite_needed(
        &self, key: &GrainKey, target: u32, minimum: u64,
    ) -> Stored<RewriteLoadOutcome> {
        let mut rows = self.lock()?;
        let Some(row) = rows.get_mut(key) else { return Ok(RewriteLoadOutcome::UpToDate) };
        let schemas = row.snapshot.iter().map(|s| s.schema).chain(
            row.journal.iter().filter_map(|r| match r {
                JournalRecord::TurnStart { schema, .. } => Some(*schema),
                _ => None,
            })
        );
        let mut oldest = target;
        let mut newest = target;
        for schema in schemas {
            oldest = oldest.min(schema);
            newest = newest.max(schema);
        }
        if newest > target {
            Ok(RewriteLoadOutcome::NewerSchema { found_schema: newest })
        } else if oldest < target {
            Ok(RewriteLoadOutcome::FencedForRewrite(row.bump(minimum)?))
        } else {
            Ok(RewriteLoadOutcome::UpToDate)
        }
    }

    fn fence_bump_and_snapshot_if_epoch(
        &self, key: &GrainKey, expected: u64, new: u64, prune: u64, snap: &SnapshotRecord,
    ) -> Stored<()> {
        self.fenced(key, expected, |row| {
            if next_epoch(expected)? != new {
                return Err(StorageError::CorruptData("handoff must advance one epoch".into()));
            }
            row.save(new, snap, prune)?;
            row.epoch = new;
            Ok(())
        })
    }

    fn put_snapshot(&self, key: &GrainKey, epoch: u64, snap: &SnapshotRecord, prune: u64)
        -> Stored<()>
    {
        self.fenced(key, epoch, |row| row.save(epoch, snap, prune))
    }

    fn replace_snapshot_and_journal(
        &self, key: &GrainKey, epoch: u64, snap: Option<&SnapshotRecord>, journal: &[JournalRecord],
    ) -> Stored<()> {
        self.fenced(key, epoch, |row| {
            if let Some(s) = snap {
                row.check_snapshot(epoch, s, s.last_turn_seq)?;
            }
            let base = snap.or(row.snapshot.as_ref()).map(|s| (s.last_turn_seq, u32::MAX));
            check_order(base, journal)?;
            if let Some(s) = snap {
                row.snapshot = Some(s.clone());
            }
            row.journal = journal.to_vec();
            Ok(())
        })
    }

    fn append_journal(&self, key: &GrainKey, epoch: u64, records: &[JournalRecord]) -> Stored<()> {
        self.fenced(key, epoch, |row| {
            check_order(row.tail(), records)?;
            row.journal.extend_from_slice(records);
            Ok(())
        })
    }

    fn put_reminder(&self, key: &GrainKey, epoch: u64, reminder: &ReminderRecord) -> Stored<()> {
        self.fenced(key, epoch, |row| {
            row.reminders.insert(reminder.reminder_id, reminder.clone());
            Ok(())
        })
    }

    fn ack_or_advance_reminder(
        &self, key: &GrainKey, epoch: u64, id: ReminderId, due: u64, next: Option<u64>,
    ) -> Stored<bool> {
        self.fenced(key, epoch, |row| {
            let Some(r) = row.reminders.get_mut(&id) else { return Ok(false) };
            if r.schedule.next_due_epoch_ms() != due {
                return Ok(false);
            }
            match (&mut r.schedule, next) {
                (_, None) => { row.reminders.remove(&id); }
                (ReminderSchedule::Repeating { next_due_epoch_ms, .. }, Some(t)) => {
                    if t < due { return Ok(false); }
                    *next_due_epoch_ms = t;
                }
                (_, Some(_)) => return Err(StorageError::CorruptData("one-shot reminder".into())),
            }
            Ok(true)
        })
    }

    fn cancel_reminder(
        &self, key: &GrainKey, epoch: u64, id: ReminderId, receipt: Option<&CancelReceipt<'_>>,
    ) -> Stored<bool> {
        self.fenced(key, epoch, |row| {
            let exists = row.reminders.contains_key(&id);
            if let Some(make_record) = receipt {
                let record = make_record(exists);
                check_order(row.tail(), std::slice::from_ref(&record))?;
                row.journal.push(record);
            }
            row.reminders.remove(&id);
            Ok(exists)
        })
    }

    fn list_shard_reminders(&self, shard: usize, count: usize)
        -> Stored<Vec<(GrainKey, ReminderRecord)>>
    {
        let mut found = Vec::new();
        if shard < count {
            for (key, row) in self.lock()?.iter() {
                if key.shard_index(count) == shard {
                    found.extend(row.reminders.values().map(|r| (key.clone(), r.clone())));
                }
            }
        }
        Ok(found)
    }

    fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Stored<()> {
        if branch.branch_id != branch.meta.branch_id {
            return Err(StorageError::CorruptData("branch provenance mismatch".into()));
        }
        let mut rows = self.lock()?;
        let row = rows.entry(key.clone()).or_default();
        if branch.origin_epoch < row.purged_at || row.sealed.contains(&branch.branch_id) {
            return Err(StorageError::BranchSealed);
        }
        row.branches.insert(branch.branch_id, branch.clone());
        Ok(())
    }

    fn list_branches(&self, key: &GrainKey) -> Stored<Vec<BranchRecord>> {
        Ok(self.lock()?.get(key).into_iter().flat_map(|r| r.branches.values().cloned()).collect())
    }

    fn merge_branches(
        &self, key: &GrainKey, epoch: u64, snap: Option<(&SnapshotRecord, u64)>,
        merged: &[BranchRecord],
    ) -> Stored<()> {
        let mut rows = self.lock()?;
        let Some(row) = rows.get_mut(key) else {
            return match snap {
                Some(_) => Err(stale(epoch, 0)),
                None if merged.is_empty() => Ok(()),
                None => Err(StorageError::BranchChanged),
            };
        };
        if snap.is_some() && (epoch == 0 || epoch != row.epoch) {
            return Err(stale(epoch, row.epoch));
        }
        if merged.iter().any(|b| row.branches.get(&b.branch_id) != Some(b)) {
            return Err(StorageError::BranchChanged);
        }
        if let Some((snapshot, prune)) = snap {
            row.save(epoch, snapshot, prune)?;
        }
        for b in merged {
            row.branches.remove(&b.branch_id);
            row.sealed.insert(b.branch_id);
        }
        Ok(())
    }

    fn has_state(&self, key: &GrainKey) -> Stored<bool> {
        Ok(self.lock()?.get(key).is_some_and(|r| r.snapshot.is_some() || !r.journal.is_empty()))
    }

    fn purge_grain(&self, key: &GrainKey) -> Stored<bool> {
        let mut rows = self.lock()?;
        let Some(row) = rows.get_mut(key) else { return Ok(false) };
        let epoch = next_epoch(row.epoch)?;
        let mut sealed = std::mem::take(&mut row.sealed);
        sealed.extend(row.branches.keys().copied());
        *row = Row { epoch, purged_at: epoch, sealed, ..Row::default() };
        Ok(true)
    }

    fn list_keys_by_type(&self, ty: &Atom, cursor: u64, limit: usize) -> Stored<ListKeysPage> {
        let rows = self.lock()?;
        let offset = usize::try_from(cursor).unwrap_or(usize::MAX);
        let mut iter = rows.keys().filter(|k| &k.grain_type == ty).skip(offset).peekable();
        let keys: Vec<_> = iter.by_ref().take(limit).cloned().collect();
        let next_cursor = (!keys.is_empty() && iter.peek().is_some())
            .then(|| cursor + keys.len() as u64);
        Ok(ListKeysPage { keys, next_cursor })
    }
}
```

There are two other places where checking and writing belong together.
Cancelling a reminder records whether it existed in the same operation
that removes it. Merging a branch checks the exact version the caller
read before sealing its ID, so a late update can't recreate it.

## Race a handoff, then wake the counter

Add these tests at the end of the file. The first gives two threads
different snapshots for the same successor epoch. The second registers
the store with a live node and lets the grain host perform its own writes.

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::{Arc, Barrier}, thread, time::Duration};
    use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
    use dreamvm::grain::{DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec};
    use dreamvm::grain::storage::{JournalTurnKind, SnapshotPayloadKind};

    #[test]
    fn only_one_handoff_commits() -> Stored<()> {
        let store = TrailStore::default();
        let key = GrainKey::from_static("trail", "ridge");
        let old = store.fence_bump_and_load(&key, 1)?.epoch;
        let new = old + 1;
        let turn = |turn_seq| JournalRecord::TurnStart {
            turn_seq, schema: 1, request_id: None, kind: JournalTurnKind::Call, payload: vec![1],
        };
        let end = JournalRecord::TurnCommit { turn_seq: 1, reply_bytes: vec![1] };
        store.append_journal(&key, old, &[turn(1), end])?;
        let start = Barrier::new(2);
        let handoff = |byte: u8| {
            let snap = SnapshotRecord {
                epoch: new, last_turn_seq: 1, schema: 1,
                payload_kind: SnapshotPayloadKind::OpaqueBytes,
                bytes: vec![byte], dedup_entries: vec![],
            };
            start.wait();
            store.fence_bump_and_snapshot_if_epoch(&key, old, new, 1, &snap)
        };
        let (a, b) = thread::scope(|s| {
            let a = s.spawn(|| handoff(10));
            let b = handoff(20);
            (a.join().unwrap(), b)
        });
        let winner = match (a, b) {
            (Ok(()), Err(e)) if e == stale(old, new) => 10,
            (Err(e), Ok(())) if e == stale(old, new) => 20,
            pair => panic!("unexpected handoff results: {pair:?}"),
        };
        assert_eq!(store.append_journal(&key, old, &[turn(2)]), Err(stale(old, new)));
        let recovered = store.fence_bump_and_load(&key, new + 1)?;
        assert_eq!(recovered.snapshot.unwrap().bytes, vec![winner]);
        assert!(recovered.journal.is_empty());
        Ok(())
    }

    struct Trail;

    impl GrainSpec for Trail {
        const GRAIN_TYPE: &'static str = "trail";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);
        type Key = String;
        type State = u64;
        type Call = ();
        type Reply = u64;
        type Cast = ();

        fn initial_state(_: &String) -> u64 { 0 }

        async fn handle_call(_: (), ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
            Ok(ctx.update(|count| {
                *count = count.saturating_add(1);
                *count
            }))
        }
    }

    #[test]
    fn another_worker_counts_the_next_hiker() -> Result<(), Box<dyn std::error::Error>> {
        let vm = Vm::start_blocking(VmConfig::new())?;
        let node = vm.node();
        let store = Arc::new(TrailStore::default());
        node.register_grain::<Trail>(store.clone())?;
        let trail = node.grain::<Trail>("ridge");
        let limit = Duration::from_secs(5);

        assert_eq!(trail.call_blocking((), limit)?, 1);
        let first = store.current_epoch(trail.key())?;
        node.grain_host().passivate_grain_blocking(trail.key(), limit)?;
        assert_eq!(node.grain_info().active_grains, 0);
        assert!(store.has_state(trail.key())?);

        assert_eq!(trail.call_blocking((), limit)?, 2);
        assert!(store.current_epoch(trail.key())? > first);
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        Ok(())
    }
}
```

Run `cargo test`. At the point where the node has zero active grains, the
store still holds the first crossing. The same address answers with two
because a new worker loaded that crossing under a higher epoch.

To take this test to disk, register an `FsWalGrainStore` opened on a
temporary directory. Stop the VM, drop every handle to the store, then open
that directory in a second VM before making the second call. That exercises
restart durability as well as passivation. A database adapter needs the same
atomic operations around its rows and a persistent `StoreId::Shared` for
all nodes that see those records. The [grain storage reference](../../reference/rust-sdk/grains.md)
describes the contract for those backends.
