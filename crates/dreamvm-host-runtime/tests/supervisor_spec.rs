// Caller-created async bodies prove Send through the canonical Fragment and
// resident effect graph, matching the owning host-runtime compiler budget.
#![recursion_limit = "256"]

//! Behavioral tests for Rust-authored supervision trees.
//!
//! Runtime tests use a real scheduler and Tokio runtime. Builder tests cover
//! OTP defaults and validation without starting a tree.

mod common;

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
#[cfg(not(feature = "beam"))]
use dreamvm_host_runtime::ProcessLimit;
use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, GenServer};
use dreamvm_host_runtime::{
    AutoShutdown, Child, PendingWorkLimit, PendingWorkLimits, ProcessSpec, RestartType,
    SchedulerRuntime, ServiceSpec, Shutdown, SpawnError, SpecError, SupervisorChildCounts,
    SupervisorChildStartError, SupervisorChildStatus, SupervisorOperationError, SupervisorSpec,
    SupervisorStartError, SupervisorStrategy,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{
    Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession, OwnedTerm,
    SelectedEncodeContext,
};
use dreamvm_node_substrate::SelectedNativeExitSource;
use dreamvm_sched::Scheduler;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

#[cfg(feature = "beam")]
const NODE: &str = "dream@127.0.0.1";

fn scheduler() -> Scheduler {
    #[cfg(feature = "beam")]
    let scheduler = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();
    scheduler
}

fn scheduler_with_process_capacity(user_slots: u32) -> Scheduler {
    #[cfg(feature = "beam")]
    {
        let scheduler = scheduler();
        let baseline =
            u32::try_from(scheduler.test_resident_count()).expect("test process count fits u32");
        scheduler.set_max_processes(baseline + user_slots);
        scheduler
    }
    #[cfg(not(feature = "beam"))]
    {
        Scheduler::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(user_slots).expect("test process capacity is nonzero"),
            PendingWorkLimits::new(),
        )
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn raw_service<G: GenServer>(id: Atom, init_args: EtfTerm) -> Child {
    Child::service(id, ServiceSpec::gen_server::<G>(init_args))
}

fn registered_raw_service<G: GenServer>(name: Atom, init_args: EtfTerm) -> Child {
    Child::service(
        name.clone(),
        ServiceSpec::gen_server::<G>(init_args).registered(name),
    )
}

/// A trivial supervised gen_server child; it just needs a live pid + name.
struct Worker;

impl GenServer for Worker {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Atom(atom("alive")), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

struct FailingWorker;

impl GenServer for FailingWorker {
    type State = ();

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        if matches!(&args, EtfTerm::Atom(reason) if reason.as_str() == "system_limit") {
            Err(args)
        } else {
            Err(EtfTerm::Atom(atom("bad_configuration")))
        }
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Nil, state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

static TOP_WORKER_STARTS: AtomicUsize = AtomicUsize::new(0);
static SUB_WORKER_STARTS: AtomicUsize = AtomicUsize::new(0);

struct RestartWorker;

impl GenServer for RestartWorker {
    type State = ();

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        match &args {
            EtfTerm::Atom(name) if name.as_str() == "top" => {
                TOP_WORKER_STARTS.fetch_add(1, Ordering::SeqCst);
            }
            EtfTerm::Atom(name) if name.as_str() == "sub" => {
                SUB_WORKER_STARTS.fetch_add(1, Ordering::SeqCst);
            }
            _ => return Err(args),
        }
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        if matches!(&call.request, EtfTerm::Atom(name) if name.as_str() == "stop") {
            call.stop(
                EtfTerm::Atom(atom("ok")),
                EtfTerm::Atom(atom("normal")),
                state,
            )
        } else {
            call.reply(EtfTerm::Atom(atom("unknown_request")), state)
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

struct StopWorker;

impl Encode for StopWorker {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        atom("stop").encode_selected(context)
    }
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
                .unwrap_or_else(|_| panic!("reserve owned reason cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode the exact owned exit reason"),
        };
    }
}

impl Request for StopWorker {
    type Reply = Atom;
}

fn wait_for_starts(counter: &AtomicUsize, expected: usize, label: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while counter.load(Ordering::SeqCst) < expected {
        assert!(
            std::time::Instant::now() < deadline,
            "{label} did not restart before the deadline"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn node_start_preserves_the_gen_server_init_error_source() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let error = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new().child(raw_service::<FailingWorker>(
            atom("failing_worker"),
            EtfTerm::Nil,
        )))
        .expect_err("an initial gen_server init error fails the tree start");

    let SpecError::StartFailed {
        source:
            SupervisorStartError::InitialChild {
                id,
                source: SupervisorChildStartError::Spawn { source },
            },
    } = error
    else {
        panic!("expected a typed initial gen_server failure, got {error:?}");
    };
    assert_eq!(id, atom("failing_worker"));
    let SpawnError::InitFailed { reason } = source else {
        panic!("expected the callback's initialization failure");
    };
    assert_eq!(decode_owned::<Atom>(reason), atom("bad_configuration"));

    drop(vm);
}

#[test]
fn user_system_limit_init_reason_is_not_process_admission() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let error = vm
        .node()
        .spawn_service_blocking(ServiceSpec::gen_server::<FailingWorker>(EtfTerm::Atom(
            atom("system_limit"),
        )))
        .expect_err("the callback deliberately rejects initialization");

    let SpawnError::InitFailed { reason } = error else {
        panic!("expected the callback's initialization failure");
    };
    assert_eq!(decode_owned::<Atom>(reason), atom("system_limit"));
}

#[test]
fn supervisor_start_reports_process_limit_and_releases_its_own_slot() {
    let vm = SchedulerRuntime::spawn(scheduler_with_process_capacity(1))
        .expect("scheduler runtime starts");
    let error = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .child(raw_service::<Worker>(atom("capacity_worker"), EtfTerm::Nil)),
        )
        .expect_err("the supervisor consumes the only process slot");

    assert!(matches!(
        error,
        SpecError::StartFailed {
            source: SupervisorStartError::InitialChild {
                source: SupervisorChildStartError::Spawn {
                    source: SpawnError::ProcessLimitReached,
                },
                ..
            },
        }
    ));

    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            Ok(())
        }))
        .expect("failed supervisor startup releases its process slot");
}

