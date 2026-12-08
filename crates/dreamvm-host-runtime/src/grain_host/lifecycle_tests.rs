//! Queue limits, control requests and `drain/1` timeouts, seen from inside the host.

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dreamvm_core_actor::grain::{
    ChainId, DurabilityMode, GrainError, GrainKey, GrainOptions, InMemoryGrainStore,
    ReentrancyPolicy,
};
use dreamvm_core_word::AtomTable;
use tokio::sync::Semaphore;

use super::{
    GrainCtx, GrainEnvelope, GrainHost, GrainSpec, MergeFn, ReplyResponder, SyncGrainCtx,
    SyncGrainSpec, SyncTypeEntry, TypeRegistration, encode_grain_bytes, run_sync_passivations,
};
use crate::NoMessage;

const HANG: Duration = Duration::from_secs(10);

/// Adds each call to its total, after a place in its type's semaphore lets the turn go on.
struct Held<const VARIANT: u8>;

static STARTED: [Semaphore; 6] = [const { Semaphore::const_new(0) }; 6];
static RELEASED: [Semaphore; 6] = [const { Semaphore::const_new(0) }; 6];

impl<const VARIANT: u8> GrainSpec for Held<VARIANT> {
    const GRAIN_TYPE: &'static str = [
        "held_passivated",
        "held_evicted",
        "held_drained",
        "held_replaced",
        "held_replaced_without_room",
        "held_worker",
    ][VARIANT as usize];
    const OPTIONS: GrainOptions = if VARIANT == 5 {
        GrainOptions::stateless_worker(1)
    } else {
        GrainOptions::single()
            .durability(DurabilityMode::Snapshot)
            .idle_timeout(None)
            .max_queued_requests(2)
    };

    type Key = String;
    type State = i64;
    type Call = i64;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_key: &String) -> i64 {
        0
    }

    async fn handle_call(delta: i64, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
        STARTED[VARIANT as usize].add_permits(1);
        let release = RELEASED[VARIANT as usize].acquire().await;
        release.expect("open").forget();
        Ok(ctx.update(|n| {
            *n += delta;
            *n
        }))
    }
}

fn call(delta: i64) -> (GrainEnvelope, tokio::sync::oneshot::Receiver<Reply>) {
    let (reply, answer) = ReplyResponder::new_async();
    let call = GrainEnvelope::Call {
        chain_id: ChainId(1),
        request_id: None,
        payload: encode_grain_bytes(&delta).expect("encode"),
        reply,
    };
    (call, answer)
}

type Reply = Result<Vec<u8>, GrainError>;

fn value(n: i64) -> Reply {
    encode_grain_bytes(&n)
}

/// A host with a `Held<VARIANT>` whose first call holds its turn and whose second fills its
/// queue, with the answers of both.
async fn full_grain<const VARIANT: u8>(
    atoms: &Arc<AtomTable>,
) -> (
    Arc<GrainHost>,
    GrainKey,
    [tokio::sync::oneshot::Receiver<Reply>; 2],
) {
    let host = GrainHost::get_or_init_for_atoms(atoms);
    host.register_grain::<Held<VARIANT>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let key = host.grain::<Held<VARIANT>>("k").expect("ref").key().clone();
    let handle = host.resolve_or_activate_async(&key).await.expect("start");
    let ((first, first_answer), (second, second_answer)) = (call(1), call(2));
    handle.mail.deliver(first).expect("running");
    let started = STARTED[VARIANT as usize].acquire().await;
    started.expect("open").forget();
    handle.mail.deliver(second).expect("running");

    let (third, refused) = call(4);
    handle.mail.deliver(third).expect("running");
    assert_eq!(
        refused.await.expect("answer"),
        Err(GrainError::ActivationQueueFull)
    );
    (host, key, [first_answer, second_answer])
}

