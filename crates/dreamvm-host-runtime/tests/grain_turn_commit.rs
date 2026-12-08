//! How a Rust grain turn commits when its storage fails, is fenced or is slow.
//!
//! Faults and interleavings are placed with [`HookedStore`] hooks and channels. A
//! `recv_timeout` only bounds a hang; no outcome depends on it.

#![cfg(all(feature = "grains", feature = "tokio"))]

mod grain_support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::time::Duration;

use dreamvm_core_actor::grain::{
    DurabilityMode, FaultOp, FsWalGrainStore, GrainError, GrainKey, GrainOptions,
    GrainStorageAdapter, InMemoryGrainStore, JournalFilter, JournalRecord, JournalTurnKind,
    PartitionPolicy, ReentrancyPolicy, ReminderId, ReminderRecord, ReminderSchedule, RequestId,
    SnapshotPayloadKind, SnapshotRecord, StorageError,
};
use dreamvm_core_word::AtomTable;
use dreamvm_host_runtime::NoMessage;
use dreamvm_host_runtime::grain_host::{
    GrainCtx, GrainHost, GrainSpec, MergeFn, ReminderDelivery, SyncGrainCtx, SyncGrainSpec,
    decode_grain_bytes, encode_grain_bytes,
};

use grain_support::{
    At, HookedStore, crash_after, crash_after_snapshot, crashed, fail_oversized_fallback,
    fence_next_snapshot, one_shot, seed_reminder, stale_epoch, stored_reminders,
};

const HANG: Duration = Duration::from_secs(10);

/// A reminder time only a test's own tick reaches: a host on a Tokio runtime also ticks by
/// the real clock.
const FAR_OFF: u64 = 1 << 60;

/// A standalone host, which runs while its atom table is alive.
fn standalone_host() -> (Arc<AtomTable>, Arc<GrainHost>) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    (atoms, host)
}

fn count_records(
    store: &dyn GrainStorageAdapter,
    key: &GrainKey,
    wanted: fn(&JournalRecord) -> bool,
) -> usize {
    let journal = store.fence_bump_and_load(key, 1).expect("load").journal;
    journal.iter().filter(|record| wanted(record)).count()
}

/// Adds each call and cast to its total, and 100 for a reminder. `VARIANT` separates the
/// grain types of tests that need different options.
struct Tally<const VARIANT: u8>;

/// A cast that makes a sync [`Tally`] schedule a reminder due at 20 instead of adding.
const SCHEDULE: i64 = -1;

/// A call that adds 5 and ignores the result of the `persist` after it.
const IGNORED_PERSIST: i64 = -2;

/// Writes a snapshot after every journaled turn.
const COMPACTING: u8 = 0;
/// As [`COMPACTING`], without journaling casts.
const UNJOURNALED_CASTS: u8 = 1;
const PLAIN_JOURNAL: u8 = 2;
const SNAPSHOT: u8 = 3;
const VOLATILE: u8 = 4;
/// A journaled grain that runs on a branch in the minority.
const AVAILABLE: u8 = 5;

const fn tally_type(variant: u8) -> &'static str {
    match variant {
        COMPACTING => "tally_compacting",
        UNJOURNALED_CASTS => "tally_unjournaled_casts",
        PLAIN_JOURNAL => "tally_journal",
        SNAPSHOT => "tally_snapshot",
        VOLATILE => "tally_volatile",
        _ => "tally_available",
    }
}

const fn tally_options(variant: u8) -> GrainOptions {
    let journal = GrainOptions::single()
        .durability(DurabilityMode::Journal)
        .idle_timeout(None);
    match variant {
        COMPACTING => journal.max_journal_entries_before_snapshot(1),
        UNJOURNALED_CASTS => journal
            .max_journal_entries_before_snapshot(1)
            .journal_filter(JournalFilter::CallsAndRemindersOnly),
        PLAIN_JOURNAL => journal,
        SNAPSHOT => journal.durability(DurabilityMode::Snapshot),
        VOLATILE => journal.durability(DurabilityMode::None),
        _ => journal.partition(PartitionPolicy::Availability),
    }
}

const fn tally_merge(variant: u8) -> Option<MergeFn<i64>> {
    match variant {
        AVAILABLE => Some(|main, branch, _meta| {
            *main += branch;
            Ok(())
        }),
        _ => None,
    }
}

impl<const VARIANT: u8> SyncGrainSpec for Tally<VARIANT> {
    const GRAIN_TYPE: &'static str = tally_type(VARIANT);
    const OPTIONS: GrainOptions = tally_options(VARIANT);
    const MERGE: Option<MergeFn<i64>> = tally_merge(VARIANT);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = i64;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        if delta == IGNORED_PERSIST {
            ctx.update(|n| *n += 5);
            let _ = ctx.persist();
            return Ok(ctx.state(|n| *n));
        }
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }

    fn handle_cast(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        if delta == SCHEDULE {
            let schedule = ReminderSchedule::OneShot { due_epoch_ms: 20 };
            ctx.schedule_reminder("tick", schedule, Vec::new())?;
            return Ok(());
        }
        ctx.update(|n| *n += delta);
        Ok(())
    }

    fn on_reminder(_due: ReminderDelivery, ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        ctx.update(|n| *n += 100);
        Ok(())
    }
}

/// [`Tally`] as an async grain.
struct AsyncTally<const VARIANT: u8>;

impl<const VARIANT: u8> GrainSpec for AsyncTally<VARIANT> {
    const GRAIN_TYPE: &'static str = tally_type(VARIANT);
    const OPTIONS: GrainOptions = tally_options(VARIANT);
    const MERGE: Option<MergeFn<i64>> = tally_merge(VARIANT);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = i64;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
        if delta == IGNORED_PERSIST {
            ctx.update(|n| *n += 5);
            let _ = ctx.persist().await;
            return Ok(ctx.state(|n| *n));
        }
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }

    async fn handle_cast(delta: i64, ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
        ctx.update(|n| *n += delta);
        Ok(())
    }

    async fn on_reminder(_due: ReminderDelivery, ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
        ctx.update(|n| *n += 100);
        Ok(())
    }
}

/// A snapshot that prunes a turn's journal records carries the turn's receipt, so a crash
/// right after it neither loses the reply nor repeats the turn.
#[cfg(feature = "beam-core")]
#[test]
fn sync_receipts_survive_a_crash_after_the_compaction_snapshot() {
    use dreamvm_host_runtime::core_vm::VmIsolate;

    let dir = tempfile::tempdir().expect("tempdir");
    let open = || FsWalGrainStore::open(dir.path()).expect("open store");
    let key = GrainKey::from_static(tally_type(COMPACTING), "k");
    seed_reminder(&open(), &key, &one_shot(1, 10));

    {
        let vm = VmIsolate::new();
        let host = vm.grain_host();
        let store = HookedStore::new(open());
        host.register_sync_grain::<Tally<COMPACTING>>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<Tally<COMPACTING>>("k").expect("ref");
        crash_after_snapshot(&store);
        assert_eq!(grain.call_blocking_with_id(RequestId(7), 5, HANG), Ok(5));
    }
    {
        let vm = VmIsolate::new();
        let host = vm.grain_host();
        let store = HookedStore::new(open());
        host.register_sync_grain::<Tally<COMPACTING>>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<Tally<COMPACTING>>("k").expect("ref");
        assert_eq!(grain.call_blocking_with_id(RequestId(7), 5, HANG), Ok(5));
        // The reminder's turn commits, and the node crashes before acknowledging it.
        crash_after_snapshot(&store);
        assert_eq!(host.tick_due_reminders(10), 1);
        assert_eq!(stored_reminders(store.as_ref()).len(), 1);
    }
    let vm = VmIsolate::new();
    let host = vm.grain_host();
    let store = Arc::new(open());
    host.register_sync_grain::<Tally<COMPACTING>>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Tally<COMPACTING>>("k").expect("ref");
    assert_eq!(host.tick_due_reminders(10), 1, "delivered again");
    assert_eq!(grain.call_blocking(0, HANG), Ok(105), "each turn ran once");
    assert!(stored_reminders(store.as_ref()).is_empty());
}

