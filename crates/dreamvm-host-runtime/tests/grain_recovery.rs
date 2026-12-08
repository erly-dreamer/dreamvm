//! Grain activation, replay and WAL-store recovery through a host.

#![cfg(feature = "grains")]

use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::grain::{
    BranchMeta, DurabilityMode, FaultAction, FaultOp, GrainError, GrainOptions,
    GrainStorageAdapter, InMemoryGrainStore, PartitionPolicy, ReminderSchedule, RequestId,
    StaleEpoch,
};
use dreamvm_core_word::AtomTable;
use dreamvm_host_runtime::NoMessage;
use dreamvm_host_runtime::grain_host::{
    GrainHost, MergeFn, ReminderDelivery, SyncGrainCtx, SyncGrainSpec,
};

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
    host.evict_without_passivate_blocking(grain.key(), timeout)
        .expect("evict");
    assert_eq!(
        grain.call_blocking(true, timeout).expect("recovered state"),
        live
    );
}

/// A recovered reminder turn leaves no cached reply for a call whose request ID is the
/// reminder's ID: the call still runs.
#[test]
fn recovered_reminder_turn_does_not_answer_a_call_with_its_id() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<ReminderGrain>(store.clone())
        .expect("register");
    let grain = host
        .sync_grain::<ReminderGrain>("shared_id")
        .expect("grain reference");
    grain.cast(true).expect("schedule");
    assert_eq!(host.tick_due_reminders(1), 1);
    let reminder_id = store.list_shard_reminders(0, 1).expect("list")[0]
        .1
        .reminder_id;
    let timeout = Duration::from_secs(1);
    let live = grain.call_blocking(true, timeout).expect("live state");
    host.evict_without_passivate_blocking(grain.key(), timeout)
        .expect("evict");
    assert_eq!(
        grain.call_blocking_with_id(RequestId(reminder_id.as_u128()), true, timeout),
        Ok(live)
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
    host.evict_without_passivate_blocking(grain.key(), timeout)
        .expect("evict");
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
    host.evict_without_passivate_blocking(grain.key(), timeout)
        .expect("evict");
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

struct BranchCounter;

impl SyncGrainSpec for BranchCounter {
    const GRAIN_TYPE: &'static str = "purge_branch_counter";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Journal)
        .partition(dreamvm_core_actor::grain::PartitionPolicy::Availability);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    const MERGE: Option<dreamvm_host_runtime::grain_host::MergeFn<i64>> =
        Some(|winner, branch, _meta| {
            *winner += branch;
            Ok(())
        });

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }
}

#[test]
fn purge_discards_the_cached_minority_branch() {
    use dreamvm_core_actor::grain::JournalRecord;

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<BranchCounter>(store.clone())
        .expect("register");
    let grain = host
        .sync_grain::<BranchCounter>("branch")
        .expect("grain reference");
    let timeout = Duration::from_secs(1);

    // Without quorum, turns write a minority branch.
    host.quorum().set_voters(3, 1);
    assert_eq!(grain.call_blocking(40, timeout).expect("branch turn"), 40);
    let before = store.list_branches(grain.key()).expect("branches");
    assert_eq!(before.len(), 1);

    assert!(
        host.evict_and_purge_grain_blocking(grain.key(), timeout)
            .expect("purge")
    );
    assert!(
        store
            .list_branches(grain.key())
            .expect("branches")
            .is_empty()
    );

    // A fresh activation opens a fresh branch holding only its own turn.
    assert_eq!(grain.call_blocking(1, timeout).expect("fresh turn"), 1);
    let after = store.list_branches(grain.key()).expect("branches");
    assert_eq!(after.len(), 1);
    assert_ne!(after[0].branch_id, before[0].branch_id);
    let commits = after[0]
        .journal_entries
        .iter()
        .filter(|record| matches!(record, JournalRecord::TurnCommit { .. }))
        .count();
    assert_eq!(commits, 1);
}

const NONE: u8 = 0;
const SNAPSHOT: u8 = 1;
const JOURNAL: u8 = 2;

const fn durability(mode: u8) -> DurabilityMode {
    match mode {
        NONE => DurabilityMode::None,
        SNAPSHOT => DurabilityMode::Snapshot,
        _ => DurabilityMode::Journal,
    }
}

fn add_branch(main: &mut i64, branch: i64, _meta: &BranchMeta) -> Result<(), GrainError> {
    *main += branch;
    Ok(())
}

/// An `Availability` counter, one grain type per durability mode.
struct HitCounter<const MODE: u8>;

impl<const MODE: u8> SyncGrainSpec for HitCounter<MODE> {
    const GRAIN_TYPE: &'static str = match MODE {
        NONE => "hits_none",
        SNAPSHOT => "hits_snapshot",
        _ => "hits_journal",
    };
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(durability(MODE))
        .partition(PartitionPolicy::Availability);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    const MERGE: Option<MergeFn<i64>> = Some(add_branch);

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }
}

/// A standalone host, which runs while its atom table is alive.
fn standalone_host() -> (Arc<AtomTable>, Arc<GrainHost>) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    (atoms, host)
}

/// Two hosts sharing one store: `main` keeps a majority, `cut_off` is in the minority.
fn split_hosts(store: &Arc<InMemoryGrainStore>) -> [(Arc<AtomTable>, Arc<GrainHost>); 2] {
    let (main, cut_off) = (standalone_host(), standalone_host());
    main.1.quorum().set_voters(3, 2);
    cut_off.1.quorum().set_voters(3, 1);
    for (_, host) in [&main, &cut_off] {
        host.register_sync_grain::<HitCounter<SNAPSHOT>>(store.clone())
            .expect("register snapshot counter");
        host.register_sync_grain::<HitCounter<JOURNAL>>(store.clone())
            .expect("register journal counter");
        host.register_sync_grain::<HitCounter<NONE>>(store.clone())
            .expect("register volatile counter");
    }
    [main, cut_off]
}

fn sync_split_heal_and_reconcile<const MODE: u8>() {
    let timeout = Duration::from_secs(1);
    let store = Arc::new(InMemoryGrainStore::new());
    let [(_main_atoms, main), (_cut_atoms, cut_off)] = split_hosts(&store);
    let on_main = main.sync_grain::<HitCounter<MODE>>("api").expect("ref");
    let on_cut = cut_off.sync_grain::<HitCounter<MODE>>("api").expect("ref");
    let mode = durability(MODE);

    // The main copy stays active with hits it has not yet persisted.
    assert_eq!(on_main.call_blocking(100, timeout), Ok(100));
    assert_eq!(on_cut.call_blocking(40, timeout), Ok(40), "branch turn");

    cut_off.quorum().set_voters(3, 2);
    assert_eq!(main.reconcile_sync_branches(on_main.key()), Ok(1));
    assert_eq!(
        on_main.call_blocking(0, timeout),
        Ok(140),
        "{mode:?}: the merge keeps the live main copy's hits"
    );
    if MODE != NONE {
        // The healed node serves the reconciled copy instead of its branch.
        assert_eq!(
            on_cut.call_blocking(1, timeout),
            Ok(141),
            "{mode:?}: healed node"
        );
    }

    // A main copy that is not running merges the stored branch as it activates.
    let cold_main = main.sync_grain::<HitCounter<MODE>>("cold").expect("ref");
    let cold_cut = cut_off.sync_grain::<HitCounter<MODE>>("cold").expect("ref");
    cut_off.quorum().set_voters(3, 1);
    assert_eq!(cold_cut.call_blocking(5, timeout), Ok(5), "branch turn");
    cut_off.quorum().set_voters(3, 2);
    assert_eq!(
        cold_main.call_blocking(0, timeout),
        Ok(5),
        "{mode:?}: inactive main copy"
    );
    assert!(
        store
            .list_branches(cold_main.key())
            .expect("branches")
            .is_empty()
    );
    assert_eq!(main.reconcile_sync_branches(cold_main.key()), Ok(0));
}

#[test]
fn sync_reconcile_after_heal_without_durability() {
    sync_split_heal_and_reconcile::<NONE>();
}

#[test]
fn sync_reconcile_after_heal_with_snapshots() {
    sync_split_heal_and_reconcile::<SNAPSHOT>();
}

#[test]
fn sync_reconcile_after_heal_with_a_journal() {
    sync_split_heal_and_reconcile::<JOURNAL>();
}

fn refuse_branch(_main: &mut i64, _branch: i64, _meta: &BranchMeta) -> Result<(), GrainError> {
    Err(GrainError::InvalidKey("branch refused".into()))
}

/// An `Availability` counter whose `MERGE` refuses every branch.
struct RefusingMerge;

impl SyncGrainSpec for RefusingMerge {
    const GRAIN_TYPE: &'static str = "refusing_merge";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Snapshot)
        .partition(PartitionPolicy::Availability);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    const MERGE: Option<MergeFn<i64>> = Some(refuse_branch);

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }
}

/// A main copy whose `MERGE` fails does not activate, so no turn runs without the branch, and
/// the branch stays stored for a later activation.
#[test]
fn a_failed_merge_fails_the_main_copy_activation() {
    let timeout = Duration::from_secs(1);
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<RefusingMerge>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<RefusingMerge>("api").expect("ref");

    host.quorum().set_voters(3, 1);
    assert_eq!(grain.call_blocking(5, timeout), Ok(5), "branch turn");
    host.quorum().set_voters(3, 2);
    let refused = Err(GrainError::InvalidKey("branch refused".into()));
    assert_eq!(grain.call_blocking(1, timeout), refused);
    assert_eq!(
        grain.call_blocking(1, timeout),
        refused,
        "still no main copy"
    );
    assert_eq!(store.list_branches(grain.key()).expect("branches").len(), 1);
}

static FAIL_SYNC_ACTIVATE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// A volatile `Availability` counter whose next `on_activate` fails when asked to.
struct FlakyActivate;

impl SyncGrainSpec for FlakyActivate {
    const GRAIN_TYPE: &'static str = "flaky_activate";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::None)
        .partition(PartitionPolicy::Availability);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    const MERGE: Option<MergeFn<i64>> = Some(add_branch);

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn on_activate(_ctx: &SyncGrainCtx<Self>, _restored: bool) -> Result<(), GrainError> {
        if FAIL_SYNC_ACTIVATE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(GrainError::InvalidKey("activation refused".into()));
        }
        Ok(())
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }
}

/// A main copy whose activation fails keeps the stored branch for the next activation, even
/// without durable state to fall back on.
#[test]
fn a_failed_activation_keeps_the_branch() {
    let timeout = Duration::from_secs(1);
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<FlakyActivate>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<FlakyActivate>("api").expect("ref");

    host.quorum().set_voters(3, 1);
    assert_eq!(grain.call_blocking(40, timeout), Ok(40), "branch turn");
    host.quorum().set_voters(3, 2);
    FAIL_SYNC_ACTIVATE.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        grain.call_blocking(1, timeout),
        Err(GrainError::InvalidKey("activation refused".into()))
    );
    assert_eq!(store.list_branches(grain.key()).expect("branches").len(), 1);
    assert_eq!(
        grain.call_blocking(1, timeout),
        Ok(41),
        "the retry merges it"
    );
}

/// The node holding the active main copy falls into the minority itself.
fn sync_main_copy_cut_off<const MODE: u8>() {
    let timeout = Duration::from_secs(1);
    let (_atoms, host) = standalone_host();
    host.quorum().set_voters(3, 2);
    host.register_sync_grain::<HitCounter<MODE>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let grain = host.sync_grain::<HitCounter<MODE>>("api").expect("ref");
    let mode = durability(MODE);

    assert_eq!(grain.call_blocking(100, timeout), Ok(100));
    host.quorum().set_voters(3, 1);
    assert_eq!(
        grain.call_blocking(40, timeout),
        Ok(40),
        "{mode:?}: the branch holds only the hits recorded while cut off"
    );
    host.quorum().set_voters(3, 2);
    assert_eq!(host.reconcile_sync_branches(grain.key()), Ok(1));
    assert_eq!(
        grain.call_blocking(0, timeout),
        Ok(140),
        "{mode:?}: each hit counted once"
    );

    // Passivating while cut off saves the main copy, not the branch.
    let parked = host.sync_grain::<HitCounter<MODE>>("parked").expect("ref");
    assert_eq!(parked.call_blocking(100, timeout), Ok(100));
    host.quorum().set_voters(3, 1);
    assert_eq!(parked.call_blocking(40, timeout), Ok(40), "branch turn");
    host.passivate_grain_blocking(parked.key(), timeout)
        .expect("passivate");
    host.quorum().set_voters(3, 2);
    // The next activation merges the stored branch.
    let saved = if MODE == NONE { 0 } else { 100 };
    assert_eq!(
        parked.call_blocking(0, timeout),
        Ok(saved + 40),
        "{mode:?}: passivated main copy"
    );
}

#[test]
fn sync_main_copy_cut_off_without_durability() {
    sync_main_copy_cut_off::<NONE>();
}

#[test]
fn sync_main_copy_cut_off_with_snapshots() {
    sync_main_copy_cut_off::<SNAPSHOT>();
}

#[test]
fn sync_main_copy_cut_off_with_a_journal() {
    sync_main_copy_cut_off::<JOURNAL>();
}

static LEASED_PASSIVATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A snapshot counter under the default `Consistency` policy.
struct LeasedCounter;

impl SyncGrainSpec for LeasedCounter {
    const GRAIN_TYPE: &'static str = "leased_counter";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }

    fn on_passivate(_ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        LEASED_PASSIVATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// Without its quorum, a consistency grain refuses passivation: its hook does not run and
/// nothing is written.
#[test]
fn sync_passivation_needs_consistency_admission() {
    let timeout = Duration::from_secs(1);
    let (_atoms, host) = standalone_host();
    host.quorum().set_voters(3, 2);
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<LeasedCounter>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<LeasedCounter>("c").expect("ref");
    assert_eq!(grain.call_blocking(5, timeout), Ok(5));

    host.quorum().set_voters(3, 1);
    assert!(host.passivate_grain_blocking(grain.key(), timeout).is_err());
    assert_eq!(
        LEASED_PASSIVATIONS.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let loaded = store.fence_bump_and_load(grain.key(), 1).expect("load");
    assert!(
        loaded.snapshot.is_none(),
        "wrote a snapshot without its quorum"
    );
}

/// An `Availability` snapshot counter that saves itself as it passivates.
struct PersistOnPassivate;

impl SyncGrainSpec for PersistOnPassivate {
    const GRAIN_TYPE: &'static str = "persist_on_passivate";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Snapshot)
        .partition(PartitionPolicy::Availability);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    const MERGE: Option<MergeFn<i64>> = Some(add_branch);

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }

    fn on_passivate(ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        ctx.persist()
    }
}

/// A passivation hook's `persist` writes the state the hook sees: a cut-off main copy
/// saves the main copy, and a branch activation saves its branch.
#[test]
fn sync_passivation_hook_persists_where_the_activation_lives() {
    let timeout = Duration::from_secs(1);
    let (_atoms, host) = standalone_host();
    host.quorum().set_voters(3, 2);
    host.register_sync_grain::<PersistOnPassivate>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");

    let main_copy = host.sync_grain::<PersistOnPassivate>("main").expect("ref");
    assert_eq!(main_copy.call_blocking(100, timeout), Ok(100));
    host.quorum().set_voters(3, 1);
    assert_eq!(main_copy.call_blocking(40, timeout), Ok(40), "branch turn");
    host.passivate_grain_blocking(main_copy.key(), timeout)
        .expect("passivate");
    host.quorum().set_voters(3, 2);
    assert_eq!(main_copy.call_blocking(0, timeout), Ok(140), "main copy");

    let branch = host
        .sync_grain::<PersistOnPassivate>("branch")
        .expect("ref");
    assert_eq!(branch.call_blocking(100, timeout), Ok(100));
    host.passivate_grain_blocking(branch.key(), timeout)
        .expect("passivate");
    host.quorum().set_voters(3, 1);
    assert_eq!(
        branch.call_blocking(40, timeout),
        Ok(40),
        "branch activation"
    );
    host.passivate_grain_blocking(branch.key(), timeout)
        .expect("passivate");
    host.quorum().set_voters(3, 2);
    assert_eq!(
        branch.call_blocking(0, timeout),
        Ok(140),
        "branch activation"
    );
}

#[cfg(feature = "tokio")]
mod async_reconcile {
    use std::sync::Arc;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainOptions, GrainStorageAdapter, InMemoryGrainStore,
        PartitionPolicy,
    };
    use std::time::Duration;

    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec, MergeFn};

    use super::{JOURNAL, NONE, SNAPSHOT, add_branch, durability, standalone_host};
    use dreamvm_host_runtime::NoMessage;

    /// The async twin of [`super::HitCounter`].
    struct AsyncHitCounter<const MODE: u8>;

    impl<const MODE: u8> GrainSpec for AsyncHitCounter<MODE> {
        const GRAIN_TYPE: &'static str = match MODE {
            NONE => "async_hits_none",
            SNAPSHOT => "async_hits_snapshot",
            _ => "async_hits_journal",
        };
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(durability(MODE))
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        const MERGE: Option<MergeFn<i64>> = Some(add_branch);

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    static FAIL_ASYNC_ACTIVATE: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// A volatile `Availability` counter whose next `on_activate` fails when asked to.
    struct AsyncFlakyActivate;

    impl GrainSpec for AsyncFlakyActivate {
        const GRAIN_TYPE: &'static str = "async_flaky_activate";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::None)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        const MERGE: Option<MergeFn<i64>> = Some(add_branch);

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn on_activate(_ctx: &GrainCtx<Self>, _restored: bool) -> Result<(), GrainError> {
            if FAIL_ASYNC_ACTIVATE.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return Err(GrainError::InvalidKey("activation refused".into()));
            }
            Ok(())
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    /// A main copy whose activation fails keeps the stored branch for the next activation,
    /// even without durable state to fall back on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_failed_activation_keeps_the_branch() {
        let store = Arc::new(InMemoryGrainStore::new());
        let (_atoms, host) = standalone_host();
        host.register_grain::<AsyncFlakyActivate>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncFlakyActivate>("api").expect("ref");

