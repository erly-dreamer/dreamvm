#![cfg(feature = "beam")]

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

fn assert_spawn_burst_placement(online: usize) {
    const N: usize = 4;
    const K: i64 = 32;

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let set = SchedulerSet::build_with_online(primary, N, online);
    let mut schedulers = set.into_schedulers();
    let (module, run) = spawn_burst_module(&schedulers[0]);
    let module = schedulers[0]
        .activate_portable_module(Arc::new(module))
        .expect("activate spawn-burst module");
    let entry = schedulers[0]
        .prepare_selected_direct_entry(run, &[Term::Integer(K as i32)])
        .expect("admit exact burst argument");
    let parent = schedulers[0].spawn_activated_module(module, entry, SpawnOpts::default());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let children = schedulers
            .iter()
            .map(|owner| {
                owner
                    .test_resident_pids()
                    .into_iter()
                    .filter(|pid| owner.has_task(pid) && *pid != parent)
                    .count()
            })
            .sum::<usize>();
        if children >= K as usize || std::time::Instant::now() >= deadline {
            break;
        }
        for owner in &mut schedulers {
            match owner.run_one() {
                RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {
                    panic!("burst owner stopped")
                }
                _ => {}
            }
        }
    }

    let children: Vec<_> = schedulers
        .iter()
        .enumerate()
        .flat_map(|(home, owner)| {
            owner
                .test_resident_pids()
                .into_iter()
                .filter(|pid| owner.has_task(pid) && *pid != parent)
                .map(move |pid| (home, pid))
        })
        .collect();
    assert_eq!(children.len(), K as usize, "the complete burst is admitted");
    for home in 0..N {
        assert_eq!(
            children
                .iter()
                .filter(|(actual, _)| *actual == home)
                .count(),
            if home < online {
                K as usize / online
            } else {
                0
            },
            "ordinary births use only the online homes"
        );
    }
    let placement = schedulers[0].migration_override();
    let domain = schedulers[0].vm_identity_domain().clone();
    let mut departing_child = None;
    for (home, child) in &children {
        let owner = &schedulers[*home];
        assert_eq!(
            owner.test_with_resident(child, |process| process.scheduler_binding()),
            Some(None),
            "ordinary child placement does not create an explicit binding"
        );
        assert!(
            owner.test_contains_resident(child),
            "the admission scheduler remains the child's physical owner"
        );
        let base_home = home_index(child, &domain, N).expect("the child belongs to this VM");
        let expected_override = (base_home != *home).then_some(*home);
        assert_eq!(placement.get(child), expected_override);
        if expected_override.is_some() && departing_child.is_none() {
            departing_child = Some((*home, child.clone()));
        }
        for (sibling_home, sibling) in schedulers.iter().enumerate() {
            if sibling_home != *home {
                assert!(
                    !sibling.test_contains_resident(child),
                    "a sibling must route the child to its admission scheduler"
                );
            }
        }
    }
    let (home, departing) = departing_child.expect("the burst includes a non-base child");
    schedulers[home].terminate_process(&departing, ExitReason::Kill);
    while schedulers[home].test_contains_resident(&departing)
        && std::time::Instant::now() < deadline
    {
        for owner in &mut schedulers {
            let _ = owner.run_one();
        }
    }
    assert!(
        !schedulers[home].test_contains_resident(&departing),
        "the exact departing child physically retires within the original deadline"
    );
    assert_eq!(
        placement.get(&departing),
        None,
        "exact exit cleanup removes the child's static placement override"
    );
}

#[test]
fn spawn_burst_children_spread_with_permanent_coherent_routing() {
    assert_spawn_burst_placement(4);
}

#[test]
fn spawn_burst_children_avoid_initially_offline_homes() {
    assert_spawn_burst_placement(2);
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

#[test]
fn real_beam_entries_retain_only_explicit_scheduler_binding() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let (module, run) = spawn_burst_module(&scheduler);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate committed spawn fixture");
    let spawn = |scheduler: &mut Scheduler, scheduler_binding| {
        let entry = scheduler
            .prepare_selected_direct_entry(run.clone(), &[Term::SmallInteger(0)])
            .expect("prepare actual BEAM entry");
        scheduler.spawn_activated_module(
            Arc::clone(&module),
            entry,
            SpawnOpts {
                scheduler_binding,
                ..SpawnOpts::default()
            },
        )
    };
    let ordinary = spawn(&mut scheduler, None);
    let bound = spawn(&mut scheduler, core::num::NonZeroUsize::new(1));
    assert_eq!(
        scheduler.test_with_resident(&ordinary, |process| process.scheduler_binding()),
        Some(None)
    );
    assert_eq!(
        scheduler.test_with_resident(&bound, |process| process.scheduler_binding()),
        Some(Some(1))
    );
}

#[test]
fn direct_beam_admission_rejects_a_sibling_binding_without_publication() {
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let mut schedulers = SchedulerSet::build_with_online(primary, 2, 2).into_schedulers();
    let scheduler = &mut schedulers[0];
    let (module, run) = spawn_burst_module(scheduler);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate committed spawn fixture");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[Term::SmallInteger(0)])
        .expect("prepare actual BEAM entry");
    let before = scheduler.test_resident_count();
    assert!(
        scheduler
            .try_spawn_activated_module(
                module,
                entry,
                SpawnOpts {
                    scheduler_binding: core::num::NonZeroUsize::new(2),
                    ..SpawnOpts::default()
                },
            )
            .is_err()
    );
    assert_eq!(scheduler.test_resident_count(), before);
}
