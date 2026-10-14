//! End-to-end tests for `Node::eval` against a VM on a background scheduler
//! thread, matching the shape used by an off-VM embedder.
//!
//! The scheduler runs on its own thread (a stripped-down `drive_scheduler`
//! loop: `run_one` + idle-park, no distribution / signals). The test thread is
//! the off-VM caller: it holds a `Node`, evaluates a committed `.beam` fixture,
//! and gets the typed result back. The test does not need an Erlang installation
//! at runtime.

// Host bodies prove Send and Sync through the canonical Fragment and resident
// effect graph, matching the owning runtime crate's compiler recursion budget.
#![recursion_limit = "256"]
#![cfg(feature = "beam")]

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    CompileError, EvalError, Node, SchedulerRuntime, ThreadTierPool, runtime_assembly,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_nif::{
    Decode, ExceptionClass, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
    OwnedTerm,
};
use dreamvm_sched::Scheduler;
use dreamvm_term::{
    OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection,
};
use erly_symbols::{AtomError, Mfa};

/// Build a scheduler with the committed probe loaded and boot it persistently
/// via `SchedulerRuntime`, the same off-VM embedding shape used by the facade.
fn scheduler() -> Scheduler {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched =
        Scheduler::new(AtomTable::default(), bifs.clone()).expect("qualified test VM clock");
    for name in [
        "node_eval_probe",
        "native_spawn_contract",
        "purge_live_frame",
        "process_info_cross_list",
    ] {
        let bytes = dreamvm_test_fixtures::fixture_bytes(name);
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse .beam");
        let module: DreamModule = lower(&repr, &bifs).expect("lower");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate eval probe through the canonical module owner");
    }

    sched
}

fn boot() -> SchedulerRuntime {
    SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts")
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

fn is_nonempty_list(source: OwnedTerm) -> bool {
    struct RootShape;
    impl OwnedTermBoundedVisitor for RootShape {
        type Error = bool;
        fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), bool> {
            Err(matches!(event, OwnedTermBoundedVisitEvent::BeginCons))
        }
    }
    let mut cursor = OwnedTermVisitCursor::new(source);
    loop {
        match cursor.resume(&mut RootShape, 1) {
            Ok(OwnedTermVisitCursorProgress::NeedCapacity { required, .. }) => {
                cursor
                    .reserve_work_capacity(required)
                    .expect("reserve root shape cursor");
            }
            Ok(OwnedTermVisitCursorProgress::Pending { .. }) => {}
            Err(failure) => {
                return match failure.rejection {
                    OwnedTermVisitCursorRejection::Visitor(nonempty) => nonempty,
                    _ => panic!("project the exact stacktrace root"),
                };
            }
            _ => panic!("a stacktrace root emits its shape"),
        }
    }
}

/// Build a public `Node` without starting the scheduler and fill its bounded
/// ingress lane. The next async operation must wait for capacity.
fn node_with_saturated_ingress(sched: &Scheduler) -> Node {
    let ingress = sched.host_op_bounded_sender();
    loop {
        let op = dreamvm_node_substrate::HostOp::Unregister {
            name: erly_symbols::Atom::known("unused"),
        };
        match ingress.try_send(op) {
            Ok(()) => {}
            Err(error) if error.is_full() => break,
            Err(_) => {
                panic!("scheduler ingress closed before the test started")
            }
        }
    }

    runtime_assembly::node_from_runtime_parts(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        ThreadTierPool::new(1),
    )
}

fn node_without_runtime(sched: &Scheduler) -> Node {
    runtime_assembly::node_from_runtime_parts(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        ThreadTierPool::new(1),
    )
}

#[test]
fn eval_blocking_rejects_an_invalid_function_name_without_dispatching() {
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let node = node_without_runtime(&sched);
    let function = "f".repeat(256);

    let outcome: Result<i64, EvalError> = node.eval_blocking(
        "node_eval_probe",
        &function,
        &[] as &[i64],
        Duration::from_secs(1),
    );

    assert!(matches!(
        outcome,
        Err(EvalError::InvalidFunctionName {
            name,
            source: AtomError::TooLong,
        }) if name == function
    ));
}

