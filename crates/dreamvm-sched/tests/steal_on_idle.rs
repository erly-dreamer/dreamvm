//! Steal-on-idle redistribution test (multi-scheduler M2).
//!
//! M1 landed the migration handoff MECHANISM; M2 FIRES it from the idle-arm steal
//! trigger. This is the integration proof that the trigger actually load-balances:
//! an imbalanced workload (all `M` CPU-bound processes seeded on scheduler 0, the
//! other `N-1` schedulers idle) must REDISTRIBUTE -- the idle siblings probe
//! scheduler 0's run queue, steal work, and run it, with no process lost or
//! duplicated across the migration, no deadlock, and a bounded migration count
//! (the anti-thrash guards prevent ping-pong livelock).
//!
//! # Why a real-bytecode CPU-bound fixture
//!
//! A steal candidate must be *runnable* (in a run queue), so the fixture is a
//! tight `Label; Jump Label` loop -- a genuine `.beam`-shaped process that stays
//! runnable across slots (it yields when its reduction budget is exhausted, then
//! re-enqueues) and whose `reductions` counter strictly advances every slot it
//! runs. That is exactly what the redistribution + no-starvation assertions read.
//! The records move over the real inbox; the thief runs the migrated process
//! against the `Arc<DreamModule>` carried in its `Task` (the same path the M1
//! handoff test proves), so no cross-scheduler module-dispatch wiring is needed.
//!
//! # Determinism
//!
//! The assertions are over *structural* counters (which tables own which pids,
//! per-process reduction deltas, the migration counter), not wall-clock timings.
//! The threads are driven to a quiescence barrier (redistribution observed, then a
//! bounded settle), and the assertions are read after every thread joins -- so the
//! test is deterministic in its conclusions even though the OS scheduling that
//! produces the imbalance is not.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::Pid as DreamPid;

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("steal oracle only tracks pids owned by this VM")
}

