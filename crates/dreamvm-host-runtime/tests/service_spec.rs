//! Public `ServiceSpec` lifecycle and policy coverage.

use dreamvm_host_runtime::ServiceContext as SvcCtx;

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::CallError;
use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, GenServer, Hibernate};
use dreamvm_host_runtime::{
    Child, HandleCall, HibernateAfter, NoMessage, PendingWorkLimit, PendingWorkLimits, RestartType,
    SchedulerRuntime, ServiceSpec, ServiceStart, SpawnError, SpecError, SupervisorChildStartError,
    SupervisorChildStatus, SupervisorSpec, SupervisorStartError, TypedCallReply, TypedGenServer,
    TypedHibernate, calls,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{
    Bytes, Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
    OwnedTerm,
};
#[cfg(feature = "beam")]
use dreamvm_nif::{Resource, resource};
use dreamvm_sched::Scheduler;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(2);

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn decode_owned<T: Decode>(source: OwnedTerm) -> T {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        session = match session.resume(256) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve owned source cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode the exact owned result"),
        };
    }
}

fn runtime() -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();
    SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts")
}

fn limits(messages: u64, signals: u64) -> PendingWorkLimits {
    PendingWorkLimits::new()
        .with_pending_messages(PendingWorkLimit::new(messages).expect("valid message limit"))
        .with_pending_signals(PendingWorkLimit::new(signals).expect("valid signal limit"))
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct InitReason {
    stage: Atom,
    code: i64,
}

#[derive(Debug, Decode, PartialEq, Eq)]
#[term(tuple)]
struct RustPanic {
    message: Bytes,
}

struct IdleService;

impl TypedGenServer for IdleService {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
}

struct RawService;

#[cfg(feature = "beam")]
struct UnadmittedReply;

#[cfg(feature = "beam")]
#[resource(name = "raw_request_conversion_probe")]
struct RequestResource;

#[cfg(feature = "beam")]
#[derive(Clone, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct ResourceRequest {
    resource: Resource<RequestResource>,
}