#[tokio::test]
async fn eval_async_rejects_an_invalid_module_name_without_dispatching() {
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let node = node_without_runtime(&sched);
    let module = "m".repeat(256);

    let outcome: Result<i64, EvalError> = node
        .eval(&module, "add", &[] as &[i64], Duration::from_secs(1))
        .await;

    assert!(matches!(
        outcome,
        Err(EvalError::InvalidModuleName {
            name,
            source: AtomError::TooLong,
        }) if name == module
    ));
}

#[test]
fn eval_mfa_blocking_checks_arity_before_dispatching() {
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let node = node_without_runtime(&sched);
    let target: Mfa = "node_eval_probe:add/2".parse().expect("valid MFA");

    let outcome: Result<i64, EvalError> =
        node.eval_mfa_blocking(&target, &[20_i64], Duration::from_secs(1));

    assert!(matches!(
        outcome,
        Err(EvalError::ArityMismatch {
            target: rejected,
            argument_count: 1,
        }) if rejected == target
    ));
}

#[test]
fn eval_blocking_runs_a_real_mfa_and_decodes_the_value() {
    let vm = boot();

    // add(7, 35) == 42, evaluated off-VM and decoded into an i64.
    let result: i64 = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "add",
            &[7_i64, 35],
            // An oversized caller duration is a valid practically-unbounded
            // deadline, not an `Instant` overflow panic.
            Duration::MAX,
        )
        .expect("eval add/2");
    assert_eq!(result, 42);

    drop(vm);
}

#[test]
fn eval_mfa_blocking_runs_a_reusable_typed_target() {
    let vm = boot();
    let target: Mfa = "node_eval_probe:add/2".parse().expect("valid MFA");

    let result: i64 = vm
        .node()
        .eval_mfa_blocking(&target, &[7_i64, 35], Duration::from_secs(5))
        .expect("eval typed add/2 target");
    assert_eq!(result, 42);

    drop(vm);
}

#[test]
fn eval_blocking_preserves_exception_class_reason_and_stacktrace() {
    let vm = boot();

    // boom() raises error:byebye. The public error retains all three BEAM
    // exception fields rather than rendering the exit reason to a string.
    let outcome: Result<i64, EvalError> = vm.node().eval_blocking(
        "node_eval_probe",
        "boom",
        &[] as &[i64],
        Duration::from_secs(1),
    );
    match outcome {
        Err(EvalError::Raised(exception)) => {
            assert_eq!(exception.class, ExceptionClass::Error);
            let reason: erly_symbols::Atom = decode_owned(exception.reason);
            assert_eq!(reason.as_str(), "byebye");
            assert!(
                is_nonempty_list(exception.stacktrace),
                "error-class eval should preserve a non-empty stacktrace"
            );
        }
        other => panic!("expected EvalError::Raised, got {other:?}"),
    }

    drop(vm);
}

#[test]
fn eval_blocking_timeout_reclaims_the_alias_and_runner() {
    let mut sched = scheduler();
    let node = runtime_assembly::node_from_runtime_parts(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        ThreadTierPool::new(1),
    );
    let caller = std::thread::spawn(move || {
        let outcome: Result<i64, EvalError> = node.eval_blocking(
            "node_eval_probe",
            "stuck",
            &[] as &[i64],
            Duration::from_millis(50),
        );
        outcome
    });

    let admission_deadline = std::time::Instant::now() + Duration::from_secs(1);
    while sched.off_vm_eval_runner_count() == 0 && std::time::Instant::now() < admission_deadline {
        let _ = sched.run_one();
        std::thread::yield_now();
    }
    assert_eq!(
        sched.off_vm_eval_runner_count(),
        1,
        "the eval must run on one transient BEAM process"
    );
    assert!(matches!(
        caller.join().expect("caller thread"),
        Err(EvalError::Timeout)
    ));

    let cleanup_deadline = std::time::Instant::now() + Duration::from_secs(1);
    while (sched.off_vm_eval_pending_count() != 0 || sched.off_vm_eval_runner_count() != 0)
        && std::time::Instant::now() < cleanup_deadline
    {
        let _ = sched.run_one();
        std::thread::yield_now();
    }
    assert_eq!(
        sched.off_vm_eval_pending_count(),
        0,
        "timeout must unregister the reply alias"
    );
    assert_eq!(
        sched.off_vm_eval_runner_count(),
        0,
        "timeout must remove and kill the transient eval runner"
    );
}