#[test]
fn nested_initial_failure_reaches_the_top_level_start_call() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let nested = SupervisorSpec::new()
        .named(atom("nested_supervisor"))
        .child(registered_raw_service::<Worker>(
            atom("nested_started_child"),
            EtfTerm::Nil,
        ))
        .child(registered_raw_service::<FailingWorker>(
            atom("bad_grandchild"),
            EtfTerm::Nil,
        ));
    let error = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .named(atom("top_supervisor"))
                .child(Child::supervisor(atom("nested"), nested)),
        )
        .expect_err("a nested initial failure fails the whole tree start");

    assert!(matches!(
        error,
        SpecError::StartFailed {
            source: SupervisorStartError::InitialChild {
                id,
                source: SupervisorChildStartError::NestedSupervisor { source },
            },
        } if id == atom("nested")
            && matches!(
                *source,
                SupervisorStartError::InitialChild {
                    ref id,
                    source: SupervisorChildStartError::Spawn {
                        source: SpawnError::InitFailed { .. },
                    },
                } if id == &atom("bad_grandchild")
            )
    ));

    // Both supervisor processes and the grandchild started before the failure
    // are gone before the call returns. Reusing every registered name proves
    // the nested cleanup is transactional, not an unobserved background stop.
    let replacement_nested = SupervisorSpec::new()
        .named(atom("nested_supervisor"))
        .child(registered_raw_service::<Worker>(
            atom("nested_started_child"),
            EtfTerm::Nil,
        ));
    vm.node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .named(atom("top_supervisor"))
                .child(Child::supervisor(atom("nested"), replacement_nested)),
        )
        .expect("failed nested startup releases every registered name");

    drop(vm);
}