#[cfg(feature = "beam")]
impl GenServer for UnadmittedReply {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Atom(atom("reply_atom_beyond_cap")), state)
    }

    fn handle_cast(state: Self::State, _message: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _message: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

impl GenServer for RawService {
    type State = i64;

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        match args {
            EtfTerm::Integer(value) => Ok(i64::from(value)),
            other => Err(other),
        }
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(
            EtfTerm::Integer(i32::try_from(state).expect("test state fits")),
            state,
        )
    }

    fn handle_cast(state: Self::State, _message: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _message: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

impl Hibernate for RawService {
    type Dormant = i64;

    fn hibernate(state: Self::State) -> Self::Dormant {
        state
    }

    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
        Ok(dormant)
    }
}

fn assert_init_reason(error: SpawnError, expected: &InitReason) {
    match error {
        SpawnError::InitFailed { reason } => {
            assert_eq!(decode_owned::<InitReason>(reason), *expected)
        }
        other => panic!("expected InitFailed, got {other:?}"),
    }
}

#[cfg(feature = "beam")]
fn admit_service_startup_atoms(scheduler: &Scheduler) {
    // Service admission installs proc_lib diagnostic metadata before running
    // init. Leave the atom-cap refusal for the request or reply under test.
    for name in [
        "$ancestors",
        "$initial_call",
        "dreamvm_native",
        "gen_server",
    ] {
        scheduler
            .atom_table()
            .intern(name)
            .expect("admit service startup metadata before exhausting atom capacity");
    }
}

#[cfg(feature = "beam")]
#[test]
fn raw_immediate_reply_atom_cap_exits_with_system_limit() {
    const CAP: u32 = 5_000;
    let scheduler =
        Scheduler::new(AtomTable::new(CAP), BifTable::new()).expect("qualified test VM clock");
    admit_service_startup_atoms(&scheduler);
    scheduler
        .atom_table()
        .intern("generation")
        .expect("admit the request tag before exhausting reply atom capacity");
    let mut suffix = 0u32;
    while scheduler.atom_table().len() < CAP - 1 {
        scheduler
            .atom_table()
            .intern(&format!("reply_cap_filler_{suffix}"))
            .expect("fill atom table to its last slot");
        suffix += 1;
    }
    let vm = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
    let service = vm
        .node()
        .spawn_service_blocking(
            ServiceSpec::gen_server::<UnadmittedReply>(EtfTerm::Nil)
                .registered(atom("only_admitted_atom")),
        )
        .expect("the registration consumes the one atom-table slot");

    let error = service
        .call_blocking(Generation, TIMEOUT)
        .expect_err("the unadmitted reply atom must stop the service");
    let CallError::ServerDown(reason) = error else {
        panic!("expected a visible server exit, got {error:?}");
    };
    assert_eq!(decode_owned::<Atom>(reason).as_str(), "system_limit");
}

#[cfg(feature = "beam")]
#[test]
fn raw_unadmitted_request_atom_rejects_caller_without_stopping_service() {
    const CAP: u32 = 5_000;
    let scheduler =
        Scheduler::new(AtomTable::new(CAP), BifTable::new()).expect("qualified test VM clock");
    admit_service_startup_atoms(&scheduler);
    let mut suffix = 0u32;
    while scheduler.atom_table().len() < CAP - 1 {
        scheduler
            .atom_table()
            .intern(&format!("request_cap_filler_{suffix}"))
            .expect("leave only the registration atom slot");
        suffix += 1;
    }
    let vm = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
    let service = vm
        .node()
        .spawn_service_blocking(
            ServiceSpec::gen_server::<UnadmittedReply>(EtfTerm::Nil)
                .registered(atom("only_admitted_atom")),
        )
        .expect("the registration consumes the last atom-table slot");

    // Generation encodes as {generation}; its tag was deliberately not admitted.
    let error = service
        .call_blocking(Generation, TIMEOUT)
        .expect_err("the request cannot enter the service mailbox");
    let CallError::ServerDown(reason) = error else {
        panic!("expected a caller-visible refusal, got {error:?}");
    };
    assert_eq!(decode_owned::<Atom>(reason).as_str(), "system_limit");
    // This callback would publish another unadmitted atom and stop the service.
    // A live target therefore also proves that the callback did not execute.
    assert!(
        service
            .summary_blocking()
            .expect("the VM answers the target query")
            .is_some()
    );
}

#[cfg(feature = "beam")]
#[test]
fn raw_unrepresentable_call_request_exits_instead_of_reaching_handle_info() {
    let vm = runtime();
    let service = vm
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<RawService>(EtfTerm::Integer(0)))
        .expect("start raw service");

    let error = service
        .call_blocking(
            ResourceRequest {
                resource: Resource::new(RequestResource),
            },
            TIMEOUT,
        )
        .expect_err("resources cannot cross the raw ETF callback boundary");
    let CallError::ServerDown(reason) = error else {
        panic!("expected a visible server exit, got {error:?}");
    };
    let (tag, detail): (Atom, Bytes) = decode_owned(reason);
    assert_eq!(tag.as_str(), "raw_call_conversion_error");
    assert!(
        String::from_utf8_lossy(detail.as_ref())
            .contains("DREAM Resource terms are not ETF-serialisable")
    );
}

#[test]
fn fallible_typed_factories_preserve_the_exact_reason_direct_and_supervised() {
    let vm = runtime();
    let direct_reason = InitReason {
        stage: atom("direct"),
        code: 41,
    };
    let expected = direct_reason.clone();
    let error = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(move || {
            Err::<IdleService, _>(direct_reason.clone())
        }))
        .expect_err("direct fallible factory must reject startup");
    assert_init_reason(error, &expected);

    let supervised_reason = InitReason {
        stage: atom("supervised"),
        code: 42,
    };
    let expected = supervised_reason.clone();
    let error = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new().child(Child::service(
            atom("fallible_service"),
            ServiceSpec::typed(move || Err::<IdleService, _>(supervised_reason.clone())),
        )))
        .expect_err("supervised fallible factory must reject startup");
    match error {
        SpecError::StartFailed {
            source:
                SupervisorStartError::InitialChild {
                    id,
                    source:
                        SupervisorChildStartError::Spawn {
                            source: SpawnError::InitFailed { reason },
                        },
                },
        } => {
            assert_eq!(id, atom("fallible_service"));
            assert_eq!(decode_owned::<InitReason>(reason), expected);
        }
        other => panic!("unexpected supervisor error: {other:?}"),
    }
}