/// A full grain still takes a forced passivation. It saves and answers once the calls
/// accepted before the request are done, ahead of the call accepted after it.
#[tokio::test(flavor = "current_thread")]
async fn a_full_grain_passivates_on_request() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let (host, key, [first, second]) = full_grain::<0>(&atoms).await;
    let handle = host.resolve_or_activate_async(&key).await.expect("handle");
    let (done, passivated) = ReplyResponder::new_async();
    handle
        .mail
        .deliver(GrainEnvelope::PassivateIfIdle {
            force: true,
            now_mono_ms: 0,
            done: Some(done),
        })
        .expect("a full mailbox takes control");

    RELEASED[0].add_permits(1);
    assert_eq!(first.await.expect("answer"), value(1));
    let (late, late_answer) = call(4);
    handle.mail.deliver(late).expect("the first place is free");
    RELEASED[0].add_permits(1);
    assert_eq!(second.await.expect("answer"), value(3));
    let passivated = tokio::time::timeout(HANG, passivated).await;
    assert_eq!(
        passivated.expect("the later call does not hold it off"),
        Ok(Ok(Vec::new()))
    );
    RELEASED[0].add_permits(1);
    assert_eq!(late_answer.await.expect("answer"), value(7));
}

/// Calls a grain accepted before its type was registered again run in order on the
/// activation that replaces it, if one more grain may start. Otherwise they are refused.
#[tokio::test(flavor = "current_thread")]
async fn a_replaced_grain_hands_its_calls_on_in_order() {
    let new_store = [value(10), value(30)];
    assert_eq!(replace_with_calls_waiting::<3>(1).await, new_store);
    let refused = [const { Err(GrainError::ActivationQueueFull) }; 2];
    assert_eq!(replace_with_calls_waiting::<4>(0).await, refused);
}

/// Register a busy `Held<VARIANT>` again while `room` more grains may start, and return the
/// answers of the calls of 10 and 20 it accepted before it stopped.
async fn replace_with_calls_waiting<const VARIANT: u8>(room: usize) -> [Reply; 2] {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let (host, key, [first, second]) = full_grain::<VARIANT>(&atoms).await;
    let old = host.resolve_or_activate_async(&key).await.expect("handle");
    host.register_grain::<Held<VARIANT>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register again");
    let ((third, third_answer), (fourth, fourth_answer)) = (call(10), call(20));
    old.mail.send_accepted(third).expect("running");
    old.mail.send_accepted(fourth).expect("running");
    let waking: Vec<_> = std::iter::from_fn(|| host.semaphore().try_acquire().ok()).collect();
    let _waking: Vec<_> = waking.into_iter().skip(room).collect();

    RELEASED[VARIANT as usize].add_permits(4);
    assert_eq!(first.await.expect("answer"), value(1));
    assert_eq!(second.await.expect("answer"), value(3));
    [
        third_answer.await.expect("answer"),
        fourth_answer.await.expect("answer"),
    ]
}

/// Registering a stateless type again closes its old worker. A call that worker has not
/// started goes to a new one, though the turn ahead of it still runs.
#[tokio::test(flavor = "current_thread")]
async fn a_closed_worker_hands_its_waiting_calls_on() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    host.register_grain::<Held<5>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let key = host.grain::<Held<5>>("k").expect("ref").key().clone();
    let worker = host.resolve_or_activate_async(&key).await.expect("worker");
    let ((first, first_answer), (second, second_answer)) = (call(1), call(2));
    worker.mail.deliver(first).expect("running");
    STARTED[5].acquire().await.expect("open").forget();
    worker.mail.deliver(second).expect("running");
    drop(worker);

    host.register_grain::<Held<5>>(Arc::new(InMemoryGrainStore::new()))
        .expect("register again");
    let started = tokio::time::timeout(HANG, STARTED[5].acquire()).await;
    started
        .expect("the new worker takes it")
        .expect("open")
        .forget();
    RELEASED[5].add_permits(2);
    assert_eq!(first_answer.await.expect("answer"), value(1));
    assert_eq!(second_answer.await.expect("answer"), value(2));
}

/// Blocks the thread its turn runs on until the test lets go of it.
struct Stuck;

static STUCK: Semaphore = Semaphore::const_new(0);
static LET_GO: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl GrainSpec for Stuck {
    const GRAIN_TYPE: &'static str = "stuck";
    const OPTIONS: GrainOptions = GrainOptions::single().idle_timeout(None);

    type Key = String;
    type State = ();
    type Call = bool;
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    async fn handle_call(stick: bool, _ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
        if stick {
            STUCK.add_permits(1);
            drop(LET_GO.lock());
        }
        Ok(())
    }
}