#[test]
fn running_supervisor_manages_dynamic_children_through_their_full_lifecycle() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new().named(atom("dynamic_supervisor")))
        .expect("empty supervisor starts");
    let id = atom("dynamic_worker");

    let first = supervisor
        .start_child_blocking(raw_service::<Worker>(id.clone(), EtfTerm::Nil))
        .expect("dynamic child starts");
    assert!(first.summary_blocking().expect("summary query").is_some());
    assert_eq!(
        supervisor.child_counts_blocking().expect("count children"),
        SupervisorChildCounts {
            specs: 1,
            workers: 1,
            supervisors: 0,
            active: 1,
        }
    );
    let children = supervisor.children_blocking().expect("list children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, id);
    assert!(matches!(
        &children[0].status,
        SupervisorChildStatus::Running(handle) if handle.pid() == first.pid()
    ));

    let duplicate = supervisor
        .start_child_blocking(raw_service::<Worker>(id.clone(), EtfTerm::Nil))
        .expect_err("a running child keeps its id reserved");
    assert!(matches!(
        duplicate,
        SupervisorOperationError::AlreadyPresent { id: ref found } if found == &id
    ));

    let running = supervisor
        .delete_child_blocking(id.clone())
        .expect_err("a running child cannot be deleted");
    assert!(matches!(
        running,
        SupervisorOperationError::Running { id: ref found } if found == &id
    ));

    supervisor
        .terminate_child_blocking(id.clone())
        .expect("termination waits for the child to stop");
    assert_eq!(
        decode_owned::<Atom>(
            first
                .wait_blocking()
                .expect("stopped address reports monitor result")
        )
        .as_str(),
        "noproc"
    );
    let children = supervisor.children_blocking().expect("list stopped child");
    assert!(matches!(children[0].status, SupervisorChildStatus::Stopped));

    let second = supervisor
        .restart_child_blocking(id.clone())
        .expect("the retained specification restarts");
    assert_ne!(first.pid(), second.pid());
    assert!(second.summary_blocking().expect("summary query").is_some());

    supervisor
        .terminate_child_blocking(id.clone())
        .expect("restarted child stops");
    supervisor
        .delete_child_blocking(id.clone())
        .expect("stopped child specification is deleted");

    let missing = supervisor
        .restart_child_blocking(id.clone())
        .expect_err("a deleted child cannot restart");
    assert!(matches!(
        missing,
        SupervisorOperationError::NotFound { id: ref found } if found == &id
    ));

    let replacement = supervisor
        .start_child_blocking(raw_service::<Worker>(id.clone(), EtfTerm::Nil))
        .expect("deleting the specification releases its id");
    assert_ne!(second.pid(), replacement.pid());
    supervisor
        .terminate_child_blocking(id.clone())
        .expect("replacement stops");
    supervisor
        .delete_child_blocking(id)
        .expect("replacement specification is deleted");

    let marker = Arc::new(());
    let retained = Arc::downgrade(&marker);
    let factory_marker = Arc::clone(&marker);
    let temporary_id = atom("temporary_worker");
    let temporary_name = temporary_id.clone();
    let temporary = Child::process(temporary_id.clone(), move || {
        let _factory_owns_application_state = &factory_marker;
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            std::future::pending::<Result<(), SelectedNativeExitSource>>().await
        })
        .registered(temporary_name.clone())
    })
    .restart(RestartType::Temporary)
    .shutdown(Shutdown::BrutalKill);
    drop(marker);
    supervisor
        .start_child_blocking(temporary)
        .expect("temporary child starts");
    assert!(retained.upgrade().is_some());

    supervisor
        .terminate_child_blocking(temporary_id)
        .expect("temporary child stops and removes its specification");
    assert!(
        retained.upgrade().is_none(),
        "removing a temporary specification drops its Rust factory"
    );
    assert_eq!(
        supervisor.child_counts_blocking().expect("count children"),
        SupervisorChildCounts::default()
    );

    drop(vm);
}

// A mixed tree starts and restarts per strategy.