#[test]
fn public_service_collision_does_not_invoke_the_factory() {
    let vm = runtime();
    let name = atom("unique_service");
    let _first = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| IdleService).registered(name.clone()))
        .expect("first service owns the name");

    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let error = vm
        .node()
        .spawn_service_blocking(
            ServiceSpec::typed(move || {
                factory_calls.fetch_add(1, Ordering::SeqCst);
                IdleService
            })
            .registered(name),
        )
        .expect_err("the second service must lose the name collision");
    assert!(matches!(error, SpawnError::AlreadyStarted { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn raw_service_constructors_apply_the_same_policy() {
    let vm = runtime();
    let policy = limits(11, 13);
    let plain = vm
        .node()
        .spawn_service_blocking(
            ServiceSpec::gen_server::<RawService>(EtfTerm::Integer(1)).pending_work_limits(policy),
        )
        .expect("start raw service");
    let hibernating = vm
        .node()
        .spawn_service_blocking(
            ServiceSpec::hibernating_gen_server::<RawService>(
                EtfTerm::Integer(2),
                HibernateAfter::Never,
            )
            .pending_work_limits(policy),
        )
        .expect("start hibernating raw service");

    for process in [plain, hibernating] {
        let summary = process
            .summary_blocking()
            .expect("read summary")
            .expect("service alive");
        assert_eq!(summary.pending_message_limit, Some(11));
        assert_eq!(summary.pending_signal_limit, Some(13));
    }
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(u64)]
struct Generation;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(bool)]
struct Restart;

struct RestartingService {
    generation: u64,
    hibernations: Arc<AtomicUsize>,
}

struct DormantService {
    generation: u64,
    hibernations: Arc<AtomicUsize>,
}

impl TypedGenServer for RestartingService {
    type Calls = calls![Generation, Restart];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Generation> for RestartingService {
    fn handle_call(&mut self, _call: Generation, _: &mut SvcCtx<'_>) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(self.generation)
    }
}

impl HandleCall<Restart> for RestartingService {
    fn handle_call(&mut self, _call: Restart, _: &mut SvcCtx<'_>) -> TypedCallReply<bool, Self> {
        TypedCallReply::stop(true, OwnedTerm::portable_atom(atom("restart_requested")))
    }
}

impl TypedHibernate for RestartingService {
    type Dormant = DormantService;

    fn hibernate(self) -> Self::Dormant {
        self.hibernations.fetch_add(1, Ordering::SeqCst);
        DormantService {
            generation: self.generation,
            hibernations: self.hibernations,
        }
    }

    fn resume(dormant: Self::Dormant) -> Result<Self, dreamvm_nif::OwnedTerm> {
        Ok(Self {
            generation: dormant.generation,
            hibernations: dormant.hibernations,
        })
    }
}

fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn supervised_service_restarts_with_fresh_state_and_retains_its_spec() {
    let vm = runtime();
    let starts = Arc::new(AtomicUsize::new(0));
    let hibernations = Arc::new(AtomicUsize::new(0));
    let factory_starts = Arc::clone(&starts);
    let factory_hibernations = Arc::clone(&hibernations);
    let name = atom("restartable_service");
    let policy = limits(7, 9);
    let service = ServiceSpec::hibernating_typed(
        move || RestartingService {
            generation: factory_starts.fetch_add(1, Ordering::SeqCst) as u64 + 1,
            hibernations: Arc::clone(&factory_hibernations),
        },
        HibernateAfter::After(Duration::from_millis(20)),
    )
    .registered(name.clone())
    .pending_work_limits(policy);
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(3, Duration::from_secs(5))
                .child(
                    Child::service(atom("service_slot"), service).restart(RestartType::Permanent),
                ),
        )
        .expect("start service tree");

    wait_until(
        || hibernations.load(Ordering::SeqCst) >= 1,
        "initial hibernation",
    );
    let first_generation: u64 = vm
        .node()
        .call_blocking(name.clone(), Generation, TIMEOUT)
        .expect("wake and call first generation");
    assert_eq!(first_generation, 1);
    let _: bool = vm
        .node()
        .call_blocking(name.clone(), Restart, TIMEOUT)
        .expect("request restart");
    wait_until(|| starts.load(Ordering::SeqCst) >= 2, "replacement factory");

    let replacement = loop {
        let child = supervisor
            .children_blocking()
            .expect("read children")
            .remove(0);
        if let SupervisorChildStatus::Running(process) = child.status
            && process
                .call_blocking(Generation, TIMEOUT)
                .is_ok_and(|generation| generation == 2)
        {
            break process;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let summary = replacement
        .summary_blocking()
        .expect("read summary")
        .expect("replacement alive");
    assert_eq!(summary.registered_name, Some(name));
    assert_eq!(summary.pending_message_limit, Some(7));
    assert_eq!(summary.pending_signal_limit, Some(9));
    wait_until(
        || hibernations.load(Ordering::SeqCst) >= 2,
        "replacement hibernation",
    );
}

struct TerminationPanicService(Arc<AtomicBool>);

impl TypedGenServer for TerminationPanicService {
    type Calls = calls![Generation];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _reason: dreamvm_nif::OwnedTerm, _: &mut SvcCtx<'_>) {
        panic!("resident termination failed");
    }
}

impl HandleCall<Generation> for TerminationPanicService {
    fn handle_call(&mut self, _: Generation, _: &mut SvcCtx<'_>) -> TypedCallReply<u64, Self> {
        // Reaching this callback proves the request's DOWN route is installed.
        self.0.store(true, Ordering::SeqCst);
        TypedCallReply::defer(std::future::pending())
    }
}

#[test]
fn supervisor_policy_is_distinct_from_its_child_service_policy() {
    let vm = runtime();
    let entered = Arc::new(AtomicBool::new(false));
    let factory_entered = Arc::clone(&entered);
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .pending_work_limits(limits(2, 3))
                .child(Child::service(
                    atom("policy_child"),
                    ServiceSpec::typed(move || {
                        TerminationPanicService(Arc::clone(&factory_entered))
                    })
                    .pending_work_limits(limits(5, 7)),
                )),
        )
        .expect("start policy tree");

    let supervisor_summary = supervisor
        .process()
        .summary_blocking()
        .expect("read supervisor")
        .expect("supervisor alive");
    assert_eq!(supervisor_summary.pending_message_limit, Some(2));
    assert_eq!(supervisor_summary.pending_signal_limit, Some(3));

    let child = supervisor
        .children_blocking()
        .expect("read children")
        .remove(0);
    let SupervisorChildStatus::Running(child) = child.status else {
        panic!("child is not running")
    };
    let child_summary = child
        .summary_blocking()
        .expect("read child")
        .expect("child alive");
    assert_eq!(child_summary.pending_message_limit, Some(5));
    assert_eq!(child_summary.pending_signal_limit, Some(7));

    let waiting_call = std::thread::spawn(move || child.call_blocking(Generation, TIMEOUT));
    wait_until(|| entered.load(Ordering::SeqCst), "monitored child call");
    supervisor
        .terminate_child_blocking(atom("policy_child"))
        .expect("terminate the exact resident child");
    let error = waiting_call
        .join()
        .expect("caller thread completes")
        .expect_err("termination panic completes the pending call through DOWN");
    let CallError::ServerDown(reason) = error else {
        panic!("expected panic DOWN, got {error:?}");
    };
    let (kind, message) = decode_owned::<(Atom, Bytes)>(reason);
    assert_eq!(kind, atom("rust_panic"));
    assert_eq!(message.as_slice(), b"resident termination failed");
}

#[test]
fn one_shot_hibernating_service_keeps_its_value_name_and_policy() {
    let vm = runtime();
    let hibernations = Arc::new(AtomicUsize::new(0));
    let name = atom("one_shot_hibernating");
    let service = RestartingService {
        generation: 23,
        hibernations: Arc::clone(&hibernations),
    };
    let process = vm
        .node()
        .spawn_service_once_blocking(
            ServiceStart::hibernating_typed(
                service,
                HibernateAfter::After(Duration::from_millis(20)),
            )
            .registered(name.clone())
            .pending_work_limits(limits(17, 19)),
        )
        .expect("start preconstructed hibernating service");

    wait_until(
        || hibernations.load(Ordering::SeqCst) == 1,
        "one-shot hibernation",
    );
    assert_eq!(
        process
            .call_blocking(Generation, TIMEOUT)
            .expect("wake preconstructed service"),
        23
    );
    let summary = process
        .summary_blocking()
        .expect("read summary")
        .expect("service alive");
    assert_eq!(summary.registered_name, Some(name));
    assert_eq!(summary.pending_message_limit, Some(17));
    assert_eq!(summary.pending_signal_limit, Some(19));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_shot_service_starts_through_the_async_node_path() {
    let vm = runtime();
    let process = vm
        .node()
        .spawn_service_once(ServiceStart::typed(IdleService))
        .await
        .expect("start preconstructed service asynchronously");
    assert!(process.summary().await.expect("read summary").is_some());
}

struct DropTrackedService(Arc<AtomicUsize>);

impl Drop for DropTrackedService {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl TypedGenServer for DropTrackedService {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
}

#[test]
fn one_shot_name_collision_drops_the_unstarted_value_without_leaking_a_process() {
    let vm = runtime();
    let name = atom("occupied_one_shot_name");
    let existing = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| IdleService).registered(name.clone()))
        .expect("occupy registered name");
    let drops = Arc::new(AtomicUsize::new(0));

    let error = vm
        .node()
        .spawn_service_once_blocking(
            ServiceStart::typed(DropTrackedService(Arc::clone(&drops))).registered(name),
        )
        .expect_err("one-shot value cannot replace the registered service");

    assert!(matches!(error, SpawnError::AlreadyStarted { .. }));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(
        existing
            .summary_blocking()
            .expect("read existing service")
            .is_some(),
        "the collision leaves only the original service alive",
    );
}

#[test]
fn sync_and_async_factory_panics_use_the_same_structured_reason() {
    let vm = runtime();

    let sync = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| -> IdleService {
            panic!("service factory panic")
        }))
        .expect_err("sync factory panic must reject startup");
    let async_invocation = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async(
            |_| -> std::pin::Pin<Box<dyn std::future::Future<Output = IdleService> + Send>> {
                panic!("service factory panic")
            },
        ))
        .expect_err("async factory invocation panic must reject startup");
    let async_poll = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async(|_| {
            Box::pin(async {
                panic!("service factory panic");
                #[allow(unreachable_code)]
                IdleService
            })
        }))
        .expect_err("async factory panic must reject startup");

    let decode = |error| match error {
        SpawnError::InitFailed { reason } => decode_owned::<RustPanic>(reason),
        other => panic!("expected InitFailed, got {other:?}"),
    };
    let expected = RustPanic {
        message: Bytes::copy_from_slice(b"service factory panic"),
    };
    assert_eq!(decode(sync), expected);
    assert_eq!(decode(async_invocation), expected);
    assert_eq!(decode(async_poll), expected);
}