        host.quorum().set_voters(3, 1);
        assert_eq!(
            grain.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "branch turn"
        );
        host.quorum().set_voters(3, 2);
        FAIL_ASYNC_ACTIVATE.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            grain.call(1, Duration::from_secs(5)).await,
            Err(GrainError::InvalidKey("activation refused".into()))
        );
        assert_eq!(store.list_branches(grain.key()).expect("branches").len(), 1);
        assert_eq!(
            grain.call(1, Duration::from_secs(5)).await,
            Ok(41),
            "the retry merges it"
        );
    }

    async fn split_heal_and_reconcile<const MODE: u8>() {
        let store = Arc::new(InMemoryGrainStore::new());
        let (_main_atoms, main) = standalone_host();
        let (_cut_atoms, cut_off) = standalone_host();
        main.quorum().set_voters(3, 2);
        cut_off.quorum().set_voters(3, 1);
        for host in [&main, &cut_off] {
            host.register_grain::<AsyncHitCounter<MODE>>(store.clone())
                .expect("register");
        }
        let on_main = main.grain::<AsyncHitCounter<MODE>>("api").expect("ref");
        let on_cut = cut_off.grain::<AsyncHitCounter<MODE>>("api").expect("ref");
        let mode = durability(MODE);

        assert_eq!(on_main.call(100, Duration::from_secs(5)).await, Ok(100));
        assert_eq!(
            on_cut.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "branch turn"
        );

        cut_off.quorum().set_voters(3, 2);
        assert_eq!(main.reconcile_branches(on_main.key()).await, Ok(1));
        assert_eq!(
            on_main.call(0, Duration::from_secs(5)).await,
            Ok(140),
            "{mode:?}: the merge keeps the live main copy's hits"
        );
        if MODE != NONE {
            assert_eq!(
                on_cut.call(1, Duration::from_secs(5)).await,
                Ok(141),
                "{mode:?}: healed node"
            );
        }

        let cold_main = main.grain::<AsyncHitCounter<MODE>>("cold").expect("ref");
        let cold_cut = cut_off.grain::<AsyncHitCounter<MODE>>("cold").expect("ref");
        cut_off.quorum().set_voters(3, 1);
        assert_eq!(
            cold_cut.call(5, Duration::from_secs(5)).await,
            Ok(5),
            "branch turn"
        );
        cut_off.quorum().set_voters(3, 2);
        // A main copy that is not running merges the stored branch as it activates.
        assert_eq!(
            cold_main.call(0, Duration::from_secs(5)).await,
            Ok(5),
            "{mode:?}: inactive main copy"
        );
        assert!(
            store
                .list_branches(cold_main.key())
                .expect("branches")
                .is_empty()
        );
        assert_eq!(main.reconcile_branches(cold_main.key()).await, Ok(0));

        // Reconciling a main copy that is not running returns once its activation merged.
        let cold_cut = cut_off.grain::<AsyncHitCounter<MODE>>("idle").expect("ref");
        cut_off.quorum().set_voters(3, 1);
        assert_eq!(
            cold_cut.call(7, Duration::from_secs(5)).await,
            Ok(7),
            "branch turn"
        );
        cut_off.quorum().set_voters(3, 2);
        assert_eq!(main.reconcile_branches(cold_cut.key()).await, Ok(0));
        assert!(
            store
                .list_branches(cold_cut.key())
                .expect("branches")
                .is_empty(),
            "{mode:?}: merged before the reconciliation returned"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_reconcile_after_heal_without_durability() {
        split_heal_and_reconcile::<NONE>().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_reconcile_after_heal_with_snapshots() {
        split_heal_and_reconcile::<SNAPSHOT>().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_reconcile_after_heal_with_a_journal() {
        split_heal_and_reconcile::<JOURNAL>().await;
    }

    /// The node holding the active main copy falls into the minority itself.
    async fn main_copy_cut_off<const MODE: u8>() {
        let (_atoms, host) = standalone_host();
        host.quorum().set_voters(3, 2);
        host.register_grain::<AsyncHitCounter<MODE>>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = host.grain::<AsyncHitCounter<MODE>>("api").expect("ref");
        let mode = durability(MODE);

        assert_eq!(grain.call(100, Duration::from_secs(5)).await, Ok(100));
        host.quorum().set_voters(3, 1);
        assert_eq!(
            grain.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "{mode:?}: the branch holds only the hits recorded while cut off"
        );
        host.quorum().set_voters(3, 2);
        assert_eq!(host.reconcile_branches(grain.key()).await, Ok(1));
        assert_eq!(
            grain.call(0, Duration::from_secs(5)).await,
            Ok(140),
            "{mode:?}: each hit counted once"
        );

        // Passivating while cut off saves the main copy, not the branch.
        let parked = host.grain::<AsyncHitCounter<MODE>>("parked").expect("ref");
        assert_eq!(parked.call(100, Duration::from_secs(5)).await, Ok(100));
        host.quorum().set_voters(3, 1);
        assert_eq!(
            parked.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "branch turn"
        );
        host.passivate_grain_blocking(parked.key(), Duration::from_secs(1))
            .expect("passivate");
        host.quorum().set_voters(3, 2);
        // The next activation merges the stored branch.
        let saved = if MODE == NONE { 0 } else { 100 };
        assert_eq!(
            parked.call(0, Duration::from_secs(5)).await,
            Ok(saved + 40),
            "{mode:?}: passivated main copy"
        );
    }

    /// A second partition after a reconcile starts its branch fresh, not from the
    /// previous, already merged branch.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_main_copy_second_partition_starts_a_fresh_branch() {
        let (_atoms, host) = standalone_host();
        host.quorum().set_voters(3, 2);
        host.register_grain::<AsyncHitCounter<SNAPSHOT>>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = host.grain::<AsyncHitCounter<SNAPSHOT>>("api").expect("ref");

        assert_eq!(grain.call(100, Duration::from_secs(5)).await, Ok(100));
        host.quorum().set_voters(3, 1);
        assert_eq!(
            grain.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "first branch"
        );
        host.quorum().set_voters(3, 2);
        assert_eq!(host.reconcile_branches(grain.key()).await, Ok(1));

        host.quorum().set_voters(3, 1);
        assert_eq!(
            grain.call(5, Duration::from_secs(5)).await,
            Ok(5),
            "second branch"
        );
        host.quorum().set_voters(3, 2);
        assert_eq!(host.reconcile_branches(grain.key()).await, Ok(1));
        assert_eq!(grain.call(0, Duration::from_secs(5)).await, Ok(145));
    }

    /// The async twin of [`super::PersistOnPassivate`].
    struct AsyncPersistOnPassivate;

    impl GrainSpec for AsyncPersistOnPassivate {
        const GRAIN_TYPE: &'static str = "async_persist_on_passivate";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(dreamvm_core_actor::grain::DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        const MERGE: Option<MergeFn<i64>> = Some(add_branch);

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }

        async fn on_passivate(ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            ctx.persist().await
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_passivation_hook_persists_where_the_activation_lives() {
        let timeout = Duration::from_secs(1);
        let (_atoms, host) = standalone_host();
        host.quorum().set_voters(3, 2);
        host.register_grain::<AsyncPersistOnPassivate>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");

        let main_copy = host.grain::<AsyncPersistOnPassivate>("main").expect("ref");
        assert_eq!(main_copy.call(100, Duration::from_secs(5)).await, Ok(100));
        host.quorum().set_voters(3, 1);
        assert_eq!(
            main_copy.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "branch turn"
        );
        host.passivate_grain_blocking(main_copy.key(), timeout)
            .expect("passivate");
        host.quorum().set_voters(3, 2);
        assert_eq!(
            main_copy.call(0, Duration::from_secs(5)).await,
            Ok(140),
            "main copy"
        );

        let branch = host
            .grain::<AsyncPersistOnPassivate>("branch")
            .expect("ref");
        assert_eq!(branch.call(100, Duration::from_secs(5)).await, Ok(100));
        host.passivate_grain_blocking(branch.key(), timeout)
            .expect("passivate");
        host.quorum().set_voters(3, 1);
        assert_eq!(
            branch.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "branch activation"
        );
        host.passivate_grain_blocking(branch.key(), timeout)
            .expect("passivate");
        host.quorum().set_voters(3, 2);
        assert_eq!(
            branch.call(0, Duration::from_secs(5)).await,
            Ok(140),
            "branch activation"
        );
    }

    /// A branch turn whose write fails caches nothing, so its retry runs and writes the branch.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_branch_turn_caches_its_reply_only_after_the_branch_write() {
        use dreamvm_core_actor::grain::{FaultAction, FaultOp, GrainStorageAdapter, RequestId};
        use dreamvm_host_runtime::grain_host::decode_grain_bytes;

        let (_atoms, host) = standalone_host();
        host.quorum().set_voters(3, 1);
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncHitCounter<SNAPSHOT>>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncHitCounter<SNAPSHOT>>("api").expect("ref");
        store.faults().inject(
            Some(FaultOp::PutBranch),
            Some(grain.key().clone()),
            1,
            FaultAction::FailIo("branch write failed".into()),
        );
        let id = RequestId(7);
        assert!(grain.call_with_id(id, 40).await.is_err());
        assert!(store.list_branches(grain.key()).expect("list").is_empty());
        // The retry starts from the stored branch, not from the failed turn's state.
        assert_eq!(grain.call_with_id(id, 40).await, Ok(40), "retry");
        let branches = store.list_branches(grain.key()).expect("list");
        let stored = branches[0].snapshot.as_ref().expect("branch snapshot");
        assert_eq!(decode_grain_bytes::<i64>(&stored.bytes), Ok(40));
    }

    /// A failed branch write stops the branch activation: a call queued behind the failed
    /// turn fails instead of committing on top of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_branch_write_failure_fails_the_queued_turn() {
        use dreamvm_core_actor::grain::{FaultAction, FaultOp, GrainStorageAdapter};
        use dreamvm_host_runtime::grain_host::decode_grain_bytes;

        let (_atoms, host) = standalone_host();
        host.quorum().set_voters(3, 1);
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncHitCounter<SNAPSHOT>>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncHitCounter<SNAPSHOT>>("api").expect("ref");
        assert_eq!(
            grain.call(0, Duration::from_secs(5)).await,
            Ok(0),
            "activate the branch"
        );
        store.faults().inject(
            Some(FaultOp::PutBranch),
            Some(grain.key().clone()),
            1,
            FaultAction::FailIo("branch write failed".into()),
        );
        let (failed, queued) = tokio::join!(
            grain.call(40, Duration::from_secs(5)),
            grain.call(2, Duration::from_secs(5))
        );
        assert!(failed.is_err());
        assert_ne!(queued, Ok(42), "the queued turn built on the failed one");
        let stored = store.list_branches(grain.key()).expect("list");
        let stored = stored[0].snapshot.as_ref().expect("branch snapshot");
        assert_ne!(decode_grain_bytes::<i64>(&stored.bytes), Ok(42));
    }

    static ASYNC_LEASED_PASSIVATIONS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    /// The async twin of [`super::LeasedCounter`].
    struct AsyncLeasedCounter;

    impl GrainSpec for AsyncLeasedCounter {
        const GRAIN_TYPE: &'static str = "async_leased_counter";
        const OPTIONS: GrainOptions =
            GrainOptions::single().durability(dreamvm_core_actor::grain::DurabilityMode::Snapshot);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            ASYNC_LEASED_PASSIVATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    /// Without its quorum, an async consistency grain refuses passivation too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_passivation_needs_consistency_admission() {
        use dreamvm_core_actor::grain::GrainStorageAdapter;

        let (_atoms, host) = standalone_host();
        host.quorum().set_voters(3, 2);
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncLeasedCounter>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncLeasedCounter>("c").expect("ref");
        assert_eq!(grain.call(5, Duration::from_secs(5)).await, Ok(5));

        host.quorum().set_voters(3, 1);
        assert!(
            host.passivate_grain_blocking(grain.key(), Duration::from_secs(1))
                .is_err()
        );
        assert_eq!(
            ASYNC_LEASED_PASSIVATIONS.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        let loaded = store.fence_bump_and_load(grain.key(), 1).expect("load");
        assert!(
            loaded.snapshot.is_none(),
            "wrote a snapshot without its quorum"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_main_copy_cut_off_without_durability() {
        main_copy_cut_off::<NONE>().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_main_copy_cut_off_with_snapshots() {
        main_copy_cut_off::<SNAPSHOT>().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_main_copy_cut_off_with_a_journal() {
        main_copy_cut_off::<JOURNAL>().await;
    }
}

/// A VM extension whose `Drop` looks up another extension on the same host.
struct ReadsExtensionOnDrop {
    host: std::sync::Weak<GrainHost>,
    dropped: std::sync::mpsc::Sender<()>,
}

struct OtherExtension;

impl Drop for ReadsExtensionOnDrop {
    fn drop(&mut self) {
        if let Some(host) = self.host.upgrade() {
            let _ = host.extension::<OtherExtension>();
        }
        let _ = self.dropped.send(());
    }
}

#[test]
fn replacing_an_extension_drops_the_old_value_outside_the_lock() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    host.insert_extension(Arc::new(OtherExtension));
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    host.insert_extension(Arc::new(ReadsExtensionOnDrop {
        host: Arc::downgrade(&host),
        dropped: dropped_tx.clone(),
    }));
    let replacer = Arc::clone(&host);
    std::thread::spawn(move || {
        replacer.insert_extension(Arc::new(ReadsExtensionOnDrop {
            host: Arc::downgrade(&replacer),
            dropped: dropped_tx,
        }));
    });
    dropped_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the replaced extension's Drop ran without deadlocking");
}

#[cfg(feature = "beam-core")]
#[test]
fn shutdown_drops_extensions_outside_the_lock() {
    use dreamvm_host_runtime::core_vm::VmIsolate;

    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let vm = VmIsolate::new();
        let host = vm.grain_host();
        host.insert_extension(Arc::new(OtherExtension));
        host.vm_extensions()
            .insert(ReadsExtensionOnDrop {
                host: Arc::downgrade(&host),
                dropped: dropped_tx,
            })
            .unwrap();
        assert!(vm.extension::<ReadsExtensionOnDrop>().is_some());
        drop(vm);
    });
    dropped_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("shutdown dropped the extension without deadlocking");
}

/// A stateless worker that answers with the epoch of the worker that ran the call.
#[cfg(feature = "tokio")]
struct EpochWorker;

#[cfg(feature = "tokio")]
impl dreamvm_host_runtime::grain_host::GrainSpec for EpochWorker {
    const GRAIN_TYPE: &'static str = "epoch_worker";
    const OPTIONS: GrainOptions = GrainOptions::stateless_worker(2);

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = u64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    async fn handle_call(
        (): (),
        ctx: &dreamvm_host_runtime::grain_host::GrainCtx<Self>,
    ) -> Result<u64, GrainError> {
        Ok(ctx.epoch().as_u64())
    }
}

/// Sequential calls to a full stateless pool go to its workers in turn.
#[cfg(feature = "tokio")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stateless_workers_take_sequential_calls_in_turn() {
    let (_atoms, host) = standalone_host();
    host.register_grain::<EpochWorker>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let grain = host.grain::<EpochWorker>("pool").expect("ref");
    let mut epochs = Vec::new();
    for _ in 0..6 {
        epochs.push(grain.call((), Duration::from_secs(5)).await.expect("call"));
    }
    // The first two calls start the two workers; later calls alternate between them.
    assert_eq!(epochs, [1, 2, 1, 2, 1, 2]);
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
    type Cast = NoMessage;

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
    assert_eq!(
        async_ref
            .call(7, Duration::from_secs(5))
            .await
            .expect("async call"),
        7
    );
    let sync_ref = vm.node().sync_grain::<ReminderGrain>("acct-2");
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
            .call(11, Duration::from_secs(5))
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
            .call(22, Duration::from_secs(5))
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
    use dreamvm_host_runtime::core_vm::VmIsolate;

    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn GrainStorageAdapter> =
        Arc::new(FsWalGrainStore::open(tmp.path()).expect("open initial FsWalGrainStore"));

    let vm = VmIsolate::new();
    let host = vm.grain_host();
    let host_weak = Arc::downgrade(&host);
    host.register_sync_grain::<ReminderGrain>(Arc::clone(&store))
        .expect("register sync grain on VmIsolate");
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
        "standalone VmIsolate grain host must retain store before drop"
    );

    // Drop VmIsolate without calling `.stop()`: Drop must evict and release the store.
    drop(vm);
    assert_eq!(
        Arc::strong_count(&store),
        1,
        "dropping standalone VmIsolate must release every grain host store reference"
    );
    assert!(
        host_weak.upgrade().is_none(),
        "standalone GrainHost must drop when VmIsolate drops"
    );

    drop(store);
    let reopened =
        FsWalGrainStore::open(tmp.path()).expect("reopen FsWalGrainStore after VmIsolate drop");
    drop(reopened);
}

#[cfg(feature = "tokio")]
mod fs_wal_schema_upcast {
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, FsWalGrainStore, GrainError, GrainKey, GrainOptions, GrainStorageAdapter,
        JournalRecord, JournalTurnKind, ReentrancyPolicy, SnapshotPayloadKind, SnapshotRecord,
    };
    use dreamvm_core_word::{BrandWord, RawWord};
    use dreamvm_host_runtime::NoMessage;
    use dreamvm_host_runtime::grain_host::{
        GrainCtx, GrainSpec, decode_grain_bytes, encode_grain_bytes,
    };
    use dreamvm_host_runtime::sdk::{ShutdownOutcome, Vm, VmConfig};
    use dreamvm_nif::core_codec::{
        BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder,
    };

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct LedgerStateV1 {
        owner: String,
        balance_cents: i64,
    }

    impl BeamEncode for LedgerStateV1 {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            (self.owner.clone(), self.balance_cents).encode_beam(sink)
        }
    }

    impl<'a> BeamDecode<'a> for LedgerStateV1 {
        fn decode_beam<'turn>(
            dec: &TurnDecoder<'a, 'turn>,
            word: BrandWord<'turn>,
        ) -> Result<Self, CoreDecodeError> {
            let (owner, balance_cents) = <(String, i64)>::decode_beam(dec, word)?;
            Ok(Self {
                owner,
                balance_cents,
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct LedgerCallV1Deposit(i64);

    impl BeamEncode for LedgerCallV1Deposit {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            self.0.encode_beam(sink)
        }
    }

    impl<'a> BeamDecode<'a> for LedgerCallV1Deposit {
        fn decode_beam<'turn>(
            dec: &TurnDecoder<'a, 'turn>,
            word: BrandWord<'turn>,
        ) -> Result<Self, CoreDecodeError> {
            Ok(Self(i64::decode_beam(dec, word)?))
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct LedgerStateV2 {
        owner: String,
        balance_cents: i64,
        vip_fee_waiver: bool,
    }

    impl BeamEncode for LedgerStateV2 {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            (self.owner.clone(), self.balance_cents, self.vip_fee_waiver).encode_beam(sink)
        }
    }

    impl<'a> BeamDecode<'a> for LedgerStateV2 {
        fn decode_beam<'turn>(
            dec: &TurnDecoder<'a, 'turn>,
            word: BrandWord<'turn>,
        ) -> Result<Self, CoreDecodeError> {
            let (owner, balance_cents, vip_fee_waiver) =
                <(String, i64, bool)>::decode_beam(dec, word)?;
            Ok(Self {
                owner,
                balance_cents,
                vip_fee_waiver,
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum LedgerCallV2 {
        Deposit(i64),
        VerifyStanding,
        CreditFrom { sender: String, amount: i64 },
        TransferTo { recipient: String, amount: i64 },
    }

    impl BeamEncode for LedgerCallV2 {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            match self {
                Self::Deposit(c) => (0_i64, *c, String::new()).encode_beam(sink),
                Self::VerifyStanding => (1_i64, 0_i64, String::new()).encode_beam(sink),
                Self::CreditFrom { sender, amount } => {
                    (2_i64, *amount, sender.clone()).encode_beam(sink)
                }
                Self::TransferTo { recipient, amount } => {
                    (3_i64, *amount, recipient.clone()).encode_beam(sink)
                }
            }
        }
    }

    impl<'a> BeamDecode<'a> for LedgerCallV2 {
        fn decode_beam<'turn>(
            dec: &TurnDecoder<'a, 'turn>,
            word: BrandWord<'turn>,
        ) -> Result<Self, CoreDecodeError> {
            let (tag, amount, peer) = <(i64, i64, String)>::decode_beam(dec, word)?;
            match tag {
                0 => Ok(Self::Deposit(amount)),
                1 => Ok(Self::VerifyStanding),
                2 => Ok(Self::CreditFrom {
                    sender: peer,
                    amount,
                }),
                3 => Ok(Self::TransferTo {
                    recipient: peer,
                    amount,
                }),
                _ => Err(CoreDecodeError::WrongType {
                    expected: "LedgerCallV2 tag 0..=3",
                    actual: "integer",
                }),
            }
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum LedgerReplyV2 {
        Balance(i64),
        Standing(bool),
        Settled {
            sender_balance: i64,
            recipient_balance: i64,
            fee_cents: i64,
        },
    }

    impl BeamEncode for LedgerReplyV2 {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            match self {
                Self::Balance(b) => (0_i64, *b, 0_i64, 0_i64).encode_beam(sink),
                Self::Standing(v) => (1_i64, i64::from(*v), 0_i64, 0_i64).encode_beam(sink),
                Self::Settled {
                    sender_balance,
                    recipient_balance,
                    fee_cents,
                } => (2_i64, *sender_balance, *recipient_balance, *fee_cents).encode_beam(sink),
            }
        }
    }

    impl<'a> BeamDecode<'a> for LedgerReplyV2 {
        fn decode_beam<'turn>(
            dec: &TurnDecoder<'a, 'turn>,
            word: BrandWord<'turn>,
        ) -> Result<Self, CoreDecodeError> {
            let (tag, a, b, c) = <(i64, i64, i64, i64)>::decode_beam(dec, word)?;
            match tag {
                0 => Ok(Self::Balance(a)),
                1 => Ok(Self::Standing(a != 0)),
                2 => Ok(Self::Settled {
                    sender_balance: a,
                    recipient_balance: b,
                    fee_cents: c,
                }),
                _ => Err(CoreDecodeError::WrongType {
                    expected: "LedgerReplyV2 tag 0..=2",
                    actual: "integer",
                }),
            }
        }
    }

    struct UpcastLedgerGrain;

    impl GrainSpec for UpcastLedgerGrain {
        const GRAIN_TYPE: &'static str = "fs_wal_upcast_ledger";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .reentrancy(ReentrancyPolicy::CallChain)
            .schema(2);

        type Key = String;
        type State = LedgerStateV2;
        type Call = LedgerCallV2;
        type Reply = LedgerReplyV2;
        type Cast = NoMessage;

        fn initial_state(key: &String) -> Self::State {
            LedgerStateV2 {
                owner: key.clone(),
                balance_cents: 0,
                vip_fee_waiver: false,
            }
        }

        fn upcast(from_schema: u32, raw_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
            match from_schema {
                1 => {
                    let v1: LedgerStateV1 = decode_grain_bytes(raw_bytes)?;
                    encode_grain_bytes(&LedgerStateV2 {
                        owner: v1.owner,
                        balance_cents: v1.balance_cents,
                        vip_fee_waiver: v1.balance_cents >= 50_000,
                    })
                }
                _ => Err(GrainError::MissingUpcast {
                    from_schema,
                    target_schema: Self::OPTIONS.schema,
                }),
            }
        }

        fn upcast_entry(from_schema: u32, entry_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
            match from_schema {
                1 => {
                    let LedgerCallV1Deposit(cents) =
                        decode_grain_bytes::<LedgerCallV1Deposit>(entry_bytes)?;
                    encode_grain_bytes(&LedgerCallV2::Deposit(cents))
                }
                _ => Err(GrainError::MissingJournalUpcast {
                    from_schema,
                    target_schema: Self::OPTIONS.schema,
                }),
            }
        }

        async fn handle_call(
            req: Self::Call,
            ctx: &GrainCtx<Self>,
        ) -> Result<Self::Reply, GrainError> {
            match req {
                LedgerCallV2::Deposit(cents) => Ok(ctx.update(|s| {
                    s.balance_cents += cents;
                    if s.balance_cents >= 50_000 {
                        s.vip_fee_waiver = true;
                    }
                    LedgerReplyV2::Balance(s.balance_cents)
                })),
                LedgerCallV2::VerifyStanding => {
                    Ok(ctx.state(|s| LedgerReplyV2::Standing(s.vip_fee_waiver)))
                }
                LedgerCallV2::CreditFrom { sender, amount } => {
                    let standing = ctx
                        .grain::<UpcastLedgerGrain>(&sender)
                        .call(LedgerCallV2::VerifyStanding)
                        .await?;
                    let fee_cents = match standing {
                        LedgerReplyV2::Standing(true) => 0,
                        _ => 25,
                    };
                    let recipient_balance = ctx.update(|s| {
                        s.balance_cents += amount;
                        s.balance_cents
                    });
                    Ok(LedgerReplyV2::Settled {
                        sender_balance: 0,
                        recipient_balance,
                        fee_cents,
                    })
                }
                LedgerCallV2::TransferTo { recipient, amount } => {
                    const MAX_FEE: i64 = 25;
                    ctx.update(|s| s.balance_cents -= amount + MAX_FEE);
                    let sender = ctx.id().clone();
                    let LedgerReplyV2::Settled {
                        recipient_balance,
                        fee_cents,
                        ..
                    } = ctx
                        .grain::<UpcastLedgerGrain>(&recipient)
                        .call(LedgerCallV2::CreditFrom { sender, amount })
                        .await?
                    else {
                        panic!("expected Settled");
                    };
                    let sender_balance = ctx.update(|s| {
                        s.balance_cents += MAX_FEE - fee_cents;
                        s.balance_cents
                    });
                    Ok(LedgerReplyV2::Settled {
                        sender_balance,
                        recipient_balance,
                        fee_cents,
                    })
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fs_wal_v1_snapshot_and_journal_upcast_cleanly_to_v2() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(FsWalGrainStore::open(tmp.path()).expect("open FsWalGrainStore"));
        let key = GrainKey::from_static("fs_wal_upcast_ledger", "acct-vip");

        let loaded = store.fence_bump_and_load(&key, 1).expect("fence");
        store
            .put_snapshot(
                &key,
                loaded.epoch,
                &SnapshotRecord {
                    epoch: loaded.epoch,
                    last_turn_seq: 1,
                    schema: 1,
                    payload_kind: SnapshotPayloadKind::PortableEtf,
                    bytes: encode_grain_bytes(&LedgerStateV1 {
                        owner: "acct-vip".into(),
                        balance_cents: 50_000,
                    })
                    .unwrap(),
                    dedup_entries: Vec::new(),
                },
                1,
            )
            .expect("put v1 snapshot");
        store
            .append_journal(
                &key,
                loaded.epoch,
                &[
                    JournalRecord::TurnStart {
                        turn_seq: 2,
                        schema: 1,
                        request_id: None,
                        kind: JournalTurnKind::Call,
                        payload: encode_grain_bytes(&LedgerCallV1Deposit(5_000)).unwrap(),
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: 2,
                        reply_bytes: encode_grain_bytes(&LedgerReplyV2::Balance(55_000)).unwrap(),
                    },
                ],
            )
            .expect("append v1 journal");

        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        vm.node()
            .register_grain::<UpcastLedgerGrain>(store as Arc<dyn GrainStorageAdapter>)
            .expect("register UpcastLedgerGrain");

        // Waking `"acct-vip"` runs `upcast(1, ...)` + `upcast_entry(1, ...)` (`50_000 + 5_000 = 55_000`)
        // and grants the VIP fee waiver (`fee_cents == 0`) on a reentrant `CallChain` transfer.
        let vip = vm.node().grain::<UpcastLedgerGrain>("acct-vip");
        let settled = vip
            .call(
                LedgerCallV2::TransferTo {
                    recipient: "acct-merchant".into(),
                    amount: 1_000,
                },
                Duration::from_secs(5),
            )
            .await
            .expect("vip transfer");
        assert_eq!(
            settled,
            LedgerReplyV2::Settled {
                sender_balance: 54_000,
                recipient_balance: 1_000,
                fee_cents: 0,
            }
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }
}

/// A branch counter whose negative calls fail with the handler's own `StaleEpoch`.
struct StaleReporter;

static STALE_REPORTER_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn own_stale_epoch() -> GrainError {
    GrainError::StaleEpoch(dreamvm_core_actor::grain::StaleEpoch {
        attempted_epoch: 7,
        current_epoch: 8,
    })
}

impl SyncGrainSpec for StaleReporter {
    const GRAIN_TYPE: &'static str = "stale_reporter";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Snapshot)
        .partition(PartitionPolicy::Availability);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    const MERGE: Option<MergeFn<i64>> = Some(add_branch);

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        STALE_REPORTER_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if delta < 0 {
            return Err(own_stale_epoch());
        }
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }
}

/// A handler's own `StaleEpoch` on a branch is its reply, not a reason to run it again.
#[test]
fn sync_branch_handler_stale_epoch_runs_once() {
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<StaleReporter>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let grain = host.sync_grain::<StaleReporter>("api").expect("ref");
    host.quorum().set_voters(3, 1);
    assert_eq!(
        grain.call_blocking(-1, Duration::from_secs(1)),
        Err(own_stale_epoch())
    );
    assert_eq!(
        STALE_REPORTER_RUNS.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[cfg(feature = "tokio")]
mod branch_turns {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainOptions, GrainStorageAdapter, InMemoryGrainStore,
        PartitionPolicy,
    };
    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec, MergeFn, decode_grain_bytes};
    use tokio::sync::Notify;

    use super::{add_branch, own_stale_epoch, standalone_host};

    static RUNS: AtomicUsize = AtomicUsize::new(0);
    static HOLDING: AtomicBool = AtomicBool::new(false);
    static RELEASE: Notify = Notify::const_new();

    /// A branch counter: negative calls fail with the handler's own `StaleEpoch`,
    /// and a zero call holds its turn until released.
    struct HeldCounter;

    impl GrainSpec for HeldCounter {
        const GRAIN_TYPE: &'static str = "held_counter";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = i64;

        const MERGE: Option<MergeFn<i64>> = Some(add_branch);

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            RUNS.fetch_add(1, Ordering::SeqCst);
            if delta < 0 {
                return Err(own_stale_epoch());
            }
            if delta == 0 {
                HOLDING.store(true, Ordering::SeqCst);
                RELEASE.notified().await;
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
    }

    /// A handler's own `StaleEpoch` on a branch is its reply, not a reason to run it again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_branch_handler_stale_epoch_runs_once() {
        let (_atoms, host) = standalone_host();
        host.register_grain::<HeldCounter>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = host.grain::<HeldCounter>("stale").expect("ref");
        host.quorum().set_voters(3, 1);
        let before = RUNS.load(Ordering::SeqCst);
        assert_eq!(
            grain.call(-1, Duration::from_secs(5)).await,
            Err(own_stale_epoch())
        );
        assert_eq!(RUNS.load(Ordering::SeqCst) - before, 1);
    }

    /// A branch handler's own `StaleEpoch` is that call's reply; work queued behind it
    /// still runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_branch_handler_error_leaves_queued_work_alone() {
        HOLDING.store(false, Ordering::SeqCst);
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<HeldCounter>(store.clone())
            .expect("register");
        let grain = Arc::new(host.grain::<HeldCounter>("queued").expect("ref"));
        host.quorum().set_voters(3, 1);

        let held = tokio::spawn({
            let grain = Arc::clone(&grain);
            async move { grain.call(0, Duration::from_secs(5)).await }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !HOLDING.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "turn never started");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // Poll the failing call once so it is queued before the cast.
        let mut failing = Box::pin(grain.call(-1, Duration::from_secs(5)));
        tokio::select! {
            biased;
            _ = &mut failing => panic!("the call ran before the held turn finished"),
            () = std::future::ready(()) => {}
        }
        grain.cast(5).expect("cast accepted");
        RELEASE.notify_one();
        assert_eq!(held.await.expect("join"), Ok(0));
        assert_eq!(failing.await, Err(own_stale_epoch()));
        assert_eq!(
            grain.call(1, Duration::from_secs(5)).await,
            Ok(6),
            "the queued cast ran"
        );
    }

    /// A cast a branch accepted before the heal still lands in the branch.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cast_accepted_before_heal_reaches_the_branch() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<HeldCounter>(store.clone())
            .expect("register");
        let grain = Arc::new(host.grain::<HeldCounter>("held").expect("ref"));
        host.quorum().set_voters(3, 1);

        let held = tokio::spawn({
            let grain = Arc::clone(&grain);
            async move { grain.call(0, Duration::from_secs(5)).await }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !HOLDING.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "turn never started");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        grain.cast(5).expect("cast accepted");
        host.quorum().set_voters(3, 2);
        RELEASE.notify_one();
        assert_eq!(held.await.expect("join"), Ok(0));

        // Wait until the branch record holds the cast.
        let branch_value = || {
            store.list_branches(grain.key()).ok().and_then(|branches| {
                let snap = branches.first()?.snapshot.as_ref()?;
                decode_grain_bytes::<i64>(&snap.bytes).ok()
            })
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while branch_value() != Some(5) {
            assert!(
                std::time::Instant::now() < deadline,
                "the cast never reached the branch: {:?}",
                branch_value()
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // The main copy's activation merges the branch.
        assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(6));
    }
}

mod retired_state_drop {
    use std::sync::{Arc, OnceLock, Weak};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainOptions, InMemoryGrainStore, PartitionPolicy,
    };
    use dreamvm_core_word::{BrandWord, RawWord};
    use dreamvm_host_runtime::grain_host::{GrainHost, MergeFn, SyncGrainCtx, SyncGrainSpec};
    use dreamvm_nif::core_codec::{
        BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TermSink, TurnDecoder,
    };

    use super::standalone_host;
    use dreamvm_host_runtime::NoMessage;

    static HOST: OnceLock<Weak<GrainHost>> = OnceLock::new();

    /// A count whose destructor inspects the host that held it.
    #[derive(Debug, PartialEq, Eq)]
    struct InspectsHostOnDrop(i64);

    impl Drop for InspectsHostOnDrop {
        fn drop(&mut self) {
            if let Some(host) = HOST.get().and_then(Weak::upgrade) {
                let _ = host.info();
            }
        }
    }

    impl BeamEncode for InspectsHostOnDrop {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            self.0.encode_beam(sink)
        }
    }

    impl<'a> BeamDecode<'a> for InspectsHostOnDrop {
        fn decode_beam<'turn>(
            dec: &TurnDecoder<'a, 'turn>,
            word: BrandWord<'turn>,
        ) -> Result<Self, CoreDecodeError> {
            Ok(Self(i64::decode_beam(dec, word)?))
        }
    }

    struct DropProbe;

    impl SyncGrainSpec for DropProbe {
        const GRAIN_TYPE: &'static str = "drop_probe";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = InspectsHostOnDrop;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        const MERGE: Option<MergeFn<InspectsHostOnDrop>> = Some(|main, branch, _meta| {
            main.0 += branch.0;
            Ok(())
        });

        fn initial_state(_key: &String) -> InspectsHostOnDrop {
            InspectsHostOnDrop(0)
        }

        fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                n.0 += delta;
                n.0
            }))
        }
    }

    /// Retiring a healed branch activation drops its state outside the host's locks.
    #[test]
    fn retiring_a_branch_drops_its_state_outside_the_lock() {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (_atoms, host) = standalone_host();
            HOST.set(Arc::downgrade(&host)).expect("first host");
            host.register_sync_grain::<DropProbe>(Arc::new(InMemoryGrainStore::new()))
                .expect("register");
            let grain = host.sync_grain::<DropProbe>("api").expect("ref");
            host.quorum().set_voters(3, 1);
            let branch = grain.call_blocking(4, Duration::from_secs(1));
            host.quorum().set_voters(3, 2);
            let main = grain.call_blocking(1, Duration::from_secs(1));
            let _ = done_tx.send((branch, main));
        });
        let (branch, main) = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("retiring the branch did not deadlock");
        assert_eq!(branch, Ok(4));
        // The main copy's activation merged the branch.
        assert_eq!(main, Ok(5));
    }
}

