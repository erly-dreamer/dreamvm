//! Native external funs used as higher-order callbacks.
//!
//! The committed OTP-29 fixture calls `maps:update_with/3` with
//! `fun native_ho_native_target:{dirty,normal}/1`. On C BEAM the target's
//! bytecode bodies both add one. This test overlays native registrations for
//! those same MFAs and proves two runtime properties:
//!
//! - a generated Rustler dirty callback stages its worker through the scheduler,
//!   so its trap
//!   parks and resumes the surrounding maps continuation without running the
//!   native body twice;
//! - the loaded maps wrapper calls a stateless Normal registration directly,
//!   executes it once synchronously, and returns the expected map.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostMetadata, BifCostModel, BifRegistration, BifVisibility, NativeCall,
    NativeOutcome,
};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::TrapCompletion;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::OwnedTerm;
use erly_etf::Term as EtfTerm;

static TEST_LOCK: Mutex<()> = Mutex::new(());
static DIRTY_CALLS: AtomicUsize = AtomicUsize::new(0);
static NORMAL_CALLS: AtomicUsize = AtomicUsize::new(0);

fn callback_value(args: BifArgs<'_>) -> i64 {
    args.with_term_ref(0, |value| value.as_small())
        .expect("fixture argument projection")
        .expect("fixture callback receives an integer")
}

#[rustler::nif(name = "dirty", schedule = "DirtyCpu")]
fn dirty_callback(value: i64) -> i64 {
    DIRTY_CALLS.fetch_add(1, Ordering::SeqCst);
    value + 1
}

rustler::init!("native_ho_native_target");

fn normal_callback<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NORMAL_CALLS.fetch_add(1, Ordering::SeqCst);
    let value = callback_value(args);
    call.return_small(args, value + 1)
        .expect("install callback answer")
}

fn bif_table() -> BifTable {
    let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table.extend_entries([BifRegistration {
        module: "native_ho_native_target",
        function: "normal",
        arity: 1,
        func: normal_callback,
        cost_model: BifCostModel::Constant(1),
        cost_metadata: BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }]);
    table
}

fn lower_fixture(name: &str, bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("committed fixture parses");
    lower(&repr, bifs).expect("committed fixture lowers")
}