/// A host shutdown waits for a grain that cannot stop only until the caller's deadline, and
/// the longest timeout there is sets no deadline instead of overflowing.
#[test]
fn shutdown_keeps_to_its_callers_deadline() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    for (timeout, sticks) in [
        (Duration::ZERO, true),
        (Duration::from_millis(50), true),
        (Duration::MAX, false),
    ] {
        let held = sticks.then(|| LET_GO.lock().expect("unpoisoned"));
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let (host, answer) = runtime.block_on(async {
            let host = GrainHost::get_or_init_for_atoms(&atoms);
            host.register_grain::<Stuck>(Arc::new(InMemoryGrainStore::new()))
                .expect("register");
            let key = host.grain::<Stuck>("k").expect("ref").key().clone();
            let grain = host.resolve_or_activate_async(&key).await.expect("start");
            let (reply, answer) = ReplyResponder::new_async();
            let call = GrainEnvelope::Call {
                chain_id: ChainId(1),
                request_id: None,
                payload: encode_grain_bytes(&sticks).expect("encode"),
                reply,
            };
            grain.mail.deliver(call).expect("running");
            if sticks {
                STUCK.acquire().await.expect("open").forget();
            }
            (host, answer)
        });
        let started = std::time::Instant::now();
        host.shutdown_and_release(None, true, timeout);
        let took = started.elapsed();
        let allowed = timeout.saturating_add(Duration::from_millis(150));
        assert!(
            took < allowed.min(Duration::from_secs(2)),
            "{timeout:?} took {took:?}"
        );
        drop(held);
        drop(answer);
    }
}

/// Blocks in its turn or its passivation hook, by its key, until the test lets go of it.
struct StuckSync;

static SYNC_STUCK: Semaphore = Semaphore::const_new(0);
static SYNC_LET_GO: std::sync::Mutex<()> = std::sync::Mutex::new(());
static SYNC_PASSIVATED: Semaphore = Semaphore::const_new(0);

impl SyncGrainSpec for StuckSync {
    const GRAIN_TYPE: &'static str = "stuck_sync";
    const OPTIONS: GrainOptions = GrainOptions::single().idle_timeout(None);

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    fn handle_call((): (), ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        if ctx.id().ends_with("turn") {
            SYNC_STUCK.add_permits(1);
            drop(SYNC_LET_GO.lock());
        }
        Ok(())
    }

    fn on_passivate(ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        if ctx.id() == "hook" {
            drop(SYNC_LET_GO.lock());
        }
        SYNC_PASSIVATED.add_permits(1);
        Ok(())
    }
}

fn stuck_sync_host() -> Arc<GrainHost> {
    let host = GrainHost::get_or_init_for_atoms(&Arc::new(AtomTable::with_bootstrap()));
    host.register_sync_grain::<StuckSync>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    host
}

/// Asserts that `stop` returns within `timeout`, give or take scheduling.
fn keeps_to<T>(timeout: Duration, stop: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let stopped = stop();
    let took = started.elapsed();
    let allowed = timeout + Duration::from_millis(150);
    assert!(took < allowed, "{timeout:?} took {took:?}");
    stopped
}

