#![cfg(feature = "beam")]

//! Real BEAM calls retain selected trap futures and publish their built results.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifFn, BifRegistration, BifVisibility, NativeCall, NativeOutcome,
};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, Pid};

#[cfg(feature = "test-observability")]
static COMPOUND_CALLBACKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn trapping_bif<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::TrapFuture(Box::pin(async {
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
            let result = builder.small(42)?;
            builder.select_result(result)
        }))
    }))
}

#[cfg(feature = "test-observability")]
fn process_local_trapping_bif<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    COMPOUND_CALLBACKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    NativeOutcome::TrapFuture(Box::pin(async {
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
            let mut result = builder.nil()?;
            for value in [3, 2, 1] {
                let head = builder.small(value)?;
                result = builder.cons(head, result)?;
            }
            builder.select_result(result)
        }))
    }))
}

fn scheduler_with_trap_bif(callback: BifFn) -> (Scheduler, Pid) {
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("pending_trap_resume"))
            .expect("parse committed real trap caller");
    let mut table = BifTable::new();
    table.extend_entries([BifRegistration {
        module: "test",
        function: "trap_bif",
        arity: 0,
        func: callback,
        cost_model: BifCostModel::Constant(1),
        cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }]);
    let module = dreamvm_ir::lower(&repr, &table).expect("lower real selected trap caller");
    let mut sched = Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    let owner = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate real caller");
    let function = sched.atom_table().intern("run").expect("entry atom");
    let pid = sched.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    (sched, pid)
}

fn drive_to_exit(sched: &mut Scheduler, pid: &Pid, max_slots: usize) -> OwnedTerm {
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(done, SchedulerExitReason::Normal, value) if done == *pid => {
                return value;
            }
            RunResult::Exited(done, reason, _) if done == *pid => {
                panic!("trap caller exits abnormally: {reason:?}")
            }
            RunResult::Exception(done, error) if done == *pid => {
                panic!("trap caller raises: {error:?}")
            }
            _ => {}
        }
    }
    panic!("process did not exit within {max_slots} slots");
}

#[test]
fn bif_return_trap_parks_and_resumes_with_future_result() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _entered = runtime.enter();
    let (mut sched, pid) = scheduler_with_trap_bif(trapping_bif as BifFn);
    let first = sched.run_one();
    assert!(
        matches!(first, RunResult::Waiting(_)),
        "expected trap Waiting, got {first:?}"
    );
    sched
        .test_with_resident(&pid, |process| {
            assert_eq!(process.status, ProcessStatus::TrapWaiting);
            assert!(process.pending_trap.is_some());
        })
        .expect("trap caller remains alive");
    let value = drive_to_exit(&mut sched, &pid, 5);
    assert_eq!(
        dreamvm_etf::owned_to_etf(value).expect("project actual trap result"),
        erly_etf::Term::SmallInteger(42)
    );
    assert!(!sched.test_contains_resident(&pid));
}

/// The resume recipe builds the compound result in the exact destination owner.
#[cfg(feature = "test-observability")]
#[test]
fn process_local_compound_trap_result_is_adopted_once() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _entered = runtime.enter();
    COMPOUND_CALLBACKS.store(0, std::sync::atomic::Ordering::SeqCst);
    let (mut sched, pid) = scheduler_with_trap_bif(process_local_trapping_bif as BifFn);
    assert!(matches!(sched.run_one(), RunResult::Waiting(_)));
    let value = drive_to_exit(&mut sched, &pid, 10);
    assert_eq!(
        dreamvm_etf::owned_to_etf(value).expect("project actual compound trap result"),
        erly_etf::Term::List {
            elements: vec![
                erly_etf::Term::SmallInteger(1),
                erly_etf::Term::SmallInteger(2),
                erly_etf::Term::SmallInteger(3)
            ],
            tail: Box::new(erly_etf::Term::Nil),
        }
    );
    assert_eq!(
        COMPOUND_CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the resumed destination build does not replay its native callback"
    );
    assert!(!sched.test_contains_resident(&pid));
}