fn scheduler_and_driver() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let atoms = AtomTable::default();
    let bifs = bif_table();
    let target = lower_fixture("native_ho_native_target", &bifs);
    let driver = lower_fixture("native_ho_native_callback", &bifs);
    let mut scheduler = Scheduler::new(atoms, bifs).expect("qualified test VM clock");
    // Higher-order maps and lists calls execute the pinned OTP wrappers.
    for name in ["erlang", "maps", "lists"] {
        let bytes =
            dreamvm_test_fixtures::otp_fixture_bytes(name).expect("committed pinned OTP module");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned wrapper");
        let module = lower(&repr, &bif_table()).expect("lower pinned wrapper");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate pinned wrapper");
    }
    let target = scheduler
        .activate_portable_module(Arc::new(target))
        .expect("activate exact target owner");
    let load = scheduler.atom_table().intern("load").expect("load entry");
    let loader = scheduler.spawn_activated_module(
        target,
        EntryPoint {
            function: load,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut loaded = false;
    for _ in 0..2_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if pid == loader =>
            {
                assert!(
                    matches!(dreamvm_etf::owned_to_etf(value).expect("project load result"), EtfTerm::Atom(ref atom) if atom.as_str() == "ok")
                );
                loaded = true;
                break;
            }
            RunResult::Exception(pid, error) if pid == loader => {
                panic!("real NIF activation failed: {error:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    assert!(loaded, "real NIF activation did not finish in 2000 slots");
    let driver = scheduler
        .activate_portable_module(Arc::new(driver))
        .expect("activate exact driver owner");
    (scheduler, driver)
}

fn spawn(
    scheduler: &mut Scheduler,
    driver: Arc<ActivatedExecutionModule>,
    function: &str,
) -> dreamvm_term::Pid {
    spawn_args(scheduler, driver, function, vec![])
}

fn spawn_args(
    scheduler: &mut Scheduler,
    driver: Arc<ActivatedExecutionModule>,
    function: &str,
    args: Vec<OwnedTerm>,
) -> dreamvm_term::Pid {
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("fixture entry atom");
    scheduler.spawn_activated_module(driver, EntryPoint { function, args }, SpawnOpts::default())
}

fn expected_integer(value: i32) -> EtfTerm {
    if let Ok(value) = u8::try_from(value) {
        EtfTerm::SmallInteger(value)
    } else {
        EtfTerm::Integer(value)
    }
}

fn expected_map() -> EtfTerm {
    let key = erly_symbols::Atom::from_utf8(b"value").expect("static atom");
    EtfTerm::Map(vec![(EtfTerm::Atom(key), expected_integer(42))])
}

fn expected_sequential_maps() -> EtfTerm {
    let key = erly_symbols::Atom::from_utf8(b"value").expect("static atom");
    EtfTerm::Tuple(vec![
        expected_map(),
        EtfTerm::Map(vec![(EtfTerm::Atom(key), expected_integer(43))]),
    ])
}

fn expected_caught_then_map() -> EtfTerm {
    let caught = erly_symbols::Atom::from_utf8(b"caught").expect("static atom");
    EtfTerm::Tuple(vec![EtfTerm::Atom(caught), expected_map()])
}

fn ascending_list(scheduler: &mut Scheduler, count: usize) -> OwnedTerm {
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let mut tail = builder.nil()?;
            for value in (0..count).rev() {
                let head = builder.small(value as i64)?;
                tail = builder.cons(head, tail)?;
            }
            builder.select_result(tail)
        }))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        scheduler,
        dreamvm_fiber::FiberFuture::new(coroutine, "callback-input".to_owned()),
    );
    for _ in 0..2_000 {
        match scheduler.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("input producer raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("canonical input producer did not complete in 2000 slots");
}

fn assert_descending_list(value: &EtfTerm, count: usize) {
    let EtfTerm::List { elements, tail } = value else {
        panic!("reversed result is not a list: {value:?}")
    };
    assert_eq!(elements.len(), count);
    for (value, expected) in elements.iter().zip((0..count).rev()) {
        assert_eq!(*value, expected_integer(expected as i32));
    }
    assert!(
        matches!(tail.as_ref(), EtfTerm::Nil),
        "reversed list retained an improper tail"
    );
}

fn drive_dirty_admission(scheduler: &mut Scheduler, pid: &dreamvm_term::Pid) {
    loop {
        let result = scheduler.run_one();
        match result {
            RunResult::Waiting(ref waiting)
                if waiting == pid && scheduler.test_has_parked_direct_process_bif_trap(pid) =>
            {
                return;
            }
            RunResult::Yielded(ref yielded) | RunResult::Waiting(ref yielded) if yielded == pid => {
            }
            RunResult::Exception(
                ref failed,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if failed == pid => {
                let (class, flags, reason, stacktrace) = exception.into_parts();
                panic!(
                    "dirty callback admission raised {class:?} ({flags:?}): {:?}, stacktrace: {:?}",
                    dreamvm_etf::owned_to_etf(reason),
                    dreamvm_etf::owned_to_etf(stacktrace)
                );
            }
            RunResult::Drained => std::thread::yield_now(),
            other => panic!("dirty callback did not install its selected trap: {other:?}"),
        }
    }
}

#[test]
fn dirty_callback_parks_once_while_stateless_normal_callback_runs_once() {
    let _guard = TEST_LOCK.lock().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("dirty worker runtime");
    let _entered = runtime.enter();
    DIRTY_CALLS.store(0, Ordering::SeqCst);
    NORMAL_CALLS.store(0, Ordering::SeqCst);

    let (mut scheduler, driver) = scheduler_and_driver();
    let dirty_pid = spawn(&mut scheduler, driver.clone(), "run_dirty");

    // The real maps wrapper reaches dirty admission before the worker body runs.
    let first = scheduler.run_one();
    assert!(
        matches!(&first, RunResult::Yielded(pid) if pid == &dirty_pid),
        "dirty callback initial staging: {first:?}"
    );
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 0);

    // Drive the real wrapper until the generated worker owns its selected trap.
    // The worker can start after this slot; completion proves exactly one call.
    drive_dirty_admission(&mut scheduler, &dirty_pid);
    assert!(DIRTY_CALLS.load(Ordering::SeqCst) <= 1);

    let dirty_result = loop {
        match scheduler.run_one() {
            RunResult::Exited(pid, _, value) if pid == dirty_pid => {
                break dreamvm_etf::owned_to_etf(value).expect("project callback result");
            }
            RunResult::Exception(pid, exception) if pid == dirty_pid => {
                panic!("dirty callback raised unexpectedly: {exception:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    };
    assert_eq!(dirty_result, expected_map());
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 1);

    let normal_pid = spawn(&mut scheduler, driver, "run_normal");
    // maps.beam invokes the external fun through ordinary CallFun. Its
    // Normal registration completes synchronously in this first drive.
    let normal_first = scheduler.run_one();
    assert!(
        matches!(normal_first, RunResult::Yielded(ref pid) if pid == &normal_pid),
        "Normal static callback must complete in its first drive: {normal_first:?}"
    );
    assert_eq!(NORMAL_CALLS.load(Ordering::SeqCst), 1);
    loop {
        match scheduler.run_one() {
            RunResult::Exited(pid, _, value) if pid == normal_pid => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("project normal result"),
                    expected_map()
                );
                break;
            }
            RunResult::Yielded(pid) | RunResult::Waiting(pid) if pid == normal_pid => {}
            RunResult::Drained => std::thread::yield_now(),
            other => {
                panic!("Normal native callback did not return through its continuation: {other:?}")
            }
        }
    }
    assert_eq!(NORMAL_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn sequential_dirty_callbacks_pop_each_continuation_before_reusing_the_stack() {
    let _guard = TEST_LOCK.lock().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("dirty worker runtime");
    let _entered = runtime.enter();
    DIRTY_CALLS.store(0, Ordering::SeqCst);

    let (mut scheduler, driver) = scheduler_and_driver();
    let pid = spawn(&mut scheduler, driver, "run_dirty_twice");

    let first = scheduler.run_one();
    assert!(
        matches!(&first, RunResult::Yielded(yielded) if yielded == &pid),
        "callback initial staging: {first:?}"
    );
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 0);
    drive_dirty_admission(&mut scheduler, &pid);
    assert!(DIRTY_CALLS.load(Ordering::SeqCst) <= 1);

    // Completing the first callback resumes its maps continuation, pops that
    // apply-fun frame, and stages the second independent callback.
    loop {
        match scheduler.run_one() {
            RunResult::Yielded(yielded)
                if yielded == pid
                    && DIRTY_CALLS.load(Ordering::SeqCst) == 1
                    && !scheduler.test_has_parked_direct_process_bif_trap(&pid) =>
            {
                break;
            }
            RunResult::Yielded(yielded) | RunResult::Waiting(yielded) if yielded == pid => {}
            RunResult::Drained => std::thread::yield_now(),
            other => panic!("first dirty continuation did not stage its successor: {other:?}"),
        }
    }
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 1);
    drive_dirty_admission(&mut scheduler, &pid);
    assert!(DIRTY_CALLS.load(Ordering::SeqCst) <= 2);

    let result = loop {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if exited == pid => {
                break dreamvm_etf::owned_to_etf(value).expect("project callback result");
            }
            RunResult::Exception(failed, exception) if failed == pid => {
                panic!("sequential dirty callback raised unexpectedly: {exception:?}")
            }
            RunResult::Yielded(yielded) | RunResult::Waiting(yielded) if yielded == pid => {}
            RunResult::Drained => std::thread::yield_now(),
            other => panic!("unexpected sequential callback scheduler outcome: {other:?}"),
        }
    };
    assert_eq!(result, expected_sequential_maps());
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 2);
}

