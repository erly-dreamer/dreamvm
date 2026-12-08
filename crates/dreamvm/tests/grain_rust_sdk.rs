//! End-to-end integration tests for the borrow-safe Rust `dreamvm::grain` SDK:
//! - Virtual activation on first `.call(..., Duration::from_secs(5))`,
//! - Idle passivation & `deactivate_on_idle()` -> transparent wake (`InMemoryGrainStore` & `FsWalGrainStore`),
//! - Zombie `StaleEpoch` & `Consistency` `lease_ttl` rejection (skipping `on_passivate`),
//! - `EffectCompletion` crash recovery (external `AtomicUsize` side-effect runs once across replay),
//! - `RequestId` in-flight coalescing & post-passivation duplicate suppression,
//! - `None`, `CallChain` (`A -> B -> A` mutating `A` before/after `.await` while queueing `C` FIFO + crash recovery), & `Interleave` reentrancy,
//! - `ReminderId` durable reminder firing across passivation + `cancel_reminder`,
//! - Chained `schema = 1 -> 2 -> 3` `upcast` + `upcast_entry`, `Availability` without `MERGE` rejected at `register_grain`, trailing branch journal folding, & `Fresh` winner `merge`,
//! - `StatelessWorker` concurrent pooling, Tokio-free `SyncGrainSpec` blocking calls, & multi-node `VmCluster` `grain_dist` arbitration + `<= 64 KiB` live teleportation.

#![cfg(feature = "grains")]
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::storage::GrainStorageAdapter;
use dreamvm::grain::{
    DurabilityMode, GrainError, GrainOptions, InMemoryGrainStore, MergeFn, PartitionPolicy,
    SyncGrainCtx, SyncGrainSpec,
};
use dreamvm::process::NoMessage;

struct TokioFreeSyncAdder;

impl SyncGrainSpec for TokioFreeSyncAdder {
    const GRAIN_TYPE: &'static str = "sdk_tokio_free_adder";
    const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

    type Key = u64;
    type State = i64;
    type Call = i64;
    type Reply = (i64, u64);
    type Cast = NoMessage;

    fn initial_state(_key: &u64) -> i64 {
        10
    }

    fn handle_call(req: i64, ctx: &SyncGrainCtx<Self>) -> Result<(i64, u64), GrainError> {
        let ep = ctx.epoch().as_u64();
        Ok(ctx.update(|s| {
            *s += req;
            (*s, ep)
        }))
    }
}

struct InvalidSyncAvailNoMerge;

impl SyncGrainSpec for InvalidSyncAvailNoMerge {
    const GRAIN_TYPE: &'static str = "sdk_sync_avail_no_merge";
    const OPTIONS: GrainOptions = GrainOptions::single().partition(PartitionPolicy::Availability);

    type Key = u64;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &u64) -> i64 {
        0
    }

    fn handle_call(req: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|s| {
            *s += req;
            *s
        }))
    }
}

struct SyncAvailCounter;

impl SyncGrainSpec for SyncAvailCounter {
    const GRAIN_TYPE: &'static str = "sdk_sync_avail_counter";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Journal)
        .partition(PartitionPolicy::Availability);

    type Key = u64;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    const MERGE: Option<MergeFn<Self::State>> = Some(|winner, branch, _meta| {
        *winner += branch;
        Ok(())
    });

    fn initial_state(_key: &u64) -> i64 {
        5
    }

    fn handle_call(req: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
        Ok(ctx.update(|s| {
            *s += req;
            *s
        }))
    }
}

