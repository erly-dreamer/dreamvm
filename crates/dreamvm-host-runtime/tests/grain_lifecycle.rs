//! How grain activations start, stop and hold what they take from their host: PIDs, places
//! among the grains waking at once, queue places and worker places.
//!
//! Interleavings are placed with store hooks, channels and semaphores. A timeout only bounds
//! a hang; no outcome depends on it.

#![cfg(all(feature = "grains", feature = "tokio"))]

#[allow(dead_code)] // Shared with the tests that use the rest of it.
mod grain_support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use dreamvm_core_actor::grain::{
    DurabilityMode, FaultOp, GrainEpoch, GrainError, GrainOptions, GrainResidence,
    GrainStorageAdapter, InMemoryGrainStore, PartitionPolicy, StorageError,
};
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_host_runtime::grain_host::{
    GrainCtx, GrainHost, GrainSpec, MergeFn, SyncGrainCtx, SyncGrainSpec, decode_grain_bytes,
};
use dreamvm_host_runtime::home::AsyncTask;
use dreamvm_host_runtime::{ProcessLimit, ProcessSpec, SpawnError, Vm, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_test_toolchain::OtpInstallation;
use erly_symbols::Atom;
use tokio::sync::Semaphore;

use grain_support::{At, HookedStore};

const HANG: Duration = Duration::from_secs(10);

/// A standalone host, which runs while its atom table is alive.
fn standalone_host() -> (Arc<AtomTable>, Arc<GrainHost>) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    (atoms, host)
}

async fn eventually(what: &str, mut holds: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(HANG, async {
        while !holds().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("never happened: {what}"));
}

/// Adds each call to its total. `SAVES` picks a durable type.
struct Total<const SAVES: bool>;

const fn total_options(saves: bool) -> GrainOptions {
    let options = GrainOptions::single().idle_timeout(None);
    if saves {
        options.durability(DurabilityMode::Snapshot)
    } else {
        options
    }
}

impl<const SAVES: bool> GrainSpec for Total<SAVES> {
    const GRAIN_TYPE: &'static str = if SAVES { "total_saved" } else { "total" };
    const OPTIONS: GrainOptions = total_options(SAVES);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = ();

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

/// The synchronous [`Total`].
struct SyncTotal<const SAVES: bool>;

impl<const SAVES: bool> SyncGrainSpec for SyncTotal<SAVES> {
    const GRAIN_TYPE: &'static str = if SAVES {
        "sync_total_saved"
    } else {
        "sync_total"
    };
    const OPTIONS: GrainOptions = total_options(SAVES);

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = ();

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

async fn process_count(vm: &Vm) -> i64 {
    vm.node()
        .eval(
            "erlang",
            "system_info",
            vec![Atom::from_static("process_count")],
            HANG,
        )
        .await
        .expect("process count")
}

/// A Rust grain holds one PID of its VM while it is resident, and gives it back when it
/// passivates, is evicted, or fails to load.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rust_grain_gives_its_pid_back_however_it_stops() {
    let vm = Vm::start(VmConfig::new()).await.expect("start vm");
    let host = vm.node().grain_host();
    let store = HookedStore::new(InMemoryGrainStore::new());
    host.register_grain::<Total<true>>(store.clone())
        .expect("register");
    host.register_sync_grain::<SyncTotal<true>>(store.clone())
        .expect("register sync");
    let grain = host.grain::<Total<true>>("k").expect("ref");
    let sync_grain = host.sync_grain::<SyncTotal<true>>("k").expect("ref");
    let idle = process_count(&vm).await;
    let drained =
        async || eventually("the PIDs return", async || process_count(&vm).await == idle).await;

    for evicts in [false, true] {
        grain.call(1).await.expect("call");
        sync_grain.call_blocking(1, HANG).expect("sync call");
        assert_eq!(process_count(&vm).await, idle + 2, "one PID per grain");
        let (stopping, keys) = (
            Arc::clone(&host),
            [grain.key().clone(), sync_grain.key().clone()],
        );
        tokio::task::spawn_blocking(move || {
            for key in &keys {
                let stopped = if evicts {
                    stopping.evict_without_passivate_blocking(key, HANG)
                } else {
                    stopping.passivate_grain_blocking(key, HANG)
                };
                stopped.expect("stop");
            }
        })
        .await
        .expect("join");
        drained().await;
    }

    store.hook(|call| {
        if call.is(At::Before, FaultOp::FenceBumpAndLoad) {
            return Err(StorageError::Io("no load".into()));
        }
        Ok(())
    });
    grain.call(1).await.expect_err("the load fails");
    sync_grain
        .call_blocking(1, HANG)
        .expect_err("the load fails");
    drained().await;
    vm.stop().await.expect("stop");
}

/// At the process limit a Rust grain fails to start before its store is touched, and starts
/// once a process exits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rust_grain_at_the_process_limit_leaves_its_store_alone() {
    let limit = ProcessLimit::new(1_024).expect("limit");
    let vm = Vm::start(VmConfig::new().process_limit(limit))
        .await
        .expect("start vm");
    let host = vm.node().grain_host();
    let store = Arc::new(InMemoryGrainStore::new());
    host.register_grain::<Total<true>>(store.clone())
        .expect("register");
    let grain = host.grain::<Total<true>>("k").expect("ref");

    let mut filler = Vec::new();
    loop {
        let idle = ProcessSpec::<AsyncTask>::async_task(|mut ctx| async move {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        });
        match vm.node().spawn_process(idle).await {
            Ok(handle) => filler.push(handle),
            Err(SpawnError::ProcessLimitReached) => break,
            Err(other) => panic!("spawn failed: {other:?}"),
        }
    }
    assert_eq!(
        grain.call(1).await,
        Err(GrainError::HandoffFailed("process limit reached".into()))
    );
    assert_eq!(
        GrainStorageAdapter::current_epoch(store.as_ref(), grain.key()),
        Ok(0),
        "the failed start fenced the grain"
    );

    for handle in &filler {
        handle.exit("kill");
    }
    eventually("a PID is free", async || {
        filler.iter().all(|h| !h.is_alive())
    })
    .await;
    assert_eq!(grain.call(1).await, Ok(1));
    vm.stop().await.expect("stop");
}