/// Stores a branch with no turns, as a cut-off node leaves one.
fn put_empty_branch(store: &InMemoryGrainStore, key: &dreamvm_core_actor::grain::GrainKey) {
    use dreamvm_core_actor::grain::{BranchId, BranchRecord};
    let branch_id = BranchId(5);
    store
        .put_branch(
            key,
            &BranchRecord {
                branch_id,
                origin_epoch: 0,
                schema: 1,
                snapshot: None,
                journal_entries: Vec::new(),
                meta: BranchMeta {
                    branch_id,
                    created_epoch_ms: 1,
                    node_name: "cut@127.0.0.1".into(),
                    creation: 1,
                },
            },
        )
        .expect("put branch");
}

mod reconcile_from_own_turn {
    use std::sync::{Arc, OnceLock, Weak};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainOptions, InMemoryGrainStore, PartitionPolicy,
        ReconcileRefusal,
    };
    use dreamvm_host_runtime::grain_host::{GrainHost, MergeFn, SyncGrainCtx, SyncGrainSpec};

    use super::{add_branch, standalone_host};
    use dreamvm_host_runtime::NoMessage;

    static SYNC_HOST: OnceLock<Weak<GrainHost>> = OnceLock::new();

    /// A counter whose call reconciles its own branches.
    struct SelfReconciler;

    impl SyncGrainSpec for SelfReconciler {
        const GRAIN_TYPE: &'static str = "self_reconciler";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = ();
        type Reply = usize;
        type Cast = NoMessage;

        const MERGE: Option<MergeFn<i64>> = Some(add_branch);

        fn initial_state(_key: &String) -> i64 {
            0
        }

        fn handle_call((): (), ctx: &SyncGrainCtx<Self>) -> Result<usize, GrainError> {
            let host = SYNC_HOST.get().and_then(Weak::upgrade).expect("host");
            let key = host.sync_grain::<Self>(ctx.id())?.key().clone();
            host.reconcile_sync_branches(&key)
        }
    }

    #[test]
    fn sync_turn_cannot_reconcile_its_own_grain() {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (_atoms, host) = standalone_host();
            SYNC_HOST.set(Arc::downgrade(&host)).expect("first host");
            let store = Arc::new(InMemoryGrainStore::new());
            host.register_sync_grain::<SelfReconciler>(store.clone())
                .expect("register");
            let grain = host.sync_grain::<SelfReconciler>("api").expect("ref");
            super::put_empty_branch(&store, grain.key());
            let _ = done_tx.send(grain.call_blocking((), Duration::from_secs(5)));
        });
        let reply = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the turn did not deadlock");
        assert_eq!(
            reply,
            Err(GrainError::ReconcileRefused(ReconcileRefusal::OwnTurn))
        );
    }

    #[cfg(feature = "tokio")]
    mod async_turn {
        use std::sync::{Arc, OnceLock, Weak};
        use std::time::Duration;

        use dreamvm_core_actor::grain::{
            DurabilityMode, GrainError, GrainOptions, InMemoryGrainStore, PartitionPolicy,
            ReconcileRefusal,
        };
        use dreamvm_host_runtime::grain_host::{GrainCtx, GrainHost, GrainSpec, MergeFn};

        use super::super::{add_branch, standalone_host};
        use dreamvm_host_runtime::NoMessage;

        static ASYNC_HOST: OnceLock<Weak<GrainHost>> = OnceLock::new();

        struct AsyncSelfReconciler;

        impl GrainSpec for AsyncSelfReconciler {
            const GRAIN_TYPE: &'static str = "async_self_reconciler";
            const OPTIONS: GrainOptions = GrainOptions::single()
                .durability(DurabilityMode::Snapshot)
                .partition(PartitionPolicy::Availability);

            type Key = String;
            type State = i64;
            type Call = ();
            type Reply = usize;
            type Cast = NoMessage;

            const MERGE: Option<MergeFn<i64>> = Some(add_branch);

            fn initial_state(_key: &String) -> i64 {
                0
            }

            async fn handle_call((): (), ctx: &GrainCtx<Self>) -> Result<usize, GrainError> {
                let host = ASYNC_HOST.get().and_then(Weak::upgrade).expect("host");
                let key = host.grain::<Self>(ctx.id())?.key().clone();
                host.reconcile_branches(&key).await
            }
        }

        static BLOCKING_HOST: OnceLock<Weak<GrainHost>> = OnceLock::new();

        /// Reconciles its own branches with the blocking entry point.
        struct BlockingSelfReconciler;

        impl GrainSpec for BlockingSelfReconciler {
            const GRAIN_TYPE: &'static str = "blocking_self_reconciler";
            const OPTIONS: GrainOptions = GrainOptions::single()
                .durability(DurabilityMode::Snapshot)
                .partition(PartitionPolicy::Availability);

            type Key = String;
            type State = i64;
            type Call = ();
            type Reply = usize;
            type Cast = NoMessage;

            const MERGE: Option<MergeFn<i64>> = Some(add_branch);

            fn initial_state(_key: &String) -> i64 {
                0
            }

            async fn handle_call((): (), ctx: &GrainCtx<Self>) -> Result<usize, GrainError> {
                let host = BLOCKING_HOST.get().and_then(Weak::upgrade).expect("host");
                let key = host.grain::<Self>(ctx.id())?.key().clone();
                host.reconcile_branches_blocking(&key)
            }
        }

        #[tokio::test(flavor = "current_thread")]
        async fn blocking_turn_cannot_reconcile_its_own_grain() {
            let (_atoms, host) = standalone_host();
            BLOCKING_HOST
                .set(Arc::downgrade(&host))
                .expect("first host");
            let store = Arc::new(InMemoryGrainStore::new());
            host.register_grain::<BlockingSelfReconciler>(store.clone())
                .expect("register");
            let grain = host.grain::<BlockingSelfReconciler>("api").expect("ref");
            super::super::put_empty_branch(&store, grain.key());
            let reply = tokio::time::timeout(
                Duration::from_secs(5),
                grain.call((), Duration::from_secs(5)),
            )
            .await
            .expect("the turn did not deadlock");
            assert_eq!(
                reply,
                Err(GrainError::ReconcileRefused(ReconcileRefusal::OwnTurn))
            );
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn async_turn_cannot_reconcile_its_own_grain() {
            let (_atoms, host) = standalone_host();
            ASYNC_HOST.set(Arc::downgrade(&host)).expect("first host");
            let store = Arc::new(InMemoryGrainStore::new());
            host.register_grain::<AsyncSelfReconciler>(store.clone())
                .expect("register");
            let grain = host.grain::<AsyncSelfReconciler>("api").expect("ref");
            super::super::put_empty_branch(&store, grain.key());
            let reply = tokio::time::timeout(
                Duration::from_secs(5),
                grain.call((), Duration::from_secs(5)),
            )
            .await
            .expect("the turn did not deadlock");
            assert_eq!(
                reply,
                Err(GrainError::ReconcileRefused(ReconcileRefusal::OwnTurn))
            );
        }
    }
}

