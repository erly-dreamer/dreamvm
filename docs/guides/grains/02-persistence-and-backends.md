# 2. Persistence and backends

To recover a grain after a program restart, choose a **store** that keeps
its records on disk and a **durability mode** that determines when they're
saved. You'll put a counter on disk, restart it, and compare what a snapshot
and a journal recover after an interruption.

Start with the [trail counter from Chapter 1](01-what-is-a-grain.md). If
you're using Elixir or Erlang, you can make the same choice of snapshot or
journal and set `storage_dir` when you [register a BEAM grain](05-elixir-and-erlang-grains.md).
BEAM is the runtime model shared by Erlang and Elixir.

## Run the ridge counter twice

To keep snapshots across runs, leave the counter in `DurabilityMode::Snapshot`
and replace the in-memory store import and setup with the following.
Registration accepts an owned store through `IntoGrainStore`. If another
node in the same process needs to share it, you can also pass an `Arc<S>`
(a reference-counted shared handle to your store type `S`) directly.

```rust,ignore
use dreamvm::grain::FsWalGrainStore;

let store = FsWalGrainStore::open("trail-data")?;
node.register_grain::<TrailCounter>(store)?;
```

Just after the third hiker's `println!`, before `vm.stop()`, add a second
clean passivation so you know exactly which count was saved.

```rust
# use dreamvm::grain::{GrainError, GrainRef, GrainSpec};
# use std::time::Duration;
# async fn save<G: GrainSpec>(ridge: &GrainRef<G>, wait: Duration) -> Result<(), GrainError> {
ridge.passivate(wait).await?;
# Ok(())
# }
```

Starting with a new `trail-data` directory, run `cargo run --quiet` twice
from the same project directory. On the second run you'll see these totals.

```text
First hiker: 4
Second hiker: 5
Active counters: 0
Third hiker: 6
```

This time the first crossing of the morning brought the count to four. Even
the program that counted the first three hikers was gone. Its replacement
needed just the same directory, grain type, and trail key to pick up the tally.

## Decide what a reply promises

Suppose the sensor has heard "two" and the machine loses power before the
worker gets a quiet moment. With a persistent store, the following choices
give different answers when the ridge wakes. A **turn** is the handler's work
on one message.

| Choice | What survives the interruption? |
| --- | --- |
| `DurabilityMode::None` (the default) | The next worker starts with `initial_state`. Use this for a live tally you can rebuild. |
| `DurabilityMode::Snapshot` | Clean passivation saves the count, as does an explicit `ctx.persist().await?`. Recovery starts at the last successful snapshot. Crossings since then may already have received replies. |
| `DurabilityMode::Journal` | With the default options, each crossing commits to the journal before the reply. The worker restores its last snapshot, or starts at zero, then replays the following turns to recover the count. |

For a **write-through snapshot**, keep `Snapshot` and replace the body of
`handle_call` with the following code. Each successful reply now means the
new count has reached the store.

```rust
# use dreamvm::grain::{GrainCtx, GrainError, GrainSpec};
# async fn count<G: GrainSpec<State = u64>>(ctx: &GrainCtx<G>) -> Result<u64, GrainError> {
let total = ctx.update(|count| {
    *count = count.saturating_add(1);
    *count
});
ctx.persist().await?;
Ok(total)
# }
```

This writes the full state on each crossing. Make persistence the last step
that can fail in this handler because a successful snapshot stays saved even
if later work fails. If the sensor loses the reply, it still can't tell
whether its crossing was counted. For retriable events in journal mode, use
`call_with_id` and give each crossing its own `RequestId`. Retrying with the
same ID returns the saved reply while that crossing is in the grain's
deduplication history.

## Choose where the records live

| Store | When it fits |
| --- | --- |
| `InMemoryGrainStore::new()` | Wake the same key several times in a test. Keep the store value alive between wakes. Dropping its last owner drops the records. |
| `FsWalGrainStore::open("trail-data")` | Keep one program's trails on local disk. The write-ahead log (WAL) records changes in checksummed frames, syncs writes by default, and recovers from a torn final write on open. Share one open store per directory. |
| SQLite or another database behind `GrainStorageAdapter` | Use a database you operate when you can implement the grain storage transactions there. The SDK supplies the memory and filesystem stores. SQLite needs an application-provided adapter. |

Consider a worker with a slow disk write still in flight when its replacement
takes over the ridge. Each activation gets an **epoch**, a rising number for
that key. If the new worker has claimed epoch 8, the store rejects a write
presenting epoch 7 and DREAM stops the stale activation with
`GrainError::StaleEpoch`. The two workers never need to agree on the time.

For SQLite, claiming the next epoch and loading its records belong in one
transaction. Checking that epoch and writing a snapshot together with its
journal prune also belong in one transaction. Otherwise a delayed writer
can pass the check, lose ownership, then overwrite the new count.
The [custom grain storage recipe](../cookbook/custom-grain-storage.md)
shows how to fence writes by epoch, check stored schemas before a rewrite,
and verify that a fresh worker restores the count after passivation.

## Bound the work on the next wake

A busy trail might go all day without passivating. With journal durability,
DREAM periodically folds completed turns into one snapshot and prunes the
records it covers. To try a shorter replay window, use the original Chapter 1
handler and replace its `OPTIONS` declaration with this one.

```rust
# use dreamvm::grain::{DurabilityMode, GrainOptions};
# use std::time::Duration;
const OPTIONS: GrainOptions = GrainOptions::single()
    .durability(DurabilityMode::Journal)
    .max_journal_entries_before_snapshot(64)
    .idle_timeout(Some(Duration::from_secs(300)));
```

The default threshold is 512. A smaller threshold writes full snapshots more
often and leaves less work for recovery. Zero disables threshold-based
compaction. You can also call `ctx.persist().await?` at a natural boundary
such as closing the trail for the evening. In journal mode that asks for a
snapshot when the turn commits. If compaction hits a transient storage error,
the committed turn keeps its reply and DREAM retries the snapshot on a later
turn. The filesystem store can reclaim the superseded WAL bytes separately.

To interrupt a shift, replace the first `ridge.passivate(wait).await?;`
in `main` with `ridge.evict_without_passivate(wait)?;`. This synchronous
operation stops the worker and leaves its existing records in the store.
With the original handler and a fresh directory, the third hiker gets `1`
in snapshot mode because the worker stopped before saving. Run it again
with the journal options above and another fresh directory, and the third
hiker gets `3` because both earlier crossings were already committed.

If you intend to delete the ridge's saved history, `ridge.purge_persistent(wait)?`
evicts its worker and removes the persisted state, journal, and reminders.
Both eviction and purge can block. The example uses multithreaded Tokio.
On a single-threaded Tokio runtime, run either operation on
`tokio::task::spawn_blocking`.

Continue with [passivation, effects, and reminders](03-passivation-effects-and-reminders.md)
to wake a sleeping grain for scheduled work. When sensor messages change
shape, carry the same recovery test into [schema evolution](04-schema-evolution.md).
