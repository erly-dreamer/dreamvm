//! Real-BEAM coverage for permanent admission-home placement.
//!
//! A BEAM child stays on the scheduler that admits it. When that physical home
//! differs from the base `pid.id() % N` resolver, the admission transaction
//! publishes a static override so every sibling routes to the real owner.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler, SchedulerSet, home_index};
use erly_etf::Term;

fn spawn_burst_module(scheduler: &Scheduler) -> (DreamModule, dreamvm_term::AtomIndex) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_spawn_burst");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse fairness_spawn_burst.beam");
    let module = lower(&repr, &BifTable::new()).expect("lower fairness_spawn_burst.beam");
    let run = scheduler.atom_table().intern("run").expect("intern run");
    (module, run)
}

#[test]
fn spawn_burst_children_stay_local_with_coherent_routing() {
    const N: usize = 4;
    const K: i64 = 32;

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            home_index(pid, &domain, N).expect("spawned pids belong to the scheduler VM")
        }),
    );
    let mut schedulers = set.into_schedulers();
    let (module, run) = spawn_burst_module(&schedulers[0]);
    let module = schedulers[0]
        .activate_portable_module(Arc::new(module))
        .expect("activate spawn-burst module");
    let entry = schedulers[0]
        .prepare_selected_direct_entry(run, &[Term::Integer(K as i32)])
        .expect("admit exact burst argument");
    let parent = schedulers[0].spawn_activated_module(module, entry, SpawnOpts::default());

    let mut owner = schedulers.remove(0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let children = owner
            .test_resident_pids()
            .into_iter()
            .filter(|pid| owner.has_task(pid) && *pid != parent)
            .count();
        if children >= K as usize || std::time::Instant::now() >= deadline {
            break;
        }
        match owner.run_one() {
            RunResult::Drained => owner.park_for_io_public(1),
            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => break,
            _ => {}
        }
    }

    let children: Vec<_> = owner
        .test_resident_pids()
        .into_iter()
        .filter(|pid| owner.has_task(pid) && *pid != parent)
        .collect();
    assert_eq!(children.len(), K as usize, "the complete burst is admitted");
    let placement = owner.migration_override();
    let domain = owner.vm_identity_domain().clone();
    let mut overrides = 0usize;
    let mut departing_child = None;
    for child in &children {
        assert!(
            owner.test_contains_resident(child),
            "the admitting scheduler remains the child's physical owner"
        );
        let base_home = home_index(child, &domain, N).expect("the child belongs to this VM");
        let expected_override = (base_home != 0).then_some(0);
        assert_eq!(placement.get(child), expected_override);
        overrides += usize::from(expected_override.is_some());
        if expected_override.is_some() && departing_child.is_none() {
            departing_child = Some(child.clone());
        }
        for sibling in &schedulers {
            assert!(
                !sibling.test_contains_resident(child),
                "a sibling must route the child to its admitting scheduler"
            );
        }
    }
    assert!(
        overrides > 0,
        "the burst must exercise static override publication"
    );

    let departing = departing_child.expect("the burst includes a non-base child");
    owner.terminate_process(&departing, ExitReason::Kill);
    // The retained owner-exit service commits physical close before routing
    // cleanup becomes observable.
    while owner.test_contains_resident(&departing) && std::time::Instant::now() < deadline {
        match owner.run_one() {
            RunResult::Drained => owner.park_for_io_public(1),
            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => break,
            _ => {}
        }
    }
    assert!(
        !owner.test_contains_resident(&departing),
        "the exact departing child physically retires within the original deadline"
    );
    assert_eq!(
        placement.get(&departing),
        None,
        "exact exit cleanup removes the child's static placement override"
    );
}

#[test]
fn one_scheduler_admission_needs_no_placement_override() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let (module, run) = spawn_burst_module(&scheduler);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate one-scheduler burst module");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[Term::SmallInteger(0)])
        .expect("admit exact empty burst argument");
    scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    let _ = scheduler.run_one();
    assert!(scheduler.migration_override().is_empty());
}