/// Reconciliation that crashes or races with a branch writer.
mod reconcile_commit {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        BranchId, BranchMeta, BranchRecord, GrainKey, GrainStorageAdapter, InMemoryGrainStore,
        JournalRecord, ListKeysPage, LoadedGrainRecord, ReminderId, ReminderRecord,
        RewriteLoadOutcome, SnapshotPayloadKind, SnapshotRecord, StorageError,
    };
    use dreamvm_host_runtime::grain_host::encode_grain_bytes;
    use erly_symbols::Atom;

    use super::{HitCounter, SNAPSHOT, standalone_host};

    /// An in-memory store whose reconcile commit can fail once, whose next branch listing
    /// can race with a branch writer, and which can lose the reply to an effect write.
    #[derive(Default)]
    pub(super) struct Interposed {
        inner: InMemoryGrainStore,
        /// The next effect result is stored, but its append returns `Io`.
        pub(super) lose_effect_reply: AtomicBool,
        fail_next_commit: AtomicBool,
        /// Written just after a later listing is taken, as a late branch turn would be: after
        /// skipping the given number of listings.
        write_after_list: Mutex<Option<(usize, GrainKey, BranchRecord)>>,
        /// Runs once, at the start of the next branch listing.
        before_next_list: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl GrainStorageAdapter for Interposed {
        fn store_id(&self) -> dreamvm_core_actor::grain::StoreId {
            self.inner.store_id()
        }

        fn current_epoch(&self, key: &GrainKey) -> Result<u64, StorageError> {
            GrainStorageAdapter::current_epoch(&self.inner, key)
        }

        fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError> {
            self.inner.claim_fence(key, epoch)
        }

        fn fence_bump_and_load(
            &self,
            key: &GrainKey,
            min_next_epoch: u64,
        ) -> Result<LoadedGrainRecord, StorageError> {
            self.inner.fence_bump_and_load(key, min_next_epoch)
        }

        fn put_snapshot(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: &SnapshotRecord,
            prune_journal_through: u64,
        ) -> Result<(), StorageError> {
            self.inner
                .put_snapshot(key, epoch, snapshot, prune_journal_through)
        }

        fn replace_snapshot_and_journal(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: Option<&SnapshotRecord>,
            journal: &[JournalRecord],
        ) -> Result<(), StorageError> {
            self.inner
                .replace_snapshot_and_journal(key, epoch, snapshot, journal)
        }

        fn append_journal(
            &self,
            key: &GrainKey,
            epoch: u64,
            records: &[JournalRecord],
        ) -> Result<(), StorageError> {
            self.inner.append_journal(key, epoch, records)?;
            let effect = matches!(records, [JournalRecord::EffectCompletion { .. }]);
            if effect && self.lose_effect_reply.swap(false, Ordering::SeqCst) {
                return Err(StorageError::Io("reply lost".into()));
            }
            Ok(())
        }

        fn put_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder: &ReminderRecord,
        ) -> Result<(), StorageError> {
            self.inner.put_reminder(key, epoch, reminder)
        }

        fn ack_or_advance_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder_id: ReminderId,
            expected_due_epoch_ms: u64,
            next_due_ms: Option<u64>,
        ) -> Result<bool, StorageError> {
            self.inner.ack_or_advance_reminder(
                key,
                epoch,
                reminder_id,
                expected_due_epoch_ms,
                next_due_ms,
            )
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
            self.inner.fence_bump_and_snapshot_if_epoch(
                key,
                expected_from_epoch,
                new_epoch,
                prune_through,
                snapshot,
            )
        }

        fn cancel_reminder(
            &self,
            key: &GrainKey,
            epoch: u64,
            reminder_id: ReminderId,
            receipt: Option<&dreamvm_core_actor::grain::CancelReceipt<'_>>,
        ) -> Result<bool, StorageError> {
            self.inner.cancel_reminder(key, epoch, reminder_id, receipt)
        }

        fn list_shard_reminders(
            &self,
            shard_idx: usize,
            shard_count: usize,
        ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError> {
            self.inner.list_shard_reminders(shard_idx, shard_count)
        }

        fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError> {
            self.inner.put_branch(key, branch)
        }

        fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError> {
            let hook = self.before_next_list.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            let listed = self.inner.list_branches(key)?;
            let mut pending = self.write_after_list.lock().unwrap();
            match pending.as_mut() {
                Some((skip, _, _)) if *skip > 0 => *skip -= 1,
                Some(_) => {
                    let (_, k, late) = pending.take().expect("pending write");
                    self.inner.put_branch(&k, &late)?;
                }
                None => {}
            }
            Ok(listed)
        }

        fn merge_branches(
            &self,
            key: &GrainKey,
            epoch: u64,
            snapshot: Option<(&SnapshotRecord, u64)>,
            merged: &[BranchRecord],
        ) -> Result<(), StorageError> {
            if self.fail_next_commit.swap(false, Ordering::SeqCst) {
                return Err(StorageError::Io("crashed during reconcile".into()));
            }
            self.inner.merge_branches(key, epoch, snapshot, merged)
        }

        fn has_state(&self, key: &GrainKey) -> Result<bool, StorageError> {
            self.inner.has_state(key)
        }

        fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError> {
            self.inner.purge_grain(key)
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

    fn branch_holding(hits: i64) -> BranchRecord {
        let branch_id = BranchId(11);
        BranchRecord {
            branch_id,
            origin_epoch: 0,
            schema: 1,
            snapshot: Some(SnapshotRecord {
                epoch: 0,
                last_turn_seq: 0,
                schema: 1,
                payload_kind: SnapshotPayloadKind::PortableEtf,
                bytes: encode_grain_bytes(&hits).expect("encode"),
                dedup_entries: Vec::new(),
            }),
            journal_entries: Vec::new(),
            meta: BranchMeta {
                branch_id,
                created_epoch_ms: 1,
                node_name: "cut@127.0.0.1".into(),
                creation: 1,
            },
        }
    }

    /// A reconcile that fails while committing merges the branch exactly once on retry.
    #[test]
    fn a_retried_reconcile_merges_a_branch_once() {
        let timeout = Duration::from_secs(1);
        let (_atoms, host) = standalone_host();
        let store = Arc::new(Interposed::default());
        host.register_sync_grain::<HitCounter<SNAPSHOT>>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<HitCounter<SNAPSHOT>>("api").expect("ref");
        assert_eq!(grain.call_blocking(100, timeout), Ok(100));
        store
            .put_branch(grain.key(), &branch_holding(40))
            .expect("branch");

        store.fail_next_commit.store(true, Ordering::SeqCst);
        assert!(host.reconcile_sync_branches(grain.key()).is_err());
        assert_eq!(host.reconcile_sync_branches(grain.key()), Ok(1));
        assert_eq!(grain.call_blocking(0, timeout), Ok(140));
    }

    /// A main copy that stops after a reconciliation picked it is activated again, and that
    /// activation merges the branch, instead of the reconciliation failing.
    #[test]
    fn a_reconcile_whose_main_copy_stops_activates_it_again() {
        let timeout = Duration::from_secs(1);
        let (_atoms, host) = standalone_host();
        let store = Arc::new(Interposed::default());
        host.register_sync_grain::<HitCounter<SNAPSHOT>>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<HitCounter<SNAPSHOT>>("api").expect("ref");
        assert_eq!(grain.call_blocking(100, timeout), Ok(100));
        store
            .put_branch(grain.key(), &branch_holding(40))
            .expect("branch");

        // The storage adapter passivates the grain once the reconciliation holds its main copy.
        let passivating = Arc::clone(&host);
        let key = grain.key().clone();
        *store.before_next_list.lock().unwrap() = Some(Box::new(move || {
            passivating
                .passivate_grain_blocking(&key, Duration::from_secs(1))
                .expect("passivate");
        }));
        assert_eq!(host.reconcile_sync_branches(grain.key()), Ok(0));
        assert!(store.list_branches(grain.key()).unwrap().is_empty());
        assert_eq!(grain.call_blocking(0, timeout), Ok(140));
    }

    /// A branch write that lands while reconcile is merging is merged, not deleted, whether
    /// it lands before the merge step reads the branch again or just before it commits.
    #[test]
    fn a_branch_write_during_reconcile_is_kept() {
        branch_write_during_reconcile_is_kept(0);
        branch_write_during_reconcile_is_kept(1);
    }

    fn branch_write_during_reconcile_is_kept(listings_before_write: usize) {
        let timeout = Duration::from_secs(1);
        let (_atoms, host) = standalone_host();
        let store = Arc::new(Interposed::default());
        host.register_sync_grain::<HitCounter<SNAPSHOT>>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<HitCounter<SNAPSHOT>>("api").expect("ref");
        assert_eq!(grain.call_blocking(100, timeout), Ok(100));
        store
            .put_branch(grain.key(), &branch_holding(40))
            .expect("branch");

        *store.write_after_list.lock().unwrap() = Some((
            listings_before_write,
            grain.key().clone(),
            branch_holding(45),
        ));
        let merged = host.reconcile_sync_branches(grain.key());
        assert_eq!(merged, Ok(1));
        assert!(store.list_branches(grain.key()).unwrap().is_empty());
        assert_eq!(
            grain.call_blocking(0, timeout),
            Ok(145),
            "write after {listings_before_write} listings"
        );
    }
}

/// An effect whose journal write fails without saying whether it was stored.
mod uncertain_effect_write {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, FaultAction, FaultOp, GrainError, GrainOptions, InMemoryGrainStore,
    };
    use dreamvm_host_runtime::grain_host::{SyncGrainCtx, SyncGrainSpec};

    use super::standalone_host;
    use dreamvm_host_runtime::NoMessage;

    /// A payment whose first journal write fails.
    struct Payment {
        store: Arc<InMemoryGrainStore>,
        fail_write: AtomicBool,
        charges: AtomicUsize,
    }

    impl Payment {
        fn new() -> Self {
            Self {
                store: Arc::new(InMemoryGrainStore::new()),
                fail_write: AtomicBool::new(true),
                charges: AtomicUsize::new(0),
            }
        }

        fn charge(&self) -> Result<u64, GrainError> {
            if self.fail_write.swap(false, Ordering::SeqCst) {
                self.store.faults().inject(
                    Some(FaultOp::AppendJournal),
                    None,
                    1,
                    FaultAction::FailIo("effect write failed".into()),
                );
            }
            self.charges.fetch_add(1, Ordering::SeqCst);
            Ok(1)
        }
    }

    static SYNC: LazyLock<Payment> = LazyLock::new(Payment::new);

    struct SyncPayer;

    impl SyncGrainSpec for SyncPayer {
        const GRAIN_TYPE: &'static str = "uncertain_sync_payer";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = u64;
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> u64 {
            0
        }

        fn handle_call(amount: u64, ctx: &SyncGrainCtx<Self>) -> Result<u64, GrainError> {
            if amount > 0 {
                // Retries a failed effect, then goes on without it.
                let charge = || ctx.effect(|| SYNC.charge());
                let _ = charge().or_else(|_| charge());
            }
            Ok(ctx.update(|paid| {
                *paid += amount;
                *paid
            }))
        }
    }

    /// The running turn can neither rerun the effect nor commit without it; the next
    /// activation resumes the turn.
    #[test]
    fn a_sync_turn_stops_and_is_resumed() {
        let timeout = Duration::from_secs(5);
        let (_atoms, host) = standalone_host();
        host.register_sync_grain::<SyncPayer>(SYNC.store.clone())
            .expect("register");
        let grain = host.sync_grain::<SyncPayer>("a").expect("ref");
        assert!(grain.call_blocking(5, timeout).is_err());
        assert_eq!(SYNC.charges.load(Ordering::SeqCst), 1);
        assert_eq!(grain.call_blocking(0, timeout), Ok(5));
        assert_eq!(SYNC.charges.load(Ordering::SeqCst), 2);
    }

    #[cfg(feature = "tokio")]
    mod async_host {
        use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec};
        use std::time::Duration;

        use super::super::reconcile_commit::Interposed;
        use super::{
            Arc, DurabilityMode, GrainError, GrainOptions, LazyLock, Ordering, Payment,
            standalone_host,
        };
        use dreamvm_host_runtime::NoMessage;

        static ASYNC: LazyLock<Payment> = LazyLock::new(Payment::new);

        struct AsyncPayer;

        impl GrainSpec for AsyncPayer {
            const GRAIN_TYPE: &'static str = "uncertain_async_payer";
            const OPTIONS: GrainOptions =
                GrainOptions::single().durability(DurabilityMode::Journal);

            type Key = String;
            type State = u64;
            type Call = u64;
            type Reply = u64;
            type Cast = NoMessage;

            fn initial_state(_key: &String) -> u64 {
                0
            }

            async fn handle_call(amount: u64, ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
                if amount > 0 && ctx.effect(|| ASYNC.charge()).await.is_err() {
                    let _ = ctx.effect(|| ASYNC.charge()).await;
                }
                Ok(ctx.update(|paid| {
                    *paid += amount;
                    *paid
                }))
            }
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn an_async_turn_stops_and_is_resumed() {
            let (_atoms, host) = standalone_host();
            host.register_grain::<AsyncPayer>(ASYNC.store.clone())
                .expect("register");
            let grain = host.grain::<AsyncPayer>("a").expect("ref");
            assert!(grain.call(5, Duration::from_secs(5)).await.is_err());
            assert_eq!(ASYNC.charges.load(Ordering::SeqCst), 1);
            assert_eq!(grain.call(0, Duration::from_secs(5)).await, Ok(5));
            assert_eq!(ASYNC.charges.load(Ordering::SeqCst), 2);
        }

        /// Adds to its total: a call with `0` reads it.
        struct Account;

        impl GrainSpec for Account {
            const GRAIN_TYPE: &'static str = "uncertain_call_target";
            const OPTIONS: GrainOptions = GrainOptions::single();

            type Key = String;
            type State = u64;
            type Call = u64;
            type Reply = u64;
            type Cast = NoMessage;

            fn initial_state(_key: &String) -> u64 {
                0
            }

            async fn handle_call(amount: u64, ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
                Ok(ctx.update(|total| {
                    *total += amount;
                    *total
                }))
            }
        }

        /// Adds 1 to the [`Account`] with its own key, through a dynamic call when given
        /// `true`. Retries a failed call once, then goes on without it.
        struct RetryingCaller;

        impl RetryingCaller {
            async fn add_one(dynamic: bool, ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
                if dynamic {
                    ctx.call_dynamic_grain::<String, u64, u64>(Account::GRAIN_TYPE, ctx.id(), &1)
                        .await
                } else {
                    ctx.grain::<Account>(ctx.id()).call(1).await
                }
            }
        }

        impl GrainSpec for RetryingCaller {
            const GRAIN_TYPE: &'static str = "uncertain_retrying_caller";
            const OPTIONS: GrainOptions =
                GrainOptions::single().durability(DurabilityMode::Journal);

            type Key = String;
            type State = Vec<u64>;
            type Call = Option<bool>;
            type Reply = Vec<u64>;
            type Cast = NoMessage;

            fn initial_state(_key: &String) -> Vec<u64> {
                Vec::new()
            }

            async fn handle_call(
                add: Option<bool>,
                ctx: &GrainCtx<Self>,
            ) -> Result<Vec<u64>, GrainError> {
                if let Some(dynamic) = add {
                    let mut added = Self::add_one(dynamic, ctx).await;
                    if added.is_err() {
                        added = Self::add_one(dynamic, ctx).await;
                    }
                    ctx.update(|seen| seen.extend(added.ok()));
                }
                Ok(ctx.state(Clone::clone))
            }
        }

        /// A call whose outcome was stored without a reply runs its target once: the
        /// handler's retry is refused before it is sent, and the next activation replays
        /// the stored outcome.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_retried_call_does_not_run_its_target_again() {
            let (_atoms, host) = standalone_host();
            let store = Arc::new(Interposed::default());
            host.register_grain::<Account>(store.clone())
                .expect("register target");
            host.register_grain::<RetryingCaller>(store.clone())
                .expect("register caller");
            for (key, dynamic) in [("typed", false), ("dynamic", true)] {
                let account = host.grain::<Account>(key).expect("ref");
                let caller = host.grain::<RetryingCaller>(key).expect("ref");
                store.lose_effect_reply.store(true, Ordering::SeqCst);
                assert!(
                    caller
                        .call(Some(dynamic), Duration::from_secs(5))
                        .await
                        .is_err(),
                    "{key}"
                );
                assert!(!store.lose_effect_reply.load(Ordering::SeqCst), "{key}");
                assert_eq!(
                    account.call(0, Duration::from_secs(5)).await,
                    Ok(1),
                    "{key}: target runs"
                );

                assert_eq!(
                    caller.call(None, Duration::from_secs(5)).await,
                    Ok(vec![1]),
                    "{key}: resumed turn"
                );
                assert_eq!(
                    account.call(0, Duration::from_secs(5)).await,
                    Ok(1),
                    "{key}: target runs"
                );
            }
        }
    }
}