/// A synchronous grain whose callback does not return holds up neither a passivation, an
/// eviction nor a host shutdown past its deadline, and a shutdown still passivates the others.
#[test]
fn a_stuck_synchronous_grain_is_left_at_the_deadline() {
    let mut held = SYNC_LET_GO.lock().expect("unpoisoned");
    for timeout in [Duration::ZERO, Duration::from_millis(50)] {
        let host = stuck_sync_host();
        let call = |id: &str| {
            let grain = host.sync_grain::<StuckSync>(id).expect("ref");
            let key = grain.key().clone();
            (
                key,
                std::thread::spawn(move || grain.call_blocking((), HANG)),
            )
        };
        let (stuck, stuck_turn) = call("turn");
        let (evicted, evicted_turn) = call("evicted turn");
        let began = std::time::Instant::now();
        while SYNC_STUCK.available_permits() < 2 {
            assert!(began.elapsed() < HANG, "both turns began");
            std::thread::yield_now();
        }
        SYNC_STUCK.try_acquire_many(2).expect("two").forget();
        call("idle").1.join().expect("join").expect("idle grain");

        let passivated = keeps_to(timeout, || host.passivate_grain_blocking(&stuck, timeout));
        assert!(matches!(passivated, Err(GrainError::HandoffFailed(_))));
        let stopped = keeps_to(timeout, || {
            host.evict_without_passivate_blocking(&evicted, timeout)
        });
        assert!(matches!(stopped, Err(GrainError::HandoffFailed(_))));
        keeps_to(timeout, || {
            host.shutdown_and_release(None, true, timeout);
        });
        let passivated = SYNC_PASSIVATED.try_acquire().map(|p| p.forget());
        assert_eq!(passivated.is_ok(), !timeout.is_zero(), "the idle grain");

        drop(held);
        for turn in [stuck_turn, evicted_turn] {
            turn.join().expect("join").expect("the turn goes on");
        }
        held = SYNC_LET_GO.lock().expect("unpoisoned");
    }

    // A passivation hook that does not return is left too.
    let host = stuck_sync_host();
    let grain = host.sync_grain::<StuckSync>("hook").expect("ref");
    grain.call_blocking((), HANG).expect("call");
    let timeout = Duration::from_millis(50);
    keeps_to(timeout, || {
        host.shutdown_and_release(None, true, timeout);
    });
    drop(held);
}

/// Waits for the test in a `true` call, and in its activation if its key is `starting`.
struct Lone;

static LONE_WAITS: Semaphore = Semaphore::const_new(0);
static LONE_LET_GO: std::sync::Mutex<()> = std::sync::Mutex::new(());
static LONE_RUNS: AtomicBool = AtomicBool::new(false);
static LONE_OVERLAPPED: AtomicBool = AtomicBool::new(false);

impl Lone {
    fn run(waits: bool) {
        if LONE_RUNS.swap(true, Ordering::AcqRel) {
            LONE_OVERLAPPED.store(true, Ordering::Release);
        }
        if waits {
            LONE_WAITS.add_permits(1);
            drop(LONE_LET_GO.lock());
        }
        LONE_RUNS.store(false, Ordering::Release);
    }
}

impl SyncGrainSpec for Lone {
    const GRAIN_TYPE: &'static str = "lone_sync";
    const OPTIONS: GrainOptions = GrainOptions::single().idle_timeout(None);

    type Key = String;
    type State = ();
    type Call = bool;
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    fn on_activate(ctx: &SyncGrainCtx<Self>, _restored: bool) -> Result<(), GrainError> {
        Self::run(ctx.id() == "starting");
        Ok(())
    }

    fn handle_call(waits: bool, _ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        Self::run(waits);
        Ok(())
    }
}