/// As [`sync_receipts_survive_a_crash_after_the_compaction_snapshot`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_receipts_survive_a_crash_after_the_compaction_snapshot() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let key = GrainKey::from_static(tally_type(COMPACTING), "k");
    seed_reminder(store.as_ref(), &key, &one_shot(1, FAR_OFF));
    let start = || {
        let (atoms, host) = standalone_host();
        store.unhook();
        host.register_grain::<AsyncTally<COMPACTING>>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncTally<COMPACTING>>("k").expect("ref");
        (atoms, host, grain)
    };

    let first = start();
    crash_after_snapshot(&store);
    assert_eq!(first.2.call_with_id(RequestId(7), 5).await, Ok(5));

    let second = start();
    assert_eq!(second.2.call_with_id(RequestId(7), 5).await, Ok(5));
    let (acking_tx, mut acking) = tokio::sync::mpsc::unbounded_channel();
    store.hook(move |call| {
        if call.is(At::Before, FaultOp::AckReminder) {
            let _ = acking_tx.send(());
            return Err(crashed());
        }
        Ok(())
    });
    assert_eq!(second.1.tick_due_reminders(FAR_OFF), 1);
    acking.recv().await.expect("the reminder turn committed");

    let third = start();
    let loaded = store.inner.fence_bump_and_load(&key, 1).expect("load");
    assert!(loaded.journal.is_empty(), "the snapshot pruned the journal");
    let (acked_tx, mut acked) = tokio::sync::mpsc::unbounded_channel();
    store.hook(move |call| {
        if call.is(At::After, FaultOp::AckReminder) {
            let _ = acked_tx.send(());
        }
        Ok(())
    });
    assert_eq!(third.1.tick_due_reminders(FAR_OFF), 1, "delivered again");
    acked.recv().await.expect("acknowledged");
    assert_eq!(
        third.2.call(0, Duration::from_secs(5)).await,
        Ok(105),
        "each turn ran once"
    );
    assert!(stored_reminders(store.as_ref()).is_empty());
}

/// An activation fenced while it compacts stops; its committed turn is replayed from the
/// journal, and a retry of the call gets the journaled reply.
#[test]
fn sync_fenced_compaction_stops_the_activation_and_keeps_the_turn() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Tally<COMPACTING>>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Tally<COMPACTING>>("k").expect("ref");
    fence_next_snapshot(&store);
    let fenced = grain.call_blocking_with_id(RequestId(7), 5, HANG);
    assert!(
        matches!(fenced, Err(GrainError::StaleEpoch(_))),
        "{fenced:?}"
    );
    assert_eq!(host.info().stale_epoch_kills, 1);
    assert_eq!(grain.call_blocking_with_id(RequestId(7), 5, HANG), Ok(5));
    assert_eq!(grain.call_blocking(0, HANG), Ok(5));
}

/// As [`sync_fenced_compaction_stops_the_activation_and_keeps_the_turn`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_fenced_compaction_stops_the_activation_and_keeps_the_turn() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncTally<COMPACTING>>(store.clone())
        .expect("register");
    let grain = host.grain::<AsyncTally<COMPACTING>>("k").expect("ref");
    fence_next_snapshot(&store);
    let fenced = grain.call_with_id(RequestId(7), 5).await;
    assert!(
        matches!(fenced, Err(GrainError::StaleEpoch(_))),
        "{fenced:?}"
    );
    assert_eq!(host.info().stale_epoch_kills, 1);
    assert_eq!(grain.call_with_id(RequestId(7), 5).await, Ok(5));
    assert_eq!(grain.call(0, Duration::from_secs(5)).await, Ok(5));
}

/// When neither the reply nor the record replacing it can be written, the activation stops
/// without caching either, and the next one resumes the turn.
#[test]
fn sync_failed_oversized_fallback_stops_the_activation() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Tally<PLAIN_JOURNAL>>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Tally<PLAIN_JOURNAL>>("k").expect("ref");
    fail_oversized_fallback(&store);
    let failed = grain.call_blocking_with_id(RequestId(7), 5, HANG);
    assert!(failed.is_err(), "{failed:?}");
    store.unhook();
    assert_eq!(grain.call_blocking_with_id(RequestId(7), 5, HANG), Ok(5));
    assert_eq!(grain.call_blocking(0, HANG), Ok(5));
}

/// As [`sync_failed_oversized_fallback_stops_the_activation`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_failed_oversized_fallback_stops_the_activation() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncTally<PLAIN_JOURNAL>>(store.clone())
        .expect("register");
    let grain = host.grain::<AsyncTally<PLAIN_JOURNAL>>("k").expect("ref");
    fail_oversized_fallback(&store);
    let failed = grain.call_with_id(RequestId(7), 5).await;
    assert!(failed.is_err(), "{failed:?}");
    store.unhook();
    assert_eq!(grain.call_with_id(RequestId(7), 5).await, Ok(5));
    assert_eq!(grain.call(0, Duration::from_secs(5)).await, Ok(5));
}

/// Fail the first snapshot write, and report each one that succeeds.
fn fail_first_snapshot<S: GrainStorageAdapter>(
    store: &HookedStore<S>,
) -> tokio::sync::mpsc::UnboundedReceiver<()> {
    let (written_tx, written) = tokio::sync::mpsc::unbounded_channel();
    let failed = AtomicBool::new(false);
    store.hook(move |call| {
        if call.is(At::Before, FaultOp::PutSnapshot) && !failed.swap(true, Ordering::SeqCst) {
            return Err(StorageError::Io("disk full".into()));
        }
        if call.is(At::After, FaultOp::PutSnapshot) {
            let _ = written_tx.send(());
        }
        Ok(())
    });
    written
}

fn stored_snapshot(store: &dyn GrainStorageAdapter, key: &GrainKey) -> Option<(u64, i64)> {
    let snapshot = store.fence_bump_and_load(key, 1).expect("load").snapshot?;
    let state = decode_grain_bytes(&snapshot.bytes).expect("snapshot state");
    Some((snapshot.last_turn_seq, state))
}

/// A failed compaction is retried by the next turn to finish, journaled or not.
#[test]
fn sync_unjournaled_cast_retries_a_failed_compaction() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Tally<UNJOURNALED_CASTS>>(store.clone())
        .expect("register");
    let grain = host
        .sync_grain::<Tally<UNJOURNALED_CASTS>>("k")
        .expect("ref");
    let mut written = fail_first_snapshot(&store);
    assert_eq!(grain.call_blocking(5, HANG), Ok(5));
    assert!(written.try_recv().is_err(), "the first snapshot failed");
    grain.cast(2).expect("cast");
    written.blocking_recv().expect("the cast wrote a snapshot");
    assert_eq!(stored_snapshot(store.as_ref(), grain.key()), Some((2, 7)));
}

/// As [`sync_unjournaled_cast_retries_a_failed_compaction`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_unjournaled_cast_retries_a_failed_compaction() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncTally<UNJOURNALED_CASTS>>(store.clone())
        .expect("register");
    let grain = host
        .grain::<AsyncTally<UNJOURNALED_CASTS>>("k")
        .expect("ref");
    let mut written = fail_first_snapshot(&store);
    assert_eq!(grain.call(5, Duration::from_secs(5)).await, Ok(5));
    assert!(written.try_recv().is_err(), "the first snapshot failed");
    grain.cast(2).expect("cast");
    written.recv().await.expect("the cast wrote a snapshot");
    assert_eq!(stored_snapshot(store.as_ref(), grain.key()), Some((2, 7)));
}

static GATE_ENTERED: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);
static GATE_OPEN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);

/// Holds each caller until the test opens it.
struct Gate;

impl GrainSpec for Gate {
    const GRAIN_TYPE: &'static str = "undo_gate";
    const OPTIONS: GrainOptions = GrainOptions::single();

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    async fn handle_call((): (), _ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
        GATE_ENTERED.add_permits(1);
        GATE_OPEN.acquire().await.expect("gate").forget();
        Ok(())
    }
}

/// Adds its argument. A call with `true` then waits at the [`Gate`] and fails.
struct Interleaved;

impl GrainSpec for Interleaved {
    const GRAIN_TYPE: &'static str = "undo_interleaved";
    const OPTIONS: GrainOptions = GrainOptions::single().reentrancy(ReentrancyPolicy::Interleave);