#[test]
fn compile_blocking_applies_its_deadline_to_the_first_stage() {
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let node = runtime_assembly::node_from_runtime_parts(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        ThreadTierPool::new(1),
    );

    let outcome = node.compile_and_load_blocking(
        "-module(deadline_probe).\n-export([value/0]).\nvalue() -> 42.\n",
        Duration::ZERO,
    );
    assert!(
        matches!(
            outcome,
            Err(CompileError::Eval {
                stage: "erl_scan:string/1",
                source: EvalError::Timeout,
            })
        ),
        "the compiler deadline must cover its first stage, got {outcome:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eval_mfa_async_runs_a_reusable_typed_target() {
    let vm = boot();
    let target: Mfa = "node_eval_probe:add/2".parse().expect("valid MFA");

    let result: i64 = vm
        .node()
        .eval_mfa(
            &target,
            &[40_i64, 2],
            // Keep the async deadline path overflow-safe too.
            Duration::MAX,
        )
        .await
        .expect("eval add/2");
    assert_eq!(result, 42);

    drop(vm);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eval_terms_async_accepts_different_argument_shapes_and_owns_the_reply() {
    let vm = boot();

    let words = vm
        .node()
        .eval_terms(
            "node_eval_probe",
            "binary_list",
            Vec::new(),
            Duration::from_secs(5),
        )
        .await
        .expect("retain the exact returned list source");

    let reply = vm
        .node()
        .eval_terms(
            "node_eval_probe",
            "pair",
            vec![
                OwnedTerm::portable_small(42).expect("portable integer"),
                words,
            ],
            Duration::from_secs(5),
        )
        .await
        .expect("eval pair/2");

    drop(vm);

    let pair: (i64, Vec<String>) = decode_owned(reply);
    assert_eq!(pair, (42, vec!["red".to_owned(), "dwarf".to_owned()]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eval_terms_async_uses_the_eval_timeout_contract() {
    let vm = boot();

    let outcome = vm
        .node()
        .eval_terms(
            "node_eval_probe",
            "stuck",
            Vec::new(),
            Duration::from_millis(150),
        )
        .await;
    assert!(
        matches!(outcome, Err(EvalError::Timeout)),
        "a stuck owned-term eval must time out, got {outcome:?}"
    );

    drop(vm);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eval_async_times_out_and_kills_a_stuck_runner() {
    let vm = boot();

    // stuck() parks forever: the caller-owned timeout fires, cancels the runner,
    // and returns EvalError::Timeout.
    let outcome: Result<i64, EvalError> = vm
        .node()
        .eval(
            "node_eval_probe",
            "stuck",
            &[] as &[i64],
            Duration::from_millis(150),
        )
        .await;
    assert!(
        matches!(outcome, Err(EvalError::Timeout)),
        "a stuck eval must time out, got {outcome:?}"
    );

    drop(vm);
}

#[tokio::test]
async fn eval_timeout_includes_the_ingress_wait() {
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let node = node_with_saturated_ingress(&sched);

    let outcome: Result<i64, EvalError> = node
        .eval(
            "node_eval_probe",
            "add",
            &[20_i64, 22],
            Duration::from_millis(25),
        )
        .await;

    assert!(
        matches!(outcome, Err(EvalError::Timeout)),
        "a saturated ingress lane must consume the eval deadline, got {outcome:?}"
    );
    assert_eq!(
        sched.off_vm_eval_pending_count(),
        0,
        "timing out before ingress must reclaim the pending reply sender"
    );
}

#[test]
fn eval_blocking_timeout_includes_the_ingress_wait() {
    let sched = scheduler();
    let node = node_with_saturated_ingress(&sched);

    let outcome: Result<i64, EvalError> = node.eval_blocking(
        "node_eval_probe",
        "add",
        &[20_i64, 22],
        Duration::from_millis(25),
    );

    assert!(matches!(outcome, Err(EvalError::Timeout)));
    assert_eq!(
        sched.off_vm_eval_pending_count(),
        0,
        "an admission timeout must reclaim the pending reply sender"
    );
}

#[test]
fn eval_blocking_waits_for_ingress_capacity_without_an_async_runtime() {
    let sched = scheduler();
    let node = node_with_saturated_ingress(&sched);
    let (runtime_tx, runtime_rx) = std::sync::mpsc::channel();

    let starter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        runtime_tx
            .send(SchedulerRuntime::spawn(sched).expect("scheduler runtime starts"))
            .expect("test retains the started VM");
    });

    let result: i64 = node
        .eval_blocking(
            "node_eval_probe",
            "add",
            &[20_i64, 22],
            Duration::from_secs(2),
        )
        .expect("released capacity admits and completes the eval");
    assert_eq!(result, 42);

    starter.join().expect("starter thread completes");
    drop(runtime_rx.recv().expect("started VM remains alive"));
}

#[test]
fn native_info_joins_real_owner_and_metadata_through_beam_eval() {
    use dreamvm_host_runtime::ProcessSpec;

    let vm = boot();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context.ready();
            let _ = release_rx.await;
            Ok(())
        }))
        .expect("native process starts");
    let pid = process.pid().clone();
    let observed: bool = vm
        .node()
        .eval_blocking(
            "native_spawn_contract",
            "native_info_contract",
            std::slice::from_ref(&pid),
            Duration::from_secs(5),
        )
        .expect("real BEAM diagnostic contract");
    assert!(observed);

    let other_vm = boot();
    let foreign: bool = other_vm
        .node()
        .eval_blocking(
            "native_spawn_contract",
            "native_info_undefined",
            std::slice::from_ref(&pid),
            Duration::from_secs(5),
        )
        .expect("foreign VM lookup is a legitimate query");
    assert!(foreign);
    release_tx.send(()).expect("release native process");
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while process.summary_blocking().expect("owner answers").is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "native process retires"
        );
        std::thread::yield_now();
    }
    let dead: bool = vm
        .node()
        .eval_blocking(
            "native_spawn_contract",
            "native_info_undefined",
            &[pid],
            Duration::from_secs(5),
        )
        .expect("dead native lookup is a legitimate query");
    assert!(dead);
}

