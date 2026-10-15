//! End-to-end tests for typed `#[import]` wrappers against a real VM.
//!
//! A `#[beam_module]` targets a committed `.beam` fixture, and the generated
//! wrapper round-trips typed values through `Node`. This uses the same runtime
//! shape as `node_eval.rs`, driven through the macro surface instead of raw
//! `Node::eval`. The test does not need an Erlang installation at runtime.

#![cfg(feature = "beam")]

use std::str::FromStr;
use std::sync::{Arc, mpsc::channel};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_nif::{ImportError, beam_module};
use dreamvm_sched::Scheduler;

// The imported BEAM surface. `add/2` is exported by the fixture; `gone/1` is
// declared here but NOT exported by the module -- the stale-target case.
// `boom/0` crashes with a reason CONTAINING the atom `undefined`, and
// `deep_undef/0` hits an undef in a DIFFERENT module: both must classify as
// Raised, never as the import target's own Undef (the classifier is
// structural, not a string match).
#[beam_module("node_import_probe")]
mod probe {
    #[import]
    pub(super) fn add(a: i64, b: i64) -> i64;

    #[import]
    pub(super) fn gone(x: i64) -> i64;

    #[import]
    pub(super) fn boom() -> i64;

    #[import]
    pub(super) fn deep_undef() -> i64;

    #[import]
    pub(super) fn slow() -> i64;
}

fn boot() -> SchedulerRuntime {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    for fixture in ["node_import_probe", "convergence_apply_mailbox"] {
        let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse .beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate import probe through the canonical module owner");
    }

    SchedulerRuntime::spawn(sched).expect("scheduler runtime starts")
}

#[test]
fn generated_import_round_trips_typed_against_a_real_beam() {
    let vm = boot();

    // The generated blocking wrapper encodes (7, 35), evals
    // node_import_probe:add/2 on a crash-isolated runner through Node, and
    // decodes the i64.
    let result =
        probe::add_blocking(vm.node(), 7, 35, Duration::from_secs(1)).expect("import add/2");
    assert_eq!(result, 42);

    drop(vm);
}

#[test]
fn generated_blocking_import_honors_its_timeout() {
    let vm = boot();

    let outcome = probe::slow_blocking(vm.node(), Duration::from_millis(25));
    assert!(
        matches!(outcome, Err(ImportError::Timeout)),
        "a stuck blocking import must time out, got {outcome:?}"
    );

    drop(vm);
}

#[test]
fn generated_blocking_import_uses_the_shared_runtime_boundary() {
    let vm = boot();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");

    let direct = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.block_on(async { probe::add_blocking(vm.node(), 7, 35, Duration::from_secs(1)) })
    }));
    assert!(
        direct.is_err(),
        "a current-thread runtime cannot drive a blocking import directly"
    );

    let node = vm.node().clone();
    let result = runtime
        .block_on(async {
            tokio::task::spawn_blocking(move || {
                probe::add_blocking(&node, 7, 35, Duration::from_secs(1))
            })
            .await
        })
        .expect("blocking import task joins")
        .expect("import add/2");
    assert_eq!(result, 42);

    drop(vm);
}

#[test]
fn generated_async_import_round_trips_and_honors_its_timeout() {
    let vm = boot();
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");

    runtime.block_on(async {
        let sum = probe::add(vm.node(), 7, 35, std::time::Duration::from_secs(1))
            .await
            .expect("async import add/2");
        assert_eq!(sum, 42);

        let missing = probe::gone(vm.node(), 1, std::time::Duration::from_secs(1)).await;
        assert!(matches!(missing, Err(ImportError::Undef { .. })));

        let timed_out = probe::slow(vm.node(), std::time::Duration::from_millis(25)).await;
        assert!(matches!(timed_out, Err(ImportError::Timeout)));
    });

    drop(vm);
}

#[test]
fn generated_fiber_import_parks_and_preserves_the_import_error_contract() {
    let vm = boot();
    let (tx, rx) = channel();

    vm.node()
        .spawn_process_blocking(
            ProcessSpec::fiber(move |fiber| {
                // Complete the spawn handshake before the body parks in its
                // first outbound import.
                let _ = fiber.try_recv::<u8>();

                let sum = probe::add_fiber(fiber, 7, 35, Duration::from_secs(1))
                    .expect("fiber import add/2");
                let missing = matches!(
                    probe::gone_fiber(fiber, 1, Duration::from_secs(1)),
                    Err(ImportError::Undef { .. })
                );
                let deep_undef = matches!(
                    probe::deep_undef_fiber(fiber, Duration::from_secs(1)),
                    Err(ImportError::Raised(_))
                );
                let timed_out = matches!(
                    probe::slow_fiber(fiber, Duration::from_millis(25)),
                    Err(ImportError::Timeout)
                );

                tx.send((sum, missing, deep_undef, timed_out))
                    .expect("test receiver remains alive");
                Ok(())
            })
            .registered(erly_symbols::Atom::from_utf8(b"typed_import_fiber").expect("valid atom")),
        )
        .expect("spawn fiber import caller");

    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("fiber import caller reports its outcomes"),
        (42, true, true, true)
    );

    drop(vm);
}