#[test]
fn async_factory_errors_preserve_the_exact_encoded_reason() {
    let vm = runtime();
    let expected = InitReason {
        stage: atom("async_init"),
        code: 73,
    };
    let reason = expected.clone();
    let error = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed_async(move |_| {
            Box::pin({
                let reason = reason.clone();
                async move { Err::<IdleService, _>(reason) }
            })
        }))
        .expect_err("fallible async factory must reject startup");
    assert_init_reason(error, &expected);
}

#[test]
fn async_name_collision_is_detected_before_factory_invocation() {
    let vm = runtime();
    let name = atom("occupied_async_name");
    let _existing = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| IdleService).registered(name.clone()))
        .expect("occupy registered name");
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);

    let error = vm
        .node()
        .spawn_service_blocking(
            ServiceSpec::typed_async(move |_| {
                Box::pin({
                    factory_calls.fetch_add(1, Ordering::SeqCst);
                    std::future::ready(IdleService)
                })
            })
            .registered(name),
        )
        .expect_err("occupied name must reject async service");
    assert!(matches!(error, SpawnError::AlreadyStarted { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

async fn wait_until_async(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduler_keeps_moving_and_calls_queue_during_async_initialization() {
    let vm = runtime();
    let node = vm.node().clone();
    let name = atom("delayed_async_service");
    let started = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let factory_started = Arc::clone(&started);
    let factory_release = Arc::clone(&release);
    let spawn_node = node.clone();
    let spawn_name = name.clone();
    let spawn = tokio::spawn(async move {
        spawn_node
            .spawn_service(
                ServiceSpec::typed_async(move |_| {
                    Box::pin({
                        let started = Arc::clone(&factory_started);
                        let release = Arc::clone(&factory_release);
                        async move {
                            started.store(1, Ordering::SeqCst);
                            release.notified().await;
                            RestartingService {
                                generation: 91,
                                hibernations: Arc::new(AtomicUsize::new(0)),
                            }
                        }
                    })
                })
                .registered(spawn_name),
            )
            .await
    });
    wait_until_async(|| started.load(Ordering::SeqCst) == 1, "factory poll").await;

    let other = node
        .spawn_service(ServiceSpec::typed(|| IdleService))
        .await
        .expect("another scheduler start completes while init is pending");
    assert!(other.summary().await.expect("read other service").is_some());

    let call_node = node.clone();
    let call_name = name.clone();
    let queued_call =
        tokio::spawn(async move { call_node.call(call_name, Generation, TIMEOUT).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !queued_call.is_finished(),
        "call waits for initialized state"
    );
    release.notify_one();

    let service = spawn
        .await
        .expect("spawn task")
        .expect("async service starts");
    assert_eq!(
        queued_call
            .await
            .expect("call task")
            .expect("queued call replies"),
        91
    );
    assert!(service.summary().await.expect("read service").is_some());
}

struct PendingInit {
    started: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
}

impl Future for PendingInit {
    type Output = IdleService;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.started.store(1, Ordering::SeqCst);
        Poll::Pending
    }
}

impl Drop for PendingInit {
    fn drop(&mut self) {
        self.dropped.store(1, Ordering::SeqCst);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_async_start_drops_the_factory_future_and_releases_the_name() {
    let vm = runtime();
    let node = vm.node().clone();
    let name = atom("cancelled_async_service");
    let started = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let future_started = Arc::clone(&started);
    let future_dropped = Arc::clone(&dropped);
    let spawn_node = node.clone();
    let spawn_name = name.clone();
    let spawn = tokio::spawn(async move {
        spawn_node
            .spawn_service(
                ServiceSpec::typed_async(move |_| {
                    Box::pin(PendingInit {
                        started: Arc::clone(&future_started),
                        dropped: Arc::clone(&future_dropped),
                    })
                })
                .registered(spawn_name),
            )
            .await
    });
    wait_until_async(|| started.load(Ordering::SeqCst) == 1, "pending init").await;
    spawn.abort();
    assert!(
        spawn
            .await
            .expect_err("spawn task was cancelled")
            .is_cancelled()
    );
    wait_until_async(|| dropped.load(Ordering::SeqCst) == 1, "init future drop").await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match node
            .spawn_service(ServiceSpec::typed(|| IdleService).registered(name.clone()))
            .await
        {
            Ok(_) => break,
            Err(SpawnError::AlreadyStarted { .. }) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "name was not released"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!("unexpected replacement error: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_supervisor_start_cancels_its_async_child_initialization() {
    let vm = runtime();
    let node = vm.node().clone();
    let name = atom("cancelled_supervised_async_service");
    let started = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let future_started = Arc::clone(&started);
    let future_dropped = Arc::clone(&dropped);
    let spawn_node = node.clone();
    let spawn_name = name.clone();
    let spawn = tokio::spawn(async move {
        spawn_node
            .spawn_supervisor(
                SupervisorSpec::new().child(Child::service(
                    atom("pending_async_child"),
                    ServiceSpec::typed_async(move |_| {
                        Box::pin(PendingInit {
                            started: Arc::clone(&future_started),
                            dropped: Arc::clone(&future_dropped),
                        })
                    })
                    .registered(spawn_name),
                )),
            )
            .await
    });
    wait_until_async(
        || started.load(Ordering::SeqCst) == 1,
        "supervised pending init",
    )
    .await;
    spawn.abort();
    assert!(
        spawn
            .await
            .expect_err("supervisor start was cancelled")
            .is_cancelled()
    );
    wait_until_async(
        || dropped.load(Ordering::SeqCst) == 1,
        "supervised init future drop",
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match node
            .spawn_service(ServiceSpec::typed(|| IdleService).registered(name.clone()))
            .await
        {
            Ok(_) => break,
            Err(SpawnError::AlreadyStarted { .. }) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "supervised name was not released"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!("unexpected replacement error: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vm_shutdown_drops_an_async_service_factory_future() {
    let vm = runtime();
    let node = vm.node().clone();
    let started = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let future_started = Arc::clone(&started);
    let future_dropped = Arc::clone(&dropped);
    let spawn_node = node.clone();
    let spawn = tokio::spawn(async move {
        spawn_node
            .spawn_service(ServiceSpec::typed_async(move |_| {
                Box::pin(PendingInit {
                    started: Arc::clone(&future_started),
                    dropped: Arc::clone(&future_dropped),
                })
            }))
            .await
    });
    wait_until_async(
        || started.load(Ordering::SeqCst) == 1,
        "shutdown pending init",
    )
    .await;

    let _ = vm.shutdown();
    let outcome = tokio::time::timeout(TIMEOUT, spawn)
        .await
        .expect("spawn waiter settles on VM shutdown")
        .expect("spawn task joins");
    assert!(
        matches!(outcome, Err(SpawnError::InitInterrupted)),
        "a created service whose VM stops during init is interrupted, got {outcome:?}"
    );
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert!(matches!(
        node.spawn_service(ServiceSpec::typed(|| IdleService)).await,
        Err(SpawnError::VmStopped)
    ));
}

#[test]
fn async_init_timeout_drops_the_future_and_releases_the_name() {
    let vm = runtime();
    let name = atom("timed_out_async_service");
    let started = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let future_started = Arc::clone(&started);
    let future_dropped = Arc::clone(&dropped);
    let timeout = Duration::from_millis(40);

    let error = vm
        .node()
        .spawn_service_blocking(
            ServiceSpec::typed_async_with_init_timeout(
                move |_| {
                    Box::pin(PendingInit {
                        started: Arc::clone(&future_started),
                        dropped: Arc::clone(&future_dropped),
                    })
                },
                timeout,
            )
            .registered(name.clone()),
        )
        .expect_err("pending init must time out");
    assert!(matches!(error, SpawnError::InitTimeout { timeout: got } if got == timeout));
    wait_until(
        || dropped.load(Ordering::SeqCst) == 1,
        "timed-out init drop",
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match vm
            .node()
            .spawn_service_blocking(ServiceSpec::typed(|| IdleService).registered(name.clone()))
        {
            Ok(_) => break,
            Err(SpawnError::AlreadyStarted { .. }) => {
                assert!(Instant::now() < deadline, "timed-out name was not released");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("unexpected replacement error: {error:?}"),
        }
    }
    assert_eq!(started.load(Ordering::SeqCst), 1);
}

#[test]
fn supervised_hibernating_async_service_restarts_with_fresh_state() {
    let vm = runtime();
    let starts = Arc::new(AtomicUsize::new(0));
    let hibernations = Arc::new(AtomicUsize::new(0));
    let factory_starts = Arc::clone(&starts);
    let factory_hibernations = Arc::clone(&hibernations);
    let name = atom("async_restartable_service");
    let service = ServiceSpec::hibernating_typed_async_with_init_timeout(
        move |_| {
            Box::pin({
                let generation = factory_starts.fetch_add(1, Ordering::SeqCst) as u64 + 1;
                let hibernations = Arc::clone(&factory_hibernations);
                async move {
                    RestartingService {
                        generation,
                        hibernations,
                    }
                }
            })
        },
        HibernateAfter::After(Duration::from_millis(20)),
        TIMEOUT,
    )
    .registered(name.clone());
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(3, Duration::from_secs(5))
                .child(
                    Child::service(atom("async_service_slot"), service)
                        .restart(RestartType::Permanent),
                ),
        )
        .expect("start async service tree");

    wait_until(
        || hibernations.load(Ordering::SeqCst) >= 1,
        "async hibernation",
    );
    assert_eq!(
        vm.node()
            .call_blocking(name.clone(), Generation, TIMEOUT)
            .expect("call initial async generation"),
        1
    );
    let _: bool = vm
        .node()
        .call_blocking(name, Restart, TIMEOUT)
        .expect("request async restart");
    wait_until(|| starts.load(Ordering::SeqCst) >= 2, "fresh async factory");

    loop {
        let child = supervisor
            .children_blocking()
            .expect("read children")
            .remove(0);
        if let SupervisorChildStatus::Running(process) = child.status
            && process
                .call_blocking(Generation, TIMEOUT)
                .is_ok_and(|generation| generation == 2)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