/// The PID of a resident Rust grain answers like any process, so inspecting every process,
/// or asking each for old code as a purge does, does not wait on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resident_rust_grain_answers_process_info_and_code_checks() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start(VmConfig::new().library_dir(otp.root().join("lib")))
        .await
        .expect("start vm");
    let host = vm.node().grain_host();
    host.register_grain::<Total<false>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    host.grain::<Total<false>>("k")
        .expect("ref")
        .call(1)
        .await
        .expect("call");

    let pids: Vec<OwnedTerm> = vm
        .node()
        .eval("erlang", "processes", Vec::<i64>::new(), HANG)
        .await
        .expect("processes");
    let mut seats = 0;
    for pid in pids {
        let lists = OwnedTerm::encode(&Atom::from_static("lists")).expect("encode");
        let runs_old_code: bool = vm
            .node()
            .eval(
                "erlang",
                "check_process_code",
                vec![pid.clone(), lists],
                HANG,
            )
            .await
            .expect("check_process_code answers");
        assert!(!runs_old_code);
        let info: OwnedTerm = vm
            .node()
            .eval(
                "erlang",
                "process_info",
                vec![
                    pid,
                    OwnedTerm::encode(&Atom::from_static("initial_call")).expect("encode"),
                ],
                HANG,
            )
            .await
            .expect("process_info answers");
        if let Ok((_, (module, function, 1))) = info.decode::<(Atom, (Atom, Atom, i64))>()
            && (module.as_str(), function.as_str()) == ("dreamvm_grain", "total")
        {
            seats += 1;
        }
    }
    assert_eq!(seats, 1, "the resident grain is one process");
    vm.stop().await.expect("stop");
}

/// Wakes wait here until a test lets them finish.
static WAKING: Semaphore = Semaphore::const_new(0);
static WAKE: Semaphore = Semaphore::const_new(0);

/// A type one of whose grains may wake at a time.
struct OneWake;

impl GrainSpec for OneWake {
    const GRAIN_TYPE: &'static str = "one_wake";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Snapshot)
        .partition(PartitionPolicy::Availability)
        .max_concurrent_activations(1);
    const MERGE: Option<MergeFn<i64>> = Some(|_, _, _| Ok(()));

    type Key = String;
    type State = i64;
    type Call = ();
    type Reply = ();
    type Cast = ();

    fn initial_state(_key: &String) -> i64 {
        0
    }

    async fn on_activate(_ctx: &GrainCtx<Self>, _restored: bool) -> Result<(), GrainError> {
        WAKING.add_permits(1);
        WAKE.acquire().await.expect("open").forget();
        Ok(())
    }

    async fn handle_call(_req: (), _ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
        Ok(())
    }
}