    type Key = String;
    type State = i64;
    type Call = (i64, bool);
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    async fn handle_call(
        (delta, fails): (i64, bool),
        ctx: &GrainCtx<Self>,
    ) -> Result<i64, GrainError> {
        let total = ctx.update(|n| {
            *n += delta;
            *n
        });
        if fails {
            ctx.grain::<Gate>("g").call(()).await?;
            return Err(GrainError::HandoffFailed("refused".into()));
        }
        Ok(total)
    }
}

/// A failed turn restores the state it started from, unless another turn changed the state
/// meanwhile: that turn has already seen and built on the change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_turn_keeps_state_an_interleaved_turn_built_on() {
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<Gate>(store.clone())
        .expect("register gate");
    host.register_grain::<Interleaved>(store).expect("register");
    for (key, interleaved, left) in [("alone", false, 0), ("overlapped", true, 15)] {
        let grain = host.grain::<Interleaved>(key).expect("ref");
        let failing = tokio::spawn({
            let grain = grain.clone();
            async move { grain.call((10, true), Duration::from_secs(5)).await }
        });
        GATE_ENTERED.acquire().await.expect("entered").forget();
        if interleaved {
            assert_eq!(grain.call((5, false), Duration::from_secs(5)).await, Ok(15));
        }
        GATE_OPEN.add_permits(1);
        assert!(failing.await.expect("join").is_err());
        assert_eq!(
            grain.call((0, false), Duration::from_secs(5)).await,
            Ok(left),
            "{key}"
        );
    }
}

fn is_sync<T: Sync>(_: &T) {}

/// How often the effects of a [`NESTED_EFFECT`] call ran.
static EFFECT_RUNS: AtomicUsize = AtomicUsize::new(0);

/// Exercises what a handler can do with its context.
struct CtxProbe;

const NESTED_STATE: u8 = 0;
const NESTED_EFFECT: u8 = 1;
const DROPPED_EFFECT: u8 = 2;

impl GrainSpec for CtxProbe {
    const GRAIN_TYPE: &'static str = "turn_ctx_probe";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    type Key = String;
    type State = u64;
    type Call = u8;
    type Reply = u64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> u64 {
        0
    }

    async fn handle_call(probe: u8, ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
        is_sync(ctx);
        let run = || {
            EFFECT_RUNS.fetch_add(1, Ordering::SeqCst);
            Ok(1_u64)
        };
        match probe {
            NESTED_STATE => {
                let nested = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    ctx.state(|_| ctx.update(|n| *n += 1));
                }));
                let text = nested.expect_err("a nested borrow panics");
                let text = text
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or(text.downcast_ref::<&str>().copied());
                assert!(
                    text.is_some_and(|text| text.contains("reentrancy")),
                    "{text:?}"
                );
                // The outer borrow was released.
                Ok(ctx.update(|n| {
                    *n += 1;
                    *n
                }))
            }
            NESTED_EFFECT => {
                let outer: u64 = ctx
                    .effect_async(|| async {
                        ctx.now_ms().await?;
                        ctx.effect(run).await
                    })
                    .await?;
                let after: u64 = ctx.effect(run).await?;
                Ok(ctx.update(|n| {
                    *n += outer + after;
                    *n
                }))
            }
            DROPPED_EFFECT => {
                let (started_tx, started) = tokio::sync::oneshot::channel::<()>();
                tokio::select! {
                    never = ctx.effect_async(|| async move {
                        let _ = started_tx.send(());
                        std::future::pending::<Result<u64, GrainError>>().await
                    }) => return never,
                    _ = started => {}
                }
                ctx.effect(|| Ok(1)).await
            }
            _ => Ok(ctx.state(|n| *n)),
        }
    }
}

const fn is_effect(record: &JournalRecord) -> bool {
    matches!(record, JournalRecord::EffectCompletion { .. })
}

/// Using the state inside a state closure fails at once instead of waiting on itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nested_state_borrow_panics() {
    let (_atoms, host) = standalone_host();
    host.register_grain::<CtxProbe>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let grain = host.grain::<CtxProbe>("nested_state").expect("ref");
    assert_eq!(
        grain.call(NESTED_STATE, Duration::from_secs(5)).await,
        Ok(1)
    );
}

/// Effects inside an effect's operation are part of it: one record, which replay returns
/// without running anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nested_effect_is_part_of_the_outer_one() {
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<CtxProbe>(store.clone())
        .expect("register");
    let grain = host.grain::<CtxProbe>("nested_effect").expect("ref");
    let before = EFFECT_RUNS.load(Ordering::SeqCst);
    assert_eq!(
        grain.call(NESTED_EFFECT, Duration::from_secs(5)).await,
        Ok(2)
    );
    assert_eq!(count_records(store.as_ref(), grain.key(), is_effect), 2);
    let (_atoms, next) = standalone_host();
    next.register_grain::<CtxProbe>(store).expect("register");
    let grain = next.grain::<CtxProbe>("nested_effect").expect("ref");
    assert_eq!(
        grain.call(u8::MAX, Duration::from_secs(5)).await,
        Ok(2),
        "replayed"
    );
    assert_eq!(EFFECT_RUNS.load(Ordering::SeqCst), before + 2);
}

/// An effect dropped while its operation runs leaves nothing behind: the next one takes its
/// place in the journal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_effect_frees_its_place() {
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<CtxProbe>(store.clone())
        .expect("register");
    let grain = host.grain::<CtxProbe>("dropped_effect").expect("ref");
    assert_eq!(
        grain.call(DROPPED_EFFECT, Duration::from_secs(5)).await,
        Ok(1)
    );
    assert_eq!(count_records(store.as_ref(), grain.key(), is_effect), 1);
}

/// Uses every storage operation of a context in one turn.
struct DiskUser;

impl GrainSpec for DiskUser {
    const GRAIN_TYPE: &'static str = "turn_disk_user";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = bool;
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    async fn handle_call((): (), ctx: &GrainCtx<Self>) -> Result<bool, GrainError> {
        ctx.now_ms().await?;
        ctx.effect(|| Ok(1_u64)).await?;
        ctx.persist().await?;
        let schedule = ReminderSchedule::OneShot {
            due_epoch_ms: u64::MAX,
        };
        let id = ctx.schedule_reminder("later", schedule, Vec::new()).await?;
        ctx.cancel_reminder(id).await
    }
}

/// Every storage write waits for another task of the same single-threaded runtime, so each
/// one must run off the runtime's thread.
#[tokio::test(flavor = "current_thread")]
async fn storage_writes_leave_a_single_threaded_runtime_running() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = HookedStore::new(FsWalGrainStore::open(dir.path()).expect("open store"));
    let (_atoms, host) = standalone_host();
    host.register_grain::<DiskUser>(store.clone())
        .expect("register");
    let (ask, mut asked) = tokio::sync::mpsc::unbounded_channel::<mpsc::Sender<()>>();
    let other = tokio::spawn(async move {
        let mut writes = 0;
        while let Some(resume) = asked.recv().await {
            writes += 1;
            let _ = resume.send(());
        }
        writes
    });
    store.hook(move |call| {
        if call.at == At::Before {
            let (resume, resumed) = mpsc::channel();
            let _ = ask.send(resume);
            resumed
                .recv_timeout(HANG)
                .map_err(|_| StorageError::Io("the runtime's thread is blocked".into()))?;
        }
        Ok(())
    });
    let grain = host.grain::<DiskUser>("d").expect("ref");
    assert_eq!(grain.call((), Duration::from_secs(5)).await, Ok(true));
    store.unhook();
    assert!(other.await.expect("join") >= 5);
}

/// A [`Tally`] with a reminder whose turn committed and whose acknowledgement failed, so the
/// next tick only acknowledges it.
fn unacknowledged_reminder(
    schedule: ReminderSchedule,
) -> (
    Arc<AtomTable>,
    Arc<GrainHost>,
    Arc<HookedStore<InMemoryGrainStore>>,
    GrainKey,
) {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let key = GrainKey::from_static(tally_type(PLAIN_JOURNAL), "k");
    let reminder = ReminderRecord {
        schedule,
        ..one_shot(1, 0)
    };
    seed_reminder(store.as_ref(), &key, &reminder);
    let (atoms, host) = standalone_host();
    host.register_sync_grain::<Tally<PLAIN_JOURNAL>>(store.clone())
        .expect("register");
    store.hook(|call| {
        if call.is(At::Before, FaultOp::AckReminder) {
            return Err(StorageError::Io("acknowledgement failed".into()));
        }
        Ok(())
    });
    assert_eq!(host.tick_due_reminders(10), 1);
    store.unhook();
    (atoms, host, store, key)
}