mod schema_rewrite {
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, FaultAction, FaultOp, GrainError, GrainKey, GrainOptions,
        GrainStorageAdapter, InMemoryGrainStore, JournalRecord, JournalTurnKind,
        SnapshotPayloadKind, SnapshotRecord,
    };
    use dreamvm_core_word::AtomTable;
    use dreamvm_host_runtime::NoMessage;
    use dreamvm_host_runtime::grain_host::{
        GrainHost, SyncGrainCtx, SyncGrainSpec, decode_grain_bytes, encode_grain_bytes,
    };

    /// Schema 1 counted whole units; schema 2 counts hundredths.
    struct CentsCounter;

    impl SyncGrainSpec for CentsCounter {
        const GRAIN_TYPE: &'static str = "rewrite_cents_counter";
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

        fn upcast_entry(_from_schema: u32, raw: &[u8]) -> Result<Vec<u8>, GrainError> {
            encode_grain_bytes(&(decode_grain_bytes::<u64>(raw)? * 100))
        }
    }

    fn seed_schema_1(store: &InMemoryGrainStore, key: &GrainKey) {
        let loaded = store.fence_bump_and_load(key, 1).expect("fence");
        let snapshot = SnapshotRecord {
            epoch: loaded.epoch,
            last_turn_seq: 1,
            schema: 1,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes: encode_grain_bytes(&5_u64).unwrap(),
            dedup_entries: Vec::new(),
        };
        store
            .put_snapshot(key, loaded.epoch, &snapshot, 1)
            .expect("schema 1 snapshot");
        let journal = [
            JournalRecord::TurnStart {
                turn_seq: 2,
                schema: 1,
                request_id: None,
                kind: JournalTurnKind::Call,
                payload: encode_grain_bytes(&7_u64).unwrap(),
            },
            JournalRecord::TurnCommit {
                turn_seq: 2,
                reply_bytes: encode_grain_bytes(&12_u64).unwrap(),
            },
        ];
        store
            .append_journal(key, loaded.epoch, &journal)
            .expect("schema 1 journal");
    }

    fn stored_schemas(store: &InMemoryGrainStore, key: &GrainKey) -> (u32, Vec<u32>) {
        let loaded = store.fence_bump_and_load(key, 1).expect("load");
        let journal = loaded
            .journal
            .iter()
            .filter_map(|rec| match rec {
                JournalRecord::TurnStart { schema, .. } => Some(*schema),
                _ => None,
            })
            .collect();
        (loaded.snapshot.expect("snapshot").schema, journal)
    }

    #[test]
    fn rewrite_replaces_snapshot_and_journal_together() {
        let store = Arc::new(InMemoryGrainStore::new());
        let key = GrainKey::from_static("rewrite_cents_counter", "acct");
        seed_schema_1(&store, &key);
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = GrainHost::get_or_init_for_atoms(&atoms);
        host.register_sync_grain::<CentsCounter>(store.clone())
            .expect("register");

        // A failed rewrite write leaves every schema 1 record in place.
        store.faults().inject(
            Some(FaultOp::ReplaceSnapshotAndJournal),
            Some(key.clone()),
            1,
            FaultAction::FailIo("rewrite write failed".into()),
        );
        assert!(host.rewrite_grain_type("rewrite_cents_counter").is_err());
        assert_eq!(stored_schemas(&store, &key), (1, vec![1]));

        // The rewrite never appends, so a failing append cannot strand pruned history.
        store.faults().inject(
            Some(FaultOp::AppendJournal),
            Some(key.clone()),
            1,
            FaultAction::FailIo("append failed".into()),
        );
        assert_eq!(host.rewrite_grain_type("rewrite_cents_counter"), Ok(1));
        assert_eq!(stored_schemas(&store, &key), (2, vec![2]));
        store.faults().clear();

        let grain = host.sync_grain::<CentsCounter>("acct").expect("grain");
        assert_eq!(grain.call_blocking(0, Duration::from_secs(1)), Ok(1_200));
    }
}

/// A journaled turn whose handler fails is closed with an abort record, so the grain
/// activates again and replay skips the failed turn.
#[cfg(feature = "tokio")]
mod failed_journal_turns {
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainKey, GrainOptions, GrainStorageAdapter,
        InMemoryGrainStore, JournalFilter, JournalRecord,
    };
    use dreamvm_host_runtime::NoMessage;
    #[cfg(feature = "tokio")]
    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec};
    use dreamvm_host_runtime::grain_host::{SyncGrainCtx, SyncGrainSpec};

    use super::standalone_host;

    const JOURNAL: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    fn refused() -> GrainError {
        GrainError::InvalidKey("negative delta".into())
    }

    /// Adds its delta; a negative delta changes the state, then fails the turn.
    struct SyncRefuser;

    impl SyncGrainSpec for SyncRefuser {
        const GRAIN_TYPE: &'static str = "sync_refuser";
        const OPTIONS: GrainOptions = JOURNAL;

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            if delta < 0 {
                ctx.update(|n| *n += 1000);
                return Err(refused());
            }
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    /// The async twin of [`SyncRefuser`].
    #[cfg(feature = "tokio")]
    struct AsyncRefuser;

    #[cfg(feature = "tokio")]
    impl GrainSpec for AsyncRefuser {
        const GRAIN_TYPE: &'static str = "async_refuser";
        const OPTIONS: GrainOptions = JOURNAL;

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            if delta < 0 {
                ctx.update(|n| *n += 1000);
                return Err(refused());
            }
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    const CALLS_ONLY: GrainOptions = JOURNAL.journal_filter(JournalFilter::CallsAndRemindersOnly);

    /// Casts are not journaled; each reads the clock, and a negative one then fails.
    struct SyncUnjournaledCasts;

    impl SyncGrainSpec for SyncUnjournaledCasts {
        const GRAIN_TYPE: &'static str = "sync_unjournaled_casts";
        const OPTIONS: GrainOptions = CALLS_ONLY;

        type Key = String;
        type State = i64;
        type Call = ();
        type Reply = i64;
        type Cast = i64;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        fn handle_call((): (), ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.state(|n| *n))
        }

        fn handle_cast(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
            ctx.now_ms()?;
            if delta < 0 {
                return Err(refused());
            }
            ctx.update(|n| *n += delta);
            Ok(())
        }
    }

    /// The async twin of [`SyncUnjournaledCasts`].
    #[cfg(feature = "tokio")]
    struct AsyncUnjournaledCasts;

    #[cfg(feature = "tokio")]
    impl GrainSpec for AsyncUnjournaledCasts {
        const GRAIN_TYPE: &'static str = "async_unjournaled_casts";
        const OPTIONS: GrainOptions = CALLS_ONLY;

        type Key = String;
        type State = i64;
        type Call = ();
        type Reply = i64;
        type Cast = i64;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call((): (), ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.state(|n| *n))
        }

        async fn handle_cast(delta: i64, ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            ctx.now_ms().await?;
            if delta < 0 {
                return Err(refused());
            }
            ctx.update(|n| *n += delta);
            Ok(())
        }
    }

    /// An effect in a turn the journal filter leaves out is not journaled either, so no
    /// effect record without its turn stops the next activation.
    #[test]
    fn sync_unjournaled_cast_effects_leave_no_journal_records() {
        let timeout = Duration::from_secs(1);
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_sync_grain::<SyncUnjournaledCasts>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<SyncUnjournaledCasts>("a").expect("ref");

        grain.cast(5).expect("cast");
        grain.cast(-1).expect("failing cast");
        assert_eq!(grain.call_blocking((), timeout), Ok(5));
        host.evict_without_passivate_blocking(grain.key(), timeout)
            .expect("evict");
        assert_eq!(effect_records(&store, grain.key()), 0);
        assert_eq!(grain.call_blocking((), timeout), Ok(0), "reactivates");
    }

    #[cfg(feature = "tokio")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_unjournaled_cast_effects_leave_no_journal_records() {
        let timeout = Duration::from_secs(1);
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncUnjournaledCasts>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncUnjournaledCasts>("a").expect("ref");

        grain.cast(5).expect("cast");
        grain.cast(-1).expect("failing cast");
        assert_eq!(grain.call((), Duration::from_secs(5)).await, Ok(5));
        host.evict_without_passivate_blocking(grain.key(), timeout)
            .expect("evict");
        assert_eq!(effect_records(&store, grain.key()), 0);
        assert_eq!(
            grain.call((), Duration::from_secs(5)).await,
            Ok(0),
            "reactivates"
        );
    }

    fn effect_records(store: &InMemoryGrainStore, key: &GrainKey) -> usize {
        store
            .fence_bump_and_load(key, 1)
            .expect("load")
            .journal
            .iter()
            .filter(|rec| matches!(rec, JournalRecord::EffectCompletion { .. }))
            .count()
    }

    fn aborts(store: &InMemoryGrainStore, key: &GrainKey) -> usize {
        store
            .fence_bump_and_load(key, 1)
            .expect("load")
            .journal
            .iter()
            .filter(|rec| matches!(rec, JournalRecord::TurnAbort { .. }))
            .count()
    }

    #[test]
    fn sync_failed_turn_aborts_and_the_grain_reactivates() {
        let timeout = Duration::from_secs(1);
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_sync_grain::<SyncRefuser>(store.clone())
            .expect("register");
        let grain = host.sync_grain::<SyncRefuser>("a").expect("ref");

        assert_eq!(grain.call_blocking(5, timeout), Ok(5));
        assert_eq!(grain.call_blocking(-1, timeout), Err(refused()));
        assert_eq!(grain.call_blocking(-2, timeout), Err(refused()));

        host.evict_without_passivate_blocking(grain.key(), timeout)
            .expect("evict");
        assert_eq!(aborts(&store, grain.key()), 2);
        assert_eq!(
            grain.call_blocking(1, timeout),
            Ok(6),
            "replay skips the failed turns"
        );
        host.evict_without_passivate_blocking(grain.key(), timeout)
            .expect("evict");
        assert_eq!(grain.call_blocking(0, timeout), Ok(6));
    }

    #[cfg(feature = "tokio")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_failed_turn_aborts_and_the_grain_reactivates() {
        let timeout = Duration::from_secs(1);
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncRefuser>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncRefuser>("a").expect("ref");

        assert_eq!(grain.call(5, Duration::from_secs(5)).await, Ok(5));
        assert_eq!(grain.call(-1, Duration::from_secs(5)).await, Err(refused()));
        assert_eq!(grain.call(-1, Duration::from_secs(5)).await, Err(refused()));

        host.evict_without_passivate_blocking(grain.key(), timeout)
            .expect("evict");
        assert_eq!(aborts(&store, grain.key()), 2);
        assert_eq!(
            grain.call(1, Duration::from_secs(5)).await,
            Ok(6),
            "replay skips the failed turns"
        );
        host.evict_without_passivate_blocking(grain.key(), timeout)
            .expect("evict");
        assert_eq!(grain.call(0, Duration::from_secs(5)).await, Ok(6));
    }
}

/// An `Availability` grain that schedules a reminder in every turn.
struct BranchReminderGrain;

impl SyncGrainSpec for BranchReminderGrain {
    const GRAIN_TYPE: &'static str = "branch_reminder_sync";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Snapshot)
        .partition(PartitionPolicy::Availability);

    type Key = String;
    type State = i64;
    type Call = ();
    type Reply = ();
    type Cast = NoMessage;

    const MERGE: Option<MergeFn<i64>> = Some(add_branch);

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call((): (), ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        let schedule = ReminderSchedule::OneShot {
            due_epoch_ms: u64::MAX,
        };
        ctx.schedule_reminder("later", schedule, Vec::new())?;
        Ok(())
    }
}

/// Reminders belong to the main copy: a sync branch turn cannot schedule one.
#[test]
fn sync_branch_turn_cannot_schedule_a_reminder() {
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.quorum().set_voters(3, 1);
    host.register_sync_grain::<BranchReminderGrain>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<BranchReminderGrain>("api").expect("ref");
    assert_eq!(
        grain.call_blocking((), Duration::from_secs(1)),
        Err(GrainError::MinorityPartition)
    );
    assert!(store.list_shard_reminders(0, 1).expect("list").is_empty());
}

#[cfg(feature = "tokio")]
mod async_branch_reminders {
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainOptions, GrainStorageAdapter, InMemoryGrainStore,
        PartitionPolicy, ReminderSchedule,
    };
    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec, MergeFn};

    use super::{add_branch, standalone_host};
    use dreamvm_host_runtime::NoMessage;

    /// The async twin of [`super::BranchReminderGrain`].
    struct AsyncBranchReminderGrain;

    impl GrainSpec for AsyncBranchReminderGrain {
        const GRAIN_TYPE: &'static str = "branch_reminder_async";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = ();
        type Reply = ();
        type Cast = NoMessage;

        const MERGE: Option<MergeFn<i64>> = Some(add_branch);

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call((): (), ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            let schedule = ReminderSchedule::OneShot {
                due_epoch_ms: u64::MAX,
            };
            ctx.schedule_reminder("later", schedule, Vec::new()).await?;
            Ok(())
        }
    }

    /// Reminders belong to the main copy: an async branch turn cannot schedule one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_branch_turn_cannot_schedule_a_reminder() {
        let store = Arc::new(InMemoryGrainStore::new());
        let (_atoms, host) = standalone_host();
        host.quorum().set_voters(3, 1);
        host.register_grain::<AsyncBranchReminderGrain>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncBranchReminderGrain>("api").expect("ref");
        assert_eq!(
            grain.call((), Duration::from_secs(5)).await,
            Err(GrainError::MinorityPartition)
        );
        assert!(store.list_shard_reminders(0, 1).expect("list").is_empty());
    }
}

/// A grain whose every call fails with `MinorityPartition`, as a target in a minority does.
struct SyncCutOffTarget;

impl SyncGrainSpec for SyncCutOffTarget {
    const GRAIN_TYPE: &'static str = "sync_cut_off_target";
    const OPTIONS: GrainOptions = GrainOptions::single();

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    fn handle_call((): (), _ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        Err(GrainError::MinorityPartition)
    }
}

/// A sync grain that forwards its call to [`SyncCutOffTarget`] and returns its error.
struct SyncForwarder;

impl SyncGrainSpec for SyncForwarder {
    const GRAIN_TYPE: &'static str = "sync_forwarder";
    const OPTIONS: GrainOptions = GrainOptions::single();

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    fn handle_call((): (), ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        let target = ctx
            .extension::<dreamvm_host_runtime::grain_host::SyncGrainRef<SyncCutOffTarget>>()
            .expect("target extension");
        target.call_blocking((), Duration::from_secs(1))
    }
}

/// Another grain's fence error is only a sync handler's result: the handler's own
/// activation keeps running.
#[test]
fn sync_target_fence_error_does_not_retire_the_caller() {
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<SyncCutOffTarget>(store.clone())
        .expect("register target");
    host.register_sync_grain::<SyncForwarder>(store)
        .expect("register forwarder");
    host.insert_extension(Arc::new(
        host.sync_grain::<SyncCutOffTarget>("t")
            .expect("target ref"),
    ));
    let forwarder = host.sync_grain::<SyncForwarder>("f").expect("ref");
    assert_eq!(
        forwarder.call_blocking((), Duration::from_secs(1)),
        Err(GrainError::MinorityPartition)
    );
    assert_eq!(host.info().stale_epoch_kills, 0);
}

#[cfg(feature = "tokio")]
mod async_outbound_outcomes {
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainKey, GrainOptions, InMemoryGrainStore,
    };
    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec};

    use super::standalone_host;
    use dreamvm_host_runtime::NoMessage;

    /// A grain whose every call fails with `MinorityPartition`, as a target in a minority
    /// does.
    struct CutOffTarget;

    impl GrainSpec for CutOffTarget {
        const GRAIN_TYPE: &'static str = "async_cut_off_target";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = ();
        type Call = ();
        type Reply = ();
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        async fn handle_call((): (), _ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            Err(GrainError::MinorityPartition)
        }
    }

    /// Call `1` forwards to [`CutOffTarget`] and returns its error. Call `2` handles a
    /// failed effect and a failed call, then a later effect, and keeps what it saw. Call
    /// `3` returns the state. Call `4` handles a call that fails before it is sent, then a
    /// later effect, and keeps what it saw.
    struct Caller;

    impl GrainSpec for Caller {
        const GRAIN_TYPE: &'static str = "async_outbound_caller";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = String;
        type Call = i64;
        type Reply = String;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> String {
            String::new()
        }

        async fn handle_call(op: i64, ctx: &GrainCtx<Self>) -> Result<String, GrainError> {
            match op {
                1 => {
                    ctx.grain::<CutOffTarget>("t").call(()).await?;
                    return Ok(String::new());
                }
                3 => return Ok(ctx.state(Clone::clone)),
                4 => {
                    // A grain type name longer than an atom is an invalid key.
                    let bad_key = ctx
                        .call_dynamic_grain::<String, (), ()>(&"t".repeat(256), "x", &())
                        .await;
                    let later = ctx.effect(|| Ok(7_u64)).await?;
                    let seen = format!("{bad_key:?} {later}");
                    ctx.update(|s| s.clone_from(&seen));
                    return Ok(seen);
                }
                _ => {}
            }
            let failed_effect = ctx
                .effect(|| Err::<u64, _>(GrainError::HandoffFailed("boom".into())))
                .await;
            let failed_call = ctx.grain::<CutOffTarget>("t").call(()).await;
            let later = ctx.effect(|| Ok(7_u64)).await?;
            let seen = format!("{failed_effect:?} {failed_call:?} {later}");
            ctx.update(|s| s.clone_from(&seen));
            Ok(seen)
        }
    }

    /// A snapshot grain that persists in every turn.
    struct Persister;

    impl GrainSpec for Persister {
        const GRAIN_TYPE: &'static str = "async_persister";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = String;
        type State = i64;
        type Call = ();
        type Reply = ();
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call((): (), ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            ctx.update(|n| *n += 1);
            // Even when the handler ignores it, a fenced write stops the activation.
            let _ = ctx.persist().await;
            Ok(())
        }
    }

    /// A snapshot write that finds a newer activation fences this one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fenced_snapshot_write_fences_the_activation() {
        use dreamvm_core_actor::grain::GrainStorageAdapter;

        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<Persister>(store.clone())
            .expect("register");
        let grain = host.grain::<Persister>("p").expect("ref");
        assert_eq!(grain.call((), Duration::from_secs(5)).await, Ok(()));
        store
            .fence_bump_and_load(grain.key(), 0)
            .expect("newer activation");
        let _ = grain.call((), Duration::from_secs(5)).await;
        assert_eq!(host.info().stale_epoch_kills, 1);
    }

    static TARGET_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Counts the calls it runs.
    struct CountingTarget;

    impl GrainSpec for CountingTarget {
        const GRAIN_TYPE: &'static str = "async_counting_target";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = ();
        type Call = ();
        type Reply = ();
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        async fn handle_call((): (), _ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            TARGET_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    /// Persists, ignoring the result, then calls [`CountingTarget`], or with `true` casts to
    /// it instead.
    struct PersistThenCall;

    impl GrainSpec for PersistThenCall {
        const GRAIN_TYPE: &'static str = "async_persist_then_call";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = String;
        type State = ();
        type Call = bool;
        type Reply = ();
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        async fn handle_call(cast: bool, ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            let _ = ctx.persist().await;
            if cast {
                return ctx.cast_dynamic_grain::<String, ()>(CountingTarget::GRAIN_TYPE, "t", &());
            }
            ctx.grain::<CountingTarget>("t").call(()).await
        }
    }

    /// Once a write has fenced the activation, its typed calls and dynamic casts are refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fenced_activation_makes_no_outbound_calls() {
        use dreamvm_core_actor::grain::GrainStorageAdapter;

        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<CountingTarget>(store.clone())
            .expect("register target");
        host.register_grain::<PersistThenCall>(store.clone())
            .expect("register caller");
        let caller = host.grain::<PersistThenCall>("p").expect("ref");
        assert_eq!(caller.call(false, Duration::from_secs(5)).await, Ok(()));
        assert_eq!(TARGET_RUNS.load(std::sync::atomic::Ordering::SeqCst), 1);
        store
            .fence_bump_and_load(caller.key(), 0)
            .expect("newer activation");
        assert!(matches!(
            caller.call(false, Duration::from_secs(5)).await,
            Err(GrainError::StaleEpoch(_))
        ));
        assert_eq!(TARGET_RUNS.load(std::sync::atomic::Ordering::SeqCst), 1);

        let caster = host.grain::<PersistThenCall>("q").expect("ref");
        assert_eq!(caster.call(true, Duration::from_secs(5)).await, Ok(()));
        store
            .fence_bump_and_load(caster.key(), 0)
            .expect("newer activation");
        assert!(matches!(
            caster.call(true, Duration::from_secs(5)).await,
            Err(GrainError::StaleEpoch(_))
        ));
    }

    /// Another grain's fence error is only the caller's call result: the caller keeps
    /// running.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn target_fence_error_does_not_fence_the_caller() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<CutOffTarget>(store.clone())
            .expect("register target");
        host.register_grain::<Caller>(store)
            .expect("register caller");
        let caller = host.grain::<Caller>("c").expect("ref");
        assert_eq!(
            caller.call(1, Duration::from_secs(5)).await,
            Err(GrainError::MinorityPartition)
        );
        assert_eq!(host.info().stale_epoch_kills, 0);
    }

    /// A committed turn that handled a failed effect and a failed call replays both
    /// failures, so recovery rebuilds the same state.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handled_failures_replay_as_they_happened() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<CutOffTarget>(store.clone())
            .expect("register target");
        host.register_grain::<Caller>(store)
            .expect("register caller");
        let caller = host.grain::<Caller>("c").expect("ref");
        let seen = caller
            .call(2, Duration::from_secs(5))
            .await
            .expect("live turn");
        assert_eq!(
            seen, "Err(HandoffFailed(\"boom\")) Err(MinorityPartition) 7",
            "live outcomes"
        );

        host.evict_without_passivate_blocking(
            &GrainKey::from_static("async_outbound_caller", "c"),
            Duration::from_secs(2),
        )
        .expect("evict");
        // A fresh activation replays the committed turn before it serves this call.
        let replayed = caller
            .call(3, Duration::from_secs(5))
            .await
            .expect("replayed turn");
        assert_eq!(replayed, seen);
    }

    /// A call that fails before it is sent, here on an invalid key, is recorded like any
    /// other outcome, so a later effect replays as itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unsent_call_replays_as_it_happened() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<Caller>(store)
            .expect("register caller");
        let caller = host.grain::<Caller>("unsent").expect("ref");
        let seen = caller
            .call(4, Duration::from_secs(5))
            .await
            .expect("live turn");
        assert!(seen.starts_with("Err(InvalidKey("), "{seen}");
        assert!(seen.ends_with(" 7"), "{seen}");

        let evict_host = Arc::clone(&host);
        tokio::task::spawn_blocking(move || {
            evict_host
                .evict_without_passivate_blocking(
                    &GrainKey::from_static("async_outbound_caller", "unsent"),
                    Duration::from_secs(2),
                )
                .expect("evict");
        })
        .await
        .expect("evict");
        assert_eq!(
            caller
                .call(3, Duration::from_secs(5))
                .await
                .expect("replayed turn"),
            seen
        );
    }
}

