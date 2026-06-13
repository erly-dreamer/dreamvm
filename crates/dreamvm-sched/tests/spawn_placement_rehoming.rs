//! Spawn-placement re-homing oracle (multi-scheduler M3).
//!
//! R6 placed a BEAM-initiated `spawn/1,3` child on the *spawning* scheduler; M3
//! re-homes a freshly-spawned child to its pid-id home (`child.id() % N`)
//! immediately after creation -- the cheapest empty-state migration (the child
//! has run no slot, so its `Process` / `Task` are trivially small to move). This
//! restores home-by-pid-id placement coherence for spawn BURSTS proactively,
//! complementing M2's reactive steal-on-idle.
//!
//! # What it asserts
//!
//! Driving the real `fairness_spawn_burst.beam` fixture (one parent spawning K
//! CPU-bound children) through a real `SchedulerSet` with the PRODUCTION
//! `pid.id() % N` resolver (`SchedulerSet::build`), after a bounded settle:
//!
//! 1. **Placement coherence.** Every child lives in the table of its pid-id home
//!    (`home_index(child) == owning_scheduler`) -- `home_is_local` agrees with
//!    where the child actually runs. R6's home-by-pid-id placement holds for the
//!    burst, not just for independently-seeded trees.
//! 2. **Spread.** The children are distributed across more than one scheduler
//!    (they did not all stay on the parent's scheduler) -- the re-home fired.
//! 3. **Empty override directory.** M3 re-homes a child TO its pure-resolver
//!    home, so the pure `pid.id() % N` already routes there and NO override entry
//!    is written. The directory stays empty -- the design's M3 DoD guarantee (the
//!    directory's size tracks only genuine steal / push migrations, never spawn
//!    placement).

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