const EVERY_10: ReminderSchedule = ReminderSchedule::Repeating {
    next_due_epoch_ms: 10,
    interval_ms: 10,
};

/// A late acknowledgement of one occurrence neither consumes nor moves the reminder once a
/// later occurrence is stored, and does not bring back a cancelled one.
#[test]
fn a_late_acknowledgement_leaves_later_reminder_changes_alone() {
    let rescheduled = ReminderRecord {
        schedule: ReminderSchedule::Repeating {
            next_due_epoch_ms: 50,
            interval_ms: 10,
        },
        ..one_shot(1, 0)
    };
    for change in [Some(rescheduled), None] {
        let (_atoms, host, store, key) = unacknowledged_reminder(EVERY_10);
        let epoch = store.current_epoch(&key).expect("epoch");
        // Change the stored reminder after the acknowledgement was claimed and before it is
        // written.
        let raced = Arc::new(AtomicBool::new(false));
        store.hook({
            let (raced, change, key) = (Arc::clone(&raced), change.clone(), key.clone());
            let store = Arc::downgrade(&store);
            move |call| {
                if call.is(At::Before, FaultOp::AckReminder) && !raced.swap(true, Ordering::SeqCst)
                {
                    let store = store.upgrade().expect("store");
                    match &change {
                        Some(reminder) => store.inner.put_reminder(&key, epoch, reminder)?,
                        None => {
                            store
                                .inner
                                .cancel_reminder(&key, epoch, ReminderId(1), None)?;
                        }
                    }
                }
                Ok(())
            }
        });
        assert_eq!(host.tick_due_reminders(11), 0, "only acknowledges");
        assert!(raced.load(Ordering::SeqCst));
        assert_eq!(
            stored_reminders(store.as_ref()),
            Vec::from_iter(change.clone())
        );
    }
}

/// Cancels its reminder when called.
struct Canceller;

impl SyncGrainSpec for Canceller {
    const GRAIN_TYPE: &'static str = "reminder_canceller";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    type Key = String;
    type State = u64;
    type Call = bool;
    type Reply = u64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> u64 {
        0
    }

    fn handle_call(cancel: bool, ctx: &SyncGrainCtx<Self>) -> Result<u64, GrainError> {
        if cancel {
            ctx.cancel_reminder(ReminderId(1))?;
        }
        Ok(ctx.state(|runs| *runs))
    }

    fn on_reminder(_due: ReminderDelivery, ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        ctx.update(|runs| *runs += 1);
        Ok(())
    }
}

/// A grain cancels its repeating reminder while a tick is acknowledging an occurrence of
/// it: the reminder stays cancelled.
#[test]
fn a_reminder_cancelled_during_an_acknowledgement_stays_cancelled() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let key = GrainKey::from_static(Canceller::GRAIN_TYPE, "k");
    let reminder = ReminderRecord {
        schedule: EVERY_10,
        ..one_shot(1, 0)
    };
    seed_reminder(store.as_ref(), &key, &reminder);
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Canceller>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Canceller>("k").expect("ref");
    store.hook(|call| {
        if call.is(At::Before, FaultOp::AckReminder) {
            return Err(StorageError::Io("acknowledgement failed".into()));
        }
        Ok(())
    });
    assert_eq!(host.tick_due_reminders(10), 1);

    let (entered_tx, entered) = mpsc::channel();
    let (resume, resumed) = mpsc::channel::<()>();
    let resumed = Mutex::new(Some(resumed));
    store.hook(move |call| {
        if call.is(At::Before, FaultOp::AckReminder)
            && let Some(resumed) = resumed.lock().unwrap().take()
        {
            let _ = entered_tx.send(());
            let _ = resumed.recv_timeout(HANG);
        }
        Ok(())
    });
    let acknowledging = std::thread::spawn({
        let host = Arc::clone(&host);
        move || host.tick_due_reminders(11)
    });
    entered
        .recv_timeout(HANG)
        .expect("the tick is acknowledging");
    let (calling_tx, calling) = mpsc::channel();
    let cancelling = std::thread::spawn({
        let grain = grain.clone();
        move || {
            let _ = calling_tx.send(());
            grain.call_blocking(true, HANG)
        }
    });
    calling.recv_timeout(HANG).expect("the cancel is under way");
    resume.send(()).expect("resume");
    acknowledging.join().expect("tick");
    assert_eq!(cancelling.join().expect("cancel"), Ok(1));
    assert!(stored_reminders(store.as_ref()).is_empty());
    assert_eq!(host.tick_due_reminders(1_000), 0);
    assert_eq!(grain.call_blocking(false, HANG), Ok(1));
}

/// A reminder due while the node is in the minority changes no branch, and runs on the main
/// copy once the node is back in the majority.
#[test]
fn sync_minority_reminder_waits_for_the_majority() {
    let store = Arc::new(InMemoryGrainStore::new());
    let key = GrainKey::from_static(tally_type(AVAILABLE), "k");
    let reminder = one_shot(1, 10);
    seed_reminder(store.as_ref(), &key, &reminder);
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Tally<AVAILABLE>>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Tally<AVAILABLE>>("k").expect("ref");
    host.quorum().set_voters(3, 2);
    assert_eq!(grain.call_blocking(1, HANG), Ok(1));
    host.quorum().set_voters(3, 1);
    host.tick_due_reminders(10);
    assert_eq!(grain.call_blocking(0, HANG), Ok(0), "the branch is empty");
    assert_eq!(stored_reminders(store.as_ref()), [reminder]);
    host.quorum().set_voters(3, 2);
    assert_eq!(host.tick_due_reminders(11), 1, "armed again");
    assert_eq!(grain.call_blocking(0, HANG), Ok(101));
    assert!(stored_reminders(store.as_ref()).is_empty());
}

/// As [`sync_minority_reminder_waits_for_the_majority`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_minority_reminder_waits_for_the_majority() {
    let store = Arc::new(InMemoryGrainStore::new());
    let key = GrainKey::from_static(tally_type(AVAILABLE), "k");
    let reminder = one_shot(1, FAR_OFF);
    seed_reminder(store.as_ref(), &key, &reminder);
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncTally<AVAILABLE>>(store.clone())
        .expect("register");
    let grain = host.grain::<AsyncTally<AVAILABLE>>("k").expect("ref");
    host.quorum().set_voters(3, 2);
    assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(1));
    host.quorum().set_voters(3, 1);
    // The grain is running, so each call queues behind the reminder sent before it.
    host.tick_due_reminders(FAR_OFF);
    assert_eq!(
        grain.call(0, Duration::from_secs(5)).await,
        Ok(0),
        "the branch is empty"
    );
    assert_eq!(stored_reminders(store.as_ref()), [reminder]);
    host.quorum().set_voters(3, 2);
    assert_eq!(host.tick_due_reminders(FAR_OFF + 1), 1, "armed again");
    assert_eq!(grain.call(0, Duration::from_secs(5)).await, Ok(101));
    assert!(stored_reminders(store.as_ref()).is_empty());
}

/// A reminder is acknowledged once its turn finishes, whatever the grain stores.
fn unjournaled_reminder_is_acknowledged<const VARIANT: u8>() {
    let store = Arc::new(InMemoryGrainStore::new());
    let key = GrainKey::from_static(tally_type(VARIANT), "k");
    seed_reminder(store.as_ref(), &key, &one_shot(1, 10));
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Tally<VARIANT>>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Tally<VARIANT>>("k").expect("ref");
    assert_eq!(host.tick_due_reminders(10), 1);
    assert!(stored_reminders(store.as_ref()).is_empty());
    assert_eq!(host.tick_due_reminders(11), 0);
    grain.cast(SCHEDULE).expect("schedule");
    assert_eq!(stored_reminders(store.as_ref()).len(), 1);
    assert_eq!(host.tick_due_reminders(20), 1);
    assert!(stored_reminders(store.as_ref()).is_empty());
    assert_eq!(grain.call_blocking(0, HANG), Ok(200));
}

