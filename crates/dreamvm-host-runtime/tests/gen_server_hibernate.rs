//! v0.8 F1 proof: a Rust service on the default home sheds its working set when
//! idle, and serves the next call from a rebuilt one.
//!
//! # What is actually being proven
//!
//! Hibernation for a native process is NOT about the BEAM heap. A native pid's
//! messages are `off_heap`, so its BEAM-side heap holds nothing to sweep --
//! there is no BEAM-side memory for a hibernate to reclaim (that is pinned by
//! `dreamvm-sched`'s `native_host_heap_residency`). What an idle native service
//! holds is its RUST state, and no BEAM-level hibernate has ever been able to
//! reach it.
//!
//! So the contract under test is the one that matters: after an idle stretch the
//! working state is traded for a dormant one and DROPPED -- the allocations
//! behind it genuinely freed -- and the next message rebuilds it. The service
//! below holds a multi-megabyte cache precisely so "was it really dropped" is a
//! question with a real answer: the cache carries a `Drop` impl that fires a
//! counter, so the assertion is on the destructor running, not on a flag the
//! callback set about itself.
//!
//! Nothing is mocked: a real `Scheduler`, the real `spawn_hibernating_gen_server`
//! install path, a real tokio runtime, the real `erly-genserver-core` dispatch.

#![cfg(feature = "beam")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    CallError, HandleCall, Hibernate, HibernateAfter, NoMessage, SchedulerRuntime, TypedCallReply,
    TypedGenServer, TypedHibernate, spawn_hibernating_gen_server,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, ReprView, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

/// Fires when the working set's cache is dropped. The ONLY honest way to ask
/// "did hibernate really free it" -- a callback cannot be trusted to report on
/// its own destruction.
static CACHE_DROPS: AtomicUsize = AtomicUsize::new(0);
/// Fires when a dormant state is rebuilt into a working one.
static RESUMES: AtomicUsize = AtomicUsize::new(0);

fn exclusive_counters() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

// ===========================================================================
// The service: a counter with an expensive cache hanging off it.
// ===========================================================================

/// The expensive part of the working set -- the thing an idle server has no
/// business holding. Its `Drop` is the test's instrument.
struct Cache {
    _bytes: Vec<u8>,
}