#[test]
fn mixed_tree_starts_native_and_nested_children_and_restarts_both() {
    TOP_WORKER_STARTS.store(0, Ordering::SeqCst);
    SUB_WORKER_STARTS.store(0, Ordering::SeqCst);
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let node = vm.node();

    // A one_for_one top supervisor owns a native gen_server and a nested
    // supervisor whose child is another gen_server.
    let subtree =
        SupervisorSpec::new().named(atom("subtree")).child(
            registered_raw_service::<RestartWorker>(atom("sub_worker"), EtfTerm::Atom(atom("sub"))),
        );

    let spec = SupervisorSpec::new()
        .named(atom("top_sup"))
        .intensity(5, Duration::from_secs(60))
        .child(registered_raw_service::<RestartWorker>(
            atom("top_worker"),
            EtfTerm::Atom(atom("top")),
        ))
        .child(Child::supervisor(atom("subtree"), subtree));

    let supervisor = node
        .spawn_supervisor_blocking(spec)
        .expect("valid tree starts through Node");
    assert_eq!(TOP_WORKER_STARTS.load(Ordering::SeqCst), 1);
    assert_eq!(SUB_WORKER_STARTS.load(Ordering::SeqCst), 1);
    assert_eq!(
        supervisor.child_counts_blocking().expect("count children"),
        SupervisorChildCounts {
            specs: 2,
            workers: 1,
            supervisors: 1,
            active: 2,
        }
    );

    // The top supervisor restarts its direct child.
    assert_eq!(
        node.call_blocking(atom("top_worker"), StopWorker, Duration::from_secs(1))
            .expect("top worker answers before stopping"),
        atom("ok")
    );
    wait_for_starts(&TOP_WORKER_STARTS, 2, "top worker");
    assert_eq!(SUB_WORKER_STARTS.load(Ordering::SeqCst), 1);

    // The nested supervisor, rather than the top supervisor, restarts its
    // child.
    assert_eq!(
        node.call_blocking(atom("sub_worker"), StopWorker, Duration::from_secs(1))
            .expect("nested worker answers before stopping"),
        atom("ok")
    );
    wait_for_starts(&SUB_WORKER_STARTS, 2, "nested worker");
    assert_eq!(TOP_WORKER_STARTS.load(Ordering::SeqCst), 2);

    drop(vm);
}

#[test]
fn supervised_restart_reuses_capacity_at_the_process_limit() {
    let vm = SchedulerRuntime::spawn(scheduler_with_process_capacity(2))
        .expect("scheduler runtime starts");
    let starts = Arc::new(AtomicUsize::new(0));
    let factory_starts = Arc::clone(&starts);

    vm.node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(3, Duration::from_secs(5))
                .child(
                    Child::process(atom("capacity_child"), move || {
                        let body_starts = Arc::clone(&factory_starts);
                        ProcessSpec::async_task(move |mut ctx| async move {
                            let generation = body_starts.fetch_add(1, Ordering::SeqCst);
                            ctx.ready();
                            if generation == 0 {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                Err(SelectedNativeExitSource::from_typed((
                                    atom("shutdown"),
                                    "restart probe".to_owned(),
                                )))
                            } else {
                                std::future::pending::<Result<(), SelectedNativeExitSource>>().await
                            }
                        })
                    })
                    .restart(RestartType::Permanent),
                ),
        )
        .expect("supervisor and first child exactly fill the process limit");

    wait_for_starts(&starts, 2, "capacity-limited child");
    assert_eq!(starts.load(Ordering::SeqCst), 2);
}