#[test]
fn reminders_of_grains_without_a_journal_are_acknowledged() {
    unjournaled_reminder_is_acknowledged::<SNAPSHOT>();
    unjournaled_reminder_is_acknowledged::<VOLATILE>();
}

/// Schema 1 counted whole units; schema 2 counts hundredths.
struct Cents;

impl SyncGrainSpec for Cents {
    const GRAIN_TYPE: &'static str = "cold_rewrite_cents";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Journal)
        .schema(2);

    type Key = String;
    type State = u64;
    type Call = u64;
    type Reply = u64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> u64 {
        0
    }

    fn handle_call(add: u64, ctx: &SyncGrainCtx<Self>) -> Result<u64, GrainError> {
        Ok(ctx.update(|total| {
            *total += add;
            *total
        }))
    }

    fn upcast(_from_schema: u32, raw: &[u8]) -> Result<Vec<u8>, GrainError> {
        encode_grain_bytes(&(decode_grain_bytes::<u64>(raw)? * 100))
    }

    fn upcast_entry(from_schema: u32, raw: &[u8]) -> Result<Vec<u8>, GrainError> {
        Self::upcast(from_schema, raw)
    }
}

/// A grain of `schema` holding `total` in its snapshot, or in one journaled call.
fn seed_cents(store: &InMemoryGrainStore, id: &str, schema: u32, total: u64, journal_only: bool) {
    let key = cents_key(id);
    let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
    let bytes = encode_grain_bytes(&total).expect("encode");
    if journal_only {
        let turn = [
            JournalRecord::TurnStart {
                turn_seq: 1,
                schema,
                request_id: None,
                kind: JournalTurnKind::Call,
                payload: bytes.clone(),
            },
            JournalRecord::TurnCommit {
                turn_seq: 1,
                reply_bytes: bytes,
            },
        ];
        store.append_journal(&key, epoch, &turn).expect("journal");
    } else {
        let snapshot = SnapshotRecord {
            epoch,
            last_turn_seq: 1,
            schema,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes,
            dedup_entries: Vec::new(),
        };
        store
            .put_snapshot(&key, epoch, &snapshot, 1)
            .expect("snapshot");
    }
}

fn cents_key(id: &str) -> GrainKey {
    GrainKey::from_type_str(Cents::GRAIN_TYPE, id.as_bytes()).expect("key")
}

/// A rewrite converts stored grains of an older schema, journal-only ones included, and
/// does not fence a grain that needs no conversion.
#[test]
fn rewrite_fences_only_the_grains_it_converts() {
    let store = Arc::new(InMemoryGrainStore::new());
    seed_cents(&store, "current", 2, 700, false);
    seed_cents(&store, "journal", 1, 3, true);
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Cents>(store.clone())
        .expect("register");
    let epoch = |id| store.current_epoch(&cents_key(id));
    let (current, journal) = (epoch("current"), epoch("journal"));
    assert_eq!(host.rewrite_grain_type(Cents::GRAIN_TYPE), Ok(1));
    assert_eq!(epoch("current"), current);
    assert!(epoch("journal") > journal);
    assert_eq!(host.rewrite_grain_type(Cents::GRAIN_TYPE), Ok(0));
    for (id, total) in [("current", 700), ("journal", 300)] {
        let grain = host.sync_grain::<Cents>(id).expect("ref");
        assert_eq!(grain.call_blocking(0, HANG), Ok(total), "{id}");
    }
}

/// A rewrite reports a grain it cannot convert, leaving that grain as it was.
#[test]
fn rewrite_reports_a_grain_of_a_newer_schema() {
    let store = Arc::new(InMemoryGrainStore::new());
    seed_cents(&store, "newer", 3, 1, false);
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Cents>(store.clone())
        .expect("register");
    let epoch = store.current_epoch(&cents_key("newer"));
    let refused = host.rewrite_grain_type(Cents::GRAIN_TYPE);
    assert!(
        matches!(refused, Err(GrainError::NewerSchema { .. })),
        "{refused:?}"
    );
    assert_eq!(store.current_epoch(&cents_key("newer")), epoch);
}

/// A grain called while it is being rewritten wakes after the rewrite, from what it wrote.
#[test]
fn a_wake_waits_for_the_rewrite_of_its_grain() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    seed_cents(&store.inner, "busy", 1, 3, false);
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Cents>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Cents>("busy").expect("ref");
    let events = Arc::new(Mutex::new(Vec::new()));
    let call = Arc::new(Mutex::new(None));
    store.hook({
        let (events, call) = (Arc::clone(&events), Arc::clone(&call));
        move |op| {
            if op.is(At::Before, FaultOp::ReplaceSnapshotAndJournal) {
                // Call the grain while its rewrite is between loading and writing.
                let (calling_tx, calling) = mpsc::channel();
                let grain = grain.clone();
                *call.lock().unwrap() = Some(std::thread::spawn(move || {
                    let _ = calling_tx.send(());
                    grain.call_blocking(1, HANG)
                }));
                let _ = calling.recv_timeout(HANG);
            }
            if op.at == At::After {
                events.lock().unwrap().push(op.op);
            }
            Ok(())
        }
    });
    assert_eq!(host.rewrite_grain_type(Cents::GRAIN_TYPE), Ok(1));
    let call = call.lock().unwrap().take().expect("called");
    assert_eq!(call.join().expect("join"), Ok(301));
    assert_eq!(
        events.lock().unwrap()[..2],
        [
            FaultOp::ReplaceSnapshotAndJournal,
            FaultOp::FenceBumpAndLoad
        ]
    );
    store.unhook();
}

/// A handler that ignores the fence its `persist` found still fails: its activation stopped.
#[test]
fn sync_turn_of_a_fenced_activation_does_not_succeed() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Tally<SNAPSHOT>>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Tally<SNAPSHOT>>("k").expect("ref");
    fence_next_snapshot(&store);
    let fenced = grain.call_blocking(IGNORED_PERSIST, HANG);
    assert!(
        matches!(fenced, Err(GrainError::StaleEpoch(_))),
        "{fenced:?}"
    );
    assert_eq!(grain.call_blocking(0, HANG), Ok(0), "nothing was stored");
    assert_eq!(grain.call_blocking(IGNORED_PERSIST, HANG), Ok(5));
}

/// As [`sync_turn_of_a_fenced_activation_does_not_succeed`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_turn_of_a_fenced_activation_does_not_succeed() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncTally<SNAPSHOT>>(store.clone())
        .expect("register");
    let grain = host.grain::<AsyncTally<SNAPSHOT>>("k").expect("ref");
    fence_next_snapshot(&store);
    let fenced = grain.call(IGNORED_PERSIST, Duration::from_secs(5)).await;
    assert!(
        matches!(fenced, Err(GrainError::StaleEpoch(_))),
        "{fenced:?}"
    );
    assert_eq!(
        grain.call(0, Duration::from_secs(5)).await,
        Ok(0),
        "nothing was stored"
    );
    assert_eq!(
        grain.call(IGNORED_PERSIST, Duration::from_secs(5)).await,
        Ok(5)
    );
}

/// A grain without durability that another node took over neither writes a reminder nor
/// fences the activation that replaced it, even if it had written none before.
#[test]
fn a_superseded_volatile_activation_writes_no_reminder() {
    for (scheduled, acknowledges) in [(false, false), (true, false), (true, true)] {
        let store = Arc::new(InMemoryGrainStore::new());
        let start = || {
            let (atoms, host) = standalone_host();
            host.register_sync_grain::<Tally<VOLATILE>>(store.clone())
                .expect("register");
            let grain = host.sync_grain::<Tally<VOLATILE>>("k").expect("ref");
            assert_eq!(grain.call_blocking(1, HANG), Ok(1));
            (atoms, host, grain)
        };
        let (_old_atoms, old, old_grain) = start();
        if scheduled {
            old_grain.cast(SCHEDULE).expect("schedule");
        }
        let stored = stored_reminders(store.as_ref());
        assert_eq!(stored.len(), usize::from(scheduled));
        let old_fence = store.current_epoch(old_grain.key());

        let (_new_atoms, new, new_grain) = start();
        let fence = store.current_epoch(old_grain.key());
        assert!(fence > old_fence, "{fence} after {old_fence}");
        if acknowledges {
            assert_eq!(old.tick_due_reminders(20), 1);
        } else {
            let _ = old_grain.cast(SCHEDULE);
        }
        assert_eq!(old.info().stale_epoch_kills, 1);
        assert_eq!(stored_reminders(store.as_ref()), stored);
        assert_eq!(store.current_epoch(old_grain.key()), fence);

        new_grain.cast(SCHEDULE).expect("schedule");
        assert_eq!(new_grain.call_blocking(0, HANG), Ok(1), "still running");
        assert_eq!(new.info().stale_epoch_kills, 0);
    }
}