/// An eviction or purge that gives up on a synchronous grain leaves its key closed until the
/// callback still running returns, so no second activation ever runs beside it. It waits no
/// longer for an activation that is starting.
#[test]
fn a_timed_out_eviction_admits_no_second_synchronous_activation() {
    type Evict = fn(&tokio::runtime::Runtime, &Arc<GrainHost>, &GrainKey, Duration) -> Evicted;
    type Evicted = Result<(), GrainError>;
    let evictions: [Evict; 3] = [
        |_, host, key, timeout| host.evict_without_passivate_blocking(key, timeout),
        |_, host, key, timeout| {
            host.evict_and_purge_grain_blocking(key, timeout)
                .map(|_| ())
        },
        |runtime, host, key, timeout| {
            runtime
                .block_on(host.evict_and_purge_grain(key, timeout))
                .map(|_| ())
        },
    ];
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let timeout = Duration::from_millis(50);
    for evict in evictions {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let host = {
            let _runtime = runtime.enter();
            GrainHost::get_or_init_for_atoms(&atoms)
        };
        host.register_sync_grain::<Lone>(Arc::new(InMemoryGrainStore::new()))
            .expect("register");
        let call = |id: &str, waits| {
            let grain = host.sync_grain::<Lone>(id).expect("ref");
            std::thread::spawn(move || grain.call_blocking(waits, HANG))
        };
        let waiting = || {
            let began = std::time::Instant::now();
            while LONE_WAITS.try_acquire().map(|p| p.forget()).is_err() {
                assert!(began.elapsed() < HANG, "the callback began");
                std::thread::yield_now();
            }
        };
        let gives_up = |key: &GrainKey| {
            let evicted = keeps_to(timeout, || evict(&runtime, &host, key, timeout));
            assert!(matches!(evicted, Err(GrainError::HandoffFailed(_))));
        };
        let key = host.sync_grain::<Lone>("k").expect("ref").key().clone();

        let held = LONE_LET_GO.lock().expect("unpoisoned");
        let first = call("k", true);
        waiting();
        gives_up(&key);
        // A second eviction has nothing to stop, and does not open the key either.
        host.evict_without_passivate_blocking(&key, timeout)
            .expect("no activation");
        let second = call("k", false);
        // A second activation would start at once.
        std::thread::sleep(Duration::from_millis(100));
        assert!(!second.is_finished(), "the key is closed");
        assert!(!LONE_OVERLAPPED.load(Ordering::Acquire));
        drop(held);
        for turn in [first, second] {
            turn.join().expect("join").expect("call");
        }
        assert!(!LONE_OVERLAPPED.load(Ordering::Acquire));

        // The longest timeout there is waits for the callback.
        let held = LONE_LET_GO.lock().expect("unpoisoned");
        let busy = call("k", true);
        waiting();
        std::thread::scope(|scope| {
            let evicting = scope.spawn(|| evict(&runtime, &host, &key, Duration::MAX));
            std::thread::sleep(timeout);
            assert!(!evicting.is_finished(), "the callback still runs");
            drop(held);
            evicting.join().expect("join").expect("evicted");
        });
        busy.join().expect("join").expect("call");

        let held = LONE_LET_GO.lock().expect("unpoisoned");
        let starting = call("starting", false);
        waiting();
        gives_up(host.sync_grain::<Lone>("starting").expect("ref").key());
        drop(held);
        starting.join().expect("join").expect("call");
    }
}

/// A stateless synchronous grain.
struct Worker;

impl SyncGrainSpec for Worker {
    const GRAIN_TYPE: &'static str = "sync_worker";
    const OPTIONS: GrainOptions = GrainOptions::stateless_worker(1);

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    fn handle_call((): (), _ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        Ok(())
    }
}

/// A call that finds a type just registered again, before its old workers retire, gets a
/// worker of the new registration, which then outlives their retirement.
#[test]
fn a_new_registration_never_uses_an_old_worker_pool() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    host.register_sync_grain::<Worker>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let key = host.sync_grain::<Worker>("k").expect("ref").key().clone();
    let old = host.resolve_or_activate_sync(&key).expect("old worker");

    let store = Arc::new(InMemoryGrainStore::new());
    {
        let mut types = host.sync_types.write().expect("types");
        let replaced = types.get(&key.grain_type).map(|old| old.registration());
        let registration = TypeRegistration::new::<Worker>(&host, Worker::OPTIONS, store, replaced);
        let entry = SyncTypeEntry::<Worker> {
            registration,
            _marker: PhantomData,
        };
        types.insert(key.grain_type.clone(), Arc::new(entry));
    }
    let new = host.resolve_or_activate_sync(&key).expect("new worker");
    assert!(!Arc::ptr_eq(&old, &new));
    host.retire_superseded(&key.grain_type);
    let next = host.resolve_or_activate_sync(&key).expect("worker");
    assert!(Arc::ptr_eq(&new, &next));
}

/// Waits in a `false` call for a `true` call.
struct Meeting;

static MET: Semaphore = Semaphore::const_new(0);

impl GrainSpec for Meeting {
    const GRAIN_TYPE: &'static str = "meeting";
    const MERGE: Option<MergeFn<()>> = Some(|_, _, _| Ok(()));
    const OPTIONS: GrainOptions = GrainOptions::single()
        .reentrancy(ReentrancyPolicy::Interleave)
        .idle_timeout(None);