#[test]
fn supervised_restart_starts_with_fresh_pending_message_accounting() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let starts = Arc::new(AtomicUsize::new(0));
    let release_first = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let factory_starts = Arc::clone(&starts);
    let factory_release = Arc::clone(&release_first);
    let pending_limits = PendingWorkLimits::new().with_pending_messages(
        PendingWorkLimit::new(7).expect("valid process pending-message limit"),
    );

    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(3, Duration::from_secs(5))
                .child(
                    Child::process(atom("pending_child"), move || {
                        let starts = Arc::clone(&factory_starts);
                        let release_first = Arc::clone(&factory_release);
                        ProcessSpec::async_task(move |mut ctx| async move {
                            let generation = starts.fetch_add(1, Ordering::SeqCst);
                            ctx.ready();
                            if generation == 0 {
                                while !release_first.load(Ordering::SeqCst) {
                                    tokio::time::sleep(Duration::from_millis(5)).await;
                                }
                                Err(SelectedNativeExitSource::from_typed((
                                    atom("shutdown"),
                                    "restart probe".to_owned(),
                                )))
                            } else {
                                std::future::pending::<Result<(), SelectedNativeExitSource>>().await
                            }
                        })
                        .pending_work_limits(pending_limits)
                    })
                    .restart(RestartType::Permanent),
                ),
        )
        .expect("supervisor starts its first child");

    let first = match &supervisor
        .children_blocking()
        .expect("read initial child snapshot")[0]
        .status
    {
        SupervisorChildStatus::Running(process) => process.clone(),
        status => panic!("initial child is not running: {status:?}"),
    };
    first
        .send_blocking(42_i64)
        .expect("queue a message in the first generation's native bridge");

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let summary = first
            .summary_blocking()
            .expect("scheduler answers")
            .expect("first generation remains alive");
        if summary.pending_message_count == 1 {
            assert_eq!(summary.pending_message_limit, Some(7));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "first generation never retained its forwarded message: {summary:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    release_first.store(true, Ordering::SeqCst);
    wait_for_starts(&starts, 2, "pending-accounting child");

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let children = supervisor
            .children_blocking()
            .expect("read replacement child snapshot");
        if let SupervisorChildStatus::Running(replacement) = &children[0].status
            && replacement.pid() != first.pid()
        {
            let summary = replacement
                .summary_blocking()
                .expect("scheduler answers")
                .expect("replacement remains alive");
            assert_eq!(summary.pending_message_count, 0);
            assert_eq!(summary.pending_message_limit, Some(7));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "replacement did not become observable before the deadline"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

// Tree settings preserve OTP values.

#[test]
fn tree_knobs_map_to_otp_values() {
    // Tree-level defaults: one_for_one, intensity 1-in-5, and auto_shutdown
    // never (OTP ?default_flags).
    let default_tree = SupervisorSpec::new();
    assert_eq!(
        default_tree.restart_strategy(),
        SupervisorStrategy::OneForOne
    );
    assert_eq!(default_tree.intensity_bounds(), (1, Duration::from_secs(5)));
    assert_eq!(default_tree.auto_shutdown_policy(), AutoShutdown::Never);
    assert!(default_tree.name().is_none());

    // Tree-level overrides.
    let tuned_tree = SupervisorSpec::new()
        .named(atom("sup"))
        .strategy(SupervisorStrategy::RestForOne)
        .intensity(7, Duration::from_secs(11))
        .auto_shutdown(AutoShutdown::AllSignificant);
    assert_eq!(tuned_tree.intensity_bounds(), (7, Duration::from_secs(11)));
    assert_eq!(
        tuned_tree.auto_shutdown_policy(),
        AutoShutdown::AllSignificant
    );
    assert_eq!(tuned_tree.name(), Some(&atom("sup")));
    assert_eq!(
        tuned_tree.restart_strategy(),
        SupervisorStrategy::RestForOne
    );
}

#[test]
fn zero_restart_intensity_is_valid() {
    let tree = SupervisorSpec::new().intensity(0, Duration::from_secs(1));

    assert_eq!(tree.intensity_bounds(), (0, Duration::from_secs(1)));
    tree.validate().expect("OTP accepts zero restart intensity");
}

#[test]
fn zero_restart_period_is_rejected() {
    let err = SupervisorSpec::new()
        .intensity(1, Duration::ZERO)
        .validate()
        .expect_err("OTP requires a positive restart period");

    assert!(matches!(
        err,
        SpecError::InvalidRestartPeriod { period } if period == Duration::ZERO
    ));
}

#[test]
fn fractional_restart_period_is_rejected() {
    let period = Duration::from_millis(1_500);
    let err = SupervisorSpec::new()
        .intensity(1, period)
        .validate()
        .expect_err("OTP accepts only whole-second restart periods");

    assert!(matches!(
        err,
        SpecError::InvalidRestartPeriod { period: got } if got == period
    ));
}

#[test]
fn zero_shutdown_timeout_validates_and_starts() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let child = raw_service::<Worker>(atom("zero_shutdown"), EtfTerm::Nil)
        .shutdown(Shutdown::Timeout(Duration::ZERO));

    vm.node()
        .spawn_supervisor_blocking(SupervisorSpec::new().child(child))
        .expect("OTP accepts a zero shutdown timeout");
    drop(vm);
}

#[test]
fn sub_millisecond_shutdown_timeout_is_rejected_with_child_context() {
    let timeout = Duration::from_nanos(1);
    let id = atom("precise_shutdown");
    let err = SupervisorSpec::new()
        .child(raw_service::<Worker>(id.clone(), EtfTerm::Nil).shutdown(Shutdown::Timeout(timeout)))
        .validate()
        .expect_err("DREAM's internal millisecond timeout cannot retain finer precision");

    assert!(matches!(
        err,
        SpecError::InvalidShutdownTimeout {
            id: got_id,
            timeout: got_timeout,
        } if got_id == id && got_timeout == timeout
    ));
}

#[test]
fn overflowing_shutdown_timeout_is_rejected_with_child_context() {
    let timeout = Duration::from_secs(u64::MAX);
    let id = atom("overflowing_shutdown");
    let err = SupervisorSpec::new()
        .child(raw_service::<Worker>(id.clone(), EtfTerm::Nil).shutdown(Shutdown::Timeout(timeout)))
        .validate()
        .expect_err("DREAM's internal millisecond timeout is bounded by u64");

    assert!(matches!(
        err,
        SpecError::InvalidShutdownTimeout {
            id: got_id,
            timeout: got_timeout,
        } if got_id == id && got_timeout == timeout
    ));
}

#[test]
fn nested_shutdown_validation_reports_the_nested_child() {
    let timeout = Duration::from_micros(1);
    let nested_id = atom("nested_bad_shutdown");
    let nested = SupervisorSpec::new().child(
        raw_service::<Worker>(nested_id.clone(), EtfTerm::Nil).shutdown(Shutdown::Timeout(timeout)),
    );
    let err = SupervisorSpec::new()
        .child(Child::supervisor(atom("nested_tree"), nested))
        .validate()
        .expect_err("shutdown validation recurses into nested trees");

    assert!(matches!(
        err,
        SpecError::InvalidShutdownTimeout {
            id: got_id,
            timeout: got_timeout,
        } if got_id == nested_id && got_timeout == timeout
    ));
}

// Invalid trees fail validation before startup.

#[test]
fn significant_child_requires_auto_shutdown() {
    // OTP supervisor.erl:2207-2208: a significant child under auto_shutdown
    // `never` is rejected.
    let err = SupervisorSpec::new()
        .child(
            raw_service::<Worker>(atom("w"), EtfTerm::Nil)
                .restart(RestartType::Transient)
                .significant(true),
        )
        .validate()
        .expect_err("significant + never must be rejected");
    assert!(matches!(
        err,
        SpecError::SignificantRequiresAutoShutdown { id } if id == atom("w")
    ));
}

#[test]
fn significant_child_cannot_be_permanent() {
    // OTP supervisor.erl:2209-2210: a significant child that is permanent is
    // rejected (checked only once auto_shutdown != never, matching OTP order).
    let err = SupervisorSpec::new()
        .auto_shutdown(AutoShutdown::AnySignificant)
        .child(
            raw_service::<Worker>(atom("w"), EtfTerm::Nil)
                .restart(RestartType::Permanent)
                .significant(true),
        )
        .validate()
        .expect_err("significant + permanent must be rejected");
    assert!(matches!(
        err,
        SpecError::SignificantChildCannotBePermanent { id } if id == atom("w")
    ));
}

#[test]
fn significant_transient_child_with_auto_shutdown_is_accepted() {
    // The valid significant shape: transient + auto_shutdown != never.
    SupervisorSpec::new()
        .auto_shutdown(AutoShutdown::AnySignificant)
        .child(
            raw_service::<Worker>(atom("w"), EtfTerm::Nil)
                .restart(RestartType::Transient)
                .significant(true),
        )
        .validate()
        .expect("a transient significant child under any_significant is valid");
}

#[test]
fn duplicate_child_ids_are_rejected() {
    let err = SupervisorSpec::new()
        .child(raw_service::<Worker>(atom("dup"), EtfTerm::Nil))
        .child(raw_service::<Worker>(atom("dup"), EtfTerm::Nil))
        .validate()
        .expect_err("duplicate ids must be rejected");
    assert!(matches!(
        err,
        SpecError::DuplicateChildId { id } if id == atom("dup")
    ));
}

#[test]
fn nested_bad_combination_fails_the_whole_tree() {
    // A bad grandchild fails the parent's validate (recursion).
    let bad_sub = SupervisorSpec::new().child(
        raw_service::<Worker>(atom("g"), EtfTerm::Nil)
            .restart(RestartType::Transient)
            .significant(true),
    );
    let err = SupervisorSpec::new()
        .child(Child::supervisor(atom("sub"), bad_sub))
        .validate()
        .expect_err("a bad nested child must fail the whole tree");
    assert!(matches!(
        err,
        SpecError::SignificantRequiresAutoShutdown { id } if id == atom("g")
    ));
}

#[test]
fn start_rejects_an_invalid_tree_without_spawning() {
    // Node startup runs validation first: an invalid tree returns the SpecError
    // rather than spawning a half-built supervisor.
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let err = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new().child(
                raw_service::<Worker>(atom("never_started"), EtfTerm::Nil)
                    .restart(RestartType::Transient)
                    .significant(true),
            ),
        )
        .expect_err("start must reject an invalid tree");
    assert!(matches!(
        err,
        SpecError::SignificantRequiresAutoShutdown { id } if id == atom("never_started")
    ));
    vm.node()
        .spawn_service_blocking(
            ServiceSpec::gen_server::<Worker>(EtfTerm::Nil).registered(atom("never_started")),
        )
        .expect("the rejected tree did not claim the child name");
    drop(vm);
}