#[test]
fn a_missing_export_surfaces_as_import_error_undef() {
    let vm = boot();

    // node_import_probe:gone/1 is not exported: the runner raises undef, which
    // surfaces as Undef -- the BEAM-shaped stale-target contract.
    match probe::gone_blocking(vm.node(), 1, Duration::from_secs(1)) {
        Err(ImportError::Undef {
            function, arity, ..
        }) => {
            assert_eq!(function, "gone");
            assert_eq!(arity, 1);
        }
        other => panic!("expected Undef for a missing export, got {other:?}"),
    }

    drop(vm);
}

#[test]
fn a_crash_reason_containing_undefined_is_not_misclassified_as_undef() {
    let vm = boot();

    // boom/0 raises {badmatch, undefined}. The target exists and ran, so this
    // is the callee's own exception, never a stale-target Undef.
    match probe::boom_blocking(vm.node(), Duration::from_secs(1)) {
        Err(ImportError::Raised(exception)) => {
            let reason = dreamvm_etf::owned_to_etf(exception.reason)
                .expect("project the callee's exact exception reason");
            assert_eq!(
                reason,
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::from_str("badmatch").unwrap()),
                    erly_etf::Term::Atom(erly_symbols::Atom::from_str("undefined").unwrap()),
                ]),
            );
        }
        other => panic!("expected Raised for a callee crash, got {other:?}"),
    }

    drop(vm);
}

#[test]
fn an_undef_deeper_in_the_callee_is_the_callees_crash_not_a_stale_target() {
    let vm = boot();

    // deep_undef/0 EXISTS and runs, then calls a missing module: the undef
    // names no_such_module_anywhere, not the import's own target, so the
    // structural classifier must report the callee's crash.
    match probe::deep_undef_blocking(vm.node(), Duration::from_secs(1)) {
        Err(ImportError::Raised(exception)) => {
            let reason =
                dreamvm_etf::owned_to_etf(exception.reason).expect("project the deep undef reason");
            assert_eq!(
                reason,
                erly_etf::Term::Atom(erly_symbols::Atom::from_str("undef").unwrap()),
            );
            let stacktrace = dreamvm_etf::owned_to_etf(exception.stacktrace)
                .expect("project the deep undef stacktrace");
            let erly_etf::Term::List { elements, .. } = &stacktrace else {
                panic!("the deep undef must retain its stacktrace list");
            };
            let Some(erly_etf::Term::Tuple(frame)) = elements.first() else {
                panic!("the deep undef must retain its original first frame");
            };
            assert_eq!(frame.len(), 4);
            assert_eq!(
                frame[0],
                erly_etf::Term::Atom(
                    erly_symbols::Atom::from_str("no_such_module_anywhere").unwrap(),
                )
            );
            assert_eq!(
                frame[1],
                erly_etf::Term::Atom(erly_symbols::Atom::from_str("huge_gaping_hole").unwrap(),)
            );
            assert_eq!(frame[2], erly_etf::Term::Nil);
        }
        other => panic!("expected Raised for a deep undef, got {other:?}"),
    }

    drop(vm);
}

// Process imports share the existing fixture and original resident endpoint.
#[beam_module("node_import_probe")]
mod process_probe {
    #[import(process)]
    pub(super) fn add(a: i64, b: i64) -> i64;

    #[import(process)]
    pub(super) fn boom() -> i64;

    #[import(process)]
    pub(super) fn gone(x: i64) -> i64;
}