/// A sync snapshot grain whose casts and calls persist mid-turn.
struct SyncPersister;

impl SyncGrainSpec for SyncPersister {
    const GRAIN_TYPE: &'static str = "sync_persister";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = String;
    type State = i64;
    type Call = ();
    type Reply = ();
    type Cast = ();

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call((): (), _ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        Ok(())
    }

    fn handle_cast((): (), ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        ctx.update(|n| *n += 1);
        ctx.persist()
    }
}

/// A cast whose own write finds a newer activation retires the sync activation, as a call
/// does.
#[test]
fn sync_fenced_cast_retires_the_activation() {
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<SyncPersister>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<SyncPersister>("p").expect("ref");
    grain
        .call_blocking((), Duration::from_secs(1))
        .expect("activate");
    store
        .fence_bump_and_load(grain.key(), 0)
        .expect("newer activation");
    grain.cast(()).expect("cast");
    assert_eq!(host.info().stale_epoch_kills, 1);
}

/// Larger than one record of the filesystem grain store.
const OVERSIZED_REPLY_LEN: usize = 64 * 1024 * 1024 + 1024;

/// Replies to `true` with a reply too large to journal, and to `false` with a short one.
struct SyncOversizedReply;

impl SyncGrainSpec for SyncOversizedReply {
    const GRAIN_TYPE: &'static str = "sync_oversized_reply";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    type Key = String;
    type State = ();
    type Call = bool;
    type Reply = String;
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    fn handle_call(huge: bool, _ctx: &SyncGrainCtx<Self>) -> Result<String, GrainError> {
        Ok(if huge {
            "x".repeat(OVERSIZED_REPLY_LEN)
        } else {
            "ok".into()
        })
    }
}

/// A sync call whose reply is too large to journal fails, and the grain still activates
/// afterwards instead of resuming the call again.
#[test]
fn sync_oversized_reply_fails_its_call() {
    use dreamvm_core_actor::grain::{FsWalGrainStore, StorageError};

    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(FsWalGrainStore::open(dir.path()).expect("open store"));
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<SyncOversizedReply>(store)
        .expect("register");
    let grain = host.sync_grain::<SyncOversizedReply>("g").expect("ref");
    let timeout = Duration::from_secs(30);
    assert!(matches!(
        grain.call_blocking(true, timeout),
        Err(GrainError::Storage(StorageError::RecordTooLarge { .. }))
    ));
    host.evict_without_passivate_blocking(grain.key(), Duration::from_secs(2))
        .expect("evict");
    assert_eq!(grain.call_blocking(false, timeout), Ok("ok".to_owned()));
}

/// Leave an open `TurnStart` for an oversized-reply call in `store`, as a crash between
/// the start and the commit of the call does.
fn seed_open_oversized_call(
    store: &dyn GrainStorageAdapter,
    key: &dreamvm_core_actor::grain::GrainKey,
) {
    use dreamvm_core_actor::grain::{JournalRecord, JournalTurnKind, RequestId};
    use dreamvm_host_runtime::grain_host::encode_grain_bytes;

    let loaded = store.fence_bump_and_load(key, 0).expect("fence");
    store
        .append_journal(
            key,
            loaded.epoch,
            &[JournalRecord::TurnStart {
                turn_seq: 1,
                schema: 1,
                request_id: Some(RequestId(9)),
                kind: JournalTurnKind::Call,
                payload: encode_grain_bytes(&true).expect("payload"),
            }],
        )
        .expect("seed open turn");
}

/// A resumed sync call whose reply is too large to journal fails like a live one, so the
/// grain activates instead of resuming it on every wake.
#[test]
fn sync_resumed_oversized_reply_fails_its_call() {
    use dreamvm_core_actor::grain::{FsWalGrainStore, GrainKey};

    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(FsWalGrainStore::open(dir.path()).expect("open store"));
    let key = GrainKey::from_static("sync_oversized_reply", "g");
    seed_open_oversized_call(store.as_ref(), &key);
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<SyncOversizedReply>(store)
        .expect("register");
    let grain = host.sync_grain::<SyncOversizedReply>("g").expect("ref");
    assert_eq!(
        grain.call_blocking(false, Duration::from_secs(30)),
        Ok("ok".to_owned())
    );
}

#[cfg(feature = "tokio")]
mod async_oversized_reply {
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, FsWalGrainStore, GrainError, GrainOptions, StorageError,
    };
    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec};

    use super::{OVERSIZED_REPLY_LEN, standalone_host};
    use dreamvm_host_runtime::NoMessage;

    /// The async twin of [`super::SyncOversizedReply`].
    struct OversizedReply;

    impl GrainSpec for OversizedReply {
        const GRAIN_TYPE: &'static str = "async_oversized_reply";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = ();
        type Call = bool;
        type Reply = String;
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        async fn handle_call(huge: bool, _ctx: &GrainCtx<Self>) -> Result<String, GrainError> {
            Ok(if huge {
                "x".repeat(OVERSIZED_REPLY_LEN)
            } else {
                "ok".into()
            })
        }
    }

    /// An async call whose reply is too large to journal fails, and the grain still
    /// activates afterwards instead of resuming the call again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_oversized_reply_fails_its_call() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(FsWalGrainStore::open(dir.path()).expect("open store"));
        let (_atoms, host) = standalone_host();
        host.register_grain::<OversizedReply>(store)
            .expect("register");
        let grain = host.grain::<OversizedReply>("g").expect("ref");
        assert!(matches!(
            grain.call(true, Duration::from_secs(5)).await,
            Err(GrainError::Storage(StorageError::RecordTooLarge { .. }))
        ));
        let evict_host = Arc::clone(&host);
        let key = grain.key().clone();
        tokio::task::spawn_blocking(move || {
            evict_host
                .evict_without_passivate_blocking(&key, Duration::from_secs(2))
                .expect("evict");
        })
        .await
        .expect("evict");
        assert_eq!(
            grain.call(false, Duration::from_secs(5)).await,
            Ok("ok".to_owned())
        );
    }

    /// A resumed async call whose reply is too large to journal fails like a live one, so
    /// the grain activates instead of resuming it on every wake.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_resumed_oversized_reply_fails_its_call() {
        use dreamvm_core_actor::grain::GrainKey;

        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(FsWalGrainStore::open(dir.path()).expect("open store"));
        let key = GrainKey::from_static("async_oversized_reply", "g");
        super::seed_open_oversized_call(store.as_ref(), &key);
        let (_atoms, host) = standalone_host();
        host.register_grain::<OversizedReply>(store)
            .expect("register");
        let grain = host.grain::<OversizedReply>("g").expect("ref");
        assert_eq!(
            grain.call(false, Duration::from_secs(5)).await,
            Ok("ok".to_owned())
        );
    }
}

static SYNC_FENCED_EFFECT_RUNS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Lets a newer activation take the grain, then runs an effect.
struct SyncFencedEffect;

impl SyncGrainSpec for SyncFencedEffect {
    const GRAIN_TYPE: &'static str = "sync_fenced_effect";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    fn handle_call((): (), ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        let store = ctx.extension::<InMemoryGrainStore>().expect("store");
        store
            .fence_bump_and_load(ctx.key(), 0)
            .expect("newer activation");
        ctx.effect(|| {
            SYNC_FENCED_EFFECT_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
    }
}

/// A live effect checks the fence before it runs: an activation fenced mid-turn does not
/// run it.
#[test]
fn sync_fenced_effect_does_not_run() {
    let store = Arc::new(InMemoryGrainStore::new());
    let (_atoms, host) = standalone_host();
    host.insert_extension(Arc::clone(&store));
    host.register_sync_grain::<SyncFencedEffect>(store)
        .expect("register");
    let grain = host.sync_grain::<SyncFencedEffect>("f").expect("ref");
    assert!(matches!(
        grain.call_blocking((), Duration::from_secs(1)),
        Err(GrainError::StaleEpoch(_))
    ));
    assert_eq!(
        SYNC_FENCED_EFFECT_RUNS.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[cfg(feature = "tokio")]
mod async_fenced_effects {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{
        DurabilityMode, GrainError, GrainOptions, GrainStorageAdapter, InMemoryGrainStore,
        ReentrancyPolicy,
    };
    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec};

    use super::standalone_host;
    use dreamvm_host_runtime::NoMessage;

    static RUNS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

    /// Lets a newer activation take the grain, then runs an effect. `INTERLEAVE` selects
    /// interleaved turns, whose effects are journaled at commit, over serial ones.
    struct FencedEffect<const INTERLEAVE: bool>;

    impl<const INTERLEAVE: bool> GrainSpec for FencedEffect<INTERLEAVE> {
        const GRAIN_TYPE: &'static str = if INTERLEAVE {
            "async_fenced_effect_interleave"
        } else {
            "async_fenced_effect_serial"
        };
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .reentrancy(if INTERLEAVE {
                ReentrancyPolicy::Interleave
            } else {
                ReentrancyPolicy::None
            });

        type Key = String;
        type State = ();
        type Call = ();
        type Reply = ();
        type Cast = NoMessage;

        fn initial_state(_key: &String) {}

        async fn handle_call((): (), ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            let store = ctx.extension::<InMemoryGrainStore>().expect("store");
            store
                .fence_bump_and_load(ctx.key(), 0)
                .expect("newer activation");
            ctx.effect(|| {
                RUNS[usize::from(INTERLEAVE)].fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await
        }
    }

    async fn fenced_effect_does_not_run<const INTERLEAVE: bool>() {
        let store = Arc::new(InMemoryGrainStore::new());
        let (_atoms, host) = standalone_host();
        host.insert_extension(Arc::clone(&store));
        host.register_grain::<FencedEffect<INTERLEAVE>>(store)
            .expect("register");
        let grain = host.grain::<FencedEffect<INTERLEAVE>>("f").expect("ref");
        assert!(matches!(
            grain.call((), Duration::from_secs(5)).await,
            Err(GrainError::StaleEpoch(_))
        ));
        assert_eq!(RUNS[usize::from(INTERLEAVE)].load(Ordering::SeqCst), 0);
    }

    /// A serial turn's live effect checks the fence before it runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn serial_fenced_effect_does_not_run() {
        fenced_effect_does_not_run::<false>().await;
    }

    /// An interleaved turn's live effect checks the fence before it runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interleaved_fenced_effect_does_not_run() {
        fenced_effect_does_not_run::<true>().await;
    }
}

/// A standalone host first looked up outside a Tokio runtime starts its automatic reminder
/// maintenance on the runtime of a later lookup, including the lookup BEAM code makes.
#[cfg(feature = "tokio")]
#[test]
fn standalone_host_runs_maintenance_on_a_later_runtime() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    host.register_sync_grain::<ReminderGrain>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let grain = host
        .sync_grain::<ReminderGrain>("later_runtime")
        .expect("grain reference");
    grain
        .cast(false)
        .expect("schedule a reminder that is already due");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        assert!(GrainHost::for_atoms(&atoms).is_some());
    });
    let timeout = Duration::from_secs(1);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while grain
        .call_blocking(true, timeout)
        .expect("state")
        .is_empty()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the reminder never ran without an explicit tick"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(feature = "tokio")]
mod async_lifecycle {
    use std::sync::{Arc, LazyLock};
    use std::time::Duration;

    use dreamvm_core_actor::grain::{GrainError, GrainOptions, InMemoryGrainStore};
    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec};
    use tokio::sync::Notify;

    use super::standalone_host;
    use dreamvm_host_runtime::NoMessage;

    static HOOK_ENTERED: LazyLock<Notify> = LazyLock::new(Notify::new);
    static HOOK_RELEASE: LazyLock<Notify> = LazyLock::new(Notify::new);

    fn hook_error() -> GrainError {
        GrainError::HandoffFailed("passivation hook failed".into())
    }

    /// A counter whose passivation hook waits for the test, then fails.
    struct FailingPassivate;

    impl GrainSpec for FailingPassivate {
        const GRAIN_TYPE: &'static str = "async_failing_passivate";
        const OPTIONS: GrainOptions = GrainOptions::single();

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            HOOK_ENTERED.notify_one();
            HOOK_RELEASE.notified().await;
            Err(hook_error())
        }
    }

    /// A failed passivation hook returns its error to the passivation, and the activation
    /// keeps serving: a call queued while the hook ran then runs on the unsaved state.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_passivation_runs_queued_calls() {
        let (_atoms, host) = standalone_host();
        host.register_grain::<FailingPassivate>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = host.grain::<FailingPassivate>("queued").expect("ref");
        assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(1));

        let passivating = {
            let host = Arc::clone(&host);
            let key = grain.key().clone();
            tokio::task::spawn_blocking(move || {
                host.passivate_grain_blocking(&key, Duration::from_secs(5))
            })
        };
        HOOK_ENTERED.notified().await;
        // The call's first poll puts it in the grain's mailbox and leaves it waiting there.
        let mut queued = Box::pin(grain.call(2, Duration::from_secs(5)));
        let waiting = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(queued.as_mut().poll(cx).is_pending())
        })
        .await;
        assert!(waiting, "the call is queued behind the passivation hook");
        HOOK_RELEASE.notify_one();

        assert_eq!(passivating.await.expect("join"), Err(hook_error()));
        assert_eq!(queued.await, Ok(3));
    }

    /// Async grains report the turns they completed in the live hot-grain list.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_grains_report_completed_turns() {
        let (_atoms, host) = standalone_host();
        host.register_grain::<FailingPassivate>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = host.grain::<FailingPassivate>("turns").expect("ref");
        assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(1));
        assert_eq!(grain.call(2, Duration::from_secs(5)).await, Ok(3));
        let hot = host.top_hot_grains(16);
        let row = hot
            .iter()
            .find(|row| &row.key == grain.key())
            .expect("the grain is listed");
        assert_eq!((row.kind, row.turns), ("rust_async", 2));
    }
}