/// `max_concurrent_activations` counts a grain until it is ready, on a branch in the
/// minority as well as with quorum, and only against its own type.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waking_grain_counts_against_its_type_until_it_is_ready() {
    let (_atoms, host) = standalone_host();
    host.register_grain::<OneWake>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    host.register_grain::<Total<false>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register other");
    for (voters_seen, first, second) in [(3, "a", "b"), (1, "c", "d")] {
        host.quorum().set_voters(3, voters_seen);
        let first = host.grain::<OneWake>(first).expect("ref");
        let second = host.grain::<OneWake>(second).expect("ref");
        let waking = tokio::spawn({
            let first = first.clone();
            async move { first.call(()).await }
        });
        WAKING.acquire().await.expect("open").forget();

        assert_eq!(second.call(()).await, Err(GrainError::ActivationQueueFull));
        if voters_seen == 3 {
            let other = host.grain::<Total<false>>("k").expect("ref");
            other.call(1).await.expect("another type still wakes");
        }

        WAKE.add_permits(1);
        assert_eq!(waking.await.expect("join"), Ok(()));
        WAKE.add_permits(1);
        assert_eq!(second.call(()).await, Ok(()));
        WAKING.acquire().await.expect("open").forget();
    }
    assert_eq!(host.semaphore().in_flight(), 0);
}

/// While one grain's store loads it, other grains of every directory and slot shard start.
/// When its only caller gives up, the load still ends cleanly, and the grain starts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_start_holds_no_lock_and_frees_its_key() {
    let (_atoms, host) = standalone_host();
    let store = HookedStore::new(InMemoryGrainStore::new());
    host.register_grain::<Total<true>>(store.clone())
        .expect("register");
    host.register_sync_grain::<SyncTotal<false>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register sync");
    let (loading_tx, mut loading) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = mpsc::channel::<()>();
    let (first, released) = (AtomicBool::new(true), Mutex::new(released));
    store.hook(move |call| {
        if call.is(At::Before, FaultOp::FenceBumpAndLoad) && first.swap(false, Ordering::SeqCst) {
            let _ = loading_tx.send(());
            let _ = released.lock().expect("release").recv_timeout(HANG);
        }
        Ok(())
    });

    let grain = host.grain::<Total<true>>("k").expect("ref");
    let caller = tokio::spawn({
        let grain = grain.clone();
        async move { grain.call(1).await }
    });
    loading.recv().await.expect("the load starts");
    let others = tokio::task::spawn_blocking({
        let host = Arc::clone(&host);
        move || {
            for id in 0..1_000 {
                let other = host
                    .sync_grain::<SyncTotal<false>>(&id.to_string())
                    .expect("ref");
                assert_eq!(other.call_blocking(1, HANG), Ok(1));
            }
        }
    });
    tokio::time::timeout(HANG / 2, others)
        .await
        .expect("no other grain waits for the load")
        .expect("join");

    caller.abort();
    assert!(caller.await.expect_err("aborted").is_cancelled());
    assert_eq!(host.semaphore().in_flight(), 1, "the load still runs");
    release.send(()).expect("release");
    eventually("the start frees its permit", async || {
        host.semaphore().in_flight() == 0
    })
    .await;
    assert_eq!(grain.call(1).await, Ok(1));
}

/// Registering a type again with another store passivates its activations to the store they
/// ran on; later calls start on the new one. Registering it unchanged keeps them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_registration_retires_the_activations_before_it() {
    let (_atoms, host) = standalone_host();
    let volatile: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
    let old = Arc::new(InMemoryGrainStore::new());
    let register = |saved: &Arc<InMemoryGrainStore>| {
        host.register_grain::<Total<false>>(Arc::clone(&volatile))
            .expect("register");
        host.register_sync_grain::<SyncTotal<false>>(Arc::clone(&volatile))
            .expect("register");
        host.register_grain::<Total<true>>(saved.clone())
            .expect("register");
        host.register_sync_grain::<SyncTotal<true>>(saved.clone())
            .expect("register");
    };
    register(&old);
    let kept = host.grain::<Total<false>>("k").expect("ref");
    let sync_kept = host.sync_grain::<SyncTotal<false>>("k").expect("ref");
    let moved = host.grain::<Total<true>>("k").expect("ref");
    let sync_moved = host.sync_grain::<SyncTotal<true>>("k").expect("ref");
    assert_eq!(kept.call(5).await, Ok(5));
    assert_eq!(sync_kept.call_blocking(5, HANG), Ok(5));
    assert_eq!(moved.call(5).await, Ok(5));
    assert_eq!(sync_moved.call_blocking(5, HANG), Ok(5));

    let passivations = host.info().total_passivations;
    register(&Arc::new(InMemoryGrainStore::new()));
    eventually("the retired activations passivate", async || {
        host.info().total_passivations == passivations + 2
    })
    .await;
    assert_eq!(moved.call(1).await, Ok(1), "a new activation, new store");
    assert_eq!(sync_moved.call_blocking(1, HANG), Ok(1));
    assert_eq!(kept.call(1).await, Ok(6), "its registration did not change");
    assert_eq!(sync_kept.call_blocking(1, HANG), Ok(6));
    for key in [moved.key(), sync_moved.key()] {
        let saved = old.fence_bump_and_load(key, 1).expect("load").snapshot;
        let total = decode_grain_bytes::<i64>(&saved.expect("snapshot").bytes);
        assert_eq!(total, Ok(5), "the old store has the state");
    }
}