    type Key = String;
    type State = ();
    type Call = bool;
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    async fn handle_call(arrives: bool, _ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
        if arrives {
            MET.add_permits(1);
        } else {
            MET.acquire().await.expect("open").forget();
        }
        Ok(())
    }
}

/// A turn of an interleaving grain may wait for a later call, so a merge or a forced
/// passivation that waits for the turn lets that call in.
#[tokio::test(flavor = "current_thread")]
async fn pending_control_lets_interleaved_calls_in() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    host.register_grain::<Meeting>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let key = host.grain::<Meeting>("k").expect("ref").key().clone();
    let merge = |done| GrainEnvelope::MergeBranches {
        branches: Vec::new(),
        done,
        activate: true,
    };
    let passivate = |done| GrainEnvelope::PassivateIfIdle {
        force: true,
        now_mono_ms: 0,
        done: Some(done),
    };
    for control in [merge as fn(ReplyResponder) -> GrainEnvelope, passivate] {
        let handle = host.resolve_or_activate_async(&key).await.expect("start");
        let (done, served) = ReplyResponder::new_async();
        let mut answers = vec![served];
        let mut mail = vec![control(done)];
        for (place, arrives) in [(0, false), (2, true)] {
            let (reply, answer) = ReplyResponder::new_async();
            let call = GrainEnvelope::Call {
                chain_id: ChainId(place as u128 + 1),
                request_id: None,
                payload: encode_grain_bytes(&arrives).expect("encode"),
                reply,
            };
            mail.insert(place, call);
            answers.push(answer);
        }
        for env in mail {
            handle.mail.deliver(env).expect("running");
        }
        for answer in answers {
            let answer = tokio::time::timeout(HANG, answer).await;
            assert!(answer.expect("no wedge").expect("answer").is_ok());
        }
    }
}

/// Panics when the grain `bad` passivates.
struct Fragile;

impl SyncGrainSpec for Fragile {
    const GRAIN_TYPE: &'static str = "fragile";
    const OPTIONS: GrainOptions = GrainOptions::single().idle_timeout(None);

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = ();
    type Cast = NoMessage;

    fn initial_state(_key: &String) {}

    fn handle_call((): (), _ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        Ok(())
    }

    fn on_passivate(ctx: &SyncGrainCtx<Self>) -> Result<(), GrainError> {
        assert_ne!(ctx.id(), "bad", "on purpose");
        Ok(())
    }
}

/// A hook that panics during a sweep keeps no other grain, nor its own, from later sweeps.
#[test]
fn a_panicking_passivation_leaves_the_sweep_going() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = GrainHost::get_or_init_for_atoms(&atoms);
    host.register_sync_grain::<Fragile>(Arc::new(InMemoryGrainStore::new()))
        .expect("register");
    let drivers = ["bad", "good"].map(|id| {
        let key = host.sync_grain::<Fragile>(id).expect("ref").key().clone();
        let driver = host.resolve_or_activate_sync(&key).expect("start");
        driver.sweeping().store(true, Ordering::Release);
        driver
    });
    run_sync_passivations(drivers.iter().map(|d| (Arc::clone(d), true, 0)).collect());
    for driver in &drivers {
        assert!(!driver.sweeping().load(Ordering::Acquire));
    }
    assert!(!drivers[1].is_alive(), "the second grain passivated");
}

/// An eviction goes ahead of a running turn and a full queue, and answers both.
#[tokio::test(flavor = "current_thread")]
async fn a_full_grain_is_evicted_at_once() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let (host, key, calls) = full_grain::<1>(&atoms).await;
    let evicting = Arc::clone(&host);
    tokio::task::spawn_blocking(move || evicting.evict_without_passivate_blocking(&key, HANG))
        .await
        .expect("join")
        .expect("evicted while its turn is held");
    for answer in calls {
        assert!(answer.await.expect("answer").is_err());
    }
}

#[cfg(all(feature = "cluster", feature = "beam-core"))]
mod drain {
    use dreamvm_cluster::epmd::{EpmdLease, EpmdStrategy};
    use erly_symbols::{Atom, NodeName};

