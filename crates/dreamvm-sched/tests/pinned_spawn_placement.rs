//! Real-BEAM coverage for permanent admission-home placement.
//!
//! A BEAM child stays on the scheduler that admits it. When that physical home
//! differs from the base `pid.id() % N` resolver, the admission transaction
//! publishes a static override so every sibling routes to the real owner.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ExitReason, Process, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet, home_index};
use dreamvm_term::Term;

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn spawn_burst_module(scheduler: &Scheduler) -> (DreamModule, dreamvm_term::AtomIndex) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_spawn_burst");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse fairness_spawn_burst.beam");
    let module = lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &BifTable::new(),
    )
    .expect("lower fairness_spawn_burst.beam");
    let run = scheduler.atom_table().intern("run").expect("intern run");
    (module, run)
}

#[test]
fn spawn_burst_children_stay_local_with_coherent_routing() {
    const N: usize = 4;
    const K: i64 = 32;

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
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
    schedulers[0].register_module(Arc::new(module.clone()));
    let parent = schedulers[0].spawn(
        module,
        EntryPoint {
            function: run,
            args: vec![Term::int(K)],
        },
        SpawnOpts::default(),
    );

    let mut owner = schedulers.remove(0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let children = owner
            .process_table()
            .iter_pids()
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
        .process_table()
        .iter_pids()
        .filter(|pid| owner.has_task(pid) && *pid != parent)
        .collect();
    assert_eq!(children.len(), K as usize, "the complete burst is admitted");
    let placement = owner.migration_override();
    let domain = owner.vm_identity_domain().clone();
    let mut overrides = 0usize;
    let mut reusable_child = None;
    for child in &children {
        assert!(
            owner.process_table().home_is_local(child),
            "the admitting scheduler remains the child's physical owner"
        );
        let base_home = home_index(child, &domain, N).expect("the child belongs to this VM");
        let expected_override = (base_home != 0).then_some(0);
        assert_eq!(placement.get(child), expected_override);
        overrides += usize::from(expected_override.is_some());
        if expected_override.is_some() && base_home != 1 && reusable_child.is_none() {
            reusable_child = Some(child.clone());
        }
        for sibling in &schedulers {
            assert!(
                !sibling.process_table().home_is_local(child),
                "a sibling must route the child to its admitting scheduler"
            );
        }
    }
    assert!(
        overrides > 0,
        "the burst must exercise static override publication"
    );

    let departing = reusable_child.expect("the burst includes a child non-base at homes 0 and 1");
    let directory = owner.process_table().pid_directory_handle();
    let old_generation = directory
        .directory_generation(&departing)
        .expect("the old resident retains one directory generation");
    owner.terminate_process(&departing, ExitReason::Kill);
    assert_eq!(
        placement.get(&departing),
        None,
        "exact exit cleanup removes the child's static placement override"
    );

    let mut replacement_owner = schedulers.remove(0);
    let mut replacement = Process::new(domain.clone(), departing.clone(), SpawnOpts::default());
    replacement.status = ProcessStatus::Runnable;
    assert_eq!(
        placement.get(&departing),
        None,
        "the replacement cannot inherit the old incarnation's home"
    );
    placement
        .prepare_fresh_set(&departing, 1)
        .expect("the replacement retains a fresh static-home slot")
        .publish();
    replacement_owner
        .process_table_mut()
        .try_install_process(replacement)
        .expect("the retired compact PID key admits a later incarnation");
    let replacement_generation = directory
        .directory_generation(&departing)
        .expect("the replacement publishes one directory generation");
    assert_ne!(replacement_generation, old_generation);
    assert_eq!(placement.get(&departing), Some(1));
    assert_eq!(owner.process_table().resolve_home(&departing), Some(1));
    assert_eq!(
        replacement_owner.process_table().inbox_owner(&departing),
        Some(1),
        "the replacement route binds its new directory generation to home 1"
    );
    assert!(!owner.process_table().home_is_local(&departing));
    assert!(replacement_owner.process_table().home_is_local(&departing));

    replacement_owner.terminate_process(&departing, ExitReason::Kill);
    assert_eq!(
        placement.get(&departing),
        None,
        "replacement exit scrubs the reused compact key again"
    );
}

#[test]
fn one_scheduler_admission_needs_no_placement_override() {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    assert!(!scheduler.process_table().has_cross_sched_outbox());
    let (module, run) = spawn_burst_module(&scheduler);
    scheduler.spawn(
        module,
        EntryPoint {
            function: run,
            args: vec![Term::int(0)],
        },
        SpawnOpts::default(),
    );
    let _ = scheduler.run_one();
    assert!(scheduler.migration_override().is_empty());
}