#[test]
fn yielding_static_bif_callback_uses_the_same_staged_continuation_path() {
    let _guard = TEST_LOCK.lock().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("dirty worker runtime");
    let _entered = runtime.enter();
    // The reverse/1 wrapper consumes two cells. Its remaining tail must
    // exceed reverse/2's bounded native slice of 160000 cells.
    const COUNT: usize = 160_003;

    let (mut scheduler, driver) = scheduler_and_driver();
    let input = ascending_list(&mut scheduler, COUNT);
    let pid = spawn_args(&mut scheduler, driver, "run_reverse", vec![input]);

    // The OTP maps wrapper calls lists:reverse/1, whose bytecode stages the
    // selected lists:reverse/2 continuation. Preparation can take several
    // turns; the actual native slice must yield with that owner still live.
    let mut bounded_slice_observed = false;
    for slot in 0..2_000 {
        let result = scheduler.run_one();
        match &result {
            RunResult::Yielded(yielded) | RunResult::Waiting(yielded) if yielded == &pid => {
                if scheduler.test_has_resident_yielding_bif(&pid) {
                    assert!(
                        matches!(&result, RunResult::Yielded(_)),
                        "the bounded native reverse slice must yield: {result:?}"
                    );
                    bounded_slice_observed = true;
                    break;
                }
            }
            other => panic!(
                "callback did not stage its resident yielding BIF after {slot} preparation slots: {other:?}"
            ),
        }
    }
    assert!(
        bounded_slice_observed,
        "callback did not yield with its resident BIF within 2000 preparation slots"
    );

    // Completing the remaining tail rejoins the original maps continuation.
    let resumed = scheduler.run_one();
    assert!(
        matches!(&resumed, RunResult::Yielded(yielded) if yielded == &pid),
        "callback reverse completion rejoins its continuation: {resumed:?}"
    );

    let result = loop {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if exited == pid => {
                break dreamvm_etf::owned_to_etf(value).expect("project callback result");
            }
            RunResult::Yielded(yielded) | RunResult::Waiting(yielded) if yielded == pid => {}
            RunResult::Exception(failed, exception) if failed == pid => {
                panic!("yielding static callback raised unexpectedly: {exception:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            other => panic!("unexpected yielding callback scheduler outcome: {other:?}"),
        }
    };
    assert_descending_list(&result, COUNT);
}

#[test]
fn resume_hook_exception_cleans_up_before_the_catch_handler_runs() {
    let _guard = TEST_LOCK.lock().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("dirty worker runtime");
    let _entered = runtime.enter();
    NORMAL_CALLS.store(0, Ordering::SeqCst);

    let (mut scheduler, driver) = scheduler_and_driver();
    let pid = spawn(&mut scheduler, driver, "run_resume_error_caught");

    let result = loop {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if exited == pid => {
                break dreamvm_etf::owned_to_etf(value).expect("project callback result");
            }
            RunResult::Yielded(yielded) | RunResult::Waiting(yielded) if yielded == pid => {}
            RunResult::Exception(failed, exception) if failed == pid => {
                panic!("caught resume-hook exception escaped unexpectedly: {exception:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            other => panic!("unexpected resume-error scheduler outcome: {other:?}"),
        }
    };

    assert_eq!(result, expected_caught_then_map());
    assert_eq!(NORMAL_CALLS.load(Ordering::SeqCst), 2);
}