/// Admitting a turn in the minority reads the grain's fence off the runtime's thread.
#[tokio::test(flavor = "current_thread")]
async fn minority_admission_leaves_a_single_threaded_runtime_running() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncTally<AVAILABLE>>(store.clone())
        .expect("register");
    let grain = host.grain::<AsyncTally<AVAILABLE>>("k").expect("ref");
    host.quorum().set_voters(3, 2);
    assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(1));

    let (ask, mut asked) = tokio::sync::mpsc::unbounded_channel::<mpsc::Sender<()>>();
    let other = tokio::spawn(async move {
        while let Some(resume) = asked.recv().await {
            let _ = resume.send(());
        }
    });
    let reads = Arc::new(Mutex::new(Vec::new()));
    store.hook_epoch_reads({
        let reads = Arc::clone(&reads);
        move || {
            let (resume, resumed) = mpsc::channel();
            let _ = ask.send(resume);
            let progressed = resumed.recv_timeout(HANG).is_ok();
            reads.lock().unwrap().push(progressed);
        }
    });
    host.quorum().set_voters(3, 1);
    assert_eq!(
        grain.call(2, Duration::from_secs(5)).await,
        Ok(2),
        "the branch"
    );
    assert_eq!(
        grain.call(2, Duration::from_secs(5)).await,
        Ok(4),
        "the branch"
    );
    let reads = reads.lock().unwrap().clone();
    assert!(!reads.is_empty() && reads.iter().all(|ok| *ok), "{reads:?}");
    other.abort();
}

/// Holds one storage write of a [`Dropper`] until its handler, which drops it, lets it go on.
struct Stall {
    reached: tokio::sync::Notify,
    settled: tokio::sync::Notify,
    resume: Mutex<mpsc::Sender<()>>,
}

impl Stall {
    /// Drop `write` once it has reached the store.
    async fn drop_write<T>(&self, write: impl Future<Output = T>) {
        tokio::select! {
            _ = write => panic!("the write is held"),
            () = self.reached.notified() => {}
        }
    }

    fn resume(&self) {
        let _ = self.resume.lock().unwrap().send(());
    }
}

/// The stalls of running tests.
static STALLS: LazyLock<Mutex<HashMap<GrainKey, Arc<Stall>>>> = LazyLock::new(Mutex::default);

/// When the storage job of a held write has settled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Settles {
    Written,
    /// Its effect record is written as well.
    Recorded,
    /// Its effect record is lost, as in a crash.
    Unrecorded,
}

/// Hold the first `op` of grain `key` in `store`.
fn stall_write(
    store: &HookedStore<InMemoryGrainStore>,
    key: &GrainKey,
    op: FaultOp,
    settles: Settles,
) -> Arc<Stall> {
    let (resume, resumed) = mpsc::channel();
    let stall = Arc::new(Stall {
        reached: tokio::sync::Notify::new(),
        settled: tokio::sync::Notify::new(),
        resume: Mutex::new(resume),
    });
    STALLS
        .lock()
        .unwrap()
        .insert(key.clone(), Arc::clone(&stall));
    let held = Arc::clone(&stall);
    let resumed = Mutex::new(resumed);
    let reached = AtomicBool::new(false);
    let settled = AtomicBool::new(false);
    store.hook(move |call| {
        if call.is(At::Before, op) && !reached.swap(true, Ordering::SeqCst) {
            held.reached.notify_one();
            let _ = resumed.lock().unwrap().recv_timeout(HANG);
        }
        let effect = call.op == FaultOp::AppendJournal && call.records.iter().any(is_effect);
        let settles_here = match settles {
            Settles::Written => call.is(At::After, op),
            Settles::Recorded => effect && call.at == At::After,
            Settles::Unrecorded => effect && call.at == At::Before,
        };
        if settles_here && !settled.swap(true, Ordering::SeqCst) {
            held.settled.notify_one();
            if settles == Settles::Unrecorded {
                return Err(crashed());
            }
        }
        Ok(())
    });
    stall
}

const PERSIST: u8 = 0;
const SCHEDULE_LATER: u8 = 1;
const CANCEL: u8 = 2;

/// Drops the storage write its [`Stall`] holds and returns success. Without a stall, it
/// waits for its writes.
struct Dropper<const JOURNAL: bool>;

impl<const JOURNAL: bool> GrainSpec for Dropper<JOURNAL> {
    const GRAIN_TYPE: &'static str = if JOURNAL {
        "dropper_journal"
    } else {
        "dropper_snapshot"
    };
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(if JOURNAL {
            DurabilityMode::Journal
        } else {
            DurabilityMode::Snapshot
        })
        .idle_timeout(None);

    type Key = String;
    type State = i64;
    type Call = u8;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    async fn handle_call(op: u8, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
        let stall = STALLS.lock().unwrap().remove(ctx.key());
        let later = ReminderSchedule::OneShot {
            due_epoch_ms: FAR_OFF,
        };
        match op {
            PERSIST => {
                let stall = stall.expect("stall");
                ctx.update(|n| *n = 10);
                stall.drop_write(ctx.persist()).await;
                ctx.update(|n| *n = 20);
                let mut newer = std::pin::pin!(ctx.persist());
                let overtaken = tokio::time::timeout(Duration::from_millis(50), &mut newer).await;
                assert!(overtaken.is_err(), "the dropped write settles first");
                stall.resume();
                newer.await?;
            }
            SCHEDULE_LATER => {
                ctx.update(|n| *n += 1);
                let write = ctx.schedule_reminder("later", later, Vec::new());
                if let Some(stall) = stall {
                    stall.drop_write(write).await;
                    stall.resume();
                } else {
                    write.await?;
                }
            }
            CANCEL => {
                ctx.update(|n| *n += 1);
                let stall = stall.expect("stall");
                stall.drop_write(ctx.cancel_reminder(ReminderId(1))).await;
                stall.resume();
            }
            _ => {}
        }
        Ok(ctx.state(|n| *n))
    }
}

/// A `persist` dropped mid-write still finishes before a later one starts, so the older
/// state never replaces the newer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_persist_never_replaces_a_newer_one() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<Dropper<false>>(store.clone())
        .expect("register");
    let grain = host.grain::<Dropper<false>>("persist").expect("ref");
    stall_write(&store, grain.key(), FaultOp::PutSnapshot, Settles::Written);
    assert_eq!(grain.call(PERSIST, Duration::from_secs(5)).await, Ok(20));
    let stored = stored_snapshot(store.as_ref(), grain.key()).expect("snapshot");
    assert_eq!(stored.1, 20);
}

/// A journaled turn that drops `schedule_reminder` mid-write fails and stops its activation.
/// The next one resumes the turn with the same reminder ID, whether or not the journal got
/// the operation's result, so one reminder exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_journaled_schedule_resumes_with_the_same_reminder() {
    for (id, settles) in [
        ("recorded", Settles::Recorded),
        ("unrecorded", Settles::Unrecorded),
    ] {
        let store = HookedStore::new(InMemoryGrainStore::new());
        let (_atoms, host) = standalone_host();
        host.register_grain::<Dropper<true>>(store.clone())
            .expect("register");
        let grain = host.grain::<Dropper<true>>(id).expect("ref");
        let stall = stall_write(&store, grain.key(), FaultOp::PutReminder, settles);
        let dropped = grain.call_with_id(RequestId(7), SCHEDULE_LATER).await;
        assert!(dropped.is_err(), "{id}: {dropped:?}");
        stall.settled.notified().await;
        let stored = stored_reminders(store.as_ref());
        assert_eq!(stored.len(), 1, "{id}");

        let resumed = grain.call_with_id(RequestId(7), SCHEDULE_LATER).await;
        assert_eq!(resumed, Ok(1), "{id}");
        assert_eq!(stored_reminders(store.as_ref()), stored, "{id}");
        assert_eq!(host.tick_due_reminders(FAR_OFF), 1, "{id}: one timer");
    }
}

