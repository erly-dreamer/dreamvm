//! Native external funs used as higher-order callbacks.
//!
//! The committed OTP-29 fixture calls `maps:update_with/3` with
//! `fun native_ho_native_target:{dirty,normal}/1`. On C BEAM the target's
//! bytecode bodies both add one. This test overlays native registrations for
//! those same MFAs and proves two runtime properties:
//!
//! - dirty metadata stages the callback through the scheduler, so its Trap
//!   parks and resumes the surrounding maps continuation without running the
//!   native body twice;
//! - a stateless Normal registration in the direct BIF table is staged once
//!   and returns through the same continuation path.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::{
    BifCostMetadata, BifRegistration, BifSchedule, NativeOutcome, ReductionChargeOwner,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::Term;

static TEST_LOCK: Mutex<()> = Mutex::new(());
static DIRTY_CALLS: AtomicUsize = AtomicUsize::new(0);
static NORMAL_CALLS: AtomicUsize = AtomicUsize::new(0);

fn dirty_callback(args: &[Term]) -> NativeOutcome {
    DIRTY_CALLS.fetch_add(1, Ordering::SeqCst);
    let value = args[0]
        .as_int()
        .expect("fixture callback receives an integer");
    NativeOutcome::Trap(Box::pin(async move { Ok(Term::int(value + 1)) }))
}

fn normal_callback(args: &[Term]) -> NativeOutcome {
    NORMAL_CALLS.fetch_add(1, Ordering::SeqCst);
    let value = args[0]
        .as_int()
        .expect("fixture callback receives an integer");
    NativeOutcome::Return(Term::int(value + 1))
}

fn bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend_entries([
        BifRegistration::manual(
            "native_ho_native_target",
            "dirty",
            1,
            1,
            dirty_callback as BifFn,
            BifCostMetadata::defaulted(
                ReductionChargeOwner::DispatchDescriptorAndContinuation,
                BifSchedule::DirtyCpu,
            ),
            env!("CARGO_PKG_NAME"),
            module_path!(),
        ),
        BifRegistration::manual(
            "native_ho_native_target",
            "normal",
            1,
            1,
            normal_callback as BifFn,
            BifCostMetadata::legacy(),
            env!("CARGO_PKG_NAME"),
            module_path!(),
        ),
    ]);
    table
}

fn lower_fixture(name: &str, atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("committed fixture parses");
    lower(&repr, bifs).expect("committed fixture lowers")
}

fn scheduler_and_driver() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let atoms = AtomTable::default();
    let bifs = bif_table();
    let target = lower_fixture("native_ho_native_target", &atoms, &bifs);
    let driver = lower_fixture("native_ho_native_callback", &atoms, &bifs);
    let mut scheduler = Scheduler::new(atoms, bifs);
    scheduler
        .activate_portable_module(Arc::new(target))
        .expect("activate exact target owner");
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
    args: Vec<Term>,
) -> dreamvm_term::Pid {
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("fixture entry atom");
    scheduler.spawn_activated_module(driver, EntryPoint { function, args }, SpawnOpts::default())
}

fn expected_map() -> Term {
    let key = erly_symbols::Atom::from_utf8(b"value").expect("static atom");
    Term::map_from_pairs(vec![(Term::atom(key), Term::int(42))])
}

fn expected_sequential_maps() -> Term {
    let key = erly_symbols::Atom::from_utf8(b"value").expect("static atom");
    Term::tuple(vec![
        Term::map_from_pairs(vec![(Term::atom(key.clone()), Term::int(42))]),
        Term::map_from_pairs(vec![(Term::atom(key), Term::int(43))]),
    ])
}

fn expected_caught_then_map() -> Term {
    let caught = erly_symbols::Atom::from_utf8(b"caught").expect("static atom");
    Term::tuple(vec![Term::atom(caught), expected_map()])
}

fn ascending_list(count: usize) -> Term {
    (0..count).rev().fold(Term::nil(), |tail, value| {
        Term::cons(Term::int(value as i64), tail)
    })
}