#[test]
fn generated_process_imports_preserve_context_after_caught_errors() {
    let runtime = boot();
    let (done, received) = channel();
    let async_done = done.clone();
    let asynchronous = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let pid = context.self_pid();
            context.send(pid.clone(), 17_u64).unwrap();
            assert_eq!(process_probe::add(&mut context, 7, 35).await.unwrap(), 42);
            assert!(matches!(
                process_probe::boom(&mut context).await,
                Err(ImportError::Raised(_))
            ));
            assert!(matches!(process_probe::gone(&mut context, 8).await,
                Err(ImportError::Undef { module, function, arity: 1 })
                if module == "node_import_probe" && function == "gone"));
            assert_eq!(process_probe::add(&mut context, 1, 2).await.unwrap(), 3);
            assert!(matches!(
                context.recv::<u64>().await,
                Some(dreamvm_messaging::Delivery::Info(17))
            ));
            assert_eq!(context.self_pid(), pid);
            async_done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    let threaded = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
            let thread = std::thread::current().id();
            let pid = context.self_pid();
            context.send(pid.clone(), 23_u64).unwrap();
            assert_eq!(
                process_probe::add_blocking(&mut context, 7, 35).unwrap(),
                42
            );
            assert!(matches!(
                process_probe::boom_blocking(&mut context),
                Err(ImportError::Raised(_))
            ));
            assert!(matches!(process_probe::gone_blocking(&mut context, 8),
                Err(ImportError::Undef { module, function, arity: 1 })
                if module == "node_import_probe" && function == "gone"));
            assert_eq!(process_probe::add_blocking(&mut context, 1, 2).unwrap(), 3);
            assert!(matches!(
                context.recv::<u64>(),
                Some(dreamvm_messaging::Delivery::Info(23))
            ));
            assert_eq!(context.self_pid(), pid);
            assert_eq!(std::thread::current().id(), thread);
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    drop((asynchronous, threaded));
    drop(runtime);
}

#[beam_module("convergence_apply_mailbox")]
mod process_mail {
    #[import(process)]
    pub(super) fn take_wait_started(tag: erly_symbols::Atom) -> i64;
}

#[test]
fn dropping_active_generated_process_import_closes_the_original_context() {
    let runtime = boot();
    let (cancel, canceled) = tokio::sync::oneshot::channel();
    let (done, received) = channel();
    let process = runtime.node().spawn_process_blocking(
        ProcessSpec::async_task(move |mut context| async move {
            {
                let pending = process_mail::take_wait_started(&mut context,
                    erly_symbols::Atom::known("release_import"));
                tokio::pin!(pending);
                tokio::select! {
                    result = &mut pending => panic!("slow import returned before cancellation: {result:?}"),
                    _ = canceled => {}
                }
            }
            assert_eq!(context.send(context.self_pid(), 11_u64),
                Err(dreamvm_host_runtime::ProcessEffectError::ProcessGone));
            done.send(()).unwrap();
            Ok(())
        })
    ).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let summary = process.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the original process did not enter its applied receive: {summary:?}"
        );
        std::thread::yield_now();
    }
    cancel.send(()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    while process.summary_blocking().unwrap().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "dropping the import did not retire the original process"
        );
        std::thread::yield_now();
    }
    drop(runtime);
}

struct ImportArgument {
    value: i64,
    drops: Arc<std::sync::atomic::AtomicUsize>,
    panic_encode: bool,
    panic_drop: bool,
}

impl dreamvm_nif::Encode for ImportArgument {
    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_nif::__private::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
    {
        assert!(!self.panic_encode, "process import encoding incident");
        dreamvm_nif::Encode::encode_selected(&self.value, context)
    }
}

impl Drop for ImportArgument {
    fn drop(&mut self) {
        self.drops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert!(
            !self.panic_drop,
            "process import source retirement incident"
        );
    }
}

#[beam_module("node_import_probe")]
mod source_probe {
    #[import(process)]
    pub(super) fn add(a: ImportArgument, b: ImportArgument) -> i64;
}

#[test]
fn unpolled_generated_process_import_retires_inputs_without_canceling_the_context() {
    let runtime = boot();
    let (done, received) = channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let argument = |value| ImportArgument {
                value,
                drops: drops.clone(),
                panic_encode: false,
                panic_drop: false,
            };
            let pending = source_probe::add(&mut context, argument(7), argument(35));
            assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 2);
            drop(pending);
            assert_eq!(process_probe::add(&mut context, 4, 5).await.unwrap(), 9);
            context.send(context.self_pid(), 13_u64).unwrap();
            assert!(matches!(
                context.recv::<u64>().await,
                Some(dreamvm_messaging::Delivery::Info(13))
            ));
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(process);
    drop(runtime);
}