/// Without a journal only the turn that dropped the write fails; its grain keeps running
/// and the write stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_cancel_fails_its_turn() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<Dropper<false>>(store.clone())
        .expect("register");
    let grain = host.grain::<Dropper<false>>("cancel").expect("ref");
    seed_reminder(store.as_ref(), grain.key(), &one_shot(1, FAR_OFF));
    assert_eq!(grain.call(u8::MAX, Duration::from_secs(5)).await, Ok(0));
    let fence = store.current_epoch(grain.key());
    let stall = stall_write(&store, grain.key(), FaultOp::AckReminder, Settles::Written);
    let dropped = grain.call(CANCEL, Duration::from_secs(5)).await;
    assert!(dropped.is_err(), "{dropped:?}");
    stall.settled.notified().await;
    assert!(stored_reminders(store.as_ref()).is_empty());
    assert_eq!(
        grain.call(u8::MAX, Duration::from_secs(5)).await,
        Ok(0),
        "the turn was undone"
    );
    assert_eq!(store.current_epoch(grain.key()), fence, "still running");
}

/// Each call of a [`Planner`] does one of these.
const CANCEL_FIRST: u8 = 0;
const SCHEDULE_TWO: u8 = 1;
/// Counts the calls its effect refuses.
const NEST: u8 = 2;
/// Adds 5 after a `schedule_reminder` whose result it ignores.
const IGNORED_SCHEDULE: u8 = 3;

const LATER: ReminderSchedule = ReminderSchedule::OneShot {
    due_epoch_ms: FAR_OFF,
};

const PLANNER_OPTIONS: GrainOptions = GrainOptions::single()
    .durability(DurabilityMode::Journal)
    .idle_timeout(None);

fn refusals(results: [Result<(), GrainError>; 3]) -> i64 {
    let refused = |result: &&Result<(), GrainError>| **result == Err(GrainError::NestedInEffect);
    results.iter().filter(refused).count() as i64
}

/// A journaled grain that changes reminders.
struct Planner;

impl SyncGrainSpec for Planner {
    const GRAIN_TYPE: &'static str = "planner_sync";
    const OPTIONS: GrainOptions = PLANNER_OPTIONS;

    type Key = String;
    type State = i64;
    type Call = u8;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(op: u8, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        let add = match op {
            CANCEL_FIRST => i64::from(ctx.cancel_reminder(ReminderId(1))?),
            SCHEDULE_TWO => {
                ctx.schedule_reminder("one", LATER, Vec::new())?;
                ctx.schedule_reminder("two", LATER, Vec::new())?;
                2
            }
            NEST => ctx.effect(|| {
                Ok(refusals([
                    ctx.persist(),
                    ctx.schedule_reminder("no", LATER, Vec::new()).map(drop),
                    ctx.cancel_reminder(ReminderId(1)).map(drop),
                ]))
            })?,
            IGNORED_SCHEDULE => {
                let _ = ctx.schedule_reminder("one", LATER, Vec::new());
                5
            }
            _ => 0,
        };
        Ok(ctx.update(|n| {
            *n += add;
            *n
        }))
    }
}

/// [`Planner`] as an async grain.
struct AsyncPlanner<const REENTRANT: bool>;

impl<const REENTRANT: bool> GrainSpec for AsyncPlanner<REENTRANT> {
    const GRAIN_TYPE: &'static str = if REENTRANT {
        "planner_reentrant"
    } else {
        "planner_serial"
    };
    const OPTIONS: GrainOptions = if REENTRANT {
        PLANNER_OPTIONS.reentrancy(ReentrancyPolicy::CallChain)
    } else {
        PLANNER_OPTIONS
    };

    type Key = String;
    type State = i64;
    type Call = u8;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    async fn handle_call(op: u8, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
        let add = match op {
            CANCEL_FIRST => i64::from(ctx.cancel_reminder(ReminderId(1)).await?),
            SCHEDULE_TWO => {
                ctx.schedule_reminder("one", LATER, Vec::new()).await?;
                ctx.schedule_reminder("two", LATER, Vec::new()).await?;
                2
            }
            NEST => {
                ctx.effect_async(|| async {
                    let scheduled = ctx.schedule_reminder("no", LATER, Vec::new()).await;
                    Ok(refusals([
                        ctx.persist().await,
                        scheduled.map(drop),
                        ctx.cancel_reminder(ReminderId(1)).await.map(drop),
                    ]))
                })
                .await?
            }
            IGNORED_SCHEDULE => {
                let _ = ctx.schedule_reminder("one", LATER, Vec::new()).await;
                5
            }
            _ => 0,
        };
        Ok(ctx.update(|n| {
            *n += add;
            *n
        }))
    }
}

/// Lose what follows the cancellation in the store: in a crash, or only its result.
fn lose_cancellation(store: &HookedStore<InMemoryGrainStore>, crash: bool) {
    if crash {
        crash_after(store, FaultOp::AckReminder);
        return;
    }
    store.hook(|call| match call.is(At::After, FaultOp::AckReminder) {
        true => Err(StorageError::Io("the answer was lost".into())),
        false => Ok(()),
    });
}

/// A journaled turn interrupted right after its cancellation was stored resumes with the
/// result its first run got, or would have got.
#[test]
fn sync_journaled_cancel_resumes_with_its_result() {
    for crash in [true, false] {
        let store = HookedStore::new(InMemoryGrainStore::new());
        let (_atoms, host) = standalone_host();
        host.register_sync_grain::<Planner>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<Planner>("k").expect("ref");
        seed_reminder(store.as_ref(), grain.key(), &one_shot(1, FAR_OFF));
        lose_cancellation(&store, crash);
        let lost = grain.call_blocking_with_id(RequestId(7), CANCEL_FIRST, HANG);
        assert!(lost.is_err(), "{lost:?}");
        assert!(stored_reminders(store.as_ref()).is_empty());
        store.unhook();
        let resumed = grain.call_blocking_with_id(RequestId(7), CANCEL_FIRST, HANG);
        assert_eq!(resumed, Ok(1), "crash: {crash}");
        assert_eq!(host.tick_due_reminders(FAR_OFF), 0, "its timer is gone");
        assert_eq!(grain.call_blocking(CANCEL_FIRST, HANG), Ok(1), "none left");
    }
}

/// As [`sync_journaled_cancel_resumes_with_its_result`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_journaled_cancel_resumes_with_its_result() {
    for crash in [true, false] {
        let store = HookedStore::new(InMemoryGrainStore::new());
        let (_atoms, host) = standalone_host();
        host.register_grain::<AsyncPlanner<false>>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncPlanner<false>>("k").expect("ref");
        seed_reminder(store.as_ref(), grain.key(), &one_shot(1, FAR_OFF));
        lose_cancellation(&store, crash);
        let lost = grain.call_with_id(RequestId(7), CANCEL_FIRST).await;
        assert!(lost.is_err(), "{lost:?}");
        assert!(stored_reminders(store.as_ref()).is_empty());
        store.unhook();
        let resumed = grain.call_with_id(RequestId(7), CANCEL_FIRST).await;
        assert_eq!(resumed, Ok(1), "crash: {crash}");
        assert_eq!(host.tick_due_reminders(FAR_OFF), 0, "its timer is gone");
        assert_eq!(
            grain.call(CANCEL_FIRST, Duration::from_secs(5)).await,
            Ok(1),
            "none left"
        );
    }
}

