//! Grain activation, replay and WAL-store recovery through a host.

#![cfg(feature = "grains")]

use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::grain::{
    DurabilityMode, FaultAction, FaultOp, GrainError, GrainOptions, GrainStorageAdapter,
    InMemoryGrainStore, ReminderSchedule,
};
use dreamvm_core_word::AtomTable;
use dreamvm_host_runtime::grain_host::{GrainHost, ReminderDelivery, SyncGrainCtx, SyncGrainSpec};

struct ReminderGrain;

impl SyncGrainSpec for ReminderGrain {
    const GRAIN_TYPE: &'static str = "reminder_recovery";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    type Key = String;
    type State = String;
    type Call = bool;
    type Reply = String;
    type Cast = bool;

    fn initial_state(_key: &String) -> String {
        String::new()
    }

    fn handle_call(_read: bool, ctx: &SyncGrainCtx<Self>) -> Result<String, GrainError> {
        Ok(ctx.state(Clone::clone))
    }

    fn handle_cast(repeat: bool, ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        let schedule = if repeat {
            ReminderSchedule::Repeating {
                next_due_epoch_ms: 1,
                interval_ms: 5,
            }
        } else {
            ReminderSchedule::OneShot { due_epoch_ms: 1 }
        };
        ctx.schedule_reminder("original", schedule, vec![42])?;
        Ok(())
    }

    fn on_reminder(reminder: ReminderDelivery, ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        ctx.update(|state| {
            state.push_str(&format!(
                "{}:{:?}:{}:{:?}|",
                reminder.name, reminder.schedule, reminder.due_epoch_ms, reminder.payload
            ));
        });
        Ok(())
    }
}

#[test]
fn reminder_replay_preserves_the_live_callback_fields() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<ReminderGrain>(store)
        .expect("register");
    let grain = host
        .sync_grain::<ReminderGrain>("replay")
        .expect("grain reference");
    grain.cast(true).expect("schedule");
    assert_eq!(host.tick_due_reminders(1), 1);
    let timeout = Duration::from_secs(1);
    let live = grain.call_blocking(true, timeout).expect("live state");
    assert_eq!(
        live,
        "original:Repeating { next_due_epoch_ms: 1, interval_ms: 5 }:1:[42]|"
    );
    host.evict_without_passivate_blocking(grain.key(), timeout);
    assert_eq!(
        grain.call_blocking(true, timeout).expect("recovered state"),
        live
    );
}

#[test]
fn reminder_tick_retries_activation_and_ack_without_repeating_callback() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<ReminderGrain>(store.clone())
        .expect("register");
    let grain = host
        .sync_grain::<ReminderGrain>("retry")
        .expect("grain reference");
    grain.cast(false).expect("schedule");
    let timeout = Duration::from_secs(1);
    host.evict_without_passivate_blocking(grain.key(), timeout);
    store.faults().inject(
        Some(FaultOp::FenceBumpAndLoad),
        Some(grain.key().clone()),
        1,
        FaultAction::FailIo("temporary activation failure".into()),
    );
    store.faults().inject(
        Some(FaultOp::AckReminder),
        Some(grain.key().clone()),
        1,
        FaultAction::FailIo("temporary acknowledgement failure".into()),
    );
    host.tick_due_reminders(1);
    assert_eq!(store.list_shard_reminders(0, 1).expect("list").len(), 1);
    host.tick_due_reminders(2);
    let live = grain
        .call_blocking(true, timeout)
        .expect("state after dispatch retry");
    assert_eq!(live, "original:OneShot { due_epoch_ms: 1 }:1:[42]|");
    assert_eq!(store.list_shard_reminders(0, 1).expect("list").len(), 1);
    host.tick_due_reminders(3);
    assert!(store.list_shard_reminders(0, 1).expect("list").is_empty());
    assert_eq!(
        grain
            .call_blocking(true, timeout)
            .expect("state after ack retry"),
        live
    );
}

#[test]
fn reminder_dispatch_replaces_cached_peer_residence() {
    use dreamvm_core_actor::grain::{GrainEpoch, GrainResidence};
    use dreamvm_core_word::RawWord;

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<ReminderGrain>(store.clone())
        .expect("register");
    let grain = host
        .sync_grain::<ReminderGrain>("rehome")
        .expect("grain reference");
    let timeout = Duration::from_secs(1);
    grain.cast(false).expect("schedule");
    host.evict_without_passivate_blocking(grain.key(), timeout);
    host.directory().insert_or_adopt(
        grain.key().clone(),
        GrainResidence {
            pid: RawWord::pid(1, 0),
            node_slot: 1,
            creation: 1,
            epoch: GrainEpoch(store.current_epoch(grain.key())),
            schema: 1,
        },
    );

    assert_eq!(host.tick_due_reminders(1), 1);
    assert!(store.list_shard_reminders(0, 1).expect("list").is_empty());
    assert_eq!(
        grain.call_blocking(true, timeout).expect("state"),
        "original:OneShot { due_epoch_ms: 1 }:1:[42]|",
    );
}

#[cfg(feature = "tokio")]
struct AsyncWalGrain;

#[cfg(feature = "tokio")]
impl dreamvm_host_runtime::grain_host::GrainSpec for AsyncWalGrain {
    const GRAIN_TYPE: &'static str = "async_wal_shutdown";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    type Key = String;
    type State = u64;
    type Call = u64;
    type Reply = u64;
    type Cast = ();

    fn initial_state(_key: &String) -> u64 {
        0
    }

    async fn handle_call(
        delta: u64,
        ctx: &dreamvm_host_runtime::grain_host::GrainCtx<Self>,
    ) -> Result<u64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }
}

