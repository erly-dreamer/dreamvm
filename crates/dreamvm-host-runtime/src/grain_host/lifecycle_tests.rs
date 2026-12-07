//! Queue limits, control requests and `drain/1` timeouts, seen from inside the host.

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::Ordering;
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
    type Cast = ();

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

/// A stateless synchronous grain.
struct Worker;

impl SyncGrainSpec for Worker {
    const GRAIN_TYPE: &'static str = "sync_worker";
    const OPTIONS: GrainOptions = GrainOptions::stateless_worker(1);

    type Key = String;
    type State = ();
    type Call = ();
    type Reply = ();
    type Cast = ();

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
    type Cast = ();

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
    type Cast = ();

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
            vm.stop().await.expect("stop");
        }
    }
}