/// A parent spawning K CPU-bound children, all created on scheduler 0, must
/// re-home each child to its `pid.id() % N` home -- restoring placement coherence
/// for the spawn burst without waiting for steal-on-idle to correct it.
#[test]
fn spawn_burst_children_rehome_to_pid_id_home() {
    const N: usize = 4;
    const K: i64 = 32; // children the parent spawns

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    // Production `pid.id() % N` resolver, but steal-on-idle (M2) DISABLED. M3
    // re-homing is the only migration force here: a freshly-spawned child is
    // pushed to its pid-id home, and -- with M2 off -- it is NOT subsequently
    // stolen back by an idle sibling, so the post-settle placement is exactly M3's
    // result. (With M2 enabled an idle scheduler could steal a re-homed child back
    // and publish an override, which would defeat the empty-directory assertion --
    // M2's own redistribution is proven by `steal_on_idle.rs` /
    // `fairness_redistribution_oracle.rs`, not here.) This isolates M3, exactly as
    // the transport-isolation stress test isolates the R2 transport.
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        N,
        Arc::new(move |pid: &erly_symbols::Pid| home_index(pid, N)),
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

    // Spawn the parent on scheduler 0; it spawns K children (each on scheduler 0
    // initially), which M3 re-homes to their pid-id homes at slot-end. The parent
    // itself is a DIRECT-API seed (the test's root), not a BEAM `spawn/1,3` child,
    // so M3 does not re-home it (M3 re-homes BEAM-initiated spawns; root placement
    // is the daemon's job). It is excluded from the per-child placement assertion.
    let parent = schedulers[0].spawn(
        module.clone(),
        EntryPoint {
            function: run,
            args: vec![Term::int(K)],
        },
        SpawnOpts::default(),
    );

    // Snapshot how many processes scheduler 0 owns before spawning the burst so
    // the threads can detect "the burst has been created + redistributed".
    let stop = Arc::new(AtomicBool::new(false));
    let total_distinct_owners = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(N);
    for mut sched in schedulers.into_iter() {
        let stop = Arc::clone(&stop);
        let total_distinct_owners = Arc::clone(&total_distinct_owners);
        let handle = std::thread::Builder::new()
            .name("spawn-rehome-sched".to_string())
            .spawn(move || {
                let mut counted = false;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return sched;
                    }
                    if !counted && sched.process_count() > 1 {
                        counted = true;
                        total_distinct_owners.fetch_add(1, Ordering::AcqRel);
                    }
                    match sched.run_one() {
                        RunResult::Drained => sched.park_for_io_public(2),
                        RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => return sched,
                        _ => {}
                    }
                }
            })
            .expect("spawn scheduler thread");
        handles.push(handle);
    }

    // Drive until the children have spread to multiple schedulers or a safety cap.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if total_distinct_owners.load(Ordering::Acquire) >= N {
            break;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    stop.store(true, Ordering::Relaxed);

    let mut final_scheds: Vec<Scheduler> = handles
        .into_iter()
        .map(|h| h.join().expect("spawn scheduler thread panicked"))
        .collect();

    // Settle: pause re-homing (set_steal_enabled also gates M3 re-homing) so the
    // in-flight handoffs land without fresh churn, then drain every inbox.
    for sched in final_scheds.iter_mut() {
        sched.set_steal_enabled(false);
    }
    const SETTLE_PASSES: usize = 8_000;
    let mut quiesced = false;
    for _ in 0..SETTLE_PASSES {
        let mut any_inbox_work = false;
        for sched in final_scheds.iter_mut() {
            if !sched.cross_sched_inbox_is_empty() {
                any_inbox_work = true;
            }
            let _ = sched.run_one();
        }
        if !any_inbox_work && final_scheds.iter().all(|s| s.cross_sched_inbox_is_empty()) {
            quiesced = true;
            break;
        }
    }
    assert!(
        quiesced,
        "spawn-placement re-homing traffic must settle to a global fixpoint \
         within {SETTLE_PASSES} passes"
    );

    // ---- Property 1 + 2: placement coherence + spread. Every child process
    // (every fixture process except the parent / placeholders) lives in the table
    // of its `pid.id() % N` home, and `home_is_local` agrees there.
    let mut owners: Vec<usize> = Vec::new();
    let mut children_seen = 0usize;
    for (k, sched) in final_scheds.iter().enumerate() {
        for pid in sched.process_table().iter_pids() {
            // A child carries a Task (it is a runnable BEAM process). The
            // per-scheduler placeholder/AC pids are task-less, so skip them.
            if !sched.has_task(&pid) {
                continue;
            }
            // The parent is a direct-API seed, not a BEAM-spawned child -- M3 does
            // not re-home it, so it is not held to the per-child placement rule.
            if pid == parent {
                continue;
            }
            children_seen += 1;
            let pure_home = home_index(&pid, N);
            assert_eq!(
                pure_home, k,
                "child {pid:?} lives on scheduler {k} but its pid-id home is \
                 {pure_home}; M3 must re-home each child to `pid.id() % N`"
            );
            assert!(
                sched.process_table().home_is_local(&pid),
                "child {pid:?} on scheduler {k} must report home_is_local == true \
                 (it lives on its resolved home)"
            );
            owners.push(k);
        }
    }
    assert!(
        children_seen >= 2,
        "the spawn burst must produce at least a couple of runnable children; \
         saw {children_seen}"
    );
    let distinct: HashSet<usize> = owners.iter().copied().collect();
    assert!(
        distinct.len() >= 2,
        "the spawn burst must distribute children across multiple schedulers via \
         M3 re-homing; all children are on scheduler(s) {distinct:?}"
    );

    // ---- Property 3: the override directory stays EMPTY. M3 re-homes to the pure
    // resolver home, so no override entry is written -- the directory tracks only
    // genuine steal / push migrations, never spawn placement.
    assert!(
        final_scheds[0].migration_override().is_empty(),
        "the migration override directory must stay empty for spawn-placement \
         re-homing (M3 routes to the pure pid-id home, so no override is needed)"
    );
}