/// A tight infinite CPU loop: `Label(1); CallOnly Label(1)`, the self tail call
/// `loop() -> loop().` compiles to. Stays runnable forever (yields each slot on
/// reduction-budget exhaustion, re-enqueues), so it is always a steal candidate
/// and its `reductions` advance every slot it runs.
///
/// The self *call* is what makes those claims true. Reductions are charged per
/// call, matching OTP, so a bare `Jump` back to the label would charge nothing:
/// the process would end its slot on the interpreter's `SLOT_STEP_CAP` safety
/// valve with `reductions` frozen at 0, and every progress assertion below
/// would be reading a counter that never moves.
fn busy_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("busy_{suffix}"))
        .expect("intern module name");
    let func_name = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallOnly {
            arity: 0,
            label: Label(1),
        },
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Spawn `count` CPU-bound loops on `sched`, returning their pids. They are not
/// driven here (the threads drive them); they enter the run queue Runnable.
fn spawn_busy_loops(sched: &mut Scheduler, count: usize) -> Vec<DreamPid> {
    let mut pids = Vec::with_capacity(count);
    for i in 0..count {
        let (module, func) = busy_loop_module(sched.atom_table(), &format!("p{i}"));
        let pid = sched.spawn(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        pids.push(pid);
    }
    pids
}

/// All `M` CPU-bound processes seeded on scheduler 0; the other `N-1` schedulers
/// start idle. Drive `N` real threads and assert the idle siblings STEAL the
/// backlog so it redistributes, every process keeps making progress, and the
/// migration count stays bounded (no ping-pong livelock).
#[test]
fn imbalanced_workload_redistributes_across_idle_siblings() {
    const N: usize = 4;
    const M: usize = 24; // all seeded on scheduler 0

    // A placement directory: which scheduler index owns each pid right now. The
    // shared PidGenerator mints pids across all N tables, so the pure id % N
    // resolver would not reflect where we seed; the explicit resolver reads this
    // map (and the M1 override wrapper consults the migration override on top).
    // After a migration the override -- not this map -- is authoritative for the
    // moved pid (the override wrapper checks it first), so a stale entry here is
    // harmless: forward-on-miss + the override carry delivery.
    let placement: Arc<std::sync::Mutex<std::collections::HashMap<(u32, u32), usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let placement_for_resolver = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let resolver_domain = primary.vm_identity_domain().clone();
    // The steal state is wired onto every scheduler.
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *placement_for_resolver
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    assert_eq!(set.len(), N);

    let mut schedulers = set.into_schedulers();
    // Enable stealing explicitly so the test states the policy it exercises
    // rather than depending on the production default.
    for s in schedulers.iter_mut() {
        s.set_steal_enabled(true);
    }

    // Seed ALL M CPU-bound processes onto scheduler 0 -- the imbalance.
    let seeded = spawn_busy_loops(&mut schedulers[0], M);
    let domain = schedulers[0].vm_identity_domain().clone();
    {
        let mut map = placement.lock().expect("placement poisoned");
        for p in &seeded {
            map.insert(local_pid_key(p, &domain), 0);
        }
    }
    let seeded_set: std::collections::HashSet<(u32, u32)> = seeded
        .iter()
        .map(|pid| local_pid_key(pid, &domain))
        .collect();

    // Run the N schedulers on N real threads. Each loops run_one + park-on-idle
    // until `stop` is set. The primary (scheduler 0) is the victim; siblings 1..N
    // start idle, probe scheduler 0, and steal. The threads hand their schedulers
    // back so the test can inspect the final table ownership + reductions.
    let stop = Arc::new(AtomicBool::new(false));
    // Count how many schedulers have, at some point, observed a non-empty run
    // queue (i.e. acquired work). A barrier-free liveness gate for the driver:
    // once all N have had work, the imbalance has demonstrably redistributed.
    let schedulers_with_work = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(N);
    for (home, mut sched) in schedulers.into_iter().enumerate() {
        let stop = Arc::clone(&stop);
        let schedulers_with_work = Arc::clone(&schedulers_with_work);
        let handle = std::thread::Builder::new()
            .name(format!("steal-sched-{home}"))
            .spawn(move || {
                let mut counted_work = false;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        // Stop producing migration traffic and hand the scheduler back.
                        // The global settle-to-fixpoint runs single-threaded after join
                        // (no concurrency -> no in-flight handoff can be lost to a
                        // sibling that already stopped draining).
                        return sched;
                    }
                    // Record the first time this scheduler has any owned work
                    // (the redistribution liveness signal).
                    if !counted_work && sched.process_count() > 1 {
                        // > 1: every scheduler carries one placeholder/AC pid; real
                        // work means at least one more (a stolen busy loop).
                        counted_work = true;
                        schedulers_with_work.fetch_add(1, Ordering::AcqRel);
                    }
                    match sched.run_one() {
                        RunResult::Drained => {
                            // Idle: park briefly (also wakes on a routed migration
                            // signal). The steal probe already fired inside run_one's
                            // idle arm.
                            sched.park_for_io_public(2);
                        }
                        RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {
                            return sched;
                        }
                        _ => {}
                    }
                }
            })
            .expect("spawn steal scheduler thread");
        handles.push(handle);
    }

    // Drive until every scheduler has acquired work (redistribution demonstrated)
    // or a wall-clock safety cap. The cap is generous and only guards against a
    // hang; the success path trips well before it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if schedulers_with_work.load(Ordering::Acquire) >= N {
            break;
        }
        if std::time::Instant::now() >= deadline {
            break; // fall through to the assertions, which will report the gap.
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Let the redistributed work run a little longer so thieves accrue reductions
    // on the stolen processes (the no-starvation evidence).
    std::thread::sleep(std::time::Duration::from_millis(50));
    stop.store(true, Ordering::Relaxed);

    let mut final_scheds: Vec<Scheduler> = handles
        .into_iter()
        .map(|h| h.join().expect("steal scheduler thread panicked"))
        .collect();

    // Global settle-to-fixpoint (single-threaded, post-join). First PAUSE stealing
    // on every scheduler so the settle drains the in-flight migration traffic
    // without initiating any new churn -- otherwise an idle scheduler's drain would
    // keep probing siblings and the system would never quiesce. With steal paused,
    // each run_one drains the inbox (landing handoffs so every process ends up in
    // exactly one table) and runs one owned process; a bounded number of passes
    // reaches the no-inbox-work fixpoint deterministically. The cap bounds a
    // regression (a settle that never quiesces blows it).
    for sched in final_scheds.iter_mut() {
        sched.set_steal_enabled(false);
    }
    {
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
            "migration traffic must settle to a global fixpoint within \
             {SETTLE_PASSES} passes (a steal policy that never settles is a \
             livelock regression)"
        );
        // Quiescent: every process is in exactly one table. Give every owned
        // process a guaranteed turn so its reductions advance (the no-starvation
        // read). The busy loops always re-enqueue, so driving each scheduler until
        // every seeded process it owns has run round-robins a turn to each. (In a
        // debug build the wedge sentinel inside run_one also re-enqueues any
        // Runnable-but-unqueued process, so a freshly-installed migrant is picked
        // up here.) Bounded to catch a genuine stall regression.
        for sched in final_scheds.iter_mut() {
            const TURN_CAP: usize = 10_000;
            for _ in 0..TURN_CAP {
                let all_ran = sched.process_table().iter_pids().all(|pid| {
                    !seeded_set.contains(&local_pid_key(&pid, &domain))
                        || sched
                            .process_table()
                            .get(&pid)
                            .map(|p| p.reductions > 0)
                            .unwrap_or(true)
                });
                if all_ran {
                    break;
                }
                let _ = sched.run_one();
            }
        }
    }

    // ---- Assertion 1: redistribution (liveness). The M seeded processes are no
    // longer all on scheduler 0 -- at least one sibling now owns some of them.
    // Locate every seeded pid across all N tables and tally per-owner counts.
    let mut owner_of: std::collections::HashMap<(u32, u32), usize> =
        std::collections::HashMap::new();
    for (k, sched) in final_scheds.iter().enumerate() {
        for pid in sched.process_table().iter_pids() {
            let key = local_pid_key(&pid, &domain);
            if seeded_set.contains(&key) {
                // No-dup guard: a seeded pid must not appear in two tables.
                assert!(
                    owner_of.insert(key, k).is_none(),
                    "seeded pid {pid:?} appears in more than one table (duplication \
                     across migration)"
                );
            }
        }
    }

    // No-loss: every seeded process lives in exactly one table.
    assert_eq!(
        owner_of.len(),
        M,
        "every seeded process must live in exactly one table after the run \
         (no loss across migration); found {} of {M}",
        owner_of.len()
    );

    // Redistribution: the seeded work is spread across more than one scheduler.
    let distinct_owners: std::collections::HashSet<usize> = owner_of.values().copied().collect();
    assert!(
        distinct_owners.len() >= 2,
        "the imbalanced workload (all on scheduler 0) must redistribute across \
         multiple schedulers via steal-on-idle; all {M} processes are still on \
         scheduler(s) {distinct_owners:?}"
    );
    // At least one process moved OFF scheduler 0 (the victim) -- the steal fired.
    let moved_off_zero = owner_of.values().filter(|&&k| k != 0).count();
    assert!(
        moved_off_zero > 0,
        "steal-on-idle must move at least one process off the overloaded \
         scheduler 0; none moved"
    );

    // ---- Assertion 2: no-starvation / progress. Every seeded process has run at
    // least once (its reductions strictly advanced from the spawn-time 0). A
    // process stuck un-run while others advance would fail this.
    for (k, sched) in final_scheds.iter().enumerate() {
        for pid in sched.process_table().iter_pids() {
            if seeded_set.contains(&local_pid_key(&pid, &domain)) {
                let reductions = sched
                    .process_table()
                    .get(&pid)
                    .expect("located pid must be present")
                    .reductions;
                assert!(
                    reductions > 0,
                    "seeded process {pid:?} (now on scheduler {k}) must have made \
                     progress (reductions advanced); a stalled process indicates \
                     starvation"
                );
            }
        }
    }

    // ---- Assertion 3: no-livelock / bounded migrations. The migration count is
    // bounded by a small constant times M -- the anti-thrash guards
    // (STEAL_MIN_VICTIM_LEN watermark + STEAL_COOLDOWN_SLOTS + bounded probe
    // budget) prevent a process from being ping-ponged forever. A livelocking
    // policy would blow this ceiling.
    let migrations = final_scheds[0].migration_count();
    const K: u64 = 8; // generous: bounded re-migration, not zero migration.
    assert!(
        migrations <= K * M as u64,
        "total migrations ({migrations}) must stay under the K*M ceiling \
         ({} = {K} * {M}); a steal policy that ping-pongs would blow it",
        K * M as u64
    );
    // Sanity: at least M-ish migrations happened (work genuinely moved, not a
    // degenerate pass where nothing migrated -- assertion 1 already implies some,
    // this pins the lower edge to catch a no-op steal regression).
    assert!(
        migrations >= moved_off_zero as u64,
        "at least as many migrations as processes that ended up off scheduler 0 \
         ({moved_off_zero}) must have occurred; got {migrations}"
    );

    #[cfg(feature = "test-observability")]
    {
        let mut observed = dreamvm_sched::work_observation::SchedulerWorkSnapshot::default();
        for scheduler in &final_scheds {
            observed.merge_from(scheduler.scheduler_work_observation());
        }
        let routes = observed
            .pull_migrations_routed()
            .saturating_add(observed.push_migrations_routed())
            .saturating_add(observed.offline_migrations_routed())
            .saturating_add(observed.spawn_placement_migrations_routed());

        assert_eq!(observed.migrations_installed(), migrations);
        assert_eq!(routes, migrations, "settled source routes match installs");
        assert_eq!(
            observed.pull_migrations_routed(),
            observed.migration_grants()
        );
        assert_eq!(
            observed.migration_requests(),
            observed
                .migration_grants()
                .saturating_add(observed.migration_declines())
        );
        assert_eq!(
            observed.idle_steal_candidates(),
            observed.migration_requests(),
            "every raw-popped idle candidate becomes one request"
        );
        assert!(observed.useful_process_slots() > 0);
    }
}

/// N=1 byte-identical guard: with a single scheduler there is no sibling to steal
/// from, so the steal state is never installed, the idle-arm probe is inert, and
/// the migration counter never moves. This pins that M2 adds no behaviour at N=1.
#[test]
fn n1_no_steal_state_and_no_migrations() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let pids = spawn_busy_loops(&mut sched, 4);
    // Drive a bunch of slots; the busy loops yield and re-enqueue each slot.
    for _ in 0..200 {
        let _ = sched.run_one();
    }
    // No outbox, no steal, no migration ever at N=1.
    assert!(
        !sched.process_table().has_cross_sched_outbox(),
        "N=1 installs no cross-scheduler outbox"
    );
    assert_eq!(
        sched.migration_count(),
        0,
        "no migration can occur at N=1 (no sibling to steal from)"
    );
    assert!(
        sched.migration_override().is_empty(),
        "the override directory stays empty at N=1"
    );
    // The processes ran (reductions advanced) -- the scheduler still works, the
    // steal path is simply never taken.
    for pid in &pids {
        assert!(
            sched.process_table().get(pid).expect("alive").reductions > 0,
            "the busy loops still run at N=1; M2 only adds the (inert) steal probe"
        );
    }
}
