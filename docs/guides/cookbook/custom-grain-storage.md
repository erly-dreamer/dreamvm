# Implement a custom grain store

Use this Rust host recipe to store Rust, Erlang, or Elixir grains in a backend you own.
Fence out old writers, replace history atomically, and test that a fresh worker restores the same key.

- [Map the adapter methods to storage operations](#map-the-adapter-methods-to-storage-operations)
- [Fence out an old writer](#fence-out-an-old-writer)
- [Refuse a newer schema and replace history atomically](#refuse-a-newer-schema-and-replace-history-atomically)
- [Page through keys and purge their state](#page-through-keys-and-purge-their-state)
- [Register the store and verify passivation](#register-the-store-and-verify-passivation)

## Map the adapter methods to storage operations

Implement `dreamvm::grain::storage::GrainStorageAdapter` in the Rust host
(`dreamvm = "0.1"`). A grain is addressed by type and key. Its current
worker, the *activation*, can be written in Rust, Erlang, or Elixir.

| Method group | Methods | What your backend must do together |
| --- | --- | --- |
| Fencing | `current_epoch`, `claim_fence`, `fence_bump_and_load`, `fence_bump_and_snapshot_if_epoch` | Read or claim the owner number (epoch). Load records with the new fence. At handoff, compare the expected fence, advance it, install the snapshot, and prune in one commit. |
| Snapshots and journals | `put_snapshot`, `append_journal`, `fence_bump_and_load_if_rewrite_needed`, `replace_snapshot_and_journal`, `put_branch`, `list_branches`, `merge_branches` | Preserve ordered turns under the writer's fence. A branch merge checks the exact records it read, applies the merge, and seals the consumed IDs. |
| Reminders | `put_reminder`, `ack_or_advance_reminder`, `cancel_reminder`, `list_shard_reminders` | Acknowledge only the expected due time. When cancellation includes a journal receipt, commit it with the removal. |
| Key management | `store_id`, `is_blocking_io`, `has_state`, `list_keys_by_type`, `purge_grain` | Identify the backing records, page through keys of one type, and retain the fence after deleting state. |

`Store` illustrates the key transaction patterns. A complete adapter must
implement the contract in the table, including the methods omitted from the
excerpts. In each row, `branches` holds separate histories written during a
network split, and `sealed` remembers consumed IDs so late writes cannot
reopen them. Reminders are durable timers that deliver a message to the grain.
An `Atom` is a BEAM symbolic name, used here to identify a grain type.

A mutex serializes changes in this process-local example. In a shared
database, use one transaction per operation and serialize competing claims
even on a missing key.

```rust
use dreamvm::grain::{GrainKey, ReminderId, StorageError};
use dreamvm::grain::storage::{
    BranchId, BranchRecord, GrainStorageAdapter, JournalRecord, ListKeysPage,
    LoadedGrainRecord, ReminderRecord, RewriteLoadOutcome, SnapshotRecord, StaleEpoch,
};
use dreamvm::process::Atom;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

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
struct Store {
    id: dreamvm::grain::storage::StoreId,
    rows: Mutex<Rows>,
}

impl Store {
    fn lock(&self) -> Result<MutexGuard<'_, Rows>, StorageError> {
        self.rows.lock().map_err(|_| StorageError::Io("store lock poisoned".into()))
    }
}
```

Return the same `id` on every `store_id()` call: allocate it once with
`StoreId::process_local()` for an in-memory store, or persist a random
`StoreId::Shared` value with your records for a shared database. Keep the
default `is_blocking_io() == true` for disk and network backends so blocking
I/O stays off scheduler and Tokio worker threads.

## Fence out an old writer

Put these methods in your adapter implementation. A claim accepts the same
positive epoch again, while a bump gives each new activation a strictly
higher epoch. Hold the lock from the comparison through the load.

```rust,ignore
fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError> {
    let mut rows = self.lock()?;
    let current = rows.get(key).map_or(0, |row| row.epoch);
    if epoch == 0 || epoch < current {
        return Err(StaleEpoch { attempted_epoch: epoch, current_epoch: current }.into());
    }
    rows.entry(key.clone()).or_default().epoch = epoch;
    Ok(())
}

fn fence_bump_and_load(
    &self, key: &GrainKey, min_next_epoch: u64,
) -> Result<LoadedGrainRecord, StorageError> {
    let mut rows = self.lock()?;
    let row = rows.entry(key.clone()).or_default();
    row.bump(min_next_epoch)
}
```

Keep the load beside the increment so the same operation can serve a schema
rewrite. Use checked addition even when the caller supplied a minimum epoch.

```rust,ignore
impl Row {
    fn bump(&mut self, minimum: u64) -> Result<LoadedGrainRecord, StorageError> {
        let next = self.epoch
            .checked_add(1)
            .ok_or_else(|| StorageError::CorruptData("epoch exhausted".into()))?;
        self.epoch = next.max(minimum);

        Ok(LoadedGrainRecord {
            epoch: self.epoch,
            snapshot: self.snapshot.clone(),
            journal: self.journal.clone(),
            reminders: self.reminders.values().cloned().collect(),
        })
    }
}
```

When the adapter returns `StorageError::StaleEpoch`, the grain caller receives
`GrainError::StaleEpoch` carrying both the attempted and current epochs.
Ordinary writes must match the current fence exactly, because only an ownership
operation may advance it.

## Refuse a newer schema and replace history atomically

During a rolling deploy, inspect the snapshot **and every retained turn
start** before claiming a key for rewrite. A newer record anywhere in that
history takes precedence over an older one.

```rust,ignore
fn fence_bump_and_load_if_rewrite_needed(
    &self, key: &GrainKey, target_schema: u32, min_next_epoch: u64,
) -> Result<RewriteLoadOutcome, StorageError> {
    let mut rows = self.lock()?;
    let Some(row) = rows.get_mut(key) else {
        return Ok(RewriteLoadOutcome::UpToDate);
    };
    let turns = row.journal.iter().filter_map(|record| match record {
        JournalRecord::TurnStart { schema, .. } => Some(*schema),
        _ => None,
    });
    let mut older = false;
    let mut newest = target_schema;
    for schema in row.snapshot.iter().map(|s| s.schema).chain(turns) {
        older |= schema < target_schema;
        newest = newest.max(schema);
    }

    if newest > target_schema {
        Ok(RewriteLoadOutcome::NewerSchema { found_schema: newest })
    } else if older {
        Ok(RewriteLoadOutcome::FencedForRewrite(row.bump(min_next_epoch)?))
    } else {
        Ok(RewriteLoadOutcome::UpToDate)
    }
}
```

When the host supplies the rewritten records, check the fence again. Validate
the entire replacement before changing either field. Passing `None` keeps
the existing snapshot and still replaces the entire journal.

```rust,ignore
fn replace_snapshot_and_journal(
    &self, key: &GrainKey, epoch: u64, snapshot: Option<&SnapshotRecord>,
    journal: &[JournalRecord],
) -> Result<(), StorageError> {
    let mut rows = self.lock()?;
    let row = rows.get_mut(key);
    let current = row.as_ref().map_or(0, |r| r.epoch);
    let Some(row) = row.filter(|r| epoch > 0 && epoch == r.epoch) else {
        return Err(StaleEpoch { attempted_epoch: epoch, current_epoch: current }.into());
    };
    let saved_seq = row.snapshot.as_ref().map(|s| s.last_turn_seq);
    if let Some(s) = snapshot
        && (s.epoch != epoch || saved_seq.is_some_and(|seq| seq > s.last_turn_seq))
    {
        return Err(StorageError::CorruptData("invalid replacement snapshot".into()));
    }

    let base = snapshot.map(|s| s.last_turn_seq).or(saved_seq);
    let mut tail = base.map(|seq| (seq, u32::MAX));
    for record in journal {
        if let JournalRecord::EffectCompletion { effect_idx, .. } = record
            && *effect_idx >= u32::MAX - 1
        {
            return Err(StorageError::CorruptData("reserved journal position".into()));
        }
        let (seq, step) = (record.turn_seq(), record.step_order());
        if let Some((last_seq, last_step)) = tail && (seq, step) <= (last_seq, last_step) {
            return Err(StorageError::NonMonotonicJournal {
                last_seq, last_step, attempted_seq: seq, attempted_step: step,
            });
        }
        tail = Some((seq, step));
    }

    if let Some(s) = snapshot {
        row.snapshot = Some(s.clone());
    }
    row.journal = journal.to_vec();
    Ok(())
}
```

Each effect sorts at `effect_idx + 1`, so the check rejects the two highest
indices to keep the final ordinal, `u32::MAX`, reserved for commit or abort.
In a database, commit those last two assignments in the same transaction.
If the process crashes midway through a rewrite, the next reader must see
one complete version of the history.

## Page through keys and purge their state

Start enumeration at zero and pass each returned cursor back to the same
adapter. This sorted map includes fence-only and branch-only rows. A zero
limit or an offset beyond the last key returns an empty final page.

```rust,ignore
fn list_keys_by_type(
    &self, grain_type: &Atom, cursor: u64, limit: usize,
) -> Result<ListKeysPage, StorageError> {
    let rows = self.lock()?;
    let offset = usize::try_from(cursor).unwrap_or(usize::MAX);
    let mut remaining = rows.keys()
        .filter(|key| &key.grain_type == grain_type)
        .skip(offset)
        .peekable();
    let keys: Vec<_> = remaining.by_ref().take(limit).cloned().collect();
    let next_cursor = if !keys.is_empty() && remaining.peek().is_some() {
        cursor.checked_add(keys.len() as u64)
    } else {
        None
    };
    Ok(ListKeysPage { keys, next_cursor })
}
```

Pause key creation for a complete traversal with offset cursors. Inserting a
key earlier in sort order between pages can cause a repeat or a missed key.

```rust,ignore
fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError> {
    let mut rows = self.lock()?;
    let Some(row) = rows.get_mut(key) else { return Ok(false) };
    let next = row.epoch.checked_add(1)
        .ok_or_else(|| StorageError::CorruptData("epoch exhausted".into()))?;
    let mut sealed = std::mem::take(&mut row.sealed);
    sealed.extend(row.branches.keys().copied());
    *row = Row {
        epoch: next,
        purged_at: next,
        sealed,
        ..Row::default()
    };
    Ok(true)
}
```

Purging twice leaves the payload empty both times. The tombstone still
counts as a stored key, so another purge returns `true` and advances its
fence again. In `put_branch`, reject a sealed ID or an origin epoch below
`purged_at` so a late branch write cannot resurrect deleted state.

## Register the store and verify passivation

Test your finished adapter with a grain that changes state on every call.
This counter journals each increment. Passivation stops its worker, so
the next increment has to recover the previous total.

```rust
use dreamvm::grain::{DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec};
use dreamvm::process::NoMessage;

struct Counter;

impl GrainSpec for Counter {
    const GRAIN_TYPE: &'static str = "stored_counter";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);
    type Key = String;
    type State = u64;
    type Call = ();
    type Reply = u64;
    type Cast = NoMessage;

    fn initial_state(_: &String) -> u64 { 0 }

    async fn handle_call(_: (), ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
        Ok(ctx.update(|value| {
            *value += 1;
            *value
        }))
    }
}
```

Run this test against a fresh instance of your adapter. Enable Tokio's
`macros` and `rt-multi-thread` features for the test. Registration accepts an
owned `Store` through `IntoGrainStore`. Here the test passes an `Arc<Store>`
so it can inspect the same records after the worker stops.

```rust,ignore
use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use std::{sync::Arc, time::Duration};

#[tokio::test(flavor = "multi_thread")]
async fn custom_store_recovers() -> Result<(), Box<dyn std::error::Error>> {
    let store = Arc::new(Store {
        id: dreamvm::grain::storage::StoreId::process_local(),
        rows: Mutex::default(),
    });
    let vm = Vm::start(VmConfig::new()).await?;
    let node = vm.node();
    let records = Arc::clone(&store);
    node.register_grain::<Counter>(store)?;
    let counter = node.grain::<Counter>("ridge");
    let limit = Duration::from_secs(5);

    assert_eq!(counter.call((), limit).await?, 1);
    let epoch = records.current_epoch(counter.key())?;
    counter.passivate(limit).await?;
    assert_eq!(node.grain_info().active_grains, 0);
    assert!(records.has_state(counter.key())?);

    assert_eq!(counter.call((), limit).await?, 2);
    assert!(records.current_epoch(counter.key())? > epoch);
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

The second call returns two under a higher epoch. To test restart durability
as well, close the VM and store, reopen the same database in a new VM, and
repeat the call. The [grain storage reference](../../reference/rust-sdk/grains.md)
covers the remaining adapter methods.
