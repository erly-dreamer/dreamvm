//! `erlang:length/1` over a very long list must not starve its co-runners.
//!
//! `length/1` is the one guard BIF that is not constant-time. OTP slices it:
//! `erts_trapping_length_1` (`erts/emulator/beam/erl_bif_guard.c`) walks at most
//! `ERTS_BIF_REDS_LEFT(p) * 16` cons cells per activation and then reschedules,
//! so no `length/1` call, on any list, occupies a scheduler for more than
//! one slot. DREAM walked the whole cons spine inside one uninterrupted native
//! BIF body, so every other process on that scheduler waited for the walk to
//! finish. That is a scheduler-visible divergence, which
//! `docs/stewardship/beam-compatibility.md` puts inside DREAM's observable
//! contract.
//!
//! This test drives a real `Scheduler` with two real `.beam` processes and
//! measures the walk in the scheduler's own currency: **how many slot
//! boundaries the walk crosses**. That is the load-bearing assertion. Exit
//! ordering alone would not discriminate: unsliced, the walk still finishes
//! its slot with a reduction debt and yields once before the co-runner runs, so
//! the co-runner still exits first. What changes is that one uninterrupted
//! 200,000-cell slot becomes four bounded slices. Verified by disabling the
//! slice bound and re-running: the yield count drops from 4 to 1.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::lower;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, PreparedTermBuildPlan};

/// One slice is 4,000 reductions x 16 cells = 64,000 cells, so 200,000 cells
/// takes four slices and the walk must cross at least three slot boundaries.
const CELLS: i64 = 200_000;

fn build_scheduler() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bif_table = BifTable::new();
    let atom_table = AtomTable::default();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fairness_length"))
        .expect("parse fairness_length beam");
    let module = lower(&repr, &bif_table).expect("lower fairness_length");
    let mut sched = Scheduler::new(atom_table, bif_table);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, module)
}

fn long_list(scheduler: &mut Scheduler, cells: i64) -> OwnedTerm {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let mut tail = builder.nil()?;
        for n in 0..cells {
            let head = builder.small(n)?;
            tail = builder.cons(head, tail)?;
        }
        builder.select_result(tail)
    })
    .expect("prepare the long list in the selected builder");
    let (list, retirement_incident) = scheduler
        .test_with_resident_ops(|residents| {
            residents.with_term_domain_lease(|lease| {
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                    lease,
                    plan,
                    |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                        unreachable!("the list contains only integers")
                    },
                )
            })
        })
        .expect("build the long list in the scheduler's term domain");
    assert!(!retirement_incident);
    list
}

#[test]
fn length_over_a_long_list_does_not_starve_a_co_scheduled_process() {
    let (mut sched, module) = build_scheduler();
    let measure = sched
        .atom_table()
        .intern("measure")
        .expect("intern measure");
    let tick = sched.atom_table().intern("tick").expect("intern tick");

    let list = long_list(&mut sched, CELLS);

    // The walker is spawned first, so it holds the head of the run queue.
    let walker = sched.spawn_activated_module(
        Arc::clone(&module),
        EntryPoint {
            function: measure,
            args: vec![list],
        },
        SpawnOpts::default(),
    );
    let worker = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: tick,
            args: vec![OwnedTerm::portable_small(16).expect("portable worker count")],
        },
        SpawnOpts::default(),
    );

    let mut walker_yields = 0usize;
    let mut worker_exited_at: Option<usize> = None;
    let mut walker_exited_at: Option<usize> = None;

    for slot in 0..256 {
        match sched.run_one() {
            RunResult::Yielded(pid) if pid == walker => walker_yields += 1,
            RunResult::Yielded(pid) if pid == worker => {
                panic!("tick(16) fits in one slot; it must not yield")
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == worker => {
                worker_exited_at = Some(slot);
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("project worker result"),
                    erly_etf::Term::Atom("done".into()),
                    "the co-runner must finish its own work, not a partial result"
                );
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == walker => {
                walker_exited_at = Some(slot);
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("project walker result"),
                    erly_etf::Term::Integer(CELLS as i32),
                    "slicing must not change length/1's answer"
                );
            }
            RunResult::Drained => break,
            other => panic!("unexpected run result at slot {slot}: {other:?}"),
        }
        if walker_exited_at.is_some() && worker_exited_at.is_some() {
            break;
        }
    }

    let walker_exited_at = walker_exited_at.expect("the walker must finish counting");
    let worker_exited_at = worker_exited_at.expect("the co-runner must exit");

    // The fairness measurement. 200,000 cells at 64,000 per slice is four
    // slices, so the walk must release the scheduler at least three times.
    // Without slicing this is 1: a single yield after the whole spine has
    // already been walked in one uninterrupted slot.
    assert!(
        walker_yields >= 3,
        "a {CELLS}-cell length/1 must yield between slices; got {walker_yields} yields"
    );
    // Liveness corroboration: the co-runner is not left behind the walk.
    assert!(
        worker_exited_at < walker_exited_at,
        "the co-runner must finish before the walk does \
         (worker exited at slot {worker_exited_at}, walker at {walker_exited_at})"
    );
}
