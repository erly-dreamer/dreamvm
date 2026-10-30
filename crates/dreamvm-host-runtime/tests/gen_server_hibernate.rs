//! Hibernation behavior for Rust services on the default process home.
//!
//! # What these tests cover
//!
//! Hibernation for a native process is NOT about the BEAM heap. A native pid's
//! messages are `off_heap`, so its BEAM-side heap holds nothing to sweep --
//! there is no BEAM-side memory for a hibernate to reclaim (that is pinned by
//! `dreamvm-sched`'s `native_host_heap_residency`). What an idle native service
//! holds is its RUST state, and no BEAM-level hibernate has ever been able to
//! reach it.
//!
//! After an idle stretch, the service trades its working state for a smaller
//! dormant state. The cache below increments a counter from `Drop`, which proves
//! the working allocation was released before the next message rebuilds it.
//! Tests exercise both the scheduler-level seam and the public `ServiceSpec`
//! path.

#![cfg(feature = "beam")]

mod common;

use dreamvm_host_runtime::ServiceContext as SvcCtx;

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, GenServer, Hibernate};
use dreamvm_host_runtime::{
    CallError, HandleCall, HibernateAfter, NoMessage, SchedulerRuntime, ServiceSpec,
    TypedCallReply, TypedGenServer, TypedHibernate, spawn_hibernating_gen_server,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, EncodeContext, OwnedTerm};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::Scheduler;
use dreamvm_term::{BuiltTerm, Pid as DreamPid, Ref as DreamRef, RegionSetTermBuildRejection};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::runtime::Runtime;

type CounterPair = (Arc<AtomicUsize>, Arc<AtomicUsize>);
static NEXT_COUNTER_ID: AtomicI32 = AtomicI32::new(1);
static COUNTER_REGISTRY: std::sync::Mutex<std::collections::BTreeMap<i32, CounterPair>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn register_counters(drops: Arc<AtomicUsize>, resumes: Arc<AtomicUsize>) -> EtfTerm {
    let id = NEXT_COUNTER_ID.fetch_add(1, Ordering::SeqCst);
    COUNTER_REGISTRY
        .lock()
        .unwrap()
        .insert(id, (drops, resumes));
    EtfTerm::Integer(id)
}

fn take_counters(args: &EtfTerm) -> CounterPair {
    let EtfTerm::Integer(id) = args else {
        panic!("expected integer counter id in Cached init args, got {args:?}");
    };
    COUNTER_REGISTRY
        .lock()
        .unwrap()
        .remove(id)
        .expect("test counters must be registered before service init")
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
    drops: Arc<AtomicUsize>,
}