fn assert_descending_list(value: &Term, count: usize) {
    let mut current = value;
    for expected in (0..count).rev() {
        let (head, tail) = current
            .as_cons()
            .unwrap_or_else(|| panic!("reversed list ended before element {expected}"));
        assert_eq!(head.as_int(), Some(expected as i64));
        current = tail;
    }
    assert!(current.is_nil(), "reversed list retained an improper tail");
}

#[test]
fn dirty_callback_parks_once_while_stateless_normal_callback_is_staged_once() {
    let _guard = TEST_LOCK.lock().unwrap();
    DIRTY_CALLS.store(0, Ordering::SeqCst);
    NORMAL_CALLS.store(0, Ordering::SeqCst);

    let (mut scheduler, driver) = scheduler_and_driver();
    let dirty_pid = spawn(&mut scheduler, driver.clone(), "run_dirty");

    // The outer maps BIF first stages its callback without invoking the body.
    assert!(matches!(scheduler.run_one(), RunResult::Yielded(pid) if pid == dirty_pid));
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 0);

    // The next slot invokes the staged dirty callback once and installs its
    // trap future. A retry here would duplicate native side effects.
    assert!(matches!(scheduler.run_one(), RunResult::Waiting(pid) if pid == dirty_pid));
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 1);

    let dirty_result = loop {
        match scheduler.run_one() {
            RunResult::Exited(pid, _, value) if pid == dirty_pid => break value,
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
    let normal_stage = scheduler.run_one();
    assert!(
        matches!(normal_stage, RunResult::Yielded(ref pid) if pid == &normal_pid),
        "Normal static callback was not staged exactly once: {normal_stage:?}"
    );
    assert_eq!(NORMAL_CALLS.load(Ordering::SeqCst), 0);
    let normal_result = scheduler.run_one();
    assert!(
        matches!(normal_result, RunResult::Exited(ref pid, _, ref value)
            if pid == &normal_pid && value == &expected_map()),
        "Normal native callback did not return through its staged continuation: \
         {normal_result:?}"
    );
    assert_eq!(NORMAL_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn sequential_dirty_callbacks_pop_each_continuation_before_reusing_the_stack() {
    let _guard = TEST_LOCK.lock().unwrap();
    DIRTY_CALLS.store(0, Ordering::SeqCst);

    let (mut scheduler, driver) = scheduler_and_driver();
    let pid = spawn(&mut scheduler, driver, "run_dirty_twice");

    assert!(matches!(scheduler.run_one(), RunResult::Yielded(ref yielded) if yielded == &pid));
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 0);
    assert!(matches!(scheduler.run_one(), RunResult::Waiting(ref waiting) if waiting == &pid));
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 1);

    // Completing the first callback resumes its maps continuation, pops that
    // apply-fun frame, and stages the second independent callback.
    assert!(matches!(scheduler.run_one(), RunResult::Yielded(ref yielded) if yielded == &pid));
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 1);
    assert!(matches!(scheduler.run_one(), RunResult::Waiting(ref waiting) if waiting == &pid));
    assert_eq!(DIRTY_CALLS.load(Ordering::SeqCst), 2);

    let result = loop {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if exited == pid => break value,
            RunResult::Exception(failed, exception) if failed == pid => {
                panic!("sequential dirty callback raised unexpectedly: {exception:?}")
            }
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
    const COUNT: usize = 160_003;

    let (mut scheduler, driver) = scheduler_and_driver();
    let pid = spawn_args(
        &mut scheduler,
        driver,
        "run_reverse",
        vec![ascending_list(COUNT)],
    );

    // The higher-order maps BIF stages lists:reverse/1 uniformly.
    assert!(matches!(scheduler.run_one(), RunResult::Yielded(ref yielded) if yielded == &pid));
    // The first native activation exhausts its bounded CPU slice.
    assert!(matches!(scheduler.run_one(), RunResult::Yielded(ref yielded) if yielded == &pid));

    let result = loop {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if exited == pid => break value,
            RunResult::Yielded(yielded) if yielded == pid => {}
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
    NORMAL_CALLS.store(0, Ordering::SeqCst);

    let (mut scheduler, driver) = scheduler_and_driver();
    let pid = spawn(&mut scheduler, driver, "run_resume_error_caught");

    let result = loop {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if exited == pid => break value,
            RunResult::Yielded(yielded) if yielded == pid => {}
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