#[test]
fn generated_process_import_preserves_system_limit_across_independent_source_panics() {
    for panic_encode in [false, true] {
        let runtime = boot();
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let original_drops = drops.clone();
        let (done, received) = channel();
        let process = runtime
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
                assert!(context.recv::<()>().await.is_some());
                let argument = |value| ImportArgument {
                    value,
                    drops: original_drops.clone(),
                    panic_encode,
                    panic_drop: true,
                };
                assert!(matches!(
                    source_probe::add(&mut context, argument(7), argument(35)).await,
                    Err(ImportError::Dispatch { .. })
                ));
                assert_eq!(original_drops.load(std::sync::atomic::Ordering::Relaxed), 2);
                assert_eq!(
                    context.send(context.self_pid(), 1_u64),
                    Err(dreamvm_host_runtime::ProcessEffectError::ProcessGone)
                );
                done.send(()).unwrap();
                Ok(())
            }))
            .unwrap();
        let target = process.pid().clone();
        let (armed, armed_rx) = channel();
        let (reason, reason_rx) = channel();
        let observer = runtime
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
                let _monitor = context.monitor(target).await.unwrap();
                context.ready();
                armed.send(()).unwrap();
                while let Some(delivery) = context.recv::<u64>().await {
                    if let dreamvm_messaging::Delivery::Down { reason: value, .. } = delivery {
                        reason.send(value).unwrap();
                        break;
                    }
                }
                Ok(())
            }))
            .unwrap();
        armed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        process.send_blocking(()).unwrap();
        received.recv_timeout(Duration::from_secs(5)).unwrap();
        let reason = reason_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason).unwrap(),
            erly_etf::Term::Atom(erly_symbols::Atom::known("system_limit"))
        );
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 2);
        drop((process, observer));
        drop(runtime);
    }
}

static LIVE_IMPORT_RESOURCES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct ImportResource(Arc<std::sync::atomic::AtomicUsize>);
impl dreamvm_resources::NifResource for ImportResource {
    const RESOURCE_NAME: &'static str = "prepared_process_import_resource";
    fn live_count() -> &'static std::sync::atomic::AtomicUsize {
        &LIVE_IMPORT_RESOURCES
    }
}
impl Drop for ImportResource {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        panic!("prepared import resource retirement");
    }
}

#[beam_module("node_import_probe")]
mod resource_probe {
    #[import(process)]
    pub(super) fn add(
        a: dreamvm_resources::Resource<ImportResource>,
        b: dreamvm_resources::Resource<ImportResource>,
    ) -> i64;
}

#[test]
fn unpolled_generated_process_import_retires_final_resource_owners() {
    let runtime = boot();
    let (done, received) = channel();
    let process = runtime
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let a = dreamvm_resources::Resource::new(ImportResource(drops.clone()));
            let b = dreamvm_resources::Resource::new(ImportResource(drops.clone()));
            let pending = resource_probe::add(&mut context, a, b);
            assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 0);
            assert!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pending))).is_ok()
            );
            assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 2);
            assert_eq!(process_probe::add(&mut context, 4, 5).await.unwrap(), 9);
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(process);
    drop(runtime);
}

#[test]
fn generated_fiber_import_source_incidents_keep_system_limit_and_original_thread_drop() {
    struct BodyDrop(
        std::thread::ThreadId,
        std::sync::mpsc::Sender<(std::thread::ThreadId, std::thread::ThreadId)>,
    );
    impl Drop for BodyDrop {
        fn drop(&mut self) {
            self.1.send((self.0, std::thread::current().id())).unwrap();
        }
    }
    for panic_encode in [false, true] {
        let runtime = boot();
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let source_drops = drops.clone();
        let (retired, retired_rx) = channel();
        let process = runtime
            .node()
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let _body = BodyDrop(std::thread::current().id(), retired);
                let _ = fiber
                    .apply(
                        erly_symbols::Atom::known("erlang"),
                        erly_symbols::Atom::known("process_flag"),
                        vec![
                            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(
                                "trap_exit",
                            )),
                            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(
                                "true",
                            )),
                        ],
                    )
                    .unwrap();
                assert!(matches!(
                    fiber.recv::<()>(),
                    dreamvm_messaging::Delivery::Info(())
                ));
                let argument = |value| ImportArgument {
                    value,
                    drops: source_drops.clone(),
                    panic_encode,
                    panic_drop: true,
                };
                let _ = source_probe::add_fiber(fiber, argument(7), argument(35));
                panic!("a source incident must never resume the Fiber continuation")
            }))
            .unwrap();
        let target = process.pid().clone();
        let (armed, armed_rx) = channel();
        let (reason, reason_rx) = channel();
        let observer = runtime
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
                let _monitor = context.monitor(target).await.unwrap();
                context.ready();
                armed.send(()).unwrap();
                while let Some(delivery) = context.recv::<u64>().await {
                    if let dreamvm_messaging::Delivery::Down { reason: value, .. } = delivery {
                        reason.send(value).unwrap();
                        break;
                    }
                }
                Ok(())
            }))
            .unwrap();
        armed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        process.send_blocking(()).unwrap();
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason_rx.recv_timeout(Duration::from_secs(5)).unwrap())
                .unwrap(),
            erly_etf::Term::Atom(erly_symbols::Atom::known("system_limit"))
        );
        let (original, actual) = retired_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(original, actual);
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 2);
        drop((process, observer, runtime));
    }
}