#[test]
fn sync_grain_spec_works_across_all_profiles_including_tokio_free() {
    let store = Arc::new(InMemoryGrainStore::new());
    let vm = Vm::start_blocking(VmConfig::new()).expect("start_blocking");
    let node = vm.node().clone();
    node.register_sync_grain::<TokioFreeSyncAdder>(
        Arc::clone(&store) as Arc<dyn GrainStorageAdapter>
    )
    .expect("register sync grain");

    assert_eq!(
        node.register_sync_grain::<InvalidSyncAvailNoMerge>(Arc::new(InMemoryGrainStore::new()))
            .unwrap_err(),
        GrainError::MissingMergeHandler
    );
    node.register_sync_grain::<SyncAvailCounter>(Arc::clone(&store) as Arc<dyn GrainStorageAdapter>)
        .expect("register SyncAvailCounter");

    let g = node.sync_grain::<TokioFreeSyncAdder>(&42);
    let (v1, ep1) = g.call_blocking(32, Duration::from_secs(2)).expect("call 1");
    assert_eq!(v1, 42);

    node.grain_host()
        .passivate_grain_blocking(g.key(), Duration::from_secs(2))
        .expect("passivate");
    assert_eq!(node.grain_info().active_grains, 0);

    let (v2, ep2) = g
        .call_blocking(8, Duration::from_secs(2))
        .expect("wake call 2");
    assert_eq!(v2, 50);
    assert!(ep2 > ep1);

    // Exercise `SyncGrainSpec` + `PartitionPolicy::Availability` minority branch isolation & heal merge!
    let avail = node.sync_grain::<SyncAvailCounter>(&99);
    // 1. Primary majority turn (`5 + 100 = 105`):
    node.grain_host().quorum().set_voters(3, 3);
    assert_eq!(
        avail.call_blocking(100, Duration::from_secs(2)).unwrap(),
        105
    );
    node.grain_host()
        .passivate_grain_blocking(avail.key(), Duration::from_secs(2))
        .expect("passivate primary");

    // 2. Drop into 1-of-3 minority partition: writes MUST go to `put_branch` without touching primary!
    node.grain_host().quorum().set_voters(3, 1);
    assert_eq!(avail.call_blocking(40, Duration::from_secs(2)).unwrap(), 45); // `5 (branch init) + 40`
    assert_eq!(store.list_branches(avail.key()).unwrap().len(), 1);
    node.grain_host()
        .passivate_grain_blocking(avail.key(), Duration::from_secs(2))
        .expect("passivate minority branch");

    // Also test a `Fresh` never-activated majority key written ONLY in minority partition:
    let fresh_avail = node.sync_grain::<SyncAvailCounter>(&100);
    assert_eq!(
        fresh_avail
            .call_blocking(20, Duration::from_secs(2))
            .unwrap(),
        25
    );
    node.grain_host()
        .passivate_grain_blocking(fresh_avail.key(), Duration::from_secs(2))
        .expect("passivate fresh minority");

    // 3. Heal majority quorum (`2 of 3`): each main copy merges its branch as it activates.
    node.grain_host().quorum().set_voters(3, 2);
    assert_eq!(
        avail.call_blocking(0, Duration::from_secs(2)).unwrap(),
        150,
        "105 (primary) + 45 (minority branch) = 150"
    );
    assert!(store.list_branches(avail.key()).unwrap().is_empty());

    assert_eq!(
        fresh_avail
            .call_blocking(0, Duration::from_secs(2))
            .unwrap(),
        30,
        "5 (Fresh initial_state) + 25 (minority branch) = 30"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn sync_primary_turn_rolls_back_state_on_handler_error() {
    // Request tag: 0 = Read, 1 = AddOk(a), 2 = AddThenFail(a), 3 = PersistThenAddAndFail(a, b)
    struct SyncRollbackGrain;

    impl SyncGrainSpec for SyncRollbackGrain {
        const GRAIN_TYPE: &'static str = "sync_primary_rollback";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = String;
        type State = i64;
        type Call = (u8, i64, i64);
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            10
        }

        fn handle_call(
            (op, a, b): (u8, i64, i64),
            ctx: &SyncGrainCtx<Self>,
        ) -> Result<i64, GrainError> {
            match op {
                0 => Ok(ctx.state(|s| *s)),
                1 => Ok(ctx.update(|s| {
                    *s += a;
                    *s
                })),
                2 => {
                    ctx.update(|s| *s += a);
                    Err(GrainError::HandoffFailed("handler rejected turn".into()))
                }
                3 => {
                    ctx.update(|s| *s += a);
                    ctx.persist()?;
                    ctx.update(|s| *s += b);
                    Err(GrainError::HandoffFailed("post-persist failure".into()))
                }
                _ => Err(GrainError::HandoffFailed("unknown op".into())),
            }
        }
    }

    let vm = Vm::start_blocking(VmConfig::new()).expect("start Vm");
    let node = vm.node();
    let store = Arc::new(InMemoryGrainStore::new());
    node.register_sync_grain::<SyncRollbackGrain>(store)
        .expect("register sync rollback grain");

    let g = node.sync_grain::<SyncRollbackGrain>("k-sync-rb");
    assert_eq!(
        g.call_blocking((1, 5, 0), Duration::from_secs(2)).unwrap(),
        15
    );
    assert!(g.call_blocking((2, 99, 0), Duration::from_secs(2)).is_err());
    assert_eq!(
        g.call_blocking((0, 0, 0), Duration::from_secs(2)).unwrap(),
        15,
        "failed primary turn must restore pre-turn state"
    );

    assert!(
        g.call_blocking((3, 7, 500), Duration::from_secs(2))
            .is_err()
    );
    assert_eq!(
        g.call_blocking((0, 0, 0), Duration::from_secs(2)).unwrap(),
        22,
        "post-persist writes must roll back while preserving mid-turn persisted state"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[cfg(feature = "tokio")]
mod async_sdk_tests {
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::Notify;

    use dreamvm::codec::{Decode, Encode};
    use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
    use dreamvm::grain::storage::{
        BranchId, BranchMeta, BranchRecord, FaultAction, FaultOp, GrainStorageAdapter,
        JournalRecord, JournalTurnKind, SnapshotPayloadKind, SnapshotRecord, decode_grain_bytes,
        encode_grain_bytes,
    };
    use dreamvm::grain::{
        DurabilityMode, FsWalGrainStore, GrainCtx, GrainError, GrainKey, GrainOptions, GrainSpec,
        InMemoryGrainStore, MergeFn, PartitionPolicy, ReentrancyPolicy, ReminderDelivery,
        ReminderId, ReminderSchedule, RequestId, SyncGrainCtx, SyncGrainSpec,
    };
    use dreamvm::process::NoMessage;

    /// Bound on each wait for a held turn or for a caller that must run while it is held.
    const HOLD_WAIT: Duration = Duration::from_secs(10);

    /// Time a blocked caller gets to reach the grain before the test checks that it is
    /// still waiting. A caller that arrives later only weakens what the check shows.
    const QUEUE_WINDOW: Duration = Duration::from_millis(25);

    /// Holds one grain turn at a suspension point until the test releases it, so the
    /// test orders other callers against that turn instead of guessing with sleeps.
    struct TurnHold {
        armed: AtomicBool,
        entered: Notify,
        release: Notify,
    }

    impl TurnHold {
        const fn new() -> Self {
            Self {
                armed: AtomicBool::new(false),
                entered: Notify::const_new(),
                release: Notify::const_new(),
            }
        }

        /// Hold the next turn that reaches [`Self::park`].
        fn arm(&self) {
            self.armed.store(true, Ordering::SeqCst);
        }

        /// Called inside the turn. When armed, reports arrival and suspends until
        /// [`Self::release`]; otherwise (replays, later turns) returns at once.
        async fn park(&self) {
            if self.armed.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
        }

        async fn wait_entered(&self) {
            tokio::time::timeout(HOLD_WAIT, self.entered.notified())
                .await
                .expect("held turn never reached its suspension point");
        }

        fn release(&self) {
            self.release.notify_one();
        }
    }

    // ============================================================================
    // 1. Virtual Activation, Passivation, & Transparent Wake (`Mem` + `FsWal`)
    // ============================================================================

    static COUNTER_ACTIVATE_COUNT: AtomicUsize = AtomicUsize::new(0);
    static COUNTER_PASSIVATE_COUNT: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
    struct CounterState {
        owner: String,
        value: i64,
    }

    #[derive(Clone, Debug, Encode, Decode)]
    enum CounterCall {
        Add(i64),
        AddAndPassivate(i64),
        Get,
    }

    struct CounterGrain;

    impl GrainSpec for CounterGrain {
        const GRAIN_TYPE: &'static str = "sdk_counter_grain";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .idle_timeout(Some(Duration::from_millis(40)));

        type Key = String;
        type State = CounterState;
        type Call = CounterCall;
        type Reply = (String, i64, u64);
        type Cast = i64;

        fn initial_state(key: &String) -> Self::State {
            CounterState {
                owner: key.clone(),
                value: 0,
            }
        }

        async fn on_activate(_ctx: &GrainCtx<Self>, _restored: bool) -> Result<(), GrainError> {
            COUNTER_ACTIVATE_COUNT.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            COUNTER_PASSIVATE_COUNT.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn handle_call(
            req: Self::Call,
            ctx: &GrainCtx<Self>,
        ) -> Result<Self::Reply, GrainError> {
            let ep = ctx.epoch().as_u64();
            match req {
                CounterCall::Add(delta) => Ok(ctx.update(|s| {
                    s.value += delta;
                    (s.owner.clone(), s.value, ep)
                })),
                CounterCall::AddAndPassivate(delta) => {
                    let out = ctx.update(|s| {
                        s.value += delta;
                        (s.owner.clone(), s.value, ep)
                    });
                    ctx.deactivate_on_idle();
                    Ok(out)
                }
                CounterCall::Get => Ok(ctx.state(|s| (s.owner.clone(), s.value, ep))),
            }
        }

        async fn handle_cast(msg: Self::Cast, ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            ctx.update(|s| s.value += msg);
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn virtual_activation_and_idle_passivation_wake_in_memory_and_fs_wal() {
        COUNTER_ACTIVATE_COUNT.store(0, Ordering::SeqCst);
        COUNTER_PASSIVATE_COUNT.store(0, Ordering::SeqCst);

        let tmp = tempfile::tempdir().expect("tempdir");
        let fs_store: Arc<dyn GrainStorageAdapter> =
            Arc::new(FsWalGrainStore::open(tmp.path()).expect("open FsWalGrainStore"));
        let mem_store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());

        for (label, store) in [("in_memory", mem_store), ("fs_wal", fs_store)] {
            let vm = Vm::start(VmConfig::new()).await.expect("start vm");
            let node = vm.node().clone();
            node.register_grain::<CounterGrain>(store)
                .expect("register");

            let g = node.grain::<CounterGrain>("acct-alpha");
            let (owner, val1, ep1) = g
                .call(CounterCall::Add(15), Duration::from_secs(5))
                .await
                .expect(label);
            assert_eq!(owner, "acct-alpha");
            assert_eq!(val1, 15);
            assert_eq!(node.grain_info().active_grains, 1);

            // Cooperative passivation via `ctx.deactivate_on_idle()`:
            let (_, val2, ep2) = g
                .call(CounterCall::AddAndPassivate(27), Duration::from_secs(5))
                .await
                .expect(label);
            assert_eq!(val2, 42);
            assert_eq!(ep2, ep1);

            // Wait briefly for post-turn passivation to complete.
            for _ in 0..40 {
                if node.grain_info().active_grains == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(
                node.grain_info().active_grains,
                0,
                "{label}: grain must passivate cleanly"
            );

            // Transparent wake on next `.call(..., Duration::from_secs(5))` restores state `42` at a strictly higher epoch!
            let (_, val3, ep3) = g
                .call(CounterCall::Add(8), Duration::from_secs(5))
                .await
                .expect(label);
            assert_eq!(val3, 50);
            assert!(ep3 > ep2, "{label}: expected epoch bump ({ep2} -> {ep3})");

            // Also verify automatic idle_timeout sweep passivation -> wake!
            node.grain_host()
                .passivate_grain_blocking(g.key(), Duration::from_secs(2))
                .expect("force idle passivate");
            assert_eq!(node.grain_info().active_grains, 0);

            let (_, val4, ep4) = g
                .call(CounterCall::Get, Duration::from_secs(5))
                .await
                .expect(label);
            assert_eq!(val4, 50);
            assert!(ep4 > ep3);

            assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
        }

        assert!(COUNTER_ACTIVATE_COUNT.load(Ordering::SeqCst) >= 6);
        assert!(COUNTER_PASSIVATE_COUNT.load(Ordering::SeqCst) >= 4);
    }

    // ============================================================================
    // 2. Zombie `StaleEpoch` Rejection (Skips `on_passivate` & Evicts Cleanly)
    // ============================================================================

    static ZOMBIE_PASSIVATE_CALLS: AtomicUsize = AtomicUsize::new(0);

    struct FencedZombieGrain;

    impl GrainSpec for FencedZombieGrain {
        const GRAIN_TYPE: &'static str = "sdk_zombie_grain";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = (i64, u64);
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            ZOMBIE_PASSIVATE_CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<(i64, u64), GrainError> {
            let next = ctx.update(|s| {
                *s += delta;
                *s
            });
            Ok((next, ctx.epoch().as_u64()))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn zombie_stale_epoch_rejection_evicts_without_passivate_and_recovers() {
        ZOMBIE_PASSIVATE_CALLS.store(0, Ordering::SeqCst);
        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        let store = node
            .register_grain_in_memory::<FencedZombieGrain>()
            .expect("register");

        let g = node.grain::<FencedZombieGrain>("z-1");
        let (v1, ep1) = g
            .call(10, Duration::from_secs(5))
            .await
            .expect("initial turn");
        assert_eq!(v1, 10);

        // Simulate a new arbiter elsewhere fencing storage strictly past `ep1` (`ep1 + 99`)!
        let target_fence = ep1 + 99;
        let bumped = store
            .fence_bump_and_load(g.key(), target_fence)
            .expect("bump fence");
        assert_eq!(bumped.epoch, target_fence);

        // The stale resident at `ep1` immediately fails its next journaled turn with `StaleEpoch`!
        let err = g
            .call(5, Duration::from_secs(5))
            .await
            .expect_err("stale resident must fail");
        match err {
            GrainError::StaleEpoch(stale) => {
                assert_eq!(stale.attempted_epoch, ep1);
                assert_eq!(stale.current_epoch, target_fence);
            }
            other => panic!("expected StaleEpoch, got {other:?}"),
        }
        assert_eq!(
            ZOMBIE_PASSIVATE_CALLS.load(Ordering::SeqCst),
            0,
            "zombie kill must NEVER invoke on_passivate"
        );
        assert_eq!(node.grain_info().stale_epoch_kills, 1);

        // Wait for zombie actor exit, then next `.call(..., Duration::from_secs(5))` wakes cleanly at `epoch >= target_fence + 1`
        // replaying the committed `+10` turn before applying `+7` -> `17`!
        for _ in 0..20 {
            if node.grain_info().active_grains == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (v2, ep2) = g
            .call(7, Duration::from_secs(5))
            .await
            .expect("fresh incarnation recovers");
        assert_eq!(v2, 17);
        assert!(ep2 > target_fence);

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // ============================================================================
    // 3. Deterministic `EffectCompletion` Crash Recovery (External Side-Effect Runs ONCE!)
    // ============================================================================

    static STEP1_SIDE_EFFECTS: AtomicUsize = AtomicUsize::new(0);
    static STEP2_SIDE_EFFECTS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, Encode, Decode)]
    enum WorkflowCall {
        RunTwoStepOrder { cents: i64 },
        Inspect,
    }

    #[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
    struct WorkflowState {
        charged_cents: i64,
        receipt_code: i64,
        recorded_ts: u64,
    }

    struct OrderWorkflowGrain;

    impl GrainSpec for OrderWorkflowGrain {
        const GRAIN_TYPE: &'static str = "sdk_order_workflow";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = WorkflowState;
        type Call = WorkflowCall;
        type Reply = WorkflowState;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> Self::State {
            WorkflowState {
                charged_cents: 0,
                receipt_code: 0,
                recorded_ts: 0,
            }
        }

        async fn handle_call(
            req: Self::Call,
            ctx: &GrainCtx<Self>,
        ) -> Result<Self::Reply, GrainError> {
            match req {
                WorkflowCall::RunTwoStepOrder { cents } => {
                    // External side-effect #0: payment gateway charge (MUST execute only ONCE!).
                    let gateway_auth: i64 = ctx
                        .effect(|| {
                            STEP1_SIDE_EFFECTS.fetch_add(1, Ordering::SeqCst);
                            Ok(cents + 1_000)
                        })
                        .await?;
                    let ts = ctx.now_ms().await?;
                    // External side-effect #1: receipt minting (executes live if crashed after #0!).
                    let receipt: i64 = ctx
                        .effect(|| {
                            STEP2_SIDE_EFFECTS.fetch_add(1, Ordering::SeqCst);
                            Ok(gateway_auth * 10)
                        })
                        .await?;
                    Ok(ctx.update(|s| {
                        s.charged_cents += cents;
                        s.receipt_code = receipt;
                        s.recorded_ts = ts;
                        s.clone()
                    }))
                }
                WorkflowCall::Inspect => Ok(ctx.state(Clone::clone)),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn effect_completion_crash_recovery_runs_side_effects_exactly_once() {
        STEP1_SIDE_EFFECTS.store(0, Ordering::SeqCst);
        STEP2_SIDE_EFFECTS.store(0, Ordering::SeqCst);

        let tmp = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(FsWalGrainStore::open(tmp.path()).expect("open wal"));
        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain::<OrderWorkflowGrain>(
            Arc::clone(&store) as Arc<dyn GrainStorageAdapter>
        )
        .expect("register");

        // Part A: Commit a journaled turn WITHOUT snapshotting, crash ungracefully, and wake!
        let wf1 = node.grain::<OrderWorkflowGrain>("order-1");
        let s1 = wf1
            .call(
                WorkflowCall::RunTwoStepOrder { cents: 250 },
                Duration::from_secs(5),
            )
            .await
            .expect("live order-1");
        assert_eq!(s1.charged_cents, 250);
        assert_eq!(s1.receipt_code, 12_500);
        assert_eq!(STEP1_SIDE_EFFECTS.load(Ordering::SeqCst), 1);
        assert_eq!(STEP2_SIDE_EFFECTS.load(Ordering::SeqCst), 1);

        // Ungraceful crash (no snapshot written!).
        node.grain_host()
            .evict_without_passivate_blocking(wf1.key(), Duration::from_secs(2))
            .expect("evict");
        assert_eq!(node.grain_info().active_grains, 0);

        // Wake and inspect: Turn 1 replays from `FsWalGrainStore` WITHOUT re-running side-effects!
        let s1_replayed = wf1
            .call(WorkflowCall::Inspect, Duration::from_secs(5))
            .await
            .expect("replay order-1");
        assert_eq!(s1_replayed, s1);
        assert_eq!(
            STEP1_SIDE_EFFECTS.load(Ordering::SeqCst),
            1,
            "committed EffectCompletion #0 must NEVER re-run on crash replay"
        );
        assert_eq!(
            STEP2_SIDE_EFFECTS.load(Ordering::SeqCst),
            1,
            "committed EffectCompletion #1 must NEVER re-run on crash replay"
        );

        // Part B: Simulate an INTERRUPTED mid-turn crash on `"order-2"` right after
        // `EffectCompletion(idx=0)` (`gateway_auth`) and `EffectCompletion(idx=1)` (`now_ms`),
        // BEFORE `EffectCompletion(idx=2)` (`receipt`) or `TurnCommit` was written!
        let wf2 = node.grain::<OrderWorkflowGrain>("order-2");
        let loaded = store.fence_bump_and_load(wf2.key(), 1).expect("fence");
        let req_bytes = encode_grain_bytes(&WorkflowCall::RunTwoStepOrder { cents: 500 }).unwrap();
        let step0_bytes = encode_grain_bytes(&1_500_i64).unwrap();
        let step1_ts_bytes = encode_grain_bytes(&777_888_u64).unwrap();
        // Simulate that `STEP1_SIDE_EFFECTS` already ran once before the process crashed mid-turn:
        STEP1_SIDE_EFFECTS.fetch_add(1, Ordering::SeqCst);
        store
            .append_journal(
                wf2.key(),
                loaded.epoch,
                &[
                    JournalRecord::TurnStart {
                        turn_seq: 1,
                        schema: 1,
                        request_id: None,
                        kind: JournalTurnKind::Call,
                        payload: req_bytes,
                    },
                    JournalRecord::EffectCompletion {
                        turn_seq: 1,
                        effect_idx: 0,
                        result_bytes: step0_bytes,
                    },
                    JournalRecord::EffectCompletion {
                        turn_seq: 1,
                        effect_idx: 1,
                        result_bytes: step1_ts_bytes,
                    },
                ],
            )
            .expect("seed interrupted tail turn");

        // Waking `"order-2"` replays steps 0 & 1 from WAL (0 extra STEP1 calls!) and resumes step 2 live!
        let s2 = wf2
            .call(WorkflowCall::Inspect, Duration::from_secs(5))
            .await
            .expect("resume interrupted tail");
        assert_eq!(s2.charged_cents, 500);
        assert_eq!(s2.recorded_ts, 777_888);
        assert_eq!(s2.receipt_code, 15_000);
        assert_eq!(
            STEP1_SIDE_EFFECTS.load(Ordering::SeqCst),
            2,
            "interrupted tail turn must replay EffectCompletion(0) without re-executing STEP1"
        );
        assert_eq!(
            STEP2_SIDE_EFFECTS.load(Ordering::SeqCst),
            2,
            "interrupted tail turn must execute unlogged STEP2 exactly once live"
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // ============================================================================
    // 4. `RequestId` In-Flight Coalescing & Post-Passivation Duplicate Suppression
    // ============================================================================

    static DEDUP_HANDLER_RUNS: AtomicUsize = AtomicUsize::new(0);

    struct DedupGrain;

    impl GrainSpec for DedupGrain {
        const GRAIN_TYPE: &'static str = "sdk_dedup_grain";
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
            DEDUP_HANDLER_RUNS.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            Ok(ctx.update(|s| {
                *s += delta;
                *s
            }))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn request_id_coalesces_in_flight_and_deduplicates_across_passivation() {
        DEDUP_HANDLER_RUNS.store(0, Ordering::SeqCst);
        let tmp = tempfile::tempdir().expect("tempdir");
        let store: Arc<dyn GrainStorageAdapter> =
            Arc::new(FsWalGrainStore::open(tmp.path()).expect("open wal"));

        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain::<DedupGrain>(store).expect("register");

        let g1 = node.grain::<DedupGrain>("idem-1");
        let g2 = g1.clone();
        let req_id = RequestId(0xDEAD_BEEF_CAFE_1234);

        // Two concurrent calls carrying the same `RequestId` coalesce onto 1 handler execution!
        let (r1, r2) = tokio::join!(g1.call_with_id(req_id, 10), g2.call_with_id(req_id, 10));
        assert_eq!(r1.unwrap(), 10);
        assert_eq!(r2.unwrap(), 10);
        assert_eq!(DEDUP_HANDLER_RUNS.load(Ordering::SeqCst), 1);

        // Passivate to `FsWalGrainStore` (persisting the bounded `RequestDedupRing` inside `SnapshotRecord`!)
        // and wake on a retry with the same `RequestId`: still returns `10` without re-running handler!
        node.grain_host()
            .passivate_grain_blocking(g1.key(), Duration::from_secs(2))
            .expect("passivate");
        assert_eq!(node.grain_info().active_grains, 0);

        let r3 = g1
            .call_with_id(req_id, 999)
            .await
            .expect("cached retry after wake");
        assert_eq!(r3, 10);
        assert_eq!(
            DEDUP_HANDLER_RUNS.load(Ordering::SeqCst),
            1,
            "SnapshotRecord-embedded RequestDedupRing must suppress duplicate execution across passivation"
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // ============================================================================
    // 5. `A -> B -> A` `CallChain` Reentrancy + Unrelated Caller `C` Queued FIFO
    // ============================================================================

    #[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
    struct ReentrantState {
        value: i64,
        trace: Vec<String>,
    }

    #[derive(Clone, Debug, Encode, Decode)]
    enum ReentrantCall {
        OuterViaPeer { peer_id: String },
        PeerBounceBack { origin_id: String },
        ReentrantCallback,
        ExternalFromC,
        ReadState,
    }

    static REENTRANT_BOUNCE_HOLD: TurnHold = TurnHold::new();

    struct ReentrantGrain;

    impl GrainSpec for ReentrantGrain {
        const GRAIN_TYPE: &'static str = "sdk_reentrant_grain";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .reentrancy(ReentrancyPolicy::CallChain)
            .durability(DurabilityMode::Journal);

        type Key = String;
        type State = ReentrantState;
        type Call = ReentrantCall;
        type Reply = ReentrantState;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> Self::State {
            ReentrantState {
                value: 0,
                trace: Vec::new(),
            }
        }

        async fn handle_call(
            req: Self::Call,
            ctx: &GrainCtx<Self>,
        ) -> Result<Self::Reply, GrainError> {
            match req {
                ReentrantCall::OuterViaPeer { peer_id } => {
                    ctx.update(|s| {
                        s.value += 10;
                        s.trace.push("A:pre".into());
                    });
                    let my_id = ctx.id().clone();
                    // Borrow of `s` was dropped before `.await`!
                    let _ = ctx
                        .grain::<ReentrantGrain>(&peer_id)
                        .call(ReentrantCall::PeerBounceBack { origin_id: my_id })
                        .await?;
                    Ok(ctx.update(|s| {
                        s.value += 5;
                        s.trace.push("A:post".into());
                        s.clone()
                    }))
                }
                ReentrantCall::PeerBounceBack { origin_id } => {
                    // Hold here so external caller `C` enqueues at `A` while `A`'s outer turn is suspended!
                    REENTRANT_BOUNCE_HOLD.park().await;
                    ctx.grain::<ReentrantGrain>(&origin_id)
                        .call(ReentrantCall::ReentrantCallback)
                        .await
                }
                ReentrantCall::ReentrantCallback => Ok(ctx.update(|s| {
                    s.value *= 2;
                    s.trace.push("B->A:reentrant".into());
                    s.clone()
                })),
                ReentrantCall::ExternalFromC => Ok(ctx.update(|s| {
                    s.value += 1;
                    s.trace.push("C:external".into());
                    s.clone()
                })),
                ReentrantCall::ReadState => Ok(ctx.state(Clone::clone)),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn call_chain_reentrancy_a_to_b_to_a_mutates_safely_while_queueing_c_fifo() {
        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain_in_memory::<ReentrantGrain>()
            .expect("register");

        let a_outer = node.grain::<ReentrantGrain>("A");
        let a_from_c = a_outer.clone();

        REENTRANT_BOUNCE_HOLD.arm();
        let outer_task = tokio::spawn(async move {
            a_outer
                .call(
                    ReentrantCall::OuterViaPeer {
                        peer_id: "B".into(),
                    },
                    Duration::from_secs(5),
                )
                .await
        });

        // Once `B` is held, `A` is suspended inside `OuterViaPeer` awaiting `B`: fire unrelated `C`!
        REENTRANT_BOUNCE_HOLD.wait_entered().await;
        let c_task = tokio::spawn(async move {
            a_from_c
                .call(ReentrantCall::ExternalFromC, Duration::from_secs(5))
                .await
        });
        tokio::time::sleep(QUEUE_WINDOW).await;
        assert!(
            !c_task.is_finished(),
            "unrelated caller C must wait while A's CallChain turn is suspended"
        );
        REENTRANT_BOUNCE_HOLD.release();

        let after_outer = outer_task.await.unwrap().expect("A -> B -> A must succeed");
        assert_eq!(
            after_outer.trace,
            vec!["A:pre", "B->A:reentrant", "A:post"],
            "unrelated caller C must NOT interleave before A's outer CallChain turn finishes"
        );
        assert_eq!(after_outer.value, 25); // (10 * 2) + 5

        let after_c = c_task
            .await
            .unwrap()
            .expect("queued caller C runs FIFO after A completes");
        assert_eq!(
            after_c.trace,
            vec!["A:pre", "B->A:reentrant", "A:post", "C:external"]
        );
        assert_eq!(after_c.value, 26);

        // Crash `A` ungracefully without passivating and verify `DurabilityMode::Journal` restores
        // the exact post-reentrant state (`26`)!
        let a_recover = node.grain::<ReentrantGrain>("A");
        node.grain_host()
            .evict_without_passivate_blocking(a_recover.key(), Duration::from_secs(2))
            .expect("evict");
        let recovered = a_recover
            .call(ReentrantCall::ReadState, Duration::from_secs(5))
            .await
            .expect("recover reentrant journal");
        assert_eq!(recovered.value, 26);
        assert_eq!(
            recovered.trace,
            vec!["A:pre", "B->A:reentrant", "A:post", "C:external"]
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    static YIELD_SLOW_HOLD: TurnHold = TurnHold::new();

    #[derive(Clone, Debug, Encode, Decode)]
    enum YieldCall {
        Slow(String),
        Fast(String),
    }

    struct SerializedNoneGrain;

    impl GrainSpec for SerializedNoneGrain {
        const GRAIN_TYPE: &'static str = "sdk_reentrancy_none_grain";
        const OPTIONS: GrainOptions = GrainOptions::single().reentrancy(ReentrancyPolicy::None);

        type Key = String;
        type State = Vec<String>;
        type Call = YieldCall;
        type Reply = Vec<String>;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> Vec<String> {
            Vec::new()
        }

        async fn handle_call(
            req: YieldCall,
            ctx: &GrainCtx<Self>,
        ) -> Result<Vec<String>, GrainError> {
            match req {
                YieldCall::Slow(tag) => {
                    ctx.update(|s| s.push(format!("{tag}:start")));
                    YIELD_SLOW_HOLD.park().await;
                    Ok(ctx.update(|s| {
                        s.push(format!("{tag}:end"));
                        s.clone()
                    }))
                }
                YieldCall::Fast(tag) => Ok(ctx.update(|s| {
                    s.push(tag);
                    s.clone()
                })),
            }
        }
    }

    struct InterleaveGrain;

    impl GrainSpec for InterleaveGrain {
        const GRAIN_TYPE: &'static str = "sdk_reentrancy_interleave_grain";
        const OPTIONS: GrainOptions =
            GrainOptions::single().reentrancy(ReentrancyPolicy::Interleave);

        type Key = String;
        type State = Vec<String>;
        type Call = YieldCall;
        type Reply = Vec<String>;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> Vec<String> {
            Vec::new()
        }

        async fn handle_call(
            req: YieldCall,
            ctx: &GrainCtx<Self>,
        ) -> Result<Vec<String>, GrainError> {
            match req {
                YieldCall::Slow(tag) => {
                    ctx.update(|s| s.push(format!("{tag}:start")));
                    YIELD_SLOW_HOLD.park().await;
                    Ok(ctx.update(|s| {
                        s.push(format!("{tag}:end"));
                        s.clone()
                    }))
                }
                YieldCall::Fast(tag) => Ok(ctx.update(|s| {
                    s.push(tag);
                    s.clone()
                })),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reentrancy_none_blocks_while_interleave_runs_at_yield_points() {
        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain_in_memory::<SerializedNoneGrain>()
            .unwrap();
        node.register_grain_in_memory::<InterleaveGrain>().unwrap();

        // 1. ReentrancyPolicy::None strictly serializes turns across `.await`:
        let gn1 = node.grain::<SerializedNoneGrain>("k");
        let gn2 = gn1.clone();
        YIELD_SLOW_HOLD.arm();
        let slow_none = tokio::spawn(async move {
            gn1.call(YieldCall::Slow("T1".into()), Duration::from_secs(5))
                .await
        });
        YIELD_SLOW_HOLD.wait_entered().await;
        let fast_none = tokio::spawn(async move {
            gn2.call(YieldCall::Fast("T2".into()), Duration::from_secs(5))
                .await
        });
        tokio::time::sleep(QUEUE_WINDOW).await;
        assert!(
            !fast_none.is_finished(),
            "ReentrancyPolicy::None must hold T2 while T1 is suspended"
        );
        YIELD_SLOW_HOLD.release();
        let _ = slow_none.await.unwrap().unwrap();
        let fast_none = fast_none.await.unwrap().unwrap();
        assert_eq!(fast_none, vec!["T1:start", "T1:end", "T2"]);

        // 2. ReentrancyPolicy::Interleave runs `T2` while `T1` is suspended at `.await`:
        let gi1 = node.grain::<InterleaveGrain>("k");
        let gi2 = gi1.clone();
        YIELD_SLOW_HOLD.arm();
        let slow_int = tokio::spawn(async move {
            gi1.call(YieldCall::Slow("T1".into()), Duration::from_secs(5))
                .await
        });
        YIELD_SLOW_HOLD.wait_entered().await;
        let fast_int = tokio::time::timeout(
            HOLD_WAIT,
            gi2.call(YieldCall::Fast("T2".into()), Duration::from_secs(5)),
        )
        .await
        .expect("Interleave must run T2 while T1 is suspended")
        .unwrap();
        assert_eq!(fast_int, vec!["T1:start", "T2"]);
        YIELD_SLOW_HOLD.release();
        let final_int = slow_int.await.unwrap().unwrap();
        assert_eq!(final_int, vec!["T1:start", "T2", "T1:end"]);

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // ============================================================================
    // 6. Durable `ReminderId` Firing Across Passivation & `cancel_reminder`
    // ============================================================================

    #[derive(Clone, Debug, Encode, Decode)]
    enum AlarmCall {
        ScheduleRepeating { due_ms: u64, interval_ms: u64 },
        Cancel(u128),
        FiredCount,
    }

    struct AlarmGrain;

    impl GrainSpec for AlarmGrain {
        const GRAIN_TYPE: &'static str = "sdk_alarm_grain";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = String;
        type State = Vec<String>;
        type Call = AlarmCall;
        type Reply = u128;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> Self::State {
            Vec::new()
        }

        async fn on_reminder(
            reminder: ReminderDelivery,
            ctx: &GrainCtx<Self>,
        ) -> Result<(), GrainError> {
            ctx.update(|s| s.push(reminder.name));
            ctx.persist().await?;
            Ok(())
        }

        async fn handle_call(req: AlarmCall, ctx: &GrainCtx<Self>) -> Result<u128, GrainError> {
            match req {
                AlarmCall::ScheduleRepeating {
                    due_ms,
                    interval_ms,
                } => {
                    let id = ctx
                        .schedule_reminder(
                            "heartbeat",
                            ReminderSchedule::Repeating {
                                next_due_epoch_ms: due_ms,
                                interval_ms,
                            },
                            b"ping".to_vec(),
                        )
                        .await?;
                    Ok(id.as_u128())
                }
                AlarmCall::Cancel(raw_id) => {
                    let cancelled = ctx.cancel_reminder(ReminderId(raw_id)).await?;
                    Ok(u128::from(cancelled))
                }
                AlarmCall::FiredCount => Ok(ctx.state(|s| s.len() as u128)),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reminder_id_fires_across_passivation_and_supports_cancel() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store: Arc<dyn GrainStorageAdapter> =
            Arc::new(FsWalGrainStore::open(tmp.path()).expect("open wal"));

        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain::<AlarmGrain>(store).expect("register");

        let alarm = node.grain::<AlarmGrain>("cron-1");
        let base_due = u64::MAX / 4; // Far-future virtual due timestamp driven deterministically!
        let raw_rem_id = alarm
            .call(
                AlarmCall::ScheduleRepeating {
                    due_ms: base_due,
                    interval_ms: 1_000,
                },
                Duration::from_secs(5),
            )
            .await
            .expect("schedule");

        // Passivate grain completely out of RAM.
        node.grain_host()
            .passivate_grain_blocking(alarm.key(), Duration::from_secs(2))
            .expect("passivate");
        assert_eq!(node.grain_info().active_grains, 0);

        // Tick reminder wheel to `base_due`: automatically wakes `"cron-1"` and runs `on_reminder`!
        assert_eq!(node.grain_host().tick_due_reminders(base_due), 1);
        for _ in 0..40 {
            if alarm
                .call(AlarmCall::FiredCount, Duration::from_secs(5))
                .await
                .unwrap()
                == 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            alarm
                .call(AlarmCall::FiredCount, Duration::from_secs(5))
                .await
                .unwrap(),
            1
        );

        // Cancel the repeating reminder and verify advancing to `base_due + 2_000` fires 0 times!
        assert_eq!(
            alarm
                .call(AlarmCall::Cancel(raw_rem_id), Duration::from_secs(5))
                .await
                .unwrap(),
            1
        );
        assert_eq!(node.grain_host().tick_due_reminders(base_due + 2_000), 0);
        assert_eq!(
            alarm
                .call(AlarmCall::FiredCount, Duration::from_secs(5))
                .await
                .unwrap(),
            1
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // ============================================================================
    // 7. Chained Schema `1 -> 2 -> 3` `upcast` + `upcast_entry`, `Availability`
    //    `MERGE` Registration Check, Branch Journal Folding, & `Fresh` Winner Merge
    // ============================================================================

    #[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
    struct ProfileV1 {
        points: i64,
    }

    #[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
    struct ProfileV2 {
        points: i64,
        tier: String,
    }

    #[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
    struct ProfileV3 {
        points: i64,
        tier: String,
        badges: Vec<String>,
    }

    #[derive(Clone, Debug, Encode, Decode)]
    enum CallV1 {
        Award(i64),
    }

    #[derive(Clone, Debug, Encode, Decode)]
    enum CallV2 {
        AwardWithTier { pts: i64, tier: String },
    }

    #[derive(Clone, Debug, Encode, Decode)]
    enum CallV3 {
        AwardFull {
            pts: i64,
            tier: String,
            badge: Option<String>,
        },
        Read,
    }

    struct InvalidAvailabilityNoMergeGrain;

    impl GrainSpec for InvalidAvailabilityNoMergeGrain {
        const GRAIN_TYPE: &'static str = "sdk_invalid_avail_no_merge";
        const OPTIONS: GrainOptions =
            GrainOptions::single().partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(req: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|s| {
                *s += req;
                *s
            }))
        }
    }

    struct ProfileGrainV3;

    impl GrainSpec for ProfileGrainV3 {
        const GRAIN_TYPE: &'static str = "sdk_profile_grain";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .partition(PartitionPolicy::Availability)
            .schema(3);

        type Key = String;
        type State = ProfileV3;
        type Call = CallV3;
        type Reply = ProfileV3;
        type Cast = NoMessage;

        const MERGE: Option<MergeFn<Self::State>> = Some(|winner, branch, meta| {
            winner.points += branch.points;
            for b in branch.badges {
                if !winner.badges.contains(&b) {
                    winner.badges.push(b);
                }
            }
            winner.badges.push(format!("merged:{}", meta.node_name));
            Ok(())
        });

        fn initial_state(_key: &String) -> Self::State {
            ProfileV3 {
                points: 0,
                tier: "bronze".into(),
                badges: vec!["init".into()],
            }
        }

        fn upcast(from_schema: u32, raw_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
            match from_schema {
                1 => {
                    let v1: ProfileV1 = decode_grain_bytes(raw_bytes)?;
                    encode_grain_bytes(&ProfileV2 {
                        points: v1.points,
                        tier: "upcasted-silver".into(),
                    })
                }
                2 => {
                    let v2: ProfileV2 = decode_grain_bytes(raw_bytes)?;
                    encode_grain_bytes(&ProfileV3 {
                        points: v2.points,
                        tier: v2.tier,
                        badges: vec!["migrated-v3".into()],
                    })
                }
                _ => Err(GrainError::MissingUpcast {
                    from_schema,
                    target_schema: 3,
                }),
            }
        }

        fn upcast_entry(from_schema: u32, entry_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
            match from_schema {
                1 => {
                    let CallV1::Award(pts) = decode_grain_bytes::<CallV1>(entry_bytes)?;
                    encode_grain_bytes(&CallV2::AwardWithTier {
                        pts,
                        tier: "gold".into(),
                    })
                }
                2 => {
                    let CallV2::AwardWithTier { pts, tier } =
                        decode_grain_bytes::<CallV2>(entry_bytes)?;
                    encode_grain_bytes(&CallV3::AwardFull {
                        pts,
                        tier,
                        badge: Some("v2-journal".into()),
                    })
                }
                _ => Err(GrainError::MissingJournalUpcast {
                    from_schema,
                    target_schema: 3,
                }),
            }
        }

        async fn handle_call(req: CallV3, ctx: &GrainCtx<Self>) -> Result<ProfileV3, GrainError> {
            match req {
                CallV3::AwardFull { pts, tier, badge } => Ok(ctx.update(|s| {
                    s.points += pts;
                    s.tier = tier;
                    if let Some(b) = badge
                        && !s.badges.contains(&b)
                    {
                        s.badges.push(b);
                    }
                    s.clone()
                })),
                CallV3::Read => Ok(ctx.state(Clone::clone)),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn schema_v1_to_v2_to_v3_upcast_and_availability_branch_merge() {
        let store = Arc::new(InMemoryGrainStore::new());
        let key = GrainKey::from_static("sdk_profile_grain", "user-9");

        // Seed a `schema = 1` snapshot (`points = 100`) + `schema = 1` journal turn (`Award(50)`)
        // + `schema = 2` journal turn (`AwardWithTier { pts: 25, tier: "platinum" }`).
        let loaded = store.fence_bump_and_load(&key, 1).unwrap();
        let v1_snap = SnapshotRecord {
            epoch: loaded.epoch,
            last_turn_seq: 1,
            schema: 1,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes: encode_grain_bytes(&ProfileV1 { points: 100 }).unwrap(),
            dedup_entries: Vec::new(),
        };
        store.put_snapshot(&key, loaded.epoch, &v1_snap, 1).unwrap();
        let v1_entry = encode_grain_bytes(&CallV1::Award(50)).unwrap();
        let v2_entry = encode_grain_bytes(&CallV2::AwardWithTier {
            pts: 25,
            tier: "platinum".into(),
        })
        .unwrap();
        let dummy_reply = encode_grain_bytes(&ProfileV3 {
            points: 175,
            tier: "platinum".into(),
            badges: Vec::new(),
        })
        .unwrap();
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
                        payload: v1_entry,
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: 2,
                        reply_bytes: dummy_reply.clone(),
                    },
                    JournalRecord::TurnStart {
                        turn_seq: 3,
                        schema: 2,
                        request_id: None,
                        kind: JournalTurnKind::Call,
                        payload: v2_entry,
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: 3,
                        reply_bytes: dummy_reply,
                    },
                ],
            )
            .unwrap();

        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();

        // Declaring `PartitionPolicy::Availability` without `MERGE` MUST fail `register_grain`!
        assert_eq!(
            node.register_grain_in_memory::<InvalidAvailabilityNoMergeGrain>()
                .unwrap_err(),
            GrainError::MissingMergeHandler
        );

        node.register_grain::<ProfileGrainV3>(Arc::clone(&store) as Arc<dyn GrainStorageAdapter>)
            .expect("register ProfileGrainV3");

        // Verify `NewerSchema` (`stored = 9 > code = 3`) is rejected cleanly:
        let future_key = GrainKey::from_static("sdk_profile_grain", "future-user");
        let fut_loaded = store.fence_bump_and_load(&future_key, 1).unwrap();
        store
            .put_snapshot(
                &future_key,
                fut_loaded.epoch,
                &SnapshotRecord {
                    epoch: fut_loaded.epoch,
                    last_turn_seq: 0,
                    schema: 9,
                    payload_kind: SnapshotPayloadKind::PortableEtf,
                    bytes: vec![131, 97, 0],
                    dedup_entries: Vec::new(),
                },
                0,
            )
            .unwrap();
        assert_eq!(
            node.grain::<ProfileGrainV3>("future-user")
                .call(CallV3::Read, Duration::from_secs(5))
                .await
                .unwrap_err(),
            GrainError::NewerSchema { stored: 9, code: 3 }
        );

        // Chained `v1 -> v2 -> v3` snapshot upcast + `v1 -> v2 -> v3` & `v2 -> v3` journal upcast:
        let g = node.grain::<ProfileGrainV3>("user-9");
        let migrated = g
            .call(CallV3::Read, Duration::from_secs(5))
            .await
            .expect("wake with v1->v2->v3 upcast");
        assert_eq!(migrated.points, 175);
        assert_eq!(migrated.tier, "platinum");
        assert!(migrated.badges.contains(&"migrated-v3".to_owned()));
        assert!(migrated.badges.contains(&"v2-journal".to_owned()));

        // Passivate, write an Availability minority branch containing BOTH a `schema = 2` snapshot
        // (`points = 30`) AND a trailing `schema = 1` branch journal entry (`Award(15)` -> `+15`),
        // and let the next activation merge it.
        node.grain_host()
            .passivate_grain_blocking(g.key(), Duration::from_secs(2))
            .unwrap();
        let branch_id = BranchId(42);
        store
            .put_branch(
                &key,
                &BranchRecord {
                    branch_id,
                    origin_epoch: 0,
                    schema: 2,
                    snapshot: Some(SnapshotRecord {
                        epoch: 0,
                        last_turn_seq: 1,
                        schema: 2,
                        payload_kind: SnapshotPayloadKind::PortableEtf,
                        bytes: encode_grain_bytes(&ProfileV2 {
                            points: 30,
                            tier: "branch".into(),
                        })
                        .unwrap(),
                        dedup_entries: Vec::new(),
                    }),
                    journal_entries: vec![JournalRecord::TurnStart {
                        turn_seq: 2,
                        schema: 1,
                        request_id: None,
                        kind: JournalTurnKind::Call,
                        payload: encode_grain_bytes(&CallV1::Award(15)).unwrap(),
                    }],
                    meta: BranchMeta {
                        branch_id,
                        created_epoch_ms: 1_000,
                        node_name: "minority@127.0.0.1".into(),
                        creation: 1,
                    },
                },
            )
            .unwrap();

        let reconciled = g
            .call(CallV3::Read, Duration::from_secs(5))
            .await
            .expect("read merged state");
        assert!(store.list_branches(&key).unwrap().is_empty());
        // 175 (majority) + 30 (branch snap) + 15 (folded trailing branch journal!) = 220!
        assert_eq!(reconciled.points, 220);
        assert!(
            reconciled
                .badges
                .contains(&"merged:minority@127.0.0.1".to_owned())
        );

        // Also verify `Fresh` majority winner state (majority timeline NEVER activated prior to heal!):
        let fresh_key = GrainKey::from_static("sdk_profile_grain", "never-activated-maj");
        store
            .put_branch(
                &fresh_key,
                &BranchRecord {
                    branch_id: BranchId(77),
                    origin_epoch: 0,
                    schema: 3,
                    snapshot: None,
                    journal_entries: vec![JournalRecord::TurnStart {
                        turn_seq: 1,
                        schema: 3,
                        request_id: None,
                        kind: JournalTurnKind::Call,
                        payload: encode_grain_bytes(&CallV3::AwardFull {
                            pts: 65,
                            tier: "edge".into(),
                            badge: Some("offline-created".into()),
                        })
                        .unwrap(),
                    }],
                    meta: BranchMeta {
                        branch_id: BranchId(77),
                        created_epoch_ms: 1_500,
                        node_name: "edge@127.0.0.1".into(),
                        creation: 1,
                    },
                },
            )
            .unwrap();

        let fresh_reconciled = node
            .grain::<ProfileGrainV3>("never-activated-maj")
            .call(CallV3::Read, Duration::from_secs(5))
            .await
            .expect("wake merged Fresh winner");
        assert_eq!(fresh_reconciled.points, 65);
        assert!(fresh_reconciled.badges.contains(&"init".to_owned()));
        assert!(
            fresh_reconciled
                .badges
                .contains(&"offline-created".to_owned())
        );
        assert!(
            fresh_reconciled
                .badges
                .contains(&"merged:edge@127.0.0.1".to_owned())
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // ============================================================================
    // 8. `StatelessWorker` Concurrent Pooling & `SyncGrainSpec` Blocking Surface
    // ============================================================================

    static WORKER_BARRIER_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
    static WORKER_PEAK_CONCURRENCY: AtomicUsize = AtomicUsize::new(0);

    struct HashWorkerGrain;

    impl GrainSpec for HashWorkerGrain {
        const GRAIN_TYPE: &'static str = "sdk_stateless_worker";
        const OPTIONS: GrainOptions = GrainOptions::stateless_worker(4);

        type Key = u64;
        type State = ();
        type Call = u64;
        type Reply = u64;
        type Cast = NoMessage;

        fn initial_state(_key: &u64) {}

        async fn handle_call(input: u64, _ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
            let cur = WORKER_BARRIER_IN_FLIGHT.fetch_add(1, Ordering::SeqCst) + 1;
            WORKER_PEAK_CONCURRENCY.fetch_max(cur, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(30)).await;
            WORKER_BARRIER_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
            Ok(input * 3)
        }
    }

    struct SyncAdderGrain;

    impl SyncGrainSpec for SyncAdderGrain {
        const GRAIN_TYPE: &'static str = "sdk_sync_adder";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = u64;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &u64) -> i64 {
            100
        }

        fn handle_call(req: i64, ctx: &SyncGrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|s| {
                *s += req;
                *s
            }))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stateless_worker_pool_concurrency_and_sync_grain_blocking_calls() {
        WORKER_BARRIER_IN_FLIGHT.store(0, Ordering::SeqCst);
        WORKER_PEAK_CONCURRENCY.store(0, Ordering::SeqCst);

        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain_in_memory::<HashWorkerGrain>()
            .expect("register worker");
        node.register_sync_grain::<SyncAdderGrain>(Arc::new(InMemoryGrainStore::new()))
            .expect("register sync grain");

        let w = node.grain::<HashWorkerGrain>(&0);
        let (a, b, c, d) = tokio::join!(
            w.call(1, Duration::from_secs(5)),
            w.call(2, Duration::from_secs(5)),
            w.call(3, Duration::from_secs(5)),
            w.call(4, Duration::from_secs(5))
        );
        assert_eq!(
            (a.unwrap(), b.unwrap(), c.unwrap(), d.unwrap()),
            (3, 6, 9, 12)
        );
        assert!(
            WORKER_PEAK_CONCURRENCY.load(Ordering::SeqCst) >= 2,
            "StatelessWorker pool must run concurrent requests across multiple local workers"
        );

        // Exercise `SyncGrainSpec` + `call_blocking` (also works on Tokio-free `beam-core,grains`!):
        let sg = node.sync_grain::<SyncAdderGrain>(&77);
        let v = tokio::task::spawn_blocking(move || sg.call_blocking(23, Duration::from_secs(2)))
            .await
            .unwrap()
            .expect("sync call");
        assert_eq!(v, 123);

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // ============================================================================
    // 9. Queued Async & Blocking Callers Wake Immediately on `zombie_killed`
    // ============================================================================

    #[derive(Clone, Debug, Encode, Decode)]
    enum ZombieQueueCall {
        SlowFencedWrite,
        QueuedRead,
    }

    static ZOMBIE_TURN_HOLD: TurnHold = TurnHold::new();

    struct ZombieQueueGrain;

    impl GrainSpec for ZombieQueueGrain {
        const GRAIN_TYPE: &'static str = "sdk_zombie_queue_grain";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .reentrancy(ReentrancyPolicy::None);

        type Key = String;
        type State = i64;
        type Call = ZombieQueueCall;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            1
        }

        async fn handle_call(
            req: ZombieQueueCall,
            ctx: &GrainCtx<Self>,
        ) -> Result<i64, GrainError> {
            match req {
                ZombieQueueCall::SlowFencedWrite => {
                    ZOMBIE_TURN_HOLD.park().await;
                    ctx.update(|s| *s += 10);
                    ctx.persist().await?;
                    Ok(ctx.state(|s| *s))
                }
                ZombieQueueCall::QueuedRead => Ok(ctx.state(|s| *s)),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn zombie_kill_wakes_queued_async_and_blocking_callers_immediately() {
        let store = Arc::new(InMemoryGrainStore::new());
        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain::<ZombieQueueGrain>(Arc::clone(&store) as Arc<dyn GrainStorageAdapter>)
            .expect("register");

        let g = node.grain::<ZombieQueueGrain>("z-queue");
        assert_eq!(
            g.call(ZombieQueueCall::QueuedRead, Duration::from_secs(5))
                .await
                .unwrap(),
            1
        );
        let ep1 = node
            .grain_host()
            .directory()
            .lookup(g.key())
            .unwrap()
            .epoch
            .as_u64();

        // Start Turn 1 (`SlowFencedWrite`), then queue both an async caller AND a blocking
        // OS-thread caller (`timeout = 5s`) behind Turn 1 in `ReentrancyGate`!
        let g_t1 = g.clone();
        ZOMBIE_TURN_HOLD.arm();
        let t1 = tokio::spawn(async move {
            g_t1.call(ZombieQueueCall::SlowFencedWrite, Duration::from_secs(5))
                .await
        });
        ZOMBIE_TURN_HOLD.wait_entered().await;

        let g_queued_async = g.clone();
        let queued_async = tokio::spawn(async move {
            g_queued_async
                .call(ZombieQueueCall::QueuedRead, Duration::from_secs(5))
                .await
        });

        let g_queued_blocking = g.clone();
        let started_at = std::time::Instant::now();
        let queued_blocking = tokio::task::spawn_blocking(move || {
            g_queued_blocking.call_blocking(ZombieQueueCall::QueuedRead, Duration::from_secs(5))
        });

        // Bump storage epoch fence while Turn 1 is held so `ctx.persist()` triggers `StaleEpoch`!
        let _ = store.fence_bump_and_load(g.key(), ep1 + 100).unwrap();
        tokio::time::sleep(QUEUE_WINDOW).await;
        assert!(
            !queued_async.is_finished() && !queued_blocking.is_finished(),
            "callers must queue behind the held Turn 1"
        );
        ZOMBIE_TURN_HOLD.release();

        let r_t1 = t1.await.unwrap();
        let r_async = queued_async.await.unwrap();
        let r_blocking = queued_blocking.await.unwrap();
        let elapsed = started_at.elapsed();

        assert!(
            matches!(r_t1, Err(GrainError::StaleEpoch(_))),
            "expected StaleEpoch on primary turn, got {r_t1:?}"
        );
        assert!(
            matches!(r_async, Err(GrainError::StaleEpoch(_))),
            "expected queued async caller to wake with StaleEpoch, got {r_async:?}"
        );
        assert!(
            matches!(r_blocking, Err(GrainError::StaleEpoch(_))),
            "expected queued blocking caller to wake with StaleEpoch, got {r_blocking:?}"
        );
        assert!(
            elapsed < Duration::from_millis(800),
            "blocking caller must wake immediately on zombie kill (< 800ms << 5s timeout), took {elapsed:?}"
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    // ============================================================================
    // 10. Reentrant `Journal` `RequestId` Dedup Across Compaction & Mid-Turn
    //     `ctx.persist()` Crash Replay Without Double-Application
    // ============================================================================

    static INTERLEAVE_JOURNAL_RUNS: AtomicUsize = AtomicUsize::new(0);
    static INTERLEAVE_SLOW_HOLD: TurnHold = TurnHold::new();

    #[derive(Clone, Debug, Encode, Decode)]
    enum InterleaveJournalCall {
        SlowAdd(i64),
        FastAdd(i64),
        Read,
    }

    struct InterleaveJournalGrain;

    impl GrainSpec for InterleaveJournalGrain {
        const GRAIN_TYPE: &'static str = "sdk_interleave_journal_dedup";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .reentrancy(ReentrancyPolicy::Interleave);

        type Key = String;
        type State = i64;
        type Call = InterleaveJournalCall;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(
            req: InterleaveJournalCall,
            ctx: &GrainCtx<Self>,
        ) -> Result<i64, GrainError> {
            match req {
                InterleaveJournalCall::SlowAdd(v) => {
                    if !ctx.is_replaying() {
                        INTERLEAVE_JOURNAL_RUNS.fetch_add(1, Ordering::SeqCst);
                    }
                    ctx.update(|s| *s += v);
                    INTERLEAVE_SLOW_HOLD.park().await;
                    Ok(ctx.update(|s| {
                        *s += 5;
                        *s
                    }))
                }
                InterleaveJournalCall::FastAdd(v) => {
                    if !ctx.is_replaying() {
                        INTERLEAVE_JOURNAL_RUNS.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(ctx.update(|s| {
                        *s += v;
                        *s
                    }))
                }
                InterleaveJournalCall::Read => Ok(ctx.state(|s| *s)),
            }
        }
    }

    static MID_PERSIST_EFFECTS: AtomicUsize = AtomicUsize::new(0);
    static ARM_MID_PERSIST_CRASH: core::sync::atomic::AtomicBool =
        core::sync::atomic::AtomicBool::new(false);
    /// The store of `MidPersistJournalGrain`, whose next write a simulated crash fails.
    static MID_PERSIST_STORE: std::sync::OnceLock<Arc<InMemoryGrainStore>> =
        std::sync::OnceLock::new();

    struct MidPersistJournalGrain;

    impl GrainSpec for MidPersistJournalGrain {
        const GRAIN_TYPE: &'static str = "sdk_mid_persist_journal";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Journal);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            if delta == 0 {
                return Ok(ctx.state(|s| *s));
            }
            // 1. Mutate state BEFORE `ctx.persist()`!
            ctx.update(|s| *s += delta);
            // 2. Call `ctx.persist()` mid-turn inside `DurabilityMode::Journal`!
            ctx.persist().await?;
            // 3. Run external side effect logged in `EffectCompletion`!
            let bonus: i64 = ctx
                .effect(|| {
                    MID_PERSIST_EFFECTS.fetch_add(1, Ordering::SeqCst);
                    Ok(25_i64)
                })
                .await?;
            // 4. Optional simulated crash BEFORE `TurnCommit`: the commit write fails, so the
            // activation stops with the turn still open.
            if ARM_MID_PERSIST_CRASH.swap(false, Ordering::SeqCst) {
                MID_PERSIST_STORE.get().expect("store").faults().inject(
                    Some(FaultOp::AppendJournal),
                    None,
                    1,
                    FaultAction::FailIo("simulated crash before TurnCommit".into()),
                );
            }
            // 5. Post-`persist()` mutation!
            Ok(ctx.update(|s| {
                *s += bonus;
                *s
            }))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reentrant_journal_dedup_survives_compaction_and_mid_turn_persist_replays_once() {
        INTERLEAVE_JOURNAL_RUNS.store(0, Ordering::SeqCst);
        MID_PERSIST_EFFECTS.store(0, Ordering::SeqCst);
        ARM_MID_PERSIST_CRASH.store(false, Ordering::SeqCst);

        let tmp = tempfile::tempdir().expect("tempdir");
        let store: Arc<dyn GrainStorageAdapter> =
            Arc::new(FsWalGrainStore::open(tmp.path()).expect("open wal"));

        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain::<InterleaveJournalGrain>(Arc::clone(&store))
            .expect("register InterleaveJournalGrain");
        let mid_persist_store =
            Arc::clone(MID_PERSIST_STORE.get_or_init(|| Arc::new(InMemoryGrainStore::new())));
        node.register_grain::<MidPersistJournalGrain>(mid_persist_store)
            .expect("register MidPersistJournalGrain");

        // --- Part A: Concurrent `Interleave` `Journal` compaction preserves BOTH `RequestId`s! ---
        let gi1 = node.grain::<InterleaveJournalGrain>("ij-1");
        let gi2 = gi1.clone();
        let req_slow = RequestId(0xAA01);
        let req_fast = RequestId(0xAA02);

        INTERLEAVE_SLOW_HOLD.arm();
        let slow_fut = tokio::spawn(async move {
            gi1.call_with_id(req_slow, InterleaveJournalCall::SlowAdd(10))
                .await
        });
        INTERLEAVE_SLOW_HOLD.wait_entered().await;
        let fast_rep = tokio::time::timeout(
            HOLD_WAIT,
            gi2.call_with_id(req_fast, InterleaveJournalCall::FastAdd(100)),
        )
        .await
        .expect("Interleave must run the fast turn while the slow turn is suspended")
        .expect("fast interleaved turn");
        assert_eq!(fast_rep, 110); // `10` (from SlowAdd start) + `100`
        INTERLEAVE_SLOW_HOLD.release();
        let slow_rep = slow_fut.await.unwrap().expect("slow interleaved turn");
        assert_eq!(slow_rep, 115); // `110 + 5`
        assert_eq!(INTERLEAVE_JOURNAL_RUNS.load(Ordering::SeqCst), 2);

        // Crash/evict without `on_passivate` (WAL was pruned through turn 2 by `ConcurrentLive` compaction!):
        node.grain_host()
            .evict_without_passivate_blocking(gi2.key(), Duration::from_secs(2))
            .expect("evict");

        // Duplicate retries of BOTH `req_fast` AND `req_slow` after wake MUST return cached replies
        // from `SnapshotRecord.dedup_entries` without re-executing `handle_call`!
        assert_eq!(
            gi2.call_with_id(req_fast, InterleaveJournalCall::FastAdd(999))
                .await
                .unwrap(),
            110
        );
        assert_eq!(
            gi2.call_with_id(req_slow, InterleaveJournalCall::SlowAdd(999))
                .await
                .unwrap(),
            115
        );
        assert_eq!(INTERLEAVE_JOURNAL_RUNS.load(Ordering::SeqCst), 2);
        assert_eq!(
            gi2.call(InterleaveJournalCall::Read, Duration::from_secs(5))
                .await
                .unwrap(),
            115
        );

        // --- Part B: Mid-turn `ctx.persist()` in `DurabilityMode::Journal` never double-applies! ---
        let gm = node.grain::<MidPersistJournalGrain>("mp-1");
        ARM_MID_PERSIST_CRASH.store(true, Ordering::SeqCst);
        assert!(
            gm.call(100, Duration::from_secs(5)).await.is_err(),
            "simulated mid-turn crash"
        );
        assert_eq!(MID_PERSIST_EFFECTS.load(Ordering::SeqCst), 1);

        // Evict crashed in-memory state and wake from WAL: Turn 1 had `TurnStart(100)`,
        // `EffectCompletion(persist)`, and `EffectCompletion(25)` with NO `TurnCommit`.
        // Replay MUST apply `+100` + `+25` = `125` ONCE (never `225`!) and run `0` extra effects!
        node.grain_host()
            .evict_without_passivate_blocking(gm.key(), Duration::from_secs(2))
            .expect("evict");
        assert_eq!(gm.call(0, Duration::from_secs(5)).await.unwrap(), 125);
        assert_eq!(MID_PERSIST_EFFECTS.load(Ordering::SeqCst), 1);

        // Now run a full committed turn (`+100 + 25 = +125` -> `250`) with `ctx.persist()`,
        // evict without `on_passivate`, and verify clean post-turn recovery at `250`!
        assert_eq!(gm.call(100, Duration::from_secs(5)).await.unwrap(), 250);
        assert_eq!(MID_PERSIST_EFFECTS.load(Ordering::SeqCst), 2);
        node.grain_host()
            .evict_without_passivate_blocking(gm.key(), Duration::from_secs(2))
            .expect("evict");
        assert_eq!(gm.call(0, Duration::from_secs(5)).await.unwrap(), 250);
        assert_eq!(MID_PERSIST_EFFECTS.load(Ordering::SeqCst), 2);

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_primary_turn_rolls_back_state_on_handler_error() {
        #[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
        enum RollbackReq {
            Read,
            AddOk(i64),
            AddThenFail(i64),
            PersistThenAddAndFail(i64, i64),
        }

        struct AsyncRollbackGrain;

        impl GrainSpec for AsyncRollbackGrain {
            const GRAIN_TYPE: &'static str = "async_primary_rollback";
            const OPTIONS: GrainOptions =
                GrainOptions::single().durability(DurabilityMode::Snapshot);

            type Key = String;
            type State = i64;
            type Call = RollbackReq;
            type Reply = i64;
            type Cast = NoMessage;

            fn initial_state(_key: &String) -> i64 {
                10
            }

            async fn handle_call(
                req: RollbackReq,
                ctx: &GrainCtx<Self>,
            ) -> Result<i64, GrainError> {
                match req {
                    RollbackReq::Read => Ok(ctx.state(|s| *s)),
                    RollbackReq::AddOk(delta) => Ok(ctx.update(|s| {
                        *s += delta;
                        *s
                    })),
                    RollbackReq::AddThenFail(delta) => {
                        ctx.update(|s| *s += delta);
                        Err(GrainError::HandoffFailed("handler rejected turn".into()))
                    }
                    RollbackReq::PersistThenAddAndFail(persisted_delta, rolled_back_delta) => {
                        ctx.update(|s| *s += persisted_delta);
                        ctx.persist().await?;
                        ctx.update(|s| *s += rolled_back_delta);
                        Err(GrainError::HandoffFailed("post-persist failure".into()))
                    }
                }
            }
        }

        let vm = Vm::start(VmConfig::new()).await.expect("start Vm");
        let node = vm.node();
        let store = Arc::new(InMemoryGrainStore::new());
        node.register_grain::<AsyncRollbackGrain>(store)
            .expect("register async rollback grain");

        let g = node.grain::<AsyncRollbackGrain>("k-async-rb");
        assert_eq!(
            g.call(RollbackReq::AddOk(5), Duration::from_secs(5))
                .await
                .unwrap(),
            15
        );
        assert!(
            g.call(RollbackReq::AddThenFail(99), Duration::from_secs(5))
                .await
                .is_err()
        );
        assert_eq!(
            g.call(RollbackReq::Read, Duration::from_secs(5))
                .await
                .unwrap(),
            15,
            "failed primary async turn must restore pre-turn state"
        );

        assert!(
            g.call(
                RollbackReq::PersistThenAddAndFail(7, 500),
                Duration::from_secs(5)
            )
            .await
            .is_err()
        );
        assert_eq!(
            g.call(RollbackReq::Read, Duration::from_secs(5))
                .await
                .unwrap(),
            22,
            "post-persist writes must roll back while preserving mid-turn persisted state"
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }
} // mod async_sdk_tests

#[cfg(all(feature = "tokio", feature = "cluster"))]
mod cluster_sdk_tests {
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use dreamvm::codec::{Bytes, Decode, Encode};
    use dreamvm::distribution::{VmCluster, VmClusterConfig};
    use dreamvm::embed::{ShutdownOutcome, VmConfig};
    use dreamvm::grain::storage::{
        BranchId, BranchMeta, BranchRecord, GrainStorageAdapter, JournalRecord, JournalTurnKind,
        encode_grain_bytes,
    };
    use dreamvm::grain::{
        DurabilityMode, GrainCtx, GrainError, GrainKey, GrainOptions, GrainSpec,
        InMemoryGrainStore, PartitionPolicy, ReentrancyPolicy, RequestId,
    };
    use dreamvm::prelude::NodeName;
    use dreamvm::process::NoMessage;

    static HOLD_HANDOFF_PASSIVATE: AtomicBool = AtomicBool::new(false);
    static HANDOFF_PASSIVATE_ENTERED: AtomicBool = AtomicBool::new(false);
    static CLUSTER_WRITE_EXECS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
    struct DistBlobState {
        counter: i64,
        blob: Bytes,
        log: Vec<String>,
    }

    #[derive(Clone, Debug, Encode, Decode)]
    enum DistGrainCall {
        WriteBlob { delta: i64, size: usize },
        AppendLog(String),
        BounceViaPeer { peer_key: String },
        BounceBack { origin_key: String },
        ReentrantAdd(i64),
        Inspect,
    }

    #[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
    struct DistInspectReply {
        counter: i64,
        blob_len: usize,
        epoch: u64,
        log: Vec<String>,
    }

    struct ClusteredGrain;

    impl GrainSpec for ClusteredGrain {
        const GRAIN_TYPE: &'static str = "sdk_clustered_grain";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .reentrancy(ReentrancyPolicy::CallChain);

        type Key = String;
        type State = DistBlobState;
        type Call = DistGrainCall;
        type Reply = DistInspectReply;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> Self::State {
            DistBlobState {
                counter: 0,
                blob: Bytes::from(Vec::new()),
                log: Vec::new(),
            }
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            if HOLD_HANDOFF_PASSIVATE.swap(false, Ordering::SeqCst) {
                HANDOFF_PASSIVATE_ENTERED.store(true, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(45)).await;
            }
            Ok(())
        }

        async fn handle_call(
            req: DistGrainCall,
            ctx: &GrainCtx<Self>,
        ) -> Result<DistInspectReply, GrainError> {
            let ep = ctx.epoch().as_u64();
            match req {
                DistGrainCall::WriteBlob { delta, size } => {
                    CLUSTER_WRITE_EXECS.fetch_add(1, Ordering::SeqCst);
                    Ok(ctx.update(|s| {
                        s.counter += delta;
                        s.blob = Bytes::from(vec![0x5A_u8; size]);
                        DistInspectReply {
                            counter: s.counter,
                            blob_len: s.blob.as_slice().len(),
                            epoch: ep,
                            log: s.log.clone(),
                        }
                    }))
                }
                DistGrainCall::AppendLog(entry) => Ok(ctx.update(|s| {
                    s.log.push(entry);
                    DistInspectReply {
                        counter: s.counter,
                        blob_len: s.blob.as_slice().len(),
                        epoch: ep,
                        log: s.log.clone(),
                    }
                })),
                DistGrainCall::BounceViaPeer { peer_key } => {
                    ctx.update(|s| s.counter += 10);
                    let my_id = ctx.id().clone();
                    let _ = ctx
                        .grain::<ClusteredGrain>(&peer_key)
                        .call(DistGrainCall::BounceBack { origin_key: my_id })
                        .await?;
                    Ok(ctx.update(|s| {
                        s.counter += 5;
                        DistInspectReply {
                            counter: s.counter,
                            blob_len: s.blob.as_slice().len(),
                            epoch: ep,
                            log: s.log.clone(),
                        }
                    }))
                }
                DistGrainCall::BounceBack { origin_key } => {
                    ctx.grain::<ClusteredGrain>(&origin_key)
                        .call(DistGrainCall::ReentrantAdd(7))
                        .await
                }
                DistGrainCall::ReentrantAdd(v) => Ok(ctx.update(|s| {
                    s.counter *= v;
                    DistInspectReply {
                        counter: s.counter,
                        blob_len: s.blob.as_slice().len(),
                        epoch: ep,
                        log: s.log.clone(),
                    }
                })),
                DistGrainCall::Inspect => Ok(ctx.state(|s| DistInspectReply {
                    counter: s.counter,
                    blob_len: s.blob.as_slice().len(),
                    epoch: ep,
                    log: s.log.clone(),
                })),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn multi_node_vm_cluster_arbiter_ring_cross_node_reentrancy_and_live_teleport() {
        HOLD_HANDOFF_PASSIVATE.store(false, Ordering::SeqCst);
        HANDOFF_PASSIVATE_ENTERED.store(false, Ordering::SeqCst);
        CLUSTER_WRITE_EXECS.store(0, Ordering::SeqCst);

        let n1 = NodeName::parse("grain_n1@127.0.0.1").unwrap();
        let n2 = NodeName::parse("grain_n2@127.0.0.1").unwrap();
        let n3 = NodeName::parse("grain_n3@127.0.0.1").unwrap();

        let cluster = VmCluster::start(
            VmClusterConfig::new("grain-sdk-cluster-cookie")
                .node(n1.clone(), VmConfig::new())
                .node(n2.clone(), VmConfig::new())
                .node(n3.clone(), VmConfig::new()),
        )
        .await
        .expect("start 3-node VmCluster");

        let shared_store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let voters = [n1.clone(), n2.clone(), n3.clone()];

        for member in cluster.members() {
            member
                .node()
                .register_grain::<ClusteredGrain>(Arc::clone(&shared_store))
                .expect("register ClusteredGrain");
            member
                .enable_cluster_grains(voters.iter().cloned())
                .await
                .expect("enable_cluster_grains");
        }
        for member in cluster.members() {
            let view = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
            assert!(view >= 1);
            assert_eq!(
                member
                    .node()
                    .grain_host()
                    .cluster_coordinator()
                    .unwrap()
                    .current_ring()
                    .members()
                    .len(),
                3
            );
        }

        let vm1 = cluster.member(&n1).unwrap();
        let vm2 = cluster.member(&n2).unwrap();
        let vm3 = cluster.member(&n3).unwrap();
        let ring = vm1
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();

        // Pick two keys owned by DIFFERENT arbiters on the 128-vnode ring (`n1` vs `n2`)!
        let mut key_on_n1 = None;
        let mut key_on_n2 = None;
        for idx in 0..500 {
            let candidate = format!("item-{idx}");
            let gk = vm1.node().grain::<ClusteredGrain>(&candidate).key().clone();
            let owner = ring.owner_for(&gk).unwrap();
            if owner.node == n1 && key_on_n1.is_none() {
                key_on_n1 = Some(candidate);
            } else if owner.node == n2 && key_on_n2.is_none() {
                key_on_n2 = Some(candidate);
            }
            if key_on_n1.is_some() && key_on_n2.is_some() {
                break;
            }
        }
        let k1 = key_on_n1.expect("found key owned by n1");
        let k2 = key_on_n2.expect("found key owned by n2");

        // 1. Calling `k2` with `RequestId(9001)` from `vm1` transparently routes to Arbiter `vm2`,
        //    activates on `vm2`, and populates `vm1`'s local `GrainDirectory` cache!
        let pre_move_req_id = RequestId(9001);
        let g_k2_from_n1 = vm1.node().grain::<ClusteredGrain>(&k2);
        let r1 = g_k2_from_n1
            .call_with_id(
                pre_move_req_id,
                DistGrainCall::WriteBlob {
                    delta: 40,
                    size: 90 * 1024, // 90 KiB (> 64 KiB -> 2 teleport chunks!)
                },
            )
            .await
            .expect("cross-node call n1 -> n2");
        assert_eq!(r1.counter, 40);
        assert_eq!(r1.blob_len, 90 * 1024);
        assert_eq!(CLUSTER_WRITE_EXECS.load(Ordering::SeqCst), 1);
        assert_eq!(vm2.node().grain_info().active_grains, 1);
        assert_eq!(vm2.node().grain_info().total_activations, 1);
        assert!(
            vm1.node()
                .grain_host()
                .directory()
                .lookup(g_k2_from_n1.key())
                .is_some(),
            "caller n1 must cache remote residence on n2"
        );

        // 2. Cross-node `CallChain` reentrancy (`k1` on `n1` -> `k2` on `n2` -> `k1` on `n1`)!
        let g_k1_on_n1 = vm1.node().grain::<ClusteredGrain>(&k1);
        let bounce = g_k1_on_n1
            .call(
                DistGrainCall::BounceViaPeer {
                    peer_key: k2.clone(),
                },
                Duration::from_secs(5),
            )
            .await
            .expect("cross-node A -> B -> A CallChain must succeed without deadlock");
        assert_eq!(bounce.counter, 75); // (10 * 7) + 5

        // 3. Live teleportation (`<= 64 KiB` chunked `HandoffFrame` stream) of `90 KiB` `k2`
        //    from `vm2` to `vm3` WHILE concurrent callers submit `m1, m2, m3` during `FreezeForHandoff`!
        HOLD_HANDOFF_PASSIVATE.store(true, Ordering::SeqCst);
        let g_k2_on_n2 = vm2.node().grain::<ClusteredGrain>(&k2);
        let g_mig = g_k2_on_n2.clone();
        let n3_target = n3.clone();
        let migrate_task = tokio::spawn(async move { g_mig.migrate_to(&n3_target).await });

        // Wait until `FreezeForHandoff` enters `on_passivate` on `vm2`:
        for _ in 0..50 {
            if HANDOFF_PASSIVATE_ENTERED.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(
            HANDOFF_PASSIVATE_ENTERED.load(Ordering::SeqCst),
            "FreezeForHandoff must enter on_passivate"
        );

        // Enqueue `m1, m2, m3` sequentially into `vm2` while `k2` is mid-freeze/transfer!
        let c1_ref = g_k2_on_n2.clone();
        let c2_ref = g_k2_on_n2.clone();
        let c3_ref = g_k2_on_n2.clone();
        let f1 = tokio::spawn(async move {
            c1_ref
                .call(
                    DistGrainCall::AppendLog("m1".into()),
                    Duration::from_secs(5),
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(3)).await;
        let f2 = tokio::spawn(async move {
            c2_ref
                .call(
                    DistGrainCall::AppendLog("m2".into()),
                    Duration::from_secs(5),
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(3)).await;
        let f3 = tokio::spawn(async move {
            c3_ref
                .call(
                    DistGrainCall::AppendLog("m3".into()),
                    Duration::from_secs(5),
                )
                .await
        });

        let moved = migrate_task
            .await
            .unwrap()
            .expect("live teleport 90 KiB state from n2 -> n3");
        assert_eq!(moved.node, n3);
        assert!(moved.epoch.as_u64() > r1.epoch);

        let r_m1 = f1.await.unwrap().expect("forwarded m1");
        let r_m2 = f2.await.unwrap().expect("forwarded m2");
        let r_m3 = f3.await.unwrap().expect("forwarded m3");
        assert_eq!(r_m1.log, vec!["m1"]);
        assert_eq!(r_m2.log, vec!["m1", "m2"]);
        assert_eq!(r_m3.log, vec!["m1", "m2", "m3"]);

        // Source node `vm2` MUST have ZERO active grains and ZERO duplicate activations (`total_activations == 1`)!
        assert_eq!(vm2.node().grain_info().active_grains, 0);
        assert_eq!(
            vm2.node().grain_info().total_activations,
            1,
            "concurrent calls during FreezeForHandoff must never spawn a duplicate activation on source node"
        );
        assert_eq!(vm3.node().grain_info().active_grains, 1);

        // 4. `vm1` still had `n2` cached in its `GrainDirectory`: calling `g_k2_from_n1` hits `n2`'s
        //    `GrainMoved` hint, redirects `vm1`'s cache to `n3`, and appends `"m4"` AFTER `["m1","m2","m3"]`!
        let after_move = g_k2_from_n1
            .call(
                DistGrainCall::AppendLog("m4".into()),
                Duration::from_secs(5),
            )
            .await
            .expect("call after live teleportation");
        assert_eq!(after_move.counter, 40);
        assert_eq!(after_move.blob_len, 90 * 1024);
        assert_eq!(after_move.epoch, moved.epoch.as_u64());
        assert_eq!(after_move.log, vec!["m1", "m2", "m3", "m4"]);

        // 5. Retrying pre-migration `RequestId(9001)` on migrated `vm3` MUST hit preserved `dedup_entries`
        //    without re-executing `WriteBlob`!
        let dedup_after_move = g_k2_from_n1
            .call_with_id(
                pre_move_req_id,
                DistGrainCall::WriteBlob {
                    delta: 999,
                    size: 4,
                },
            )
            .await
            .expect("dedup hit on target node after live migration");
        assert_eq!(dedup_after_move.counter, 40);
        assert_eq!(dedup_after_move.blob_len, 90 * 1024);
        assert_eq!(CLUSTER_WRITE_EXECS.load(Ordering::SeqCst), 1);

        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.expect("stop member"), ShutdownOutcome::Drained);
        }
    }

    static REFUSE_RESTORE: AtomicBool = AtomicBool::new(false);
    static HOLD_FREEZE: AtomicBool = AtomicBool::new(false);
    static FREEZE_ENTERED: AtomicBool = AtomicBool::new(false);

    /// A volatile counter whose `on_activate` can refuse restored state.
    struct RestoreRefusingGrain;

    impl GrainSpec for RestoreRefusingGrain {
        const GRAIN_TYPE: &'static str = "sdk_restore_refusing";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::None);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = i64;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            // Hold the handoff freeze open so the test can send mail into it.
            FREEZE_ENTERED.store(true, Ordering::SeqCst);
            for _ in 0..500 {
                if !HOLD_FREEZE.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            Ok(())
        }

        async fn handle_cast(delta: i64, ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            ctx.update(|s| *s += delta);
            Ok(())
        }

        async fn on_activate(_ctx: &GrainCtx<Self>, restored: bool) -> Result<(), GrainError> {
            // Every restore is refused, so the source must resume its own frozen activation.
            if restored && REFUSE_RESTORE.load(Ordering::SeqCst) {
                return Err(GrainError::CorruptSnapshot("restore refused".into()));
            }
            Ok(())
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|s| {
                *s += delta;
                *s
            }))
        }
    }

    /// Enabling cluster routing fails cleanly when its endpoint cannot start: grains stay
    /// unclustered with the quorum and ring view they had, and a later attempt succeeds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_cluster_enable_leaves_grains_unclustered() {
        use dreamvm::prelude::atom;
        use dreamvm::process::ProcessSpec;

        let local = NodeName::parse("enable_fail_n1@127.0.0.1").unwrap();
        let absent = NodeName::parse("enable_fail_n2@127.0.0.1").unwrap();
        let cluster = VmCluster::start(
            VmClusterConfig::new("grain-enable-fail-cookie").node(local.clone(), VmConfig::new()),
        )
        .await
        .expect("start VmCluster");
        let member = cluster.member(&local).unwrap();
        // Another process holds the name the grain endpoint registers until it is released.
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        member
            .node()
            .spawn_process(
                ProcessSpec::async_task(move |mut ctx| async move {
                    ctx.ready();
                    let _ = released.await;
                    Ok(())
                })
                .registered(atom("__dreamvm_grain_dist")),
            )
            .await
            .expect("squat the endpoint name");
        let host = member.node().grain_host();
        let ring_view = host.refresh_connected_ring_members().await;

        assert!(
            member
                .enable_cluster_grains([local.clone(), absent])
                .await
                .is_err()
        );
        assert!(host.cluster_coordinator().is_none());
        assert_eq!(host.refresh_connected_ring_members().await, ring_view);
        assert!(host.quorum().has_quorum());

        release.send(()).expect("release the name");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let coord = loop {
            match member.enable_cluster_grains([local.clone()]).await {
                Ok(coord) => break coord,
                Err(err) => assert!(
                    std::time::Instant::now() < deadline,
                    "enable never succeeded: {err:?}"
                ),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(Arc::ptr_eq(
            &coord,
            &host.cluster_coordinator().expect("coordinator")
        ));
    }

    /// The target confirms a move only once the grain has activated there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn migration_fails_when_the_target_cannot_activate_the_grain() {
        let source = NodeName::parse("refuse_n1@127.0.0.1").unwrap();
        let target = NodeName::parse("refuse_n2@127.0.0.1").unwrap();
        let cluster = VmCluster::start(
            VmClusterConfig::new("grain-refuse-cluster-cookie")
                .node(source.clone(), VmConfig::new())
                .node(target.clone(), VmConfig::new()),
        )
        .await
        .expect("start 2-node VmCluster");
        let store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let voters = [source.clone(), target.clone()];
        for member in cluster.members() {
            member
                .node()
                .register_grain::<RestoreRefusingGrain>(Arc::clone(&store))
                .expect("register");
            member
                .enable_cluster_grains(voters.iter().cloned())
                .await
                .expect("enable_cluster_grains");
        }
        for member in cluster.members() {
            let _ = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }
        let on_source = cluster.member(&source).unwrap();
        let ring = on_source
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let id = (0..500)
            .map(|i| format!("refusing-{i}"))
            .find(|id| {
                let key = on_source
                    .node()
                    .grain::<RestoreRefusingGrain>(id)
                    .key()
                    .clone();
                ring.owner_for(&key).unwrap().node == source
            })
            .expect("an id owned by the source node");
        let grain = on_source.node().grain::<RestoreRefusingGrain>(&id);
        assert_eq!(grain.call(5, Duration::from_secs(5)).await, Ok(5));

        REFUSE_RESTORE.store(true, Ordering::SeqCst);
        HOLD_FREEZE.store(true, Ordering::SeqCst);
        let migrating = grain.clone();
        let target_node = target.clone();
        let moving = tokio::spawn(async move { migrating.migrate_to(&target_node).await });
        for _ in 0..500 {
            if FREEZE_ENTERED.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(
            FREEZE_ENTERED.load(Ordering::SeqCst),
            "the freeze never started"
        );
        // Accepted during the freeze, this cast travels to the target ahead of the final frame.
        grain.cast(3).expect("cast during the freeze");
        HOLD_FREEZE.store(false, Ordering::SeqCst);
        let moved = moving.await.expect("join");
        assert!(moved.is_err(), "{moved:?}");
        // The refused grain has no other copy, so it resumes on the source with its state and
        // the cast it accepted during the freeze.
        assert_eq!(grain.call(0, Duration::from_secs(5)).await, Ok(8));

        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.expect("stop member"), ShutdownOutcome::Drained);
        }
    }

    static LEASE_ZOMBIE_PASSIVATES: AtomicUsize = AtomicUsize::new(0);

    struct ShortLeaseConsistencyGrain;

    impl GrainSpec for ShortLeaseConsistencyGrain {
        const GRAIN_TYPE: &'static str = "sdk_short_lease_consistency";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Journal)
            .partition(PartitionPolicy::Consistency {
                lease_ttl: Duration::from_millis(120),
            });

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            LEASE_ZOMBIE_PASSIVATES.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
            Ok(ctx.update(|s| {
                *s += delta;
                *s
            }))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn multi_node_consistency_quorum_lease_renews_while_healthy_and_fences_on_partition() {
        LEASE_ZOMBIE_PASSIVATES.store(0, Ordering::SeqCst);
        let n1 = NodeName::parse("lease_n1@127.0.0.1").unwrap();
        let n2 = NodeName::parse("lease_n2@127.0.0.1").unwrap();
        let n3 = NodeName::parse("lease_n3@127.0.0.1").unwrap();

        let cluster = VmCluster::start(
            VmClusterConfig::new("grain-lease-cluster-cookie")
                .node(n1.clone(), VmConfig::new())
                .node(n2.clone(), VmConfig::new())
                .node(n3.clone(), VmConfig::new()),
        )
        .await
        .expect("start 3-node VmCluster");

        let shared_store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let voters = [n1.clone(), n2.clone(), n3.clone()];

        for member in cluster.members() {
            member
                .node()
                .register_grain::<ShortLeaseConsistencyGrain>(Arc::clone(&shared_store))
                .expect("register ShortLeaseConsistencyGrain");
            member
                .enable_cluster_grains(voters.iter().cloned())
                .await
                .expect("enable_cluster_grains");
        }
        for member in cluster.members() {
            let _ = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }

        let vm1 = cluster.member(&n1).unwrap();

        // Find a key owned by `n1` so `vm1` hosts it locally.
        let ring = vm1
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let key_on_n1 = (0..500)
            .map(|i| format!("lease-item-{i}"))
            .find(|cand| {
                let gk = vm1
                    .node()
                    .grain::<ShortLeaseConsistencyGrain>(cand)
                    .key()
                    .clone();
                ring.owner_for(&gk).unwrap().node == n1
            })
            .expect("key owned by n1");

        let g1 = vm1.node().grain::<ShortLeaseConsistencyGrain>(&key_on_n1);
        assert_eq!(
            g1.call(10, Duration::from_secs(5))
                .await
                .expect("initial call"),
            10
        );

        // 1. Sleep `320ms` (`> 2.5 * lease_ttl` where `lease_ttl == 120ms`) while connected:
        //    periodic `LeaseHeartbeatReq` / `LeaseHeartbeatAck` renewal MUST keep `Consistency` alive!
        tokio::time::sleep(Duration::from_millis(320)).await;
        assert_eq!(
            g1.call(5, Duration::from_secs(5))
                .await
                .expect("Consistency call after > 2 * lease_ttl"),
            15
        );

        // 2. Partition `vm1` from majority peers (`n2` & `n3`) via bidirectional message blackhole
        //    and wait `> lease_ttl` (`200ms`): `Consistency` calls on `vm1` MUST fail with
        //    `LeaseExpired` or `MinorityPartition`!
        cluster
            .partition(std::slice::from_ref(&n1), &[n2.clone(), n3.clone()])
            .expect("partition members");

        tokio::time::sleep(Duration::from_millis(200)).await;
        let fenced_err = g1
            .call(1, Duration::from_secs(5))
            .await
            .expect_err("isolated minority node must reject Consistency call past lease_ttl");
        assert!(
            matches!(
                fenced_err,
                GrainError::LeaseExpired | GrainError::MinorityPartition
            ),
            "expected LeaseExpired or MinorityPartition, got {fenced_err:?}"
        );
        assert_eq!(
            LEASE_ZOMBIE_PASSIVATES.load(Ordering::SeqCst),
            0,
            "zombie-killed Consistency grain must never invoke on_passivate"
        );

        // 3. Heal the partition -> background heartbeat renews quorum lease!
        cluster.heal();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            g1.call(7, Duration::from_secs(5))
                .await
                .expect("Consistency call after partition heal"),
            22
        );

        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.expect("stop member"), ShutdownOutcome::Drained);
        }
    }

    /// An `Availability` counter that saves state only on passivation.
    struct SnapshotHitCounter;

    impl GrainSpec for SnapshotHitCounter {
        const GRAIN_TYPE: &'static str = "sdk_snapshot_hit_counter";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = i64;

        const MERGE: Option<dreamvm::grain::MergeFn<i64>> = Some(|main, branch, _meta| {
            *main += branch;
            Ok(())
        });

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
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

    static HOLD_MERGE_HANDOFF: AtomicBool = AtomicBool::new(false);
    static MERGE_HANDOFF_ENTERED: AtomicBool = AtomicBool::new(false);

    /// An `Availability` counter whose passivation for a move can be held open.
    struct MovingHitCounter;

    impl GrainSpec for MovingHitCounter {
        const GRAIN_TYPE: &'static str = "sdk_moving_hit_counter";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .partition(PartitionPolicy::Availability);

        type Key = String;
        type State = i64;
        type Call = i64;
        type Reply = i64;
        type Cast = NoMessage;

        const MERGE: Option<dreamvm::grain::MergeFn<i64>> = Some(|main, branch, _meta| {
            *main += branch;
            Ok(())
        });

        fn initial_state(_key: &String) -> i64 {
            0
        }

        async fn on_passivate(_ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            if HOLD_MERGE_HANDOFF.swap(false, Ordering::SeqCst) {
                MERGE_HANDOFF_ENTERED.store(true, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(300)).await;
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

    /// A merge that reaches a grain while it moves to another node is routed to the grain's
    /// new home once the move completes, instead of failing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_merge_during_a_move_follows_the_grain() {
        let source = NodeName::parse("move_merge_n1@127.0.0.1").unwrap();
        let target = NodeName::parse("move_merge_n2@127.0.0.1").unwrap();
        let third = NodeName::parse("move_merge_n3@127.0.0.1").unwrap();
        let cluster = VmCluster::start(
            VmClusterConfig::new("grain-move-merge-cookie")
                .node(source.clone(), VmConfig::new())
                .node(target.clone(), VmConfig::new())
                .node(third.clone(), VmConfig::new()),
        )
        .await
        .expect("start 3-node VmCluster");
        let store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let voters = [source.clone(), target.clone(), third.clone()];
        for member in cluster.members() {
            member
                .node()
                .register_grain::<MovingHitCounter>(Arc::clone(&store))
                .expect("register counter");
            member
                .enable_cluster_grains(voters.iter().cloned())
                .await
                .expect("enable_cluster_grains");
        }
        for member in cluster.members() {
            let _ = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }
        let on_source = cluster.member(&source).unwrap();
        let ring = on_source
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let id = (0..500)
            .map(|i| format!("moving-{i}"))
            .find(|id| {
                let key = on_source.node().grain::<MovingHitCounter>(id).key().clone();
                ring.owner_for(&key).unwrap().node == source
            })
            .expect("an id owned by the source node");
        let grain = on_source.node().grain::<MovingHitCounter>(&id);
        assert_eq!(grain.call(100, Duration::from_secs(5)).await, Ok(100));

        // A branch a cut-off node left behind, holding one turn that added 40.
        let branch_id = BranchId(11);
        store
            .put_branch(
                grain.key(),
                &BranchRecord {
                    branch_id,
                    origin_epoch: 0,
                    schema: 1,
                    snapshot: None,
                    journal_entries: vec![JournalRecord::TurnStart {
                        turn_seq: 1,
                        schema: 1,
                        request_id: None,
                        kind: JournalTurnKind::Call,
                        payload: encode_grain_bytes(&40_i64).unwrap(),
                    }],
                    meta: BranchMeta {
                        branch_id,
                        created_epoch_ms: 1,
                        node_name: "cut@127.0.0.1".into(),
                        creation: 1,
                    },
                },
            )
            .expect("branch");

        HOLD_MERGE_HANDOFF.store(true, Ordering::SeqCst);
        let moving = grain.clone();
        let to = target.clone();
        let move_task = tokio::spawn(async move { moving.migrate_to(&to).await });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !MERGE_HANDOFF_ENTERED.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "the move never froze the grain"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let host = on_source.node().grain_host();
        let key = grain.key().clone();
        let merged = host.reconcile_branches(&key).await;
        let moved = move_task.await.unwrap().expect("move");
        assert_eq!(moved.node, target);
        // The request waited for the move; the grain's new activation merged the branch as
        // it started, so the request itself merged none.
        assert_eq!(merged, Ok(0));
        assert!(store.list_branches(&key).expect("branches").is_empty());
        assert_eq!(grain.call(0, Duration::from_secs(5)).await, Ok(140));

        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.expect("stop member"), ShutdownOutcome::Drained);
        }
    }

    /// Waits until `vm` does (or does not) hold the 120 ms majority lease.
    async fn wait_for_lease(vm: &dreamvm::distribution::NamedVm, held: bool) {
        let lease = Duration::from_millis(120);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            if vm
                .node()
                .grain_host()
                .quorum()
                .is_lease_valid(lease, now_ms)
                == held
            {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{}: lease never became held={held}",
                vm.name()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until no branch of `key` is stored.
    async fn wait_until_merged(store: &Arc<dyn GrainStorageAdapter>, key: &GrainKey) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !store.list_branches(key).expect("branches").is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the branches of {key:?} were never merged"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_heal_merges_branches_into_running_main_copies_and_retires_the_minority_branch() {
        let cut = NodeName::parse("heal_n1@127.0.0.1").unwrap();
        let owner = NodeName::parse("heal_n2@127.0.0.1").unwrap();
        let third = NodeName::parse("heal_n3@127.0.0.1").unwrap();
        let cluster = VmCluster::start(
            VmClusterConfig::new("grain-heal-cluster-cookie")
                .node(cut.clone(), VmConfig::new())
                .node(owner.clone(), VmConfig::new())
                .node(third.clone(), VmConfig::new()),
        )
        .await
        .expect("start 3-node VmCluster");
        let store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let voters = [cut.clone(), owner.clone(), third.clone()];
        for member in cluster.members() {
            // The short consistency lease bounds how fast the cut-off node notices the split.
            member
                .node()
                .register_grain::<ShortLeaseConsistencyGrain>(Arc::clone(&store))
                .expect("register lease grain");
            // The third node does not host the counter; it still reaches it, as a caller.
            if member.name() != third {
                member
                    .node()
                    .register_grain::<SnapshotHitCounter>(Arc::clone(&store))
                    .expect("register counter");
            }
            member
                .enable_cluster_grains(voters.iter().cloned())
                .await
                .expect("enable_cluster_grains");
        }
        for member in cluster.members() {
            let _ = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }
        let on_cut = cluster.member(&cut).unwrap();
        let on_owner = cluster.member(&owner).unwrap();
        let ring = on_cut
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let mut owned = (0..500).map(|i| format!("endpoint-{i}")).filter(|id| {
            let key = on_cut.node().grain::<SnapshotHitCounter>(id).key().clone();
            ring.owner_for(&key).unwrap().node == owner
        });
        let id = owned.next().expect("an id owned by the owner node");
        let quiet_id = owned.next().expect("a second id owned by the owner node");
        let cold_id = owned.next().expect("a third id owned by the owner node");
        let from_cut = on_cut.node().grain::<SnapshotHitCounter>(&id);
        let from_owner = on_owner.node().grain::<SnapshotHitCounter>(&id);
        let quiet_from_cut = on_cut.node().grain::<SnapshotHitCounter>(&quiet_id);
        let quiet_from_owner = on_owner.node().grain::<SnapshotHitCounter>(&quiet_id);

        // The owner's copy stays active and never snapshots these hits.
        assert_eq!(from_cut.call(100, Duration::from_secs(5)).await, Ok(100));
        assert_eq!(
            quiet_from_owner.call(100, Duration::from_secs(5)).await,
            Ok(100)
        );

        cluster
            .partition(std::slice::from_ref(&cut), &[owner.clone(), third.clone()])
            .expect("partition");
        wait_for_lease(on_cut, false).await;
        assert_eq!(
            from_cut.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "branch on the cut-off node"
        );
        assert_eq!(
            from_owner.call(1, Duration::from_secs(5)).await,
            Ok(101),
            "main copy on the owner"
        );
        assert_eq!(
            quiet_from_cut.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "second branch"
        );
        // No main copy of this key runs anywhere during the split.
        let cold_from_cut = on_cut.node().grain::<SnapshotHitCounter>(&cold_id);
        assert_eq!(
            cold_from_cut.call(40, Duration::from_secs(5)).await,
            Ok(40),
            "third branch"
        );

        let activations = || {
            cluster
                .members()
                .iter()
                .map(|member| member.node().grain_info().total_activations)
                .collect::<Vec<_>>()
        };
        let before = activations();
        cluster.heal();
        wait_for_lease(on_cut, true).await;
        let key = from_owner.key().clone();
        let quiet_key = quiet_from_owner.key().clone();
        // Back in the majority, the formerly cut-off node merges its branches into the main
        // copies running on the owner, which keep their unsaved hits. No node activates a
        // copy to do it.
        wait_until_merged(&store, &key).await;
        wait_until_merged(&store, &quiet_key).await;
        assert_eq!(from_owner.call(0, Duration::from_secs(5)).await, Ok(141));
        assert_eq!(
            quiet_from_owner.call(0, Duration::from_secs(5)).await,
            Ok(140)
        );
        assert_eq!(activations(), before);
        // A branch is not a main copy, so it cannot move to another node.
        let moved = from_cut.migrate_to(&third).await;
        assert!(
            matches!(moved, Err(GrainError::HandoffFailed(_))),
            "{moved:?}"
        );
        // Nothing is left to reconcile, from any node.
        let on_third = cluster.member(&third).unwrap();
        assert_eq!(
            on_third.node().grain_host().reconcile_branches(&key).await,
            Ok(0)
        );
        assert_eq!(
            on_cut.node().grain_host().reconcile_branches(&key).await,
            Ok(0)
        );
        assert_eq!(activations(), before);
        // The formerly cut-off node's first message reaches the merged main copy.
        from_cut.cast(5).expect("cast");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while from_owner.call(0, Duration::from_secs(5)).await != Ok(146) {
            assert!(
                std::time::Instant::now() < deadline,
                "the cast never reached the main copy"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(from_cut.call(0, Duration::from_secs(5)).await, Ok(146));

        // No main copy of the cold key runs, so the heal leaves its branch for the main
        // copy's activation, which merges it by itself.
        assert_eq!(
            store
                .list_branches(cold_from_cut.key())
                .expect("branches")
                .len(),
            1
        );
        assert_eq!(cold_from_cut.call(2, Duration::from_secs(5)).await, Ok(42));
        assert!(
            store
                .list_branches(cold_from_cut.key())
                .expect("branches")
                .is_empty()
        );

        // The network splits again: the cut-off node starts a fresh branch of the quiet key,
        // which the next heal merges as well.
        cluster
            .partition(std::slice::from_ref(&cut), &[owner.clone(), third.clone()])
            .expect("second partition");
        wait_for_lease(on_cut, false).await;
        assert_eq!(
            quiet_from_cut.call(7, Duration::from_secs(5)).await,
            Ok(7),
            "fresh second branch"
        );
        cluster.heal();
        wait_for_lease(on_cut, true).await;
        wait_until_merged(&store, &quiet_key).await;
        assert_eq!(
            quiet_from_owner.call(0, Duration::from_secs(5)).await,
            Ok(147)
        );

        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.expect("stop member"), ShutdownOutcome::Drained);
        }
    }

    /// A counter that keeps its state in snapshots, or none, as `DURABLE` says.
    struct Tally<const DURABLE: bool>;

    impl<const DURABLE: bool> GrainSpec for Tally<DURABLE> {
        const GRAIN_TYPE: &'static str = if DURABLE {
            "sdk_durable_tally"
        } else {
            "sdk_volatile_tally"
        };
        const OPTIONS: GrainOptions = GrainOptions::single().durability(if DURABLE {
            DurabilityMode::Snapshot
        } else {
            DurabilityMode::None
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
            Ok(ctx.update(|n| {
                *n += delta;
                *n
            }))
        }
    }

    /// A cluster of `names`, each registering `Tally<true>` with the store `store_for` gives
    /// it, with routing on for `voters` and one lease round run on every node.
    async fn tally_cluster(
        cookie: &str,
        names: &[&NodeName],
        voters: &[&NodeName],
        store_for: impl Fn(&NodeName) -> Arc<dyn GrainStorageAdapter>,
        before_routing: impl AsyncFnOnce(&VmCluster),
    ) -> VmCluster {
        let mut config = VmClusterConfig::new(cookie);
        for name in names {
            config = config.node((*name).clone(), VmConfig::new());
        }
        let cluster = VmCluster::start(config).await.expect("start VmCluster");
        for member in cluster.members() {
            member
                .node()
                .register_grain::<Tally<true>>(store_for(&member.name()))
                .expect("register");
        }
        before_routing(&cluster).await;
        for member in cluster.members() {
            member
                .enable_cluster_grains(voters.iter().map(|v| (*v).clone()))
                .await
                .expect("enable_cluster_grains");
        }
        refresh_all(&cluster).await;
        cluster
    }

    async fn refresh_all(cluster: &VmCluster) {
        for member in cluster.members() {
            let _ = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }
    }

    async fn stop_all(cluster: VmCluster) {
        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.expect("stop member"), ShutdownOutcome::Drained);
        }
    }

    fn assert_store_mismatch<T: core::fmt::Debug>(outcome: Result<T, GrainError>, peer: &NodeName) {
        match outcome {
            Err(GrainError::StoreMismatch { grain_type, node }) => {
                assert_eq!(grain_type.as_str(), "sdk_durable_tally");
                assert_eq!(&node, peer);
            }
            other => panic!("expected StoreMismatch naming {peer:?}, got {other:?}"),
        }
    }

    /// A grain that runs on a node with its own store cannot move to a node that learned so:
    /// the source refuses before it freezes the grain, which keeps running there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_move_between_separate_stores_is_refused_by_the_source() {
        let a = NodeName::parse("move_src_a@127.0.0.1").unwrap();
        let b = NodeName::parse("move_src_b@127.0.0.1").unwrap();
        let cluster = tally_cluster(
            "grain-move-src-cookie",
            &[&a, &b],
            &[&a, &b],
            |_| Arc::new(InMemoryGrainStore::new()),
            async |cluster: &VmCluster| {
                // Running on `a` before routing starts, so no activation check ran.
                let node = cluster.member(&a).unwrap().node();
                assert_eq!(
                    node.grain::<Tally<true>>("moving")
                        .call(1, Duration::from_secs(5))
                        .await,
                    Ok(1)
                );
            },
        )
        .await;
        let grain = cluster
            .member(&a)
            .unwrap()
            .node()
            .grain::<Tally<true>>("moving");
        assert_store_mismatch(grain.migrate_to(&b).await, &b);
        stop_all(cluster).await;
    }

    /// A conflict outlasts the peer that caused it: with `a` storing the type apart and then
    /// gone, `b` and `c` keep their quorum and still refuse to activate its grains, which
    /// `a` may have written to its own store.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_store_conflict_outlasts_the_peers_departure() {
        let a = NodeName::parse("depart_a@127.0.0.1").unwrap();
        let b = NodeName::parse("depart_b@127.0.0.1").unwrap();
        let c = NodeName::parse("depart_c@127.0.0.1").unwrap();
        let shared: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
        let cluster = tally_cluster(
            "grain-depart-cookie",
            &[&a, &b, &c],
            &[&a, &b, &c],
            |name| {
                if name == &a {
                    Arc::new(InMemoryGrainStore::new())
                } else {
                    Arc::clone(&shared)
                }
            },
            async |_: &VmCluster| {},
        )
        .await;
        cluster
            .partition(std::slice::from_ref(&a), &[b.clone(), c.clone()])
            .expect("partition");
        for peer in [&b, &c] {
            let node = cluster.member(peer).unwrap();
            let _ = node.core_node().disconnect_node(&a).await;
        }
        refresh_all(&cluster).await;
        for peer in [&b, &c] {
            let node = cluster.member(peer).unwrap().node();
            for id in ["k1", "k2", "k3", "k4"] {
                assert_store_mismatch(
                    node.grain::<Tally<true>>(id)
                        .call(1, Duration::from_secs(5))
                        .await,
                    &a,
                );
            }
        }
        cluster.heal();
        stop_all(cluster).await;
    }

    /// Nodes that host a durable grain type with different stores refuse to activate its
    /// grains once their heartbeats meet, naming the other node, while a type that keeps no
    /// state still runs with separate stores.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn separate_stores_for_a_durable_type_refuse_activation() {
        let a = NodeName::parse("stores_a@127.0.0.1").unwrap();
        let b = NodeName::parse("stores_b@127.0.0.1").unwrap();
        let cluster = VmCluster::start(
            VmClusterConfig::new("grain-stores-cluster-cookie")
                .node(a.clone(), VmConfig::new())
                .node(b.clone(), VmConfig::new()),
        )
        .await
        .expect("start 2-node VmCluster");
        let voters = [a.clone(), b.clone()];
        for member in cluster.members() {
            let node = member.node();
            node.register_grain::<Tally<true>>(Arc::new(InMemoryGrainStore::new()))
                .expect("register durable");
            node.register_grain::<Tally<false>>(Arc::new(InMemoryGrainStore::new()))
                .expect("register volatile");
            member
                .enable_cluster_grains(voters.iter().cloned())
                .await
                .expect("enable_cluster_grains");
        }
        // One lease round on each node: every heartbeat names the sender's stores.
        for member in cluster.members() {
            let _ = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }

        for (member, other) in [(&a, &b), (&b, &a)] {
            let node = cluster.member(member).unwrap().node();
            for id in ["k1", "k2", "k3", "k4"] {
                match node
                    .grain::<Tally<true>>(id)
                    .call(1, Duration::from_secs(5))
                    .await
                {
                    Err(GrainError::StoreMismatch { grain_type, node }) => {
                        assert_eq!(grain_type.as_str(), "sdk_durable_tally");
                        assert!(node == *member || node == *other, "{node:?}");
                    }
                    other => panic!("expected StoreMismatch, got {other:?}"),
                }
                assert_eq!(
                    node.grain::<Tally<false>>(id)
                        .call(1, Duration::from_secs(5))
                        .await
                        .map(|_| ()),
                    Ok(())
                );
            }
        }
        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.unwrap(), ShutdownOutcome::Drained);
        }
    }

    /// A grain without durability that moves holds the fence of the target's store, above any
    /// activation that store has seen, whether or not the nodes share the store.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_moved_volatile_grain_holds_its_new_stores_fence() {
        for shared in [true, false] {
            let a = NodeName::parse("fence_src@127.0.0.1").unwrap();
            let b = NodeName::parse("fence_dst@127.0.0.1").unwrap();
            let cluster = VmCluster::start(
                VmClusterConfig::new("fence-move-cookie")
                    .node(a.clone(), VmConfig::new())
                    .node(b.clone(), VmConfig::new()),
            )
            .await
            .expect("start cluster");
            let target = Arc::new(InMemoryGrainStore::new());
            for member in cluster.members() {
                let own = if shared || member.name() == b {
                    Arc::clone(&target)
                } else {
                    Arc::new(InMemoryGrainStore::new())
                };
                member
                    .node()
                    .register_grain::<Tally<false>>(own)
                    .expect("register");
                member
                    .enable_cluster_grains([a.clone(), b.clone()])
                    .await
                    .expect("enable_cluster_grains");
            }
            refresh_all(&cluster).await;
            let on_a = cluster.member(&a).unwrap().node();
            let ring = on_a
                .grain_host()
                .cluster_coordinator()
                .unwrap()
                .current_ring();
            let grain = (0..200)
                .map(|i| on_a.grain::<Tally<false>>(&format!("k{i}")))
                .find(|grain| ring.owner_for(grain.key()).unwrap().node == a)
                .expect("key owned by node A");
            if !shared {
                let seen = target.fence_bump_and_load(grain.key(), 1 << 50);
                assert_eq!(seen.expect("fence").epoch, 1 << 50);
            }
            grain
                .call(1, Duration::from_secs(5))
                .await
                .expect("activate on A");
            let before = target.current_epoch(grain.key());

            let moved = grain.migrate_to(&b).await.expect("move to B");
            assert_eq!(moved.node, b);
            assert!(moved.epoch.as_u64() > before, "shared: {shared}");
            assert_eq!(target.current_epoch(grain.key()), moved.epoch.as_u64());
            grain
                .call(1, Duration::from_secs(5))
                .await
                .expect("runs on B");
            stop_all(cluster).await;
        }
    }

    /// Live handoff preflights the target BEFORE freezing the source or bumping the storage
    /// epoch: when the target does not host the grain type, the move fails cleanly and the
    /// durable source activation stays alive at its original epoch with zero `StaleEpoch` kills.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn preflight_handoff_failure_leaves_durable_source_alive_and_unfenced() {
        let a = NodeName::parse("preflight_src@127.0.0.1").unwrap();
        let b = NodeName::parse("preflight_dst@127.0.0.1").unwrap();
        let voters = vec![a.clone(), b.clone()];
        let cluster = VmCluster::start(
            VmClusterConfig::new("preflight-cookie")
                .node(a.clone(), VmConfig::new())
                .node(b.clone(), VmConfig::new()),
        )
        .await
        .expect("start cluster");
        let store = Arc::new(InMemoryGrainStore::new());

        // Register `SnapshotHitCounter` ONLY on node A, NOT on node B!
        cluster
            .member(&a)
            .unwrap()
            .node()
            .register_grain::<SnapshotHitCounter>(store.clone())
            .expect("register on A");

        for member in cluster.members() {
            member
                .enable_cluster_grains(voters.clone())
                .await
                .expect("enable_cluster_grains");
        }
        for member in cluster.members() {
            let _ = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }

        let on_a = cluster.member(&a).unwrap();
        let ring = on_a
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let id = (0..200)
            .map(|i| format!("pf-{i}"))
            .find(|id| {
                let k = on_a.node().grain::<SnapshotHitCounter>(id).key().clone();
                ring.owner_for(&k).unwrap().node == a
            })
            .expect("key owned by node A");
        let grain = on_a.node().grain::<SnapshotHitCounter>(&id);
        assert_eq!(grain.call(10, Duration::from_secs(5)).await, Ok(10));
        let epoch_before = store.current_epoch(grain.key());
        let kills_before = on_a.node().grain_info().stale_epoch_kills;

        let moved = grain.migrate_to(&b).await;
        assert!(
            moved.is_err(),
            "move to unregistered target must fail: {moved:?}"
        );

        assert_eq!(
            store.current_epoch(grain.key()),
            epoch_before,
            "failed preflight must NOT bump storage epoch"
        );
        assert_eq!(
            on_a.node().grain_info().stale_epoch_kills,
            kills_before,
            "failed preflight must NOT cause stale_epoch_kills"
        );
        assert_eq!(
            grain.call(5, Duration::from_secs(5)).await,
            Ok(15),
            "durable source grain stays alive and serves subsequent calls"
        );

        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.unwrap(), ShutdownOutcome::Drained);
        }
    }

    struct ClusterReminderGrain;

    impl GrainSpec for ClusterReminderGrain {
        const GRAIN_TYPE: &'static str = "sdk_cluster_reminder_grain";
        const OPTIONS: GrainOptions = GrainOptions::single().durability(DurabilityMode::Snapshot);

        type Key = String;
        type State = Vec<u64>;
        type Call = Option<u64>;
        type Reply = Vec<u64>;
        type Cast = NoMessage;

        fn initial_state(_key: &String) -> Vec<u64> {
            Vec::new()
        }

        async fn handle_call(
            schedule_due: Option<u64>,
            ctx: &GrainCtx<Self>,
        ) -> Result<Vec<u64>, GrainError> {
            if let Some(due_ms) = schedule_due {
                ctx.schedule_reminder(
                    "move_rem",
                    dreamvm::grain::ReminderSchedule::OneShot {
                        due_epoch_ms: due_ms,
                    },
                    vec![7],
                )
                .await?;
            }
            Ok(ctx.state(Clone::clone))
        }

        async fn on_reminder(
            reminder: dreamvm::grain::ReminderDelivery,
            ctx: &GrainCtx<Self>,
        ) -> Result<(), GrainError> {
            ctx.update(|log| log.push(reminder.due_epoch_ms));
            Ok(())
        }
    }

    /// Live handoff cancels the source node's reminder timer and arms it on the destination,
    /// so advancing reminders after the move fires once on the destination without waking the
    /// source node.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn clustered_reminder_transfers_across_live_handoff_without_source_firing() {
        let a = NodeName::parse("rem_src@127.0.0.1").unwrap();
        let b = NodeName::parse("rem_dst@127.0.0.1").unwrap();
        let voters = vec![a.clone(), b.clone()];
        let cluster = VmCluster::start(
            VmClusterConfig::new("rem-move-cookie")
                .node(a.clone(), VmConfig::new())
                .node(b.clone(), VmConfig::new()),
        )
        .await
        .expect("start cluster");
        let store = Arc::new(InMemoryGrainStore::new());

        for member in cluster.members() {
            member
                .node()
                .register_grain::<ClusterReminderGrain>(store.clone())
                .expect("register");
            member
                .enable_cluster_grains(voters.clone())
                .await
                .expect("enable_cluster_grains");
        }
        for member in cluster.members() {
            let _ = member
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }

        let on_a = cluster.member(&a).unwrap();
        let on_b = cluster.member(&b).unwrap();
        let ring = on_a
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let id = (0..200)
            .map(|i| format!("rem-key-{i}"))
            .find(|id| {
                let k = on_a.node().grain::<ClusterReminderGrain>(id).key().clone();
                ring.owner_for(&k).unwrap().node == a
            })
            .expect("key owned by node A");

        let far_future_ms = 4_000_000_000_000_u64;
        let g_a = on_a.node().grain::<ClusterReminderGrain>(&id);
        assert_eq!(
            g_a.call(Some(far_future_ms), Duration::from_secs(5)).await,
            Ok(Vec::new())
        );
        assert_eq!(on_a.node().grain_info().active_reminders, 1);

        let moved = g_a.migrate_to(&b).await.expect("migrate to B");
        assert_eq!(moved.node, b);
        assert_eq!(
            on_a.node().grain_info().active_reminders,
            0,
            "source reminder timer must be cancelled after live handoff"
        );
        assert_eq!(
            on_b.node().grain_info().active_reminders,
            1,
            "destination reminder timer must be armed after live handoff"
        );

        assert_eq!(
            on_a.node().grain_host().tick_due_reminders(far_future_ms),
            0,
            "source must NOT fire transferred reminder"
        );
        assert_eq!(
            on_b.node().grain_host().tick_due_reminders(far_future_ms),
            1,
            "destination must fire transferred reminder once"
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
        let g_b = on_b.node().grain::<ClusterReminderGrain>(&id);
        assert_eq!(
            g_b.call(None, Duration::from_secs(5)).await,
            Ok(vec![far_future_ms])
        );
        assert_eq!(on_a.node().grain_info().stale_epoch_kills, 0);
        assert_eq!(on_b.node().grain_info().stale_epoch_kills, 0);

        for (_member, outcome) in cluster.stop().await {
            assert_eq!(outcome.unwrap(), ShutdownOutcome::Drained);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn clustered_migrated_grain_reminder_survives_membership_refresh_without_fencing_target()
    {
        let a = NodeName::parse("rem_refresh_a@127.0.0.1").unwrap();
        let b = NodeName::parse("rem_refresh_b@127.0.0.1").unwrap();
        let voters = vec![a.clone(), b.clone()];
        let cluster = VmCluster::start(
            VmClusterConfig::new("rem-refresh-cookie")
                .node(a.clone(), VmConfig::new())
                .node(b.clone(), VmConfig::new()),
        )
        .await
        .expect("start cluster");
        let store = Arc::new(InMemoryGrainStore::new());

        for member in cluster.members() {
            member
                .node()
                .register_grain::<ClusterReminderGrain>(store.clone())
                .expect("register");
            member
                .enable_cluster_grains(voters.clone())
                .await
                .expect("enable_cluster_grains");
        }
        refresh_all(&cluster).await;

        let on_a = cluster.member(&a).unwrap();
        let on_b = cluster.member(&b).unwrap();
        let ring = on_a
            .node()
            .grain_host()
            .cluster_coordinator()
            .unwrap()
            .current_ring();
        let id = (0..200)
            .map(|i| format!("rem-refresh-key-{i}"))
            .find(|id| {
                let k = on_a.node().grain::<ClusterReminderGrain>(id).key().clone();
                ring.owner_for(&k).unwrap().node == a
            })
            .expect("key owned by node A");

        let far_future_ms = 4_000_000_000_000_u64;
        let g_a = on_a.node().grain::<ClusterReminderGrain>(&id);
        assert_eq!(
            g_a.call(Some(far_future_ms), Duration::from_secs(5)).await,
            Ok(Vec::new())
        );
        assert_eq!(on_a.node().grain_info().active_reminders, 1);

        let moved = g_a.migrate_to(&b).await.expect("migrate to B");
        assert_eq!(moved.node, b);

        // Refresh cluster membership and reconcile reminders on BOTH nodes: ring-primary
        // Node A must NOT re-arm the migrated grain's reminder or fence-kill Node B.
        refresh_all(&cluster).await;
        assert_eq!(
            on_a.node().grain_info().active_reminders,
            0,
            "ring-primary source must not re-arm migrated grain reminder after refresh"
        );
        assert_eq!(
            on_b.node().grain_info().active_reminders,
            1,
            "destination must keep armed reminder after refresh"
        );
        assert_eq!(
            on_a.node().grain_host().tick_due_reminders(far_future_ms),
            0
        );
        assert_eq!(
            on_b.node().grain_host().tick_due_reminders(far_future_ms),
            1
        );
        tokio::time::sleep(Duration::from_millis(60)).await;

        let g_b = on_b.node().grain::<ClusterReminderGrain>(&id);
        assert_eq!(
            g_b.call(None, Duration::from_secs(5)).await,
            Ok(vec![far_future_ms])
        );
        assert_eq!(on_a.node().grain_info().stale_epoch_kills, 0);
        assert_eq!(on_b.node().grain_info().stale_epoch_kills, 0);

        stop_all(cluster).await;
    }
}