/// Registering a type again refuses the grain that is starting, but not a call that waits
/// for the start: that one starts the grain anew.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_waiting_for_a_start_outlives_a_changed_registration() {
    let (_atoms, host) = standalone_host();
    let store = HookedStore::new(InMemoryGrainStore::new());
    host.register_grain::<Total<true>>(store.clone())
        .expect("register");
    let (loading_tx, mut loading) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    store.hook(move |call| {
        if call.is(At::Before, FaultOp::FenceBumpAndLoad) {
            let _ = loading_tx.send(());
            let _ = released.lock().expect("release").recv_timeout(HANG);
        }
        Ok(())
    });
    let grain = host.grain::<Total<true>>("k").expect("ref");
    let starting = tokio::spawn({
        let grain = grain.clone();
        async move { grain.call(1).await }
    });
    loading.recv().await.expect("the load starts");
    let mut waiting = std::pin::pin!(grain.call(2));
    // One poll takes the call to its wait for the slot.
    let polled = std::future::poll_fn(|cx| std::task::Poll::Ready(waiting.as_mut().poll(cx)));
    assert!(polled.await.is_pending());

    host.register_grain::<Total<true>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register again");
    release.send(()).expect("release");
    let refused = starting.await.expect("join");
    assert!(
        matches!(refused, Err(GrainError::HandoffFailed(_))),
        "{refused:?}"
    );
    assert_eq!(waiting.await, Ok(2));
}

/// A grain that another node is found to run, later than this start, does not start here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_gives_way_to_a_later_activation_elsewhere() {
    let (_atoms, host) = standalone_host();
    let store = HookedStore::new(InMemoryGrainStore::new());
    host.register_grain::<Total<true>>(store.clone())
        .expect("register");
    let grain = host.grain::<Total<true>>("k").expect("ref");
    let elsewhere = GrainResidence {
        pid: RawWord::local_pid(0, 0, 1),
        node_slot: 9,
        creation: 1,
        epoch: GrainEpoch(u64::MAX),
        schema: 1,
    };
    let (directory, key) = (Arc::clone(host.directory()), grain.key().clone());
    store.hook(move |call| {
        if call.is(At::After, FaultOp::FenceBumpAndLoad) {
            directory.insert_or_adopt(key.clone(), elsewhere);
        }
        Ok(())
    });
    assert_eq!(grain.call(1).await, Err(GrainError::GrainNotFound));
    assert_eq!(host.directory().lookup(grain.key()), Some(elsewhere));
    assert_eq!(host.info().total_activations, 0);
}

/// The longest timeout there is means no deadline, not an overflow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_blocking_wait_takes_the_longest_timeout() {
    let (_atoms, host) = standalone_host();
    host.register_grain::<Total<true>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    host.register_sync_grain::<SyncTotal<true>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register sync");
    let grain = host.grain::<Total<true>>("k").expect("ref");
    let sync_grain = host.sync_grain::<SyncTotal<true>>("k").expect("ref");
    grain.call(0).await.expect("activate");
    let waits = tokio::task::spawn_blocking(move || {
        let forever = Duration::MAX;
        for key in [grain.key(), sync_grain.key()] {
            assert_eq!(grain.call_blocking(0, forever), Ok(0));
            assert_eq!(sync_grain.call_blocking(0, forever), Ok(0));
            host.passivate_grain_blocking(key, forever)
                .expect("passivate");
            assert_eq!(grain.call_blocking(0, forever), Ok(0));
            assert_eq!(sync_grain.call_blocking(0, forever), Ok(0));
            host.evict_without_passivate_blocking(key, forever)
                .expect("evict");
            assert_eq!(grain.call_blocking(0, forever), Ok(0));
            assert_eq!(sync_grain.call_blocking(0, forever), Ok(0));
            host.evict_and_purge_grain_blocking(key, forever)
                .expect("purge");
        }
    });
    tokio::time::timeout(HANG, waits)
        .await
        .expect("no wait hangs")
        .expect("no wait overflows");
}