/// Blocking reconciliation inside a current-thread runtime is refused with an error that
/// names the async method, instead of panicking.
#[cfg(feature = "tokio")]
#[tokio::test(flavor = "current_thread")]
async fn blocking_reconcile_on_a_current_thread_runtime_is_refused() {
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<ReminderGrain>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let grain = host
        .sync_grain::<ReminderGrain>("current_thread")
        .expect("grain reference");
    match host.reconcile_branches_blocking(grain.key()) {
        Err(GrainError::HandoffFailed(msg)) => assert!(msg.contains("reconcile_branches"), "{msg}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A grain whose reminder handler asks to passivate.
struct PassivatingReminder;

impl SyncGrainSpec for PassivatingReminder {
    const GRAIN_TYPE: &'static str = "passivating_reminder";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = String;
    type State = u32;
    type Call = ();
    type Reply = u32;
    type Cast = ();

    fn initial_state(_key: &String) -> u32 {
        0
    }

    fn handle_call((): (), ctx: &SyncGrainCtx<Self>) -> Result<u32, GrainError> {
        Ok(ctx.state(|n| *n))
    }

    fn handle_cast((): (), ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        ctx.schedule_reminder(
            "sleep",
            ReminderSchedule::OneShot { due_epoch_ms: 1 },
            Vec::new(),
        )?;
        Ok(())
    }

    fn on_reminder(
        _reminder: ReminderDelivery,
        ctx: &SyncGrainCtx<Self>,
    ) -> Result<(), GrainError> {
        ctx.update(|n| *n += 1);
        ctx.deactivate_on_idle();
        Ok(())
    }
}

#[test]
fn a_reminder_turn_can_request_passivation() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    host.register_sync_grain::<PassivatingReminder>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let grain = host
        .sync_grain::<PassivatingReminder>("k")
        .expect("grain reference");
    grain.cast(()).expect("schedule");
    let passivations = host.info().total_passivations;
    assert_eq!(host.tick_due_reminders(1), 1);
    assert_eq!(host.info().total_passivations, passivations + 1);
    assert_eq!(host.info().active_grains, 0);
    // The passivation saved the reminder turn's state.
    assert_eq!(grain.call_blocking((), Duration::from_secs(1)), Ok(1));
}

/// A journaled grain whose call `(delta, persist)` adds `delta` and, when `persist` is set,
/// asks for a snapshot at the turn's commit. A negative `delta` then fails the turn.
struct JournalPersister;

impl SyncGrainSpec for JournalPersister {
    const GRAIN_TYPE: &'static str = "sync_journal_persister";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

    type Key = String;
    type State = i64;
    type Call = (i64, bool);
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(
        (delta, persist): (i64, bool),
        ctx: &SyncGrainCtx<Self>,
    ) -> Result<i64, GrainError> {
        let n = ctx.update(|n| {
            *n += delta;
            *n
        });
        if persist {
            ctx.persist()?;
        }
        if delta < 0 {
            return Err(GrainError::InvalidKey("negative delta".into()));
        }
        Ok(n)
    }
}

/// The snapshot stored for `key`, as `(last_turn_seq, state)`.
fn stored_snapshot(
    store: &InMemoryGrainStore,
    key: &dreamvm_core_actor::grain::GrainKey,
) -> Option<(u64, i64)> {
    let loaded = store.fence_bump_and_load(key, 0).expect("load");
    loaded.snapshot.map(|snap| {
        let state = dreamvm_host_runtime::grain_host::decode_grain_bytes(&snap.bytes)
            .expect("snapshot state");
        (snap.last_turn_seq, state)
    })
}

/// A journaled turn is committed before the snapshot it asked for: when that snapshot fails,
/// the call still gets its reply, and the next commit writes the snapshot.
#[test]
fn sync_failed_snapshot_keeps_the_committed_reply() {
    let (_atoms, host) = standalone_host();
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<JournalPersister>(store.clone())
        .expect("register");
    let grain = host
        .sync_grain::<JournalPersister>("p")
        .expect("grain reference");
    let timeout = Duration::from_secs(1);

    store.faults().inject(
        Some(FaultOp::PutSnapshot),
        Some(grain.key().clone()),
        1,
        FaultAction::FailIo("snapshot write failed".into()),
    );
    assert_eq!(grain.call_blocking((5, true), timeout), Ok(5));
    assert_eq!(grain.call_blocking((1, false), timeout), Ok(6));
    assert_eq!(stored_snapshot(&store, grain.key()), Some((2, 6)));
}

/// A turn that asks for a snapshot and then fails commits nothing, so no later turn writes
/// the snapshot it asked for.
#[test]
fn sync_failed_turn_drops_its_snapshot_request() {
    let (_atoms, host) = standalone_host();
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<JournalPersister>(store.clone())
        .expect("register");
    let grain = host
        .sync_grain::<JournalPersister>("refused")
        .expect("grain reference");
    let timeout = Duration::from_secs(1);

    assert!(grain.call_blocking((-1, true), timeout).is_err());
    assert!(grain.call_blocking((1, false), timeout).is_ok());
    assert_eq!(stored_snapshot(&store, grain.key()), None);
}

/// A turn replayed on wake asks for a snapshot that then fails: the turn is committed, so
/// the activation still starts, and the next commit writes the snapshot.
#[test]
fn sync_failed_snapshot_after_replay_keeps_the_activation() {
    let (_atoms, host) = standalone_host();
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<JournalPersister>(store.clone())
        .expect("register");
    let grain = host
        .sync_grain::<JournalPersister>("replayed")
        .expect("grain reference");
    let timeout = Duration::from_secs(1);
    let fail_next_snapshot = || {
        store.faults().inject(
            Some(FaultOp::PutSnapshot),
            Some(grain.key().clone()),
            1,
            FaultAction::FailIo("snapshot write failed".into()),
        );
    };

    // Leave a committed turn that asked for a snapshot only in the journal.
    fail_next_snapshot();
    assert_eq!(grain.call_blocking((5, true), timeout), Ok(5));
    host.evict_without_passivate_blocking(grain.key(), timeout)
        .expect("evict");
    assert_eq!(stored_snapshot(&store, grain.key()), None);

    fail_next_snapshot();
    assert_eq!(grain.call_blocking((1, false), timeout), Ok(6));
    assert_eq!(stored_snapshot(&store, grain.key()), Some((2, 6)));
}

/// A grain that keeps its state in snapshots alone: a call adds to the count.
struct SnapshotCounter;

impl SyncGrainSpec for SnapshotCounter {
    const GRAIN_TYPE: &'static str = "sync_snapshot_counter";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }
}

/// A passivation whose snapshot fails returns the error and keeps the activation serving
/// with its unsaved state; a later passivation saves it.
#[test]
fn sync_failed_passivation_keeps_serving() {
    let (_atoms, host) = standalone_host();
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<SnapshotCounter>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<SnapshotCounter>("s").expect("ref");
    let timeout = Duration::from_secs(1);

    assert_eq!(grain.call_blocking(5, timeout), Ok(5));
    store.faults().inject(
        Some(FaultOp::PutSnapshot),
        Some(grain.key().clone()),
        1,
        FaultAction::FailIo("snapshot write failed".into()),
    );
    assert!(host.passivate_grain_blocking(grain.key(), timeout).is_err());
    assert_eq!(grain.call_blocking(1, timeout), Ok(6));
    host.passivate_grain_blocking(grain.key(), timeout)
        .expect("passivate");
    assert_eq!(
        stored_snapshot(&store, grain.key()).map(|(_, n)| n),
        Some(6)
    );
}

/// An epoch error from another grain, as a passivation hook would pass it on.
fn foreign_fence() -> GrainError {
    GrainError::StaleEpoch(StaleEpoch {
        attempted_epoch: 1,
        current_epoch: 2,
    })
}

/// A snapshot counter whose passivation hook fails with another grain's epoch error.
struct ForeignFencePassivate;

impl SyncGrainSpec for ForeignFencePassivate {
    const GRAIN_TYPE: &'static str = "sync_foreign_fence_passivate";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    fn handle_call(delta: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }

    fn on_passivate(_ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        Err(foreign_fence())
    }
}

/// An epoch error the passivation hook passes on from another grain does not fence this
/// one: the passivation fails and the grain keeps serving its unsaved state.
#[test]
fn sync_foreign_fence_in_passivation_keeps_serving() {
    let (_atoms, host) = standalone_host();
    host.register_sync_grain::<ForeignFencePassivate>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let grain = host.sync_grain::<ForeignFencePassivate>("f").expect("ref");
    let timeout = Duration::from_secs(1);

    assert_eq!(grain.call_blocking(5, timeout), Ok(5));
    assert_eq!(
        host.passivate_grain_blocking(grain.key(), timeout),
        Err(foreign_fence())
    );
    assert_eq!(grain.call_blocking(1, timeout), Ok(6));
}

/// A passivation whose own snapshot write finds the grain fenced stops the activation: a
/// newer activation owns the grain, so the next call starts from the stored state.
#[test]
fn sync_fenced_passivation_write_stops_the_activation() {
    let (_atoms, host) = standalone_host();
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_sync_grain::<SnapshotCounter>(store.clone())
        .expect("register");
    let grain = host.sync_grain::<SnapshotCounter>("fenced").expect("ref");
    let timeout = Duration::from_secs(1);

    assert_eq!(grain.call_blocking(5, timeout), Ok(5));
    store.fence_bump_and_load(grain.key(), 1).expect("fence");
    assert!(matches!(
        host.passivate_grain_blocking(grain.key(), timeout),
        Err(GrainError::StaleEpoch(_))
    ));
    assert_eq!(grain.call_blocking(1, timeout), Ok(1));
}

#[cfg(feature = "tokio")]
mod async_deferred_snapshot {
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm_core_actor::grain::GrainStorageAdapter;

    use dreamvm_core_actor::grain::{
        DurabilityMode, FaultAction, FaultOp, GrainError, GrainOptions, InMemoryGrainStore,
    };
    use dreamvm_host_runtime::grain_host::{GrainCtx, GrainSpec};

    use super::{standalone_host, stored_snapshot};
    use dreamvm_host_runtime::NoMessage;

    /// The async twin of [`super::JournalPersister`].
    struct AsyncJournalPersister;

    impl GrainSpec for AsyncJournalPersister {
        const GRAIN_TYPE: &'static str = "async_journal_persister";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = i64;
        type Call = (i64, bool);
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(
            (delta, persist): (i64, bool),
            ctx: &GrainCtx<Self>,
        ) -> Result<i64, GrainError> {
            let n = ctx.update(|n| {
                *n += delta;
                *n
            });
            if persist {
                ctx.persist().await?;
            }
            Ok(n)
        }
    }

    /// As [`super::sync_failed_snapshot_keeps_the_committed_reply`], for an async grain.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_failed_snapshot_keeps_the_committed_reply() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncJournalPersister>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncJournalPersister>("p").expect("ref");

        store.faults().inject(
            Some(FaultOp::PutSnapshot),
            Some(grain.key().clone()),
            1,
            FaultAction::FailIo("snapshot write failed".into()),
        );
        assert_eq!(grain.call((5, true), Duration::from_secs(5)).await, Ok(5));
        assert_eq!(grain.call((1, false), Duration::from_secs(5)).await, Ok(6));
        assert_eq!(stored_snapshot(&store, grain.key()), Some((2, 6)));
    }

    /// As [`super::sync_failed_snapshot_after_replay_keeps_the_activation`], for an async
    /// grain.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_failed_snapshot_after_replay_keeps_the_activation() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncJournalPersister>(store.clone())
            .expect("register");
        let grain = host
            .grain::<AsyncJournalPersister>("replayed")
            .expect("ref");
        let timeout = Duration::from_secs(1);
        let fail_next_snapshot = || {
            store.faults().inject(
                Some(FaultOp::PutSnapshot),
                Some(grain.key().clone()),
                1,
                FaultAction::FailIo("snapshot write failed".into()),
            );
        };

        fail_next_snapshot();
        assert_eq!(grain.call((5, true), Duration::from_secs(5)).await, Ok(5));
        host.evict_without_passivate_blocking(grain.key(), timeout)
            .expect("evict");
        assert_eq!(stored_snapshot(&store, grain.key()), None);

        fail_next_snapshot();
        assert_eq!(grain.call((1, false), Duration::from_secs(5)).await, Ok(6));
        assert_eq!(stored_snapshot(&store, grain.key()), Some((2, 6)));
    }

    /// The async twin of [`super::SnapshotCounter`].
    struct AsyncSnapshotCounter;

    impl GrainSpec for AsyncSnapshotCounter {
        const GRAIN_TYPE: &'static str = "async_snapshot_counter";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    /// The async twin of [`super::ForeignFencePassivate`].
    struct AsyncForeignFencePassivate;

    impl GrainSpec for AsyncForeignFencePassivate {
        const GRAIN_TYPE: &'static str = "async_foreign_fence_passivate";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            Err(super::foreign_fence())
        }
    }

    /// As [`super::sync_foreign_fence_in_passivation_keeps_serving`], for an async grain.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_foreign_fence_in_passivation_keeps_serving() {
        let (_atoms, host) = standalone_host();
        host.register_grain::<AsyncForeignFencePassivate>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let grain = host.grain::<AsyncForeignFencePassivate>("f").expect("ref");
        let timeout = Duration::from_secs(1);

        assert_eq!(grain.call(5, Duration::from_secs(5)).await, Ok(5));
        assert_eq!(
            host.passivate_grain_blocking(grain.key(), timeout),
            Err(super::foreign_fence())
        );
        assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(6));
    }

    /// As [`super::sync_fenced_passivation_write_stops_the_activation`], for an async grain.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_fenced_passivation_write_stops_the_activation() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncSnapshotCounter>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncSnapshotCounter>("fenced").expect("ref");
        let timeout = Duration::from_secs(1);

        assert_eq!(grain.call(5, Duration::from_secs(5)).await, Ok(5));
        store.fence_bump_and_load(grain.key(), 1).expect("fence");
        assert!(matches!(
            host.passivate_grain_blocking(grain.key(), timeout),
            Err(GrainError::StaleEpoch(_))
        ));
        assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(1));
    }

    /// As [`super::sync_failed_passivation_keeps_serving`], for an async grain.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_failed_passivation_keeps_serving() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncSnapshotCounter>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncSnapshotCounter>("s").expect("ref");
        let timeout = Duration::from_secs(1);

        assert_eq!(grain.call(5, Duration::from_secs(5)).await, Ok(5));
        store.faults().inject(
            Some(FaultOp::PutSnapshot),
            Some(grain.key().clone()),
            1,
            FaultAction::FailIo("snapshot write failed".into()),
        );
        assert!(host.passivate_grain_blocking(grain.key(), timeout).is_err());
        assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(6));
        host.passivate_grain_blocking(grain.key(), timeout)
            .expect("passivate");
        assert_eq!(
            stored_snapshot(&store, grain.key()).map(|(_, n)| n),
            Some(6)
        );
    }

    /// `evict_and_purge_grain` on a `current_thread` Tokio runtime under concurrent calls
    /// and reminder ticks completes cleanly without deadlocking the single async worker.
    #[tokio::test(flavor = "current_thread")]
    async fn evict_and_purge_on_current_thread_tokio_never_deadlocks() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncSnapshotCounter>(store.clone())
            .expect("register");
        let grain = host.grain::<AsyncSnapshotCounter>("ct-purge").expect("ref");

        assert_eq!(grain.call(10, Duration::from_secs(5)).await, Ok(10));

        let g_call = grain.clone();
        let call_task = tokio::spawn(async move { g_call.call(5, Duration::from_secs(5)).await });
        let purge_res = tokio::time::timeout(
            Duration::from_secs(3),
            host.evict_and_purge_grain(grain.key(), Duration::from_secs(3)),
        )
        .await
        .expect("evict_and_purge_grain must not deadlock on current_thread runtime");
        assert!(purge_res.is_ok(), "purge failed: {purge_res:?}");
        let _ = call_task.await;
        assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(1));
    }

    /// Cold wake on `FsWalGrainStore` offloads blocking disk I/O via `StorageExecutor` so a
    /// sibling task on a `current_thread` Tokio runtime continues making progress.
    #[tokio::test(flavor = "current_thread")]
    async fn fs_wal_cold_wake_never_blocks_current_thread_tokio_worker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(
            dreamvm_core_actor::grain::FsWalGrainStore::open(dir.path()).expect("open wal"),
        );
        let (_atoms, host) = standalone_host();
        host.register_grain::<AsyncSnapshotCounter>(store)
            .expect("register");
        let grain = host.grain::<AsyncSnapshotCounter>("fs-ct").expect("ref");

        let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticks_bg = Arc::clone(&ticks);
        let ticker = tokio::spawn(async move {
            for _ in 0..5 {
                ticks_bg.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tokio::task::yield_now().await;
            }
        });
        let val = tokio::time::timeout(
            Duration::from_secs(3),
            grain.call(7, Duration::from_secs(5)),
        )
        .await
        .expect("cold FsWal wake completes")
        .expect("call ok");
        assert_eq!(val, 7);
        ticker.await.expect("ticker finished");
        assert_eq!(ticks.load(std::sync::atomic::Ordering::Relaxed), 5);
    }

    struct RollbackBranchGrain;

    impl GrainSpec for RollbackBranchGrain {
        const GRAIN_TYPE: &'static str = "rollback_branch_grain";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(super::PartitionPolicy::Availability);
        const MERGE: Option<super::MergeFn<i64>> = Some(|main, branch, _meta| {
            *main += branch;
            Ok(())
        });

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            let next = ctx.update(|s| {
                *s += delta;
                *s
            });
            if delta < 0 {
                return Err(GrainError::HandoffFailed("negative rejected".into()));
            }
            Ok(next)
        }
    }

    /// A minority branch turn that returns `Err` or fails `put_branch` rolls back its
    /// in-memory state so subsequent turns on the branch never observe dirty mutations.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn minority_branch_rolls_back_state_on_handler_error_and_put_branch_failure() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<RollbackBranchGrain>(store.clone())
            .expect("register");
        host.quorum().set_voters(3, 1);
        let grain = host.grain::<RollbackBranchGrain>("rb-1").expect("ref");

        assert_eq!(grain.call(10, Duration::from_secs(5)).await, Ok(10));
        assert!(grain.call(-5, Duration::from_secs(5)).await.is_err());
        assert_eq!(
            grain.call(0, Duration::from_secs(5)).await,
            Ok(10),
            "handler error must roll back branch state"
        );

        store.faults().inject(
            Some(FaultOp::PutBranch),
            Some(grain.key().clone()),
            1,
            FaultAction::FailIo("branch write fail".into()),
        );
        assert!(grain.call(20, Duration::from_secs(5)).await.is_err());
        assert_eq!(
            grain.call(0, Duration::from_secs(5)).await,
            Ok(10),
            "put_branch error must roll back branch state"
        );
    }

    struct DedupReminderAsyncGrain;

    impl GrainSpec for DedupReminderAsyncGrain {
        const GRAIN_TYPE: &'static str = "dedup_reminder_async_grain";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = String;
        type State = Vec<u64>;
        type Call = ();
        type Reply = Vec<u64>;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> Vec<u64> {
            Vec::new()
        }

        async fn handle_call((): (), ctx: &GrainCtx<Self>) -> Result<Vec<u64>, GrainError> {
            Ok(ctx.state(Clone::clone))
        }

        async fn on_reminder(
            reminder: super::ReminderDelivery,
            ctx: &GrainCtx<Self>,
        ) -> Result<(), GrainError> {
            ctx.update(|log| log.push(reminder.due_epoch_ms));
            Ok(())
        }
    }

    /// Re-delivering the same `(reminder_id, due_epoch_ms)` occurrence across host restarts
    /// is suppressed via `RequestDedupRing`, while a later `due_epoch_ms` executes normally.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rust_reminder_redelivery_deduplicates_same_occurrence_only() {
        let store = Arc::new(InMemoryGrainStore::new());
        let rem_id = dreamvm_core_actor::grain::ReminderId(777);
        let key = dreamvm_core_actor::grain::GrainKey::from_static(
            DedupReminderAsyncGrain::GRAIN_TYPE,
            "rem-1",
        );
        let rec1 = dreamvm_core_actor::grain::ReminderRecord {
            reminder_id: rem_id,
            name: "bill".into(),
            schedule: super::ReminderSchedule::OneShot { due_epoch_ms: 100 },
            payload: vec![1],
        };
        let loaded0 = store.fence_bump_and_load(&key, 1).expect("init epoch");
        store
            .put_reminder(&key, loaded0.epoch, &rec1)
            .expect("put rem1");

        // Host 1 registers type -> arms `rec1` -> ticks at 100 -> passivates (persisting dedup ring).
        let (_a1, host1) = standalone_host();
        host1
            .register_grain::<DedupReminderAsyncGrain>(store.clone())
            .expect("register host1");
        let g1 = host1
            .grain::<DedupReminderAsyncGrain>("rem-1")
            .expect("ref1");
        host1.tick_due_reminders(100);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(g1.call((), Duration::from_secs(5)).await, Ok(vec![100]));
        host1
            .passivate_grain_blocking(&key, Duration::from_secs(2))
            .expect("passivate host1");

        // Simulate crash before ack: re-insert exact same `(rem_id, 100)` into store and boot host 2.
        let cur_ep = store.current_epoch(&key);
        store.put_reminder(&key, cur_ep, &rec1).expect("reput rem1");
        let (_a2, host2) = standalone_host();
        host2
            .register_grain::<DedupReminderAsyncGrain>(store.clone())
            .expect("register host2");
        let g2 = host2
            .grain::<DedupReminderAsyncGrain>("rem-1")
            .expect("ref2");
        host2.tick_due_reminders(100);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            g2.call((), Duration::from_secs(5)).await,
            Ok(vec![100]),
            "duplicate (reminder_id, due_epoch_ms) must be suppressed via dedup ring"
        );
        host2
            .passivate_grain_blocking(&key, Duration::from_secs(2))
            .expect("passivate host2");

        // A later `due_epoch_ms` (200) for the same `reminder_id` IS a new occurrence and runs.
        let rec2 = dreamvm_core_actor::grain::ReminderRecord {
            reminder_id: rem_id,
            name: "bill".into(),
            schedule: super::ReminderSchedule::OneShot { due_epoch_ms: 200 },
            payload: vec![1],
        };
        let cur_ep2 = store.current_epoch(&key);
        store.put_reminder(&key, cur_ep2, &rec2).expect("put rem2");
        let (_a3, host3) = standalone_host();
        host3
            .register_grain::<DedupReminderAsyncGrain>(store.clone())
            .expect("register host3");
        let g3 = host3
            .grain::<DedupReminderAsyncGrain>("rem-1")
            .expect("ref3");
        host3.tick_due_reminders(200);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            g3.call((), Duration::from_secs(5)).await,
            Ok(vec![100, 200])
        );
    }

    struct AutoCompactJournalGrain;

    impl GrainSpec for AutoCompactJournalGrain {
        const GRAIN_TYPE: &'static str = "auto_compact_journal_grain";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .max_journal_entries_before_snapshot(4);

        type Key = String;
        type State = u64;
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> u64 {
            0
        }

        async fn handle_call(delta: u64, ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
            Ok(ctx.update(|s| {
                *s += delta;
                *s
            }))
        }
    }

    /// `DurabilityMode::Journal` automatically compacts into a fresh snapshot and prunes the
    /// journal once `max_journal_entries_before_snapshot` turns have committed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn journal_auto_compacts_at_max_journal_entries_before_snapshot() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AutoCompactJournalGrain>(store.clone())
            .expect("register");
        let grain = host.grain::<AutoCompactJournalGrain>("ac-1").expect("ref");

        for i in 1..=4 {
            assert_eq!(grain.call(1, Duration::from_secs(5)).await, Ok(i));
        }
        let loaded = store.fence_bump_and_load(grain.key(), 1).expect("load");
        assert!(
            loaded.snapshot.is_some(),
            "auto-compaction must write a snapshot after 4 journal turns"
        );
        assert!(
            loaded.journal.is_empty(),
            "auto-compaction must prune journal entries through the compacted turn"
        );
    }

    /// Non-epoch eviction (`evict_without_passivate_blocking`) does not fabricate a
    /// `StaleEpoch` or increment `stale_epoch_kills`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn non_epoch_eviction_never_increments_stale_epoch_kills() {
        let (_atoms, host) = standalone_host();
        let store = Arc::new(InMemoryGrainStore::new());
        host.register_grain::<AsyncSnapshotCounter>(store)
            .expect("register");
        let grain = host
            .grain::<AsyncSnapshotCounter>("no-fake-stale")
            .expect("ref");
        assert_eq!(grain.call(3, Duration::from_secs(5)).await, Ok(3));
        assert_eq!(host.info().stale_epoch_kills, 0);

        host.evict_without_passivate_blocking(grain.key(), Duration::from_secs(2))
            .expect("evict");
        assert_eq!(
            host.info().stale_epoch_kills,
            0,
            "normal non-epoch eviction must not fabricate StaleEpoch kills"
        );
    }
}