impl Cache {
    fn build(drops: Arc<AtomicUsize>) -> Self {
        Self {
            _bytes: vec![7u8; 4 * 1024 * 1024],
            drops,
        }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

/// The working state: the durable core (`count`) plus the reconstructible cache.
struct Working {
    count: i64,
    _cache: Cache,
    drops: Arc<AtomicUsize>,
    resumes: Arc<AtomicUsize>,
}

/// The dormant state keeps only the durable counter.
struct Dormant {
    count: i64,
    drops: Arc<AtomicUsize>,
    resumes: Arc<AtomicUsize>,
}

struct Cached;

impl GenServer for Cached {
    type State = Working;

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        let (drops, resumes) = take_counters(&args);
        Ok(Working {
            count: 0,
            _cache: Cache::build(drops.clone()),
            drops,
            resumes,
        })
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        match &call.request {
            EtfTerm::Atom(a) if a.as_str() == "bump" => {
                let next = Working {
                    count: state.count + 1,
                    _cache: state._cache,
                    drops: state.drops,
                    resumes: state.resumes,
                };
                call.reply(EtfTerm::Integer(next.count as i32), next)
            }
            _ => call.reply(EtfTerm::Atom(Atom::known("badreq")), state),
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

impl Hibernate for Cached {
    type Dormant = Dormant;

    /// Shed the cache; keep the count. Dropping `Working` here is what frees the
    /// 4 MiB -- and what fires `drops`.
    fn hibernate(state: Self::State) -> Self::Dormant {
        Dormant {
            count: state.count,
            drops: state.drops,
            resumes: state.resumes,
        }
    }

    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
        dormant.resumes.fetch_add(1, Ordering::SeqCst);
        Ok(Working {
            count: dormant.count,
            _cache: Cache::build(dormant.drops.clone()),
            drops: dormant.drops,
            resumes: dormant.resumes,
        })
    }
}

// Scheduler-level call helpers.

fn spawn_caller(sched: &mut Scheduler) -> DreamPid {
    sched.test_admit_resident(SpawnOpts::default())
}

/// Enqueue the exact `{'$gen_call', {From, Mref}, Req}` wire term that
/// `gen_server:call` emits.
fn send_gen_call(
    sched: &mut Scheduler,
    server: &DreamPid,
    caller: &DreamPid,
    mref: &DreamRef,
    request: EtfTerm,
) {
    let call = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("$gen_call")),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller.to_erly()),
            EtfTerm::Reference(mref.to_erly()),
        ]),
        request,
    ]);
    let source =
        dreamvm_node_substrate::SelectedHostSendSource::from_etf(&call, sched.vm_identity_domain())
            .expect("classify gen_call in the receiving VM");
    sched
        .host_op_sender()
        .send_selected_host_source(
            server.clone(),
            dreamvm_node_substrate::SendDest::LocalPid(server.clone()),
            source,
        )
        .expect("the gen_call must enqueue into the server's mailbox");
}

fn poll_for_reply(
    sched: &mut Scheduler,
    caller: &DreamPid,
    mref: &DreamRef,
    tries: usize,
) -> EtfTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        match sched.test_take_mailbox_message(caller) {
            Ok(Some(message)) => {
                let reply = dreamvm_etf::owned_to_etf(message)
                    .expect("project the exact tagged gen_call reply");
                let EtfTerm::Tuple(pair) = &reply else {
                    panic!("reply must be a tagged pair");
                };
                assert_eq!(pair.len(), 2, "reply must be a tagged pair");
                assert!(
                    matches!(&pair[0], EtfTerm::Reference(reference) if *reference == mref.to_erly()),
                    "reply must retain its exact call reference"
                );
                return pair[1].clone();
            }
            Ok(None)
            | Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
            )) => {}
            Err(error) => panic!("caller mailbox remains available: {error:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("reply never reached the caller within {tries} slots");
}

fn call_int(sched: &mut Scheduler, server: &DreamPid, request: &str, seq: u32) -> i64 {
    call_term_int(sched, server, EtfTerm::Atom(atom(request)), seq)
}

fn call_term_int(sched: &mut Scheduler, server: &DreamPid, request: EtfTerm, seq: u32) -> i64 {
    let caller = spawn_caller(sched);
    let mref = sched
        .vm_identity_domain()
        .mint_ref([seq, 0, 0])
        .expect("valid test ref");
    send_gen_call(sched, server, &caller, &mref, request);
    match poll_for_reply(sched, &caller, &mref, 400) {
        EtfTerm::SmallInteger(n) => i64::from(n),
        EtfTerm::Integer(n) => i64::from(n),
        other => panic!("expected an integer reply, got {other:?}"),
    }
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct BumpAndHibernate {
    amount: i64,
}

struct RawBump;

impl Encode for RawBump {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        atom("bump").encode(context)
    }
}

impl Request for RawBump {
    type Reply = i64;
}

struct TypedCached {
    count: i64,
    _cache: Cache,
    drops: Arc<AtomicUsize>,
    resumes: Arc<AtomicUsize>,
}