    use super::{Arc, HANG, Held, InMemoryGrainStore, RELEASED, STARTED};
    use crate::VmConfig;
    use crate::embedded_node::{NamedNodeConfig, NamedVm};

    const PROBE: &str = r"
-module(drain_probe).
-export([drain/1, late/0]).

%% The draining process stays, for late/0 to look in its mailbox.
drain(Target) ->
    Caller = self(),
    Drainer = spawn(fun() ->
        Caller ! {drained, dreamvm_grain:drain(Target)},
        receive {late, From} -> ok end,
        Late = receive {'$dreamvm_grain_reply', _, _} -> true after 0 -> false end,
        From ! {late, Late}
    end),
    persistent_term:put(?MODULE, Drainer),
    receive {drained, Result} -> Result end.

late() ->
    persistent_term:get(?MODULE) ! {late, self()},
    receive {late, Late} -> Late end.
";

    /// `drain/1` gives up while a grain it moves still runs a turn. The move goes on, and its
    /// answer does not reach the caller's mailbox afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_timed_out_drain_leaves_no_late_message() {
        let probe = crate::grain_beam::test_vm::compile_probe("drain_probe", PROBE);
        let epmd = EpmdLease::start(EpmdStrategy::Private, ([127, 0, 0, 1], 0).into())
            .await
            .expect("EPMD");
        let names = ["drain_a@127.0.0.1", "drain_b@127.0.0.1"]
            .map(|name| NodeName::parse(name).expect("name"));
        let mut vms = Vec::new();
        for name in &names {
            let node = NamedNodeConfig::new(name.clone(), "drain-cookie")
                .epmd(EpmdStrategy::External, epmd.address());
            let vm = NamedVm::start(VmConfig::new().with_beam_bytes(probe.clone()), node)
                .await
                .expect("start vm");
            vms.push(vm);
        }
        assert!(vms[0].connect(&names[1]).await.expect("connect"));
        let store = Arc::new(InMemoryGrainStore::new());
        for vm in &vms {
            vm.node()
                .grain_host()
                .register_grain::<Held<2>>(store.clone())
                .expect("register");
            vm.node()
                .enable_grain_cluster(Arc::clone(vm.core_node()), names.iter().cloned())
                .await
                .expect("cluster");
        }
        for vm in &vms {
            let _ = vm
                .node()
                .grain_host()
                .refresh_connected_ring_members()
                .await;
        }

        // The node a grain starts on depends on its key.
        let mut held = None;
        for id in 0..100 {
            let host = vms[0].node().grain_host();
            let grain = host.grain::<Held<2>>(&id.to_string()).expect("ref");
            let key = grain.key().clone();
            let call = tokio::spawn(async move { grain.call(1).await });
            STARTED[2].acquire().await.expect("open").forget();
            if host.slots.is_live_resident(&key) {
                held = Some((host, key, call));
                break;
            }
            RELEASED[2].add_permits(1);
            assert_eq!(call.await.expect("join"), Ok(1));
        }
        let (host, key, call) = held.expect("a grain on the first node");

        let (error, reason): (Atom, Atom) = vms[0]
            .node()
            .eval("drain_probe", "drain", vec![names[1].as_atom()], HANG)
            .await
            .expect("drain");
        assert_eq!((error.as_str(), reason.as_str()), ("error", "timeout"));

        RELEASED[2].add_permits(1);
        assert_eq!(call.await.expect("join"), Ok(1));
        tokio::time::timeout(HANG, async {
            while host.slots.is_live_resident(&key) || host.info().active_grains > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the move goes on");
        // A second drain finds nothing to move, so its answer follows the first one's.
        assert_eq!(host.drain_local_grains_to(&names[1]).await, Ok(0));
        let late: bool = vms[0]
            .node()
            .eval("drain_probe", "late", Vec::<i64>::new(), HANG)
            .await
            .expect("late");
        assert!(!late, "the drain's answer arrived after its timeout");
        for vm in vms {
            let _ = vm.stop().await.expect("stop");
        }
    }
}