/// A reentrant turn journals nothing until it commits, so a retry runs it from the start. It
/// replaces the reminders of the run that failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_reentrant_turn_schedules_the_same_reminders() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncPlanner<true>>(store.clone())
        .expect("register");
    let grain = host.grain::<AsyncPlanner<true>>("k").expect("ref");
    store.hook(|call| {
        match call.is(At::Before, FaultOp::AppendJournal) && !call.records.is_empty() {
            true => Err(crashed()),
            false => Ok(()),
        }
    });
    let failed = grain.call_with_id(RequestId(7), SCHEDULE_TWO).await;
    assert!(failed.is_err(), "{failed:?}");
    let stored = stored_reminders(store.as_ref());
    assert_eq!(stored.len(), 2);
    store.unhook();
    assert_eq!(
        grain.call_with_id(RequestId(7), SCHEDULE_TWO).await,
        Ok(2),
        "ran again"
    );
    assert_eq!(stored_reminders(store.as_ref()), stored);
    assert_eq!(
        grain.call(SCHEDULE_TWO, Duration::from_secs(5)).await,
        Ok(4)
    );
    assert_eq!(stored_reminders(store.as_ref()).len(), 4, "another request");
}

/// An effect of a journaled grain can neither persist nor change reminders, however the
/// grain runs its turns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_journaled_effect_refuses_persist_and_reminders() {
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncPlanner<false>>(store.clone())
        .expect("register");
    host.register_grain::<AsyncPlanner<true>>(store.clone())
        .expect("register");
    host.register_sync_grain::<Planner>(store.clone())
        .expect("register");
    let serial = host.grain::<AsyncPlanner<false>>("k").expect("ref");
    assert_eq!(serial.call(NEST, Duration::from_secs(5)).await, Ok(3));
    let reentrant = host.grain::<AsyncPlanner<true>>("k").expect("ref");
    assert_eq!(reentrant.call(NEST, Duration::from_secs(5)).await, Ok(3));
    let sync = host.sync_grain::<Planner>("k").expect("ref");
    let nested = tokio::task::spawn_blocking(move || sync.call_blocking(NEST, HANG));
    assert_eq!(nested.await.expect("join"), Ok(3));
    assert!(stored_reminders(store.as_ref()).is_empty());
}

/// Fence only the first reminder write, so that a later commit would be stored, and note each
/// activation and turn commit.
fn fence_resumed_turn(store: &HookedStore<InMemoryGrainStore>) -> Arc<Mutex<Vec<&'static str>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let noted = Arc::clone(&events);
    let fenced = AtomicBool::new(false);
    store.hook(move |call| {
        let commits = matches!(call.records.last(), Some(JournalRecord::TurnCommit { .. }));
        if call.is(At::Before, FaultOp::PutReminder) && !fenced.swap(true, Ordering::SeqCst) {
            noted.lock().unwrap().push("fenced");
            return Err(stale_epoch());
        }
        if call.is(At::After, FaultOp::FenceBumpAndLoad) {
            noted.lock().unwrap().push("activated");
        } else if call.is(At::After, FaultOp::AppendJournal) && commits {
            noted.lock().unwrap().push("committed");
        }
        Ok(())
    });
    events
}

/// A resumed turn that ignores the fence it found does not commit. The next activation
/// resumes it again.
#[test]
fn sync_resumed_turn_of_a_fenced_activation_does_not_commit() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<Planner>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<Planner>("k").expect("ref");
    crash_after(&store, FaultOp::AppendJournal);
    let interrupted = grain.call_blocking_with_id(RequestId(7), IGNORED_SCHEDULE, HANG);
    assert!(interrupted.is_err(), "{interrupted:?}");
    let events = fence_resumed_turn(&store);
    let fenced = grain.call_blocking_with_id(RequestId(7), IGNORED_SCHEDULE, HANG);
    if fenced.is_err() {
        assert!(
            matches!(fenced, Err(GrainError::StaleEpoch(_))),
            "{fenced:?}"
        );
        assert_eq!(
            grain.call_blocking_with_id(RequestId(7), IGNORED_SCHEDULE, HANG),
            Ok(5)
        );
    }
    let events = events.lock().unwrap().clone();
    assert_eq!(events, ["activated", "fenced", "activated", "committed"]);
}

/// As [`sync_resumed_turn_of_a_fenced_activation_does_not_commit`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_resumed_turn_of_a_fenced_activation_does_not_commit() {
    let store = HookedStore::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_grain::<AsyncPlanner<false>>(store.clone())
        .expect("register");
    let grain = host.grain::<AsyncPlanner<false>>("k").expect("ref");
    crash_after(&store, FaultOp::AppendJournal);
    let interrupted = grain.call_with_id(RequestId(7), IGNORED_SCHEDULE).await;
    assert!(interrupted.is_err(), "{interrupted:?}");
    let events = fence_resumed_turn(&store);
    let fenced = grain.call_with_id(RequestId(7), IGNORED_SCHEDULE).await;
    if fenced.is_err() {
        assert!(
            matches!(fenced, Err(GrainError::StaleEpoch(_))),
            "{fenced:?}"
        );
        assert_eq!(
            grain.call_with_id(RequestId(7), IGNORED_SCHEDULE).await,
            Ok(5)
        );
    }
    let events = events.lock().unwrap().clone();
    assert_eq!(events, ["activated", "fenced", "activated", "committed"]);
}

/// A partition that heals and splits again while a turn's admission reads the fence gives
/// the new partition's branch a fence read during that partition.
#[cfg(feature = "cluster")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_starts_from_a_fence_read_in_its_own_partition() {
    use dreamvm_cluster::epmd::{EpmdLease, EpmdStrategy};
    use dreamvm_cluster::grain_dist::{ClusterGrainCoordinator, RingMember};
    use dreamvm_host_runtime::embedded_node::{NamedNodeConfig, NamedVm};
    use dreamvm_host_runtime::sdk::VmConfig;
    use erly_symbols::NodeName;

    let epmd = EpmdLease::start(
        EpmdStrategy::Private,
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
    )
    .await
    .expect("isolated EPMD");
    let local = NodeName::parse("admission_n1@127.0.0.1").unwrap();
    let peer = NodeName::parse("admission_n2@127.0.0.1").unwrap();
    let third = NodeName::parse("admission_n3@127.0.0.1").unwrap();
    let vm = NamedVm::start(
        VmConfig::new().native_only(),
        NamedNodeConfig::new(local.clone(), "admission-cookie")
            .epmd(EpmdStrategy::External, epmd.address()),
    )
    .await
    .expect("start");
    let store = HookedStore::new(InMemoryGrainStore::new());
    vm.node()
        .register_grain::<AsyncTally<AVAILABLE>>(store.clone())
        .expect("register");
    vm.node()
        .enable_grain_cluster(Arc::clone(vm.core_node()), [local, peer.clone(), third])
        .await
        .expect("cluster");
    let coord = vm
        .node()
        .grain_host()
        .cluster_coordinator()
        .expect("coordinator");
    let grain = vm.node().grain::<AsyncTally<AVAILABLE>>("k");
    let key = grain.key().clone();

    let reads = AtomicUsize::new(0);
    let weak = Arc::downgrade(&store);
    let hook_key = key.clone();
    store.hook_epoch_reads(move || match reads.fetch_add(1, Ordering::SeqCst) {
        0 => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_millis() as u64;
            let before = coord.partition_generation();
            coord.update_membership([RingMember::new(peer.clone(), 1, 2)]);
            let beat = coord.build_lease_heartbeat(now, Vec::new());
            let voter = ClusterGrainCoordinator::new(RingMember::new(peer.clone(), 1, 2), [], now);
            let ack = voter
                .handle_lease_heartbeat(&beat, Vec::new())
                .expect("ack");
            assert!(coord.record_lease_acks(&[ack], now));
            coord.update_membership([]);
            assert_eq!(coord.partition_generation(), before + 1);
        }
        1 => {
            let store = weak.upgrade().expect("store");
            store
                .inner
                .fence_bump_and_load(&hook_key, 9)
                .expect("fence");
        }
        _ => {}
    });
    assert_eq!(
        grain.call(1, Duration::from_secs(5)).await,
        Ok(1),
        "the branch"
    );
    let branches = store.list_branches(&key).expect("branches");
    let origins: Vec<u64> = branches.iter().map(|branch| branch.origin_epoch).collect();
    assert_eq!(origins, [9]);
    let _ = vm.stop().await.expect("stop");
}