impl TypedGenServer for TypedCached {
    type Calls = BumpAndHibernate;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<BumpAndHibernate> for TypedCached {
    fn handle_call(
        &mut self,
        request: BumpAndHibernate,
        _: &mut SvcCtx<'_>,
    ) -> TypedCallReply<i64, Self> {
        self.count += request.amount;
        TypedCallReply::ReplyHibernate(self.count)
    }
}

impl TypedHibernate for TypedCached {
    type Dormant = Dormant;

    fn hibernate(self) -> Self::Dormant {
        Dormant {
            count: self.count,
            drops: self.drops,
            resumes: self.resumes,
        }
    }

    fn resume(dormant: Self::Dormant) -> Result<Self, OwnedTerm> {
        dormant.resumes.fetch_add(1, Ordering::SeqCst);
        Ok(Self {
            count: dormant.count,
            _cache: Cache::build(dormant.drops.clone()),
            drops: dormant.drops,
            resumes: dormant.resumes,
        })
    }
}

struct FailingResume {
    hibernated: std::sync::mpsc::Sender<()>,
}

impl TypedGenServer for FailingResume {
    type Calls = BumpAndHibernate;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<BumpAndHibernate> for FailingResume {
    fn handle_call(
        &mut self,
        request: BumpAndHibernate,
        _: &mut SvcCtx<'_>,
    ) -> TypedCallReply<i64, Self> {
        TypedCallReply::ReplyHibernate(request.amount)
    }
}

impl TypedHibernate for FailingResume {
    type Dormant = ();

    fn hibernate(self) -> Self::Dormant {
        self.hibernated
            .send(())
            .expect("hibernation receiver lives");
    }

    fn resume(_dormant: Self::Dormant) -> Result<Self, OwnedTerm> {
        Err(OwnedTerm::portable_atom(atom("resume_failed")))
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

/// An idle service releases its cache and retains durable state across resume.
#[test]
fn an_idle_service_sheds_its_working_set_and_serves_the_next_call_from_a_rebuilt_one() {
    let drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let args = register_counters(drops.clone(), resumes.clone());

    let rt = runtime();
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let server = spawn_hibernating_gen_server::<Cached>(
        &mut sched,
        atom("cached_service"),
        args,
        rt.handle(),
        HibernateAfter::After(Duration::from_millis(60)),
    )
    .expect("the hibernating service must start");

    // The first call uses the initial working state.
    assert_eq!(call_int(&mut sched, &server, "bump", 1), 1);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        0,
        "a busy service must not hibernate"
    );

    // Leave the service idle past its 60ms hibernation deadline.
    idle_for(&mut sched, 400);

    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "hibernation must drop the working cache"
    );
    assert_eq!(
        resumes.load(Ordering::SeqCst),
        0,
        "nothing has woken it yet"
    );

    // The next call rebuilds the cache and continues from the retained count.
    assert_eq!(
        call_int(&mut sched, &server, "bump", 2),
        2,
        "the dormant state must retain the count"
    );
    assert_eq!(
        resumes.load(Ordering::SeqCst),
        1,
        "the wake must have rebuilt the working set exactly once"
    );
}

/// `HibernateAfter::Never` keeps the working state across idle periods.
#[test]
fn hibernate_after_never_means_never() {
    let drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let args = register_counters(drops.clone(), resumes.clone());

    let rt = runtime();
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let server = spawn_hibernating_gen_server::<Cached>(
        &mut sched,
        atom("never_service"),
        args,
        rt.handle(),
        HibernateAfter::Never,
    )
    .expect("the service must start");

    assert_eq!(call_int(&mut sched, &server, "bump", 1), 1);
    idle_for(&mut sched, 300);

    assert_eq!(
        drops.load(Ordering::SeqCst),
        0,
        "HibernateAfter::Never must never hibernate, however long the service idles"
    );
    assert_eq!(call_int(&mut sched, &server, "bump", 2), 2);
    assert_eq!(
        resumes.load(Ordering::SeqCst),
        0,
        "a service that never slept never resumes"
    );
}

/// A typed callback can request hibernation directly. The action uses the same
/// dormant representation as idle hibernation, but does not require an idle
/// deadline.
#[test]
fn typed_reply_hibernates_immediately_and_wakes_on_the_next_call() {
    let drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));

    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let server = {
        let drops = drops.clone();
        let resumes = resumes.clone();
        vm.node()
            .spawn_service_blocking(ServiceSpec::hibernating_typed(
                move || TypedCached {
                    count: 0,
                    _cache: Cache::build(drops.clone()),
                    drops: drops.clone(),
                    resumes: resumes.clone(),
                },
                HibernateAfter::Never,
            ))
            .expect("the typed hibernating service must start")
    };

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
        drops.load(Ordering::SeqCst),
        1,
        "the callback-requested action must release the working cache"
    );
    assert_eq!(resumes.load(Ordering::SeqCst), 0);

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
    assert_eq!(resumes.load(Ordering::SeqCst), 1);
}

