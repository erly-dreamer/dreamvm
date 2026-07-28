//! Spawn-placement routing-coherence oracle (multi-scheduler R6 / ADR 0014).
//!
//! A BEAM-initiated `spawn/1,3` child is created on the *spawning* scheduler
//! ("spawn placement is local at R6"). The pure `pid.id() % N` resolver, however,
//! names a possibly-different home -- a disagreement that silently DROPS every
//! cross-scheduler signal (a message, a monitor DOWN, a gen_server reply) aimed
//! at a locally-spawned child: the sender routes by the resolver to the wrong
//! sibling, whose table does not contain the child. That drop was the
//! multi-scheduler inbound-IO stall (the Phoenix/ThousandIsland serving chain
//! spawns its acceptors + per-connection handlers this way).
//!
//! The fix keeps the child where it spawned (no fragile mid-flight migration) and
//! PUBLISHES the child's real home into the shared override directory at
//! slot-end, so the wrapped resolver (`override.get(pid).unwrap_or(pure)`) routes
//! every scheduler's signals to where the child resides.
//!
//! # What it asserts
//!
//! Driving the real `fairness_spawn_burst.beam` fixture (one parent spawning K
//! CPU-bound children) through a real `SchedulerSet` with the PRODUCTION
//! `pid.id() % N` resolver, steal-on-idle disabled (so placement stays static):
//!
//! 1. **Local placement.** Every child lives in the spawning scheduler's table
//!    (scheduler 0) -- spawn placement is local, no re-homing.
//! 2. **Routing coherence.** On the scheduler that owns a child,
//!    `home_is_local(child)` is `true`; on every sibling it is `false`. A
//!    cross-scheduler send from any sibling therefore routes onto the owning
//!    scheduler's inbox (not dropped). This is the property whose absence caused
//!    the inbound-IO stall.
//! 3. **Override directory carries the placement.** Each child has an override
//!    entry mapping it to its actual home (the spawning scheduler), so the
//!    resolver agrees with residency for every child from every scheduler.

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

/// A parent spawning K children on scheduler 0: every child stays on scheduler 0
/// (local placement), and routing resolves each child to scheduler 0 from every
/// scheduler via the override directory -- so a cross-scheduler send is delivered,
/// never dropped.
#[test]
fn spawn_burst_children_stay_local_with_coherent_routing() {
    const N: usize = 4;
    const K: i64 = 32; // children the parent spawns

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let domain = primary.vm_identity_domain().clone();
    // Production `pid.id() % N` resolver, steal-on-idle (M2) DISABLED so placement
    // is static: a child created on scheduler 0 stays on scheduler 0, and the only
    // routing input is the spawn-time override publish. (With M2 on an idle
    // sibling could steal a child; M2's redistribution is proven by
    // `steal_on_idle.rs` / `fairness_redistribution_oracle.rs`, not here.)
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        N,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            home_index(pid, &domain, N).expect("spawned pids belong to the scheduler VM")
        }),
    );
    assert_eq!(set.len(), N);
    let mut schedulers = set.into_schedulers();

    // Load + register the spawn-burst fixture (shared registry -> every sibling
    // resolves `fairness_spawn_burst:child/0`, the spawn target).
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

    // Spawn the parent on scheduler 0; it spawns K children (all on scheduler 0).
    let parent = schedulers[0].spawn(
        module.clone(),
        EntryPoint {
            function: run,
            args: vec![Term::int(K)],
        },
        SpawnOpts::default(),
    );

    // Drive scheduler 0 (the only scheduler with work) until the burst has been
    // created and every child has run at least one slot (so its override entry is
    // published), or a safety cap. The CPU-bound children run for a while; we only
    // need them created + their spawn-intent drained, so a bounded drive suffices.
    let mut sched0 = schedulers.remove(0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        // Count runnable children (every fixture process except the parent).
        let children = sched0
            .process_table()
            .iter_pids()
            .filter(|p| sched0.has_task(p) && *p != parent)
            .count();
        if children >= K as usize {
            break;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        match sched0.run_one() {
            RunResult::Drained => sched0.park_for_io_public(1),
            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => break,
            _ => {}
        }
    }

    // ---- Property 1: every child lives on scheduler 0 (local placement).
    let mut children_seen = 0usize;
    let child_pids: Vec<_> = sched0
        .process_table()
        .iter_pids()
        .filter(|p| sched0.has_task(p) && *p != parent)
        .collect();
    for pid in &child_pids {
        children_seen += 1;
        // ---- Property 2a: the owning scheduler (0) reports home_is_local == true.
        assert!(
            sched0.process_table().home_is_local(pid),
            "child {pid:?} lives on scheduler 0 but home_is_local reports false -- \
             a cross-scheduler send would route away from where it lives and be \
             dropped (the inbound-IO stall)"
        );
    }
    assert!(
        children_seen >= 2,
        "the spawn burst must produce at least a couple of runnable children; \
         saw {children_seen}"
    );

    // ---- Property 2b + 3: from every SIBLING, routing resolves each child to
    // scheduler 0 (home_is_local false on the sibling, and the override carries
    // home 0), so a sibling's cross-scheduler send reaches scheduler 0's inbox.
    let override_dir = sched0.migration_override();
    assert!(
        !override_dir.is_empty(),
        "the override directory must carry each locally-spawned child's real home \
         so every scheduler routes to where the child lives"
    );
    for sched in &schedulers {
        for pid in &child_pids {
            assert!(
                !sched.process_table().home_is_local(pid),
                "child {pid:?} lives on scheduler 0; a sibling must report \
                 home_is_local == false so its send routes to scheduler 0"
            );
        }
    }
    for pid in &child_pids {
        assert_eq!(
            override_dir.get(pid),
            Some(0),
            "child {pid:?}'s override must map it to its real home (scheduler 0)"
        );
    }
}