#[cfg(feature = "tokio")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vm_stop_breaks_grain_host_cycle_and_releases_wal_store() {
    use dreamvm_core_actor::grain::FsWalGrainStore;
    use dreamvm_host_runtime::sdk::{ShutdownOutcome, Vm, VmConfig};

    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn GrainStorageAdapter> =
        Arc::new(FsWalGrainStore::open(tmp.path()).expect("open initial FsWalGrainStore"));

    let vm = Vm::start(VmConfig::new()).await.expect("start vm");
    let host_weak = Arc::downgrade(&vm.node().grain_host());
    vm.node()
        .register_grain::<AsyncWalGrain>(Arc::clone(&store))
        .expect("register async grain");
    vm.node()
        .register_sync_grain::<ReminderGrain>(Arc::clone(&store))
        .expect("register sync grain");

    let async_ref = vm.node().grain::<AsyncWalGrain>("acct-1");
    assert_eq!(async_ref.call(7).await.expect("async call"), 7);
    let sync_ref = vm
        .node()
        .sync_grain::<ReminderGrain>("acct-2")
        .expect("sync grain ref");
    assert_eq!(
        sync_ref
            .call_blocking(true, Duration::from_secs(1))
            .expect("sync call"),
        ""
    );
    drop(async_ref);
    drop(sync_ref);

    assert!(
        Arc::strong_count(&store) > 1,
        "running VM grain host must hold store references"
    );

    assert_eq!(vm.stop().await.expect("stop vm"), ShutdownOutcome::Drained);
    assert_eq!(
        Arc::strong_count(&store),
        1,
        "stopping and dropping VM must release every grain host store reference"
    );
    assert!(
        host_weak.upgrade().is_none(),
        "GrainHost must drop cleanly without a CoreNodeInner or resident Arc cycle"
    );

    drop(store);
    let reopened = FsWalGrainStore::open(tmp.path()).expect("reopen FsWalGrainStore after vm stop");
    drop(reopened);
}

#[cfg(feature = "tokio")]
#[tokio::test]
async fn current_thread_vm_stop_and_drop_release_wal_store() {
    use dreamvm_core_actor::grain::FsWalGrainStore;
    use dreamvm_host_runtime::sdk::{ShutdownOutcome, Vm, VmConfig};

    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Graceful `vm.stop().await` from a `current_thread` Tokio runtime.
    let store1: Arc<dyn GrainStorageAdapter> =
        Arc::new(FsWalGrainStore::open(tmp.path()).expect("open initial FsWalGrainStore"));
    let vm1 = Vm::start(VmConfig::new()).await.expect("start vm1");
    let host_weak1 = Arc::downgrade(&vm1.node().grain_host());
    vm1.node()
        .register_grain::<AsyncWalGrain>(Arc::clone(&store1))
        .expect("register async grain");
    assert_eq!(
        vm1.node()
            .grain::<AsyncWalGrain>("ct-stop")
            .call(11)
            .await
            .expect("call vm1"),
        11
    );
    assert_eq!(
        vm1.stop().await.expect("stop vm1"),
        ShutdownOutcome::Drained
    );
    assert_eq!(Arc::strong_count(&store1), 1);
    assert!(host_weak1.upgrade().is_none());
    drop(store1);

    // 2. Reopen immediately, then `drop(vm2)` without calling `.stop().await`.
    let store2: Arc<dyn GrainStorageAdapter> =
        Arc::new(FsWalGrainStore::open(tmp.path()).expect("reopen after current_thread stop"));
    let vm2 = Vm::start(VmConfig::new()).await.expect("start vm2");
    let host_weak2 = Arc::downgrade(&vm2.node().grain_host());
    vm2.node()
        .register_grain::<AsyncWalGrain>(Arc::clone(&store2))
        .expect("register async grain");
    assert_eq!(
        vm2.node()
            .grain::<AsyncWalGrain>("ct-drop")
            .call(22)
            .await
            .expect("call vm2"),
        22
    );
    drop(vm2);
    assert_eq!(Arc::strong_count(&store2), 1);
    assert!(host_weak2.upgrade().is_none());
    drop(store2);

    let reopened = FsWalGrainStore::open(tmp.path())
        .expect("reopen FsWalGrainStore after current_thread drop");
    drop(reopened);
}

#[cfg(feature = "beam-core")]
#[test]
fn dropping_standalone_core_vm_releases_wal_store() {
    use dreamvm_core_actor::grain::FsWalGrainStore;
    use dreamvm_host_runtime::core_vm::CoreVm;

    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn GrainStorageAdapter> =
        Arc::new(FsWalGrainStore::open(tmp.path()).expect("open initial FsWalGrainStore"));

    let vm = CoreVm::new();
    let host = vm.grain_host();
    let host_weak = Arc::downgrade(&host);
    host.register_sync_grain::<ReminderGrain>(Arc::clone(&store))
        .expect("register sync grain on CoreVm");
    let grain = host
        .sync_grain::<ReminderGrain>("standalone-drop")
        .expect("sync grain ref");
    assert_eq!(
        grain
            .call_blocking(true, Duration::from_secs(1))
            .expect("sync call"),
        ""
    );
    drop(grain);
    drop(host);

    assert!(
        Arc::strong_count(&store) > 1,
        "standalone CoreVm grain host must retain store before drop"
    );

    // Drop CoreVm without calling `.stop()` — Drop must evict and release the store.
    drop(vm);
    assert_eq!(
        Arc::strong_count(&store),
        1,
        "dropping standalone CoreVm must release every grain host store reference"
    );
    assert!(
        host_weak.upgrade().is_none(),
        "standalone GrainHost must drop when CoreVm drops"
    );

    drop(store);
    let reopened =
        FsWalGrainStore::open(tmp.path()).expect("reopen FsWalGrainStore after CoreVm drop");
    drop(reopened);
}