impl Cache {
    fn build() -> Self {
        Self {
            _bytes: vec![7u8; 4 * 1024 * 1024],
        }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        CACHE_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

/// The working state: the durable core (`count`) plus the reconstructible cache.
struct Working {
    count: i64,
    _cache: Cache,
}

/// The dormant state: the durable core, and nothing else. This is the whole
/// point -- what survives the sleep is what could not be rebuilt.
struct Dormant {
    count: i64,
}

struct Cached;

impl GenServer for Cached {
    type State = Working;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(Working {
            count: 0,
            _cache: Cache::build(),
        })
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        match &envelope.request {
            EtfTerm::Atom(a) if a.as_str() == "bump" => {
                let next = Working {
                    count: state.count + 1,
                    _cache: state._cache,
                };
                CallReply::Reply {
                    reply_term: EtfTerm::Integer(next.count as i32),
                    state: next,
                }
            }
            _ => CallReply::Reply {
                reply_term: EtfTerm::Atom(Atom::known("badreq")),
                state,
            },
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

impl Hibernate for Cached {
    type Dormant = Dormant;

    /// Shed the cache; keep the count. Dropping `Working` here is what frees the
    /// 4 MiB -- and what fires `CACHE_DROPS`.
    fn hibernate(state: Self::State) -> Self::Dormant {
        Dormant { count: state.count }
    }

    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
        RESUMES.fetch_add(1, Ordering::SeqCst);
        Ok(Working {
            count: dormant.count,
            _cache: Cache::build(),
        })
    }
}

// ===========================================================================
// Harness (the same construction the C1 round-trip uses).
// ===========================================================================

fn spawn_caller(sched: &mut Scheduler) -> ErlPid {
    sched.process_table_mut().spawn(SpawnOpts::default())
}

/// Enqueue the exact `{'$gen_call', {From, Mref}, Req}` wire term that
/// `gen_server:call` emits.
fn send_gen_call(
    sched: &mut Scheduler,
    server: &ErlPid,
    caller: &ErlPid,
    mref: &ErlRef,
    request: DreamTerm,
) {
    let envelope = DreamTerm::tuple(vec![
        DreamTerm::atom_indexed(AtomIndex::pack(atom("$gen_call"), 0, 0)),
        DreamTerm::tuple(vec![
            DreamTerm::pid(dreamvm_term::Pid::new(caller.clone())),
            DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
        ]),
        request,
    ]);
    assert!(
        sched.process_table_mut().send(server, envelope),
        "the gen_call envelope must enqueue into the server's mailbox"
    );
}

fn poll_for_reply(
    sched: &mut Scheduler,
    caller: &ErlPid,
    mref: &ErlRef,
    tries: usize,
) -> DreamTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        let proc = sched
            .process_table_mut()
            .get_mut(caller)
            .expect("caller alive");
        if let dreamvm_mailbox::RecvResult::Consumed(msg) = proc.inbox.try_receive(|t| {
            matches!(t.view(), ReprView::Tuple(p) if p.len() == 2
                && matches!(p[0].view(), ReprView::Ref(r) if r.inner() == mref))
        }) {
            let ReprView::Tuple(pair) = msg.view() else {
                unreachable!("matched a 2-tuple")
            };
            return pair[1].clone();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("reply never reached the caller within {tries} slots");
}

fn call_int(sched: &mut Scheduler, server: &ErlPid, request: &str, seq: u32) -> i64 {
    call_term_int(
        sched,
        server,
        DreamTerm::atom_indexed(AtomIndex::pack(atom(request), 0, 0)),
        seq,
    )
}

fn call_term_int(sched: &mut Scheduler, server: &ErlPid, request: DreamTerm, seq: u32) -> i64 {
    let caller = spawn_caller(sched);
    let mref = ErlRef::new(atom(NODE), 0, &[seq, 0, 0]).expect("ref");
    send_gen_call(sched, server, &caller, &mref, request);
    match poll_for_reply(sched, &caller, &mref, 400).view() {
        ReprView::Int(n) => n,
        other => panic!("expected an integer reply, got {other:?}"),
    }
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct BumpAndHibernate {
    amount: i64,
}

struct TypedCached {
    count: i64,
    _cache: Cache,
}

impl TypedGenServer for TypedCached {
    type Calls = BumpAndHibernate;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<BumpAndHibernate> for TypedCached {
    fn handle_call(&mut self, request: BumpAndHibernate) -> TypedCallReply<i64> {
        self.count += request.amount;
        TypedCallReply::ReplyHibernate(self.count)
    }
}

impl TypedHibernate for TypedCached {
    type Dormant = Dormant;

    fn hibernate(self) -> Self::Dormant {
        Dormant { count: self.count }
    }

    fn resume(dormant: Self::Dormant) -> Result<Self, OwnedTerm> {
        RESUMES.fetch_add(1, Ordering::SeqCst);
        Ok(Self {
            count: dormant.count,
            _cache: Cache::build(),
        })
    }
}

struct FailingResume;

impl TypedGenServer for FailingResume {
    type Calls = BumpAndHibernate;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<BumpAndHibernate> for FailingResume {
    fn handle_call(&mut self, request: BumpAndHibernate) -> TypedCallReply<i64> {
        TypedCallReply::ReplyHibernate(request.amount)
    }
}

impl TypedHibernate for FailingResume {
    type Dormant = ();

    fn hibernate(self) -> Self::Dormant {}

    fn resume(_dormant: Self::Dormant) -> Result<Self, OwnedTerm> {
        Err(OwnedTerm::encode_owned(atom("resume_failed")))
    }
}

/// Keep the scheduler turning for `ms`, so the drive task's idle deadline can
/// actually elapse (the drive task lives on tokio; `run_one` is what pumps the
/// scheduler side).
fn idle_for(sched: &mut Scheduler, ms: u64) {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    while std::time::Instant::now() < deadline {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ===========================================================================
// The proofs.
// ===========================================================================

/// The whole contract in one run: the service answers a call, goes quiet, sheds
/// its cache (destructor fires), and then answers the NEXT call correctly from a
/// rebuilt working set -- with its durable state (the count) carried across the
/// sleep intact.
///
/// The count is the load-bearing assertion. A hibernate that dropped the cache
/// but lost the count would be a memory optimisation that ate the server's
/// state; a hibernate that kept the count but never dropped the cache would be
/// a no-op wearing a costume. Both are excluded here.
#[test]
fn an_idle_service_sheds_its_working_set_and_serves_the_next_call_from_a_rebuilt_one() {
    let _counters = exclusive_counters();
    CACHE_DROPS.store(0, Ordering::SeqCst);
    RESUMES.store(0, Ordering::SeqCst);

    let rt = runtime();
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let server = spawn_hibernating_gen_server::<Cached>(
        &mut sched,
        atom("cached_service"),
        EtfTerm::Nil,
        rt.handle(),
        HibernateAfter::After(Duration::from_millis(60)),
    )
    .expect("the hibernating service must start");

    // Warm: one call, served from the initial working set. Nothing has slept.
    assert_eq!(call_int(&mut sched, &server, "bump", 1), 1);
    assert_eq!(
        CACHE_DROPS.load(Ordering::SeqCst),
        0,
        "a busy service must not hibernate"
    );

    // Go quiet, well past the 60ms idle deadline.
    idle_for(&mut sched, 400);

    assert_eq!(
        CACHE_DROPS.load(Ordering::SeqCst),
        1,
        "an idle service must SHED its working set -- the cache's destructor must \
         have run, which is the only evidence that the memory was actually freed \
         (a `Dormant` that merely re-wrapped the same `Working` would leave this at 0)"
    );
    assert_eq!(
        RESUMES.load(Ordering::SeqCst),
        0,
        "nothing has woken it yet"
    );

    // The next call must be served correctly from a REBUILT working set, and the
    // durable state must have survived the sleep: 1 + 1 == 2, not 1 (state lost)
    // and not an error (server wedged).
    assert_eq!(
        call_int(&mut sched, &server, "bump", 2),
        2,
        "the dormant state's count must survive the hibernation and the rebuilt \
         working set must serve the call"
    );
    assert_eq!(
        RESUMES.load(Ordering::SeqCst),
        1,
        "the wake must have rebuilt the working set exactly once"
    );
}

/// `HibernateAfter::Never` is a real answer, not a placeholder: the service runs
/// exactly as `spawn_gen_server` would, and never sheds anything however long it
/// sits. (OTP's own default for `hibernate_after`.) This is what lets a caller
/// plumb the policy straight through from config without branching.
#[test]
fn hibernate_after_never_means_never() {
    let _counters = exclusive_counters();
    CACHE_DROPS.store(0, Ordering::SeqCst);
    RESUMES.store(0, Ordering::SeqCst);

    let rt = runtime();
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let server = spawn_hibernating_gen_server::<Cached>(
        &mut sched,
        atom("never_service"),
        EtfTerm::Nil,
        rt.handle(),
        HibernateAfter::Never,
    )
    .expect("the service must start");

    assert_eq!(call_int(&mut sched, &server, "bump", 1), 1);
    idle_for(&mut sched, 300);

    assert_eq!(
        CACHE_DROPS.load(Ordering::SeqCst),
        0,
        "HibernateAfter::Never must never hibernate, however long the service idles"
    );
    assert_eq!(call_int(&mut sched, &server, "bump", 2), 2);
    assert_eq!(
        RESUMES.load(Ordering::SeqCst),
        0,
        "a service that never slept never resumes"
    );
}

/// A typed callback can request hibernation directly. The action uses the same
/// dormant representation as idle hibernation, but does not require an idle
/// deadline.
#[test]
fn typed_reply_hibernates_immediately_and_wakes_on_the_next_call() {
    let _counters = exclusive_counters();
    CACHE_DROPS.store(0, Ordering::SeqCst);
    RESUMES.store(0, Ordering::SeqCst);

    let sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let vm = SchedulerRuntime::spawn(sched);
    let server = vm
        .node()
        .spawn_hibernating_typed_gen_server_blocking(
            TypedCached {
                count: 0,
                _cache: Cache::build(),
            },
            HibernateAfter::Never,
        )
        .expect("the typed hibernating service must start");

    assert_eq!(
        server
            .call_blocking(
                BumpAndHibernate { amount: 2 },
                std::time::Duration::from_secs(2),
            )
            .expect("the first typed call must reply"),
        2
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        CACHE_DROPS.load(Ordering::SeqCst),
        1,
        "the callback-requested action must release the working cache"
    );
    assert_eq!(RESUMES.load(Ordering::SeqCst), 0);

    assert_eq!(
        server
            .call_blocking(
                BumpAndHibernate { amount: 3 },
                std::time::Duration::from_secs(2),
            )
            .expect("the waking typed call must reply"),
        5,
        "the next call must wake the service with its durable state intact"
    );
    assert_eq!(RESUMES.load(Ordering::SeqCst), 1);
}

#[test]
fn named_hibernating_typed_service_is_reachable_through_the_registry() {
    let _counters = exclusive_counters();
    let sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let vm = SchedulerRuntime::spawn(sched);

    vm.node()
        .spawn_named_hibernating_typed_gen_server_blocking(
            atom("typed_cached_service"),
            TypedCached {
                count: 0,
                _cache: Cache::build(),
            },
            HibernateAfter::Never,
        )
        .expect("the named hibernating service must start");

    let count: i64 = vm
        .node()
        .call_blocking(
            atom("typed_cached_service"),
            BumpAndHibernate { amount: 4 },
            Duration::from_secs(2),
        )
        .expect("the registered name must reach the service");
    assert_eq!(count, 4);
}

#[test]
fn typed_resume_failure_preserves_its_owned_exit_reason() {
    let sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let vm = SchedulerRuntime::spawn(sched);
    let server = vm
        .node()
        .spawn_hibernating_typed_gen_server_blocking(FailingResume, HibernateAfter::Never)
        .expect("the failing-resume service must start");

    assert_eq!(
        server
            .call_blocking(BumpAndHibernate { amount: 7 }, Duration::from_secs(2),)
            .expect("the first call replies before hibernating"),
        7
    );
    let result = server.call_blocking(BumpAndHibernate { amount: 1 }, Duration::from_secs(2));
    assert!(matches!(
        result,
        Err(CallError::ServerDown(reason))
            if reason.decode::<Atom>().is_ok_and(|reason| reason.as_str() == "resume_failed")
    ));
}
