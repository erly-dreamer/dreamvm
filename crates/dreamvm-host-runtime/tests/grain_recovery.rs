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