#[test]
fn internal_purge_rejects_ordinary_beam_callers_before_argument_checks() {
    let vm = boot();
    let actual: (bool, bool) = vm
        .node()
        .eval_blocking(
            "purge_live_frame",
            "internal_purge_rejections",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("ordinary internal purge calls return caught notsup");
    assert_eq!(actual, (true, true));
}

#[test]
fn internal_walltime_uses_exact_vm_state_and_true_only_enablement() {
    let vm = boot();
    let actual: Vec<bool> = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "internal_walltime_values",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("internal wall-time returns each prior state");
    assert_eq!(actual, [false, false, true, false]);
}

#[test]
fn host_system_information_uses_selected_caller_results() {
    let vm = boot();
    let actual: Vec<bool> = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "host_capabilities",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("host queries return their semantic contracts");
    assert!(actual.iter().all(|value| *value));
    assert!(!actual.is_empty());
}

#[test]
fn allocator_capability_preserves_otp_validation_precedence() {
    let vm = boot();
    let actual: bool = vm
        .node()
        .eval_blocking(
            "process_info_cross_list",
            "allocator_capability_contract",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("allocator queries return their capability and validation results");
    assert!(actual);
}

#[test]
fn system_information_reads_updated_limit_and_logger_destination() {
    let vm = boot();
    let actual: bool = vm
        .node()
        .eval_blocking(
            "process_info_cross_list",
            "system_flag_linkage",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("system-info getters observe their setters and restore both settings");
    assert!(actual);
}

#[test]
fn vm_information_reads_its_live_owners_and_updated_spawn_defaults() {
    let vm = boot();
    let actual: Vec<bool> = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "vm_information_defaults",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("VM counters and defaults retain their query contracts");
    assert!(actual.iter().all(|value| *value));
    assert!(!actual.is_empty());
}

#[test]
#[cfg(unix)]
fn accounting_statistics_observe_completed_gc_and_port_work() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("I/O host runtime");
    let mut sched = scheduler();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    for name in ["erlang", "erts_internal", "io"] {
        let bytes =
            dreamvm_test_fixtures::otp_fixture_bytes(name).expect("committed OTP wrapper module");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse OTP wrapper");
        let module = lower(&repr, &table).expect("lower OTP wrapper");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate real OTP wrapper");
    }
    let group_leader = dreamvm_host_runtime::install_io_host(&mut sched, runtime.handle())
        .expect("install real I/O host");
    let vm = SchedulerRuntime::spawn_with_handle(sched, runtime.handle().clone())
        .expect("scheduler runtime starts");
    let actual: bool = vm
        .node()
        .eval_blocking(
            "node_eval_probe",
            "accounting_statistics",
            &[group_leader],
            Duration::from_secs(5),
        )
        .unwrap_or_else(|error| match error {
            EvalError::Raised(exception) => panic!(
                "statistics raise {:?} with stack {:?}",
                dreamvm_etf::owned_to_etf(exception.reason),
                dreamvm_etf::owned_to_etf(exception.stacktrace),
            ),
            error => panic!("statistics read the current VM's accounting owners: {error}"),
        });
    assert!(actual);
}

struct NativeGraphService {
    graph: OwnedTerm,
}
impl dreamvm_host_runtime::TypedGenServer for NativeGraphService {
    type Calls = dreamvm_host_runtime::NoMessage;
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
    fn handle_foreign_call(
        &mut self,
        _: OwnedTerm,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedCallReply<OwnedTerm, Self> {
        dreamvm_host_runtime::TypedCallReply::Reply(self.graph.clone())
    }
}

fn native_graph_service(
    arguments: OwnedTerm,
    name: erly_symbols::Atom,
    runtime: &tokio::runtime::Handle,
) -> Result<dreamvm_host_runtime::PlannedChild, dreamvm_sched::SelectedNativeChildFactoryRefusal> {
    Ok(
        dreamvm_host_runtime::ServiceSpec::typed(move || NativeGraphService {
            graph: arguments.clone(),
        })
        .registered(name)
        .start(runtime),
    )
}

fn native_graph_rejection(
    arguments: OwnedTerm,
    name: erly_symbols::Atom,
    runtime: &tokio::runtime::Handle,
) -> Result<dreamvm_host_runtime::PlannedChild, dreamvm_sched::SelectedNativeChildFactoryRefusal> {
    Ok(dreamvm_host_runtime::ServiceSpec::typed(move || {
        Err::<NativeGraphService, _>((erly_symbols::Atom::known("rejected"), arguments.clone()))
    })
    .registered(name)
    .start(runtime))
}

inventory::submit! {
    dreamvm_host_runtime::CompiledNativeChildRegistration {
        name: "native_graph_service",
        prepare: native_graph_service,
    }
}
inventory::submit! {
    dreamvm_host_runtime::CompiledNativeChildRegistration {
        name: "native_graph_rejection",
        prepare: native_graph_rejection,
    }
}

static NATIVE_GRAPH_RESOURCES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
struct NativeGraphResource {
    drops: Arc<std::sync::atomic::AtomicUsize>,
}
impl dreamvm_resources::NifResource for NativeGraphResource {
    const RESOURCE_NAME: &'static str = "native_graph_initialization";
    fn live_count() -> &'static std::sync::atomic::AtomicUsize {
        &NATIVE_GRAPH_RESOURCES
    }
}
impl Drop for NativeGraphResource {
    fn drop(&mut self) {
        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn native_spawn_preserves_resource_fun_graph_and_exact_init_failure() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("native factory runtime");
    let scheduler = scheduler();
    dreamvm_host_runtime::install_compiled_native_child_factories(&scheduler, runtime.handle());
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, runtime.handle().clone())
        .expect("existing scheduler runtime starts");
    let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let resource = dreamvm_resources::Resource::new_unregistered(NativeGraphResource {
        drops: Arc::clone(&drops),
    });
    let observed: bool = vm
        .node()
        .eval_blocking(
            "native_spawn_contract",
            "native_graph_contract",
            std::slice::from_ref(&resource),
            Duration::from_secs(5),
        )
        .expect("real BEAM native initialization graph and rejection contract");
    assert!(observed);
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(vm);
    drop(runtime);
    drop(resource);
    assert_eq!(
        drops.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the same shared resource retires after native child and failure sources"
    );
}