#[test]
fn named_hibernating_typed_service_is_reachable_through_the_registry() {
    let drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));

    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    vm.node()
        .spawn_service_blocking(
            ServiceSpec::hibernating_typed(
                move || TypedCached {
                    count: 0,
                    _cache: Cache::build(drops.clone()),
                    drops: drops.clone(),
                    resumes: resumes.clone(),
                },
                HibernateAfter::Never,
            )
            .registered(atom("typed_cached_service")),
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
fn raw_hibernating_services_start_through_node() {
    let drops = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let args = register_counters(drops.clone(), resumes.clone());

    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let anonymous = vm
        .node()
        .spawn_service_blocking(ServiceSpec::hibernating_gen_server::<Cached>(
            args,
            HibernateAfter::After(Duration::from_millis(40)),
        ))
        .expect("start anonymous raw hibernating service");

    assert_eq!(
        anonymous
            .call_blocking(RawBump, Duration::from_secs(2))
            .expect("call anonymous raw service"),
        1
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        anonymous
            .call_blocking(RawBump, Duration::from_secs(2))
            .expect("wake anonymous raw service"),
        2
    );
    assert_eq!(resumes.load(Ordering::SeqCst), 1);

    let named_drops = Arc::new(AtomicUsize::new(0));
    let named_resumes = Arc::new(AtomicUsize::new(0));
    let named_args = register_counters(named_drops.clone(), named_resumes.clone());

    vm.node()
        .spawn_service_blocking(
            ServiceSpec::hibernating_gen_server::<Cached>(named_args, HibernateAfter::Never)
                .registered(atom("raw_cached_service")),
        )
        .expect("start named raw hibernating service");
    let count: i64 = vm
        .node()
        .call_blocking(atom("raw_cached_service"), RawBump, Duration::from_secs(2))
        .expect("call named raw service");
    assert_eq!(count, 1);
}

#[test]
fn typed_resume_failure_preserves_its_owned_exit_reason() {
    let (hibernated, hibernation) = std::sync::mpsc::channel();
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let server = vm
        .node()
        .spawn_service_blocking(ServiceSpec::hibernating_typed(
            move || FailingResume {
                hibernated: hibernated.clone(),
            },
            HibernateAfter::Never,
        ))
        .expect("the failing-resume service must start");

    assert_eq!(
        server
            .call_blocking(BumpAndHibernate { amount: 7 }, Duration::from_secs(2),)
            .expect("the first call replies before hibernating"),
        7
    );
    // A queued request can be served before hibernation, so wait for the
    // hibernation callback before sending the wakeup request.
    hibernation
        .recv_timeout(Duration::from_secs(2))
        .expect("the service must hibernate after its first reply");
    let result = server.call_blocking(BumpAndHibernate { amount: 1 }, Duration::from_secs(2));
    assert!(
        matches!(
            &result,
            Err(CallError::ServerDown(reason))
                if reason.as_portable_atom().is_some_and(|reason| reason.as_str() == "resume_failed")
        ),
        "expected resume_failed, got {result:?}"
    );
}
