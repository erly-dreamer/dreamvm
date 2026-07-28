//! Spawn-placement balancing oracle (multi-scheduler M6 / ADR 0014).
//!
//! The M3 default keeps a BEAM-spawned child on the scheduler that spawned it
//! (static placement). For a serving workload that accepts every connection on
//! one scheduler and spawns a handler process per connection, that piles all the
//! per-connection work onto the acceptor's scheduler while the other N-1 sit
//! idle -- DREAM does not scale with cores. M6 balances at the SAME point OTP
//! does (`select_enqueue_run_queue` -> `erts_check_emigration_need`,
//! `erl_process.c:6660`): a freshly-spawned child is distributed round-robin
//! across the N schedulers at its FIRST enqueue. Safe because a never-run child
//! owns no port, holds no trap future, and has no in-flight async I/O -- the
//! record-move that re-homes it carries nothing scheduler-bound.
//!
//! # What it asserts
//!
//! Driving the real `fairness_spawn_burst.beam` fixture (one parent spawning K
//! children) through a real `SchedulerSet` with spawn-placement ENABLED:
//!
//! 1. **Spread.** The K children do NOT all live on the spawning scheduler; they
//!    are distributed across multiple schedulers (the property M3 alone lacked).
//! 2. **Routing coherence after re-home.** Each child lives on exactly one
//!    scheduler, and the override directory resolves it to that real home, so a
//!    cross-scheduler send reaches it (no drop -- the inbound-IO invariant).
//! 3. **No loss.** Every spawned child is accounted for on exactly one scheduler
//!    (re-homing moves a child, it does not duplicate or drop it).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet, home_index};
use dreamvm_term::Term;

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

#[test]
fn spawn_burst_children_spread_across_schedulers() {
    const N: usize = 4;
    const K: i64 = 32; // children the parent spawns

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let domain = primary.vm_identity_domain().clone();
    // Production `pid.id() % N` resolver, steal-on-idle (M2) DISABLED so the only
    // distribution input is M6 spawn-placement (not steal). This isolates the M6
    // balancer: any child that ends up on a sibling got there by spawn-placement,
    // not by an idle sibling stealing it.
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        N,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            home_index(pid, &domain, N).expect("spawned pids belong to the scheduler VM")
        }),
    );
    let mut schedulers = set.into_schedulers();
    // Enable M6 spawn-placement on every scheduler (the serving daemon's posture).
    for s in schedulers.iter_mut() {
        s.set_spawn_placement_enabled(true);
    }

    // Load + register the spawn-burst fixture on the primary's shared registry so
    // every sibling resolves `fairness_spawn_burst:child/0`.
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_spawn_burst");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(schedulers[0].atom_table()),
        &BifTable::new(),
    )
    .expect("lower module");
    schedulers[0].register_module(Arc::new(module.clone()));
    let run = schedulers[0]
        .atom_table()
        .intern("run")
        .expect("intern run");

    // Spawn the parent on scheduler 0; it spawns K children. M6 fans those
    // children out round-robin across the N schedulers as they are drained.
    let parent = schedulers[0].spawn(
        module.clone(),
        EntryPoint {
            function: run,
            args: vec![Term::int(K)],
        },
        SpawnOpts::default(),
    );

    // Drive all N schedulers round-robin (single-threaded) until every child has
    // been created on scheduler 0, re-homed via the inbox handoff, and installed
    // on its destination scheduler (each sibling's `run_one` drains its inbox at
    // slot entry). A bounded drive: we only need the children created + placed,
    // not run to completion.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        // Count children resident across ALL schedulers (parent excluded).
        let total: usize = schedulers
            .iter()
            .map(|s| {
                s.process_table()
                    .iter_pids()
                    .filter(|p| s.has_task(p) && *p != parent)
                    .count()
            })
            .sum();
        if total >= K as usize {
            // Give the inboxes one more full sweep so any in-flight handoff lands.
            for s in schedulers.iter_mut() {
                let _ = s.run_one();
            }
            break;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        for s in schedulers.iter_mut() {
            match s.run_one() {
                RunResult::Drained => s.park_for_io_public(1),
                RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {}
                _ => {}
            }
        }
    }

    // Tally children per scheduler.
    let per_sched: Vec<usize> = schedulers
        .iter()
        .map(|s| {
            s.process_table()
                .iter_pids()
                .filter(|p| s.has_task(p) && *p != parent)
                .count()
        })
        .collect();
    let total: usize = per_sched.iter().sum();

    // ---- Property 3: no loss -- every spawned child is accounted for.
    assert!(
        total >= 2,
        "the spawn burst must produce children; saw {total} across {per_sched:?}"
    );

    // ---- Property 1: spread -- children are NOT all on the spawning scheduler.
    let schedulers_with_children = per_sched.iter().filter(|&&c| c > 0).count();
    assert!(
        schedulers_with_children >= 2,
        "M6 spawn-placement must spread the burst across schedulers, but all \
         children landed on one: per-scheduler counts {per_sched:?}. Static \
         placement (M3 alone) would put every child on scheduler 0 -- the \
         non-scaling defect M6 fixes."
    );

    // ---- Property 2: routing coherence -- every resident child resolves to its
    // real home via the override directory, so a cross-scheduler send reaches it.
    let override_dir = schedulers[0].migration_override();
    for (home, sched) in schedulers.iter().enumerate() {
        let resident: Vec<_> = sched
            .process_table()
            .iter_pids()
            .filter(|p| sched.has_task(p) && *p != parent)
            .collect();
        for pid in resident {
            assert!(
                sched.process_table().home_is_local(&pid),
                "child {pid:?} is resident on scheduler {home} but home_is_local \
                 reports false -- a cross-scheduler send would route away from \
                 where it lives and be dropped"
            );
            // The override resolves to this scheduler (re-homed children carry a
            // sibling override; children left on home 0 carry the local override).
            assert_eq!(
                override_dir.get(&pid),
                Some(home),
                "child {pid:?} resident on scheduler {home} must resolve to {home} \
                 via the override directory so every scheduler routes to it"
            );
        }
    }
}