/// Stops normally on `stop`; an init argument of `slow` makes its `terminate`
/// take a while, holding a tree shutdown on this child.
struct Mortal;

impl GenServer for Mortal {
    type State = bool;

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(matches!(&args, EtfTerm::Atom(mode) if mode.as_str() == "slow"))
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.stop(
            EtfTerm::Atom(atom("ok")),
            EtfTerm::Atom(atom("normal")),
            state,
        )
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn terminate(_reason: EtfTerm, slow: Self::State, _: &mut Ctx<'_>) {
        if slow {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

#[test]
fn tree_shutdown_completes_when_a_sibling_dies_while_another_is_terminating() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let node = vm.node();

    // Reverse start order terminates `slow` first, then `early`. `early` dies
    // on its own while `slow` is still shutting down, so its DOWN arrives
    // before the supervisor turns to it.
    let spec = SupervisorSpec::new()
        .named(atom("shutdown_race_sup"))
        .intensity(0, Duration::from_secs(60))
        .child(
            registered_raw_service::<Mortal>(atom("early"), EtfTerm::Nil)
                .shutdown(Shutdown::Timeout(Duration::from_millis(200))),
        )
        .child(registered_raw_service::<Mortal>(
            atom("trigger"),
            EtfTerm::Nil,
        ))
        .child(registered_raw_service::<Mortal>(
            atom("slow"),
            EtfTerm::Atom(atom("slow")),
        ));
    let supervisor = node
        .spawn_supervisor_blocking(spec)
        .expect("valid tree starts through Node");

    // One restart exceeds an intensity of zero and stops the tree.
    node.call_blocking(atom("trigger"), StopWorker, Duration::from_secs(1))
        .expect("trigger stops");
    std::thread::sleep(Duration::from_millis(150));
    node.call_blocking(atom("early"), StopWorker, Duration::from_secs(1))
        .expect("early stops while slow terminates");

    let _exit = supervisor
        .process()
        .wait_timeout_blocking(Duration::from_secs(5))
        .expect("the supervisor exits instead of waiting on a child that is already gone");
    drop(vm);
}