/// A grain of `$schema`, as one build or another of the same program declares it.
#[cfg(feature = "tokio")]
macro_rules! counter_of_schema {
    ($name:ident, $schema:expr) => {
        struct $name;

        impl dreamvm_host_runtime::grain_host::GrainSpec for $name {
            const GRAIN_TYPE: &'static str = "counter_across_builds";
            const OPTIONS: GrainOptions = GrainOptions::single()
                .durability(DurabilityMode::Journal)
                .idle_timeout(None)
                .schema($schema);

            type Key = String;
            type State = u64;
            type Call = u64;
            type Reply = u64;
            type Cast = NoMessage;

            fn initial_state(_key: &String) -> u64 {
                0
            }

            async fn handle_call(
                delta: u64,
                ctx: &dreamvm_host_runtime::grain_host::GrainCtx<Self>,
            ) -> Result<u64, GrainError> {
                let n = ctx.update(|n| {
                    *n += delta;
                    *n
                });
                ctx.persist().await?;
                Ok(n)
            }
        }
    };
}

#[cfg(feature = "tokio")]
counter_of_schema!(OlderCounter, 1);
#[cfg(feature = "tokio")]
counter_of_schema!(NewerCounter, 2);

/// Every call to a grain that fails to wake gets the reason, including calls that reach its
/// mailbox only after the failed activation closed it, and a transient wake failure leaves
/// no resident entry blocking recovery once the store succeeds again.
#[cfg(feature = "tokio")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_call_to_a_grain_that_cannot_wake_gets_the_reason() {
    use dreamvm_core_actor::grain::FsWalGrainStore;
    use dreamvm_host_runtime::sdk::{Vm, VmConfig};

    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().expect("tempdir");
        let open = || -> Arc<dyn GrainStorageAdapter> {
            Arc::new(FsWalGrainStore::open(tmp.path()).expect("open the store"))
        };
        let newer = Vm::start(VmConfig::new().native_only())
            .await
            .expect("start vm");
        newer
            .node()
            .register_grain::<NewerCounter>(open())
            .expect("register");
        assert_eq!(
            newer
                .node()
                .grain::<NewerCounter>("shared")
                .call(1, Duration::from_secs(5))
                .await
                .expect("write"),
            1
        );
        let _ = newer.stop().await.expect("stop vm");

        let older = Vm::start(VmConfig::new().native_only())
            .await
            .expect("start vm");
        older
            .node()
            .register_grain::<OlderCounter>(open())
            .expect("register");
        let grain = older.node().grain::<OlderCounter>("shared");
        for round in 0..20u128 {
            let calls: Vec<_> = (0..16u128)
                .map(|idx| {
                    let grain = grain.clone();
                    tokio::spawn(async move {
                        if idx % 2 == 0 {
                            grain.call(1, Duration::from_secs(5)).await
                        } else {
                            grain
                                .call_with_id(RequestId((round << 8) | (idx + 1)), 1)
                                .await
                        }
                    })
                })
                .collect();
            for call in calls {
                let reply = call.await.expect("join");
                assert!(
                    matches!(reply, Err(GrainError::NewerSchema { .. })),
                    "{reply:?}"
                );
            }
            while older.node().grain_info().active_grains != 0 {
                tokio::task::yield_now().await;
            }
        }
        let _ = older.stop().await.expect("stop vm");

        // Exercise the same concurrent wake failure against an in-memory store so the spawned
        // actor fails synchronously before its first `.await` and races `claim.publish`.
        let mem_store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let newer_mem = Vm::start(VmConfig::new().native_only())
            .await
            .expect("start vm");
        newer_mem
            .node()
            .register_grain::<NewerCounter>(Arc::clone(&mem_store))
            .expect("register");
        assert_eq!(
            newer_mem
                .node()
                .grain::<NewerCounter>("shared")
                .call(1, Duration::from_secs(5))
                .await
                .expect("write"),
            1
        );
        let _ = newer_mem.stop().await.expect("stop vm");

        let older_mem = Vm::start(VmConfig::new().native_only())
            .await
            .expect("start vm");
        older_mem
            .node()
            .register_grain::<OlderCounter>(mem_store)
            .expect("register");
        let mem_grain = older_mem.node().grain::<OlderCounter>("shared");
        for round in 0..20u128 {
            let calls: Vec<_> = (0..16u128)
                .map(|idx| {
                    let grain = mem_grain.clone();
                    tokio::spawn(async move {
                        if idx % 2 == 0 {
                            grain.call(1, Duration::from_secs(5)).await
                        } else {
                            grain
                                .call_with_id(RequestId((round << 8) | (idx + 1)), 1)
                                .await
                        }
                    })
                })
                .collect();
            for call in calls {
                let reply = call.await.expect("join");
                assert!(
                    matches!(reply, Err(GrainError::NewerSchema { .. })),
                    "{reply:?}"
                );
            }
            while older_mem.node().grain_info().active_grains != 0 {
                tokio::task::yield_now().await;
            }
        }
        let _ = older_mem.stop().await.expect("stop vm");
    })
    .await
    .expect("every_call_to_a_grain_that_cannot_wake_gets_the_reason timed out");
}

#[cfg(feature = "tokio")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_grain_recovers_after_transient_wake_failure() {
    struct FailOnceActivateGrain;

    static FAIL_ACTIVATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    impl dreamvm_host_runtime::grain_host::GrainSpec for FailOnceActivateGrain {
        const GRAIN_TYPE: &'static str = "fail_once_activate";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .idle_timeout(None);

        type Key = String;
        type State = u64;
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> u64 {
            10
        }

        async fn on_activate(
            _ctx: &dreamvm_host_runtime::grain_host::GrainCtx<Self>,
            _restored: bool,
        ) -> Result<(), GrainError> {
            if FAIL_ACTIVATE.swap(false, std::sync::atomic::Ordering::AcqRel) {
                return Err(GrainError::Storage(
                    dreamvm_core_actor::grain::StorageError::Io("transient wake failure".into()),
                ));
            }
            Ok(())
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

    tokio::time::timeout(Duration::from_secs(30), async {
        FAIL_ACTIVATE.store(true, std::sync::atomic::Ordering::Release);
        let vm = dreamvm_host_runtime::sdk::Vm::start(
            dreamvm_host_runtime::sdk::VmConfig::new().native_only(),
        )
        .await
        .expect("start vm");
        let mem_store = Arc::new(InMemoryGrainStore::new());
        let store: Arc<dyn GrainStorageAdapter> = Arc::clone(&mem_store) as _;
        vm.node()
            .register_grain::<FailOnceActivateGrain>(store)
            .expect("register");
        let grain = vm.node().grain::<FailOnceActivateGrain>("k1");

        assert!(matches!(
            grain.call(5, Duration::from_secs(5)).await,
            Err(GrainError::Storage(dreamvm_core_actor::grain::StorageError::Io(msg)))
                if msg == "transient wake failure"
        ));
        while vm.node().grain_info().active_grains != 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            grain
                .call(5, Duration::from_secs(5))
                .await
                .expect("recover on next call"),
            15
        );
        assert_eq!(vm.node().grain_info().active_grains, 1);

        let grain2 = vm.node().grain::<FailOnceActivateGrain>("k2");
        mem_store.faults().inject(
            Some(FaultOp::FenceBumpAndLoad),
            Some(grain2.key().clone()),
            1,
            FaultAction::FailIo("transient store load failure".into()),
        );
        assert!(matches!(
            grain2.call(7, Duration::from_secs(5)).await,
            Err(GrainError::Storage(dreamvm_core_actor::grain::StorageError::InjectedFault(msg)))
                if msg == "transient store load failure"
        ));
        assert_eq!(vm.node().grain_info().active_grains, 1);
        assert_eq!(
            grain2
                .call(7, Duration::from_secs(5))
                .await
                .expect("recover after store fault"),
            17
        );
        assert_eq!(vm.node().grain_info().active_grains, 2);
        let _ = vm.stop().await.expect("stop vm");
    })
    .await
    .expect("async_grain_recovers_after_transient_wake_failure timed out");
}

#[cfg(feature = "tokio")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn async_and_blocking_resolvers_surface_wake_error_across_transient_failure() {
    struct TransientSyncFailGrain;

    static FAIL_NEXT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    impl dreamvm_host_runtime::grain_host::GrainSpec for TransientSyncFailGrain {
        const GRAIN_TYPE: &'static str = "transient_sync_fail_resolver";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .idle_timeout(None);

        type Key = String;
        type State = u64;
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> u64 {
            1
        }

        async fn on_activate(
            _ctx: &dreamvm_host_runtime::grain_host::GrainCtx<Self>,
            _restored: bool,
        ) -> Result<(), GrainError> {
            if FAIL_NEXT.swap(false, std::sync::atomic::Ordering::AcqRel) {
                return Err(GrainError::Storage(
                    dreamvm_core_actor::grain::StorageError::Io(
                        "transient resolver wake error".into(),
                    ),
                ));
            }
            Ok(())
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

    tokio::time::timeout(Duration::from_secs(30), async {
        let vm = dreamvm_host_runtime::sdk::Vm::start(
            dreamvm_host_runtime::sdk::VmConfig::new().native_only(),
        )
        .await
        .expect("start vm");
        let store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        vm.node()
            .register_grain::<TransientSyncFailGrain>(store)
            .expect("register");

        // Exercise both async and blocking resolvers concurrently on the same failing
        // activation (one-shot failure per round): callers that observe the failed handle
        // must get the wake error rather than `GrainNotFound`.
        for round in 0..16u32 {
            let key_id = format!("transient-{round}");
            let grain = vm.node().grain::<TransientSyncFailGrain>(&key_id);
            FAIL_NEXT.store(true, std::sync::atomic::Ordering::Release);
            let mut async_tasks = Vec::new();
            for _ in 0..4 {
                let g = grain.clone();
                async_tasks.push(tokio::spawn(async move {
                    g.call(1, Duration::from_secs(5)).await
                }));
            }
            let mut blocking_tasks = Vec::new();
            for _ in 0..4 {
                let g = grain.clone();
                blocking_tasks.push(tokio::task::spawn_blocking(move || {
                    g.call_blocking(1, Duration::from_secs(5))
                }));
            }
            let mut saw_wake_err = false;
            for t in async_tasks {
                match t.await.expect("join async") {
                    Err(GrainError::Storage(dreamvm_core_actor::grain::StorageError::Io(msg)))
                        if msg == "transient resolver wake error" =>
                    {
                        saw_wake_err = true;
                    }
                    Ok(_) => {}
                    other => panic!("async caller got unexpected error: {other:?}"),
                }
            }
            for t in blocking_tasks {
                match t.await.expect("join blocking") {
                    Err(GrainError::Storage(dreamvm_core_actor::grain::StorageError::Io(msg)))
                        if msg == "transient resolver wake error" =>
                    {
                        saw_wake_err = true;
                    }
                    Ok(_) => {}
                    other => panic!("blocking caller got unexpected error: {other:?}"),
                }
            }
            assert!(saw_wake_err, "round {round} must observe the wake error");
        }
        let _ = vm.stop().await.expect("stop vm");
    })
    .await
    .expect("async_and_blocking_resolvers_surface_wake_error_across_transient_failure timed out");
}

#[cfg(all(feature = "cluster", feature = "tokio"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handoff_forwarded_calls_surface_destination_wake_error() {
    use dreamvm_cluster::epmd::{EpmdLease, EpmdStrategy};
    use dreamvm_core_actor::grain::GrainKey;
    use dreamvm_host_runtime::embedded_node::{NamedNodeConfig, NamedVm};
    use dreamvm_host_runtime::sdk::VmConfig;
    use erly_symbols::NodeName;

    static LOCAL_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    struct FailRestoreOnHandoffGrain;

    impl dreamvm_host_runtime::grain_host::GrainSpec for FailRestoreOnHandoffGrain {
        const GRAIN_TYPE: &'static str = "fail_restore_on_handoff";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .idle_timeout(None);

        type Key = String;
        type State = u64;
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> u64 {
            10
        }

        async fn on_activate(
            _ctx: &dreamvm_host_runtime::grain_host::GrainCtx<Self>,
            restored: bool,
        ) -> Result<(), GrainError> {
            if restored {
                return Err(GrainError::Storage(
                    dreamvm_core_actor::grain::StorageError::Io(
                        "handoff destination activate failed".into(),
                    ),
                ));
            }
            Ok(())
        }

        async fn handle_call(
            delta: u64,
            ctx: &dreamvm_host_runtime::grain_host::GrainCtx<Self>,
        ) -> Result<u64, GrainError> {
            LOCAL_CALLS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Ok(ctx.update(|s| {
                *s += delta;
                *s
            }))
        }
    }

    LOCAL_CALLS.store(0, std::sync::atomic::Ordering::Release);

    tokio::time::timeout(Duration::from_secs(30), async {
        let epmd_lease = EpmdLease::start(
            EpmdStrategy::Private,
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        )
        .await
        .expect("isolated EPMD");
        let epmd_addr = epmd_lease.address();
        let cookie = "handoff-wake-err-cookie";
        let n1 = NodeName::parse("handoff_wake_n1@127.0.0.1").unwrap();
        let n2 = NodeName::parse("handoff_wake_n2@127.0.0.1").unwrap();
        let voters = [n1.clone(), n2.clone()];

        let vm1 = NamedVm::start(
            VmConfig::new().native_only(),
            NamedNodeConfig::new(n1.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm1");
        let vm2 = NamedVm::start(
            VmConfig::new().native_only(),
            NamedNodeConfig::new(n2.clone(), cookie).epmd(EpmdStrategy::External, epmd_addr),
        )
        .await
        .expect("start vm2");
        assert!(vm1.connect(&n2).await.expect("connect"));

        let mem_store = Arc::new(InMemoryGrainStore::new());
        let store: Arc<dyn GrainStorageAdapter> = Arc::clone(&mem_store) as _;
        for m in [&vm1, &vm2] {
            m.node()
                .register_grain::<FailRestoreOnHandoffGrain>(Arc::clone(&store))
                .expect("register");
            m.node()
                .enable_grain_cluster(Arc::clone(m.core_node()), voters.iter().cloned())
                .await
                .expect("enable_grain_cluster");
        }
        for m in [&vm1, &vm2] {
            let _ = m.node().grain_host().refresh_connected_ring_members().await;
        }
        let ring = vm1
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let id = (0..600)
            .map(|i| format!("handoff-fail-{i}"))
            .find(|cand| {
                ring.owner_for(&GrainKey::from_static("fail_restore_on_handoff", cand))
                    .unwrap()
                    .node
                    == n1
            })
            .expect("key owned by n1");
        let grain = vm1.node().grain::<FailRestoreOnHandoffGrain>(&id);
        assert_eq!(grain.call(1, Duration::from_secs(5)).await.expect("activate on n1"), 11);
        assert_eq!(LOCAL_CALLS.load(std::sync::atomic::Ordering::Acquire), 1);

        // Delay the handoff's post-freeze fence bump so calls queued while the grain is
        // frozen on n1 are guaranteed to enter the forwarded handoff prefix (`ordered_envelopes`)
        // and reach n2's destination installer, where `on_activate` fails immediately.
        mem_store.faults().inject(
            Some(FaultOp::FenceAndSnapshot),
            Some(grain.key().clone()),
            1,
            FaultAction::Delay(Duration::from_millis(300)),
        );

        let host1 = vm1.node().grain_host();
        let key = grain.key().clone();
        let dest = n2.clone();
        let migration = tokio::spawn(async move { host1.migrate_grain_to(&key, &dest).await });
        tokio::time::sleep(Duration::from_millis(100)).await;

        let mut forwarded = Vec::new();
        for _ in 0..8 {
            let g = grain.clone();
            forwarded.push(tokio::spawn(async move { g.call(1, Duration::from_secs(5)).await }));
        }

        let mig_res = migration.await.expect("join migration");
        assert!(
            matches!(
                &mig_res,
                Err(GrainError::Storage(dreamvm_core_actor::grain::StorageError::Io(msg)))
                    if msg == "handoff destination activate failed"
            ),
            "migration must report destination wake error, got: {mig_res:?}"
        );
        for (idx, call) in forwarded.into_iter().enumerate() {
            let res = call.await.expect("join forwarded");
            assert!(
                matches!(
                    &res,
                    Err(GrainError::Storage(dreamvm_core_actor::grain::StorageError::Io(msg)))
                        if msg == "handoff destination activate failed"
                ),
                "forwarded call #{idx} must report destination wake error (not GrainNotFound), got: {res:?}"
            );
        }
        assert_eq!(
            LOCAL_CALLS.load(std::sync::atomic::Ordering::Acquire),
            1,
            "forwarded calls must not have executed locally on n1"
        );

        let _ = vm1.stop().await.expect("stop vm1");
        let _ = vm2.stop().await.expect("stop vm2");
        drop(epmd_lease);
    })
    .await
    .expect("handoff_forwarded_calls_surface_destination_wake_error timed out");
}
