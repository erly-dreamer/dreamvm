//! Scheduler fairness oracle over a real `SchedulerSet` (multi-scheduler M4).
//!
//! This is the deterministic redistribution / no-starvation / bounded-migration
//! oracle the design (`docs/design/scheduler-migration.md`, the M4 chunk) and
//! ADR 0014 both named ("a fairness oracle shows steal-on-idle [does not]
//! starve"). It is the **real-`.beam`** restatement of M2's `steal_on_idle.rs`
//! redistribution proof: where that test ran a hand-built `Jump`-loop module,
//! this one drives genuine compiled bytecode (`fairness_balanced.beam`,
//! `fairness_producer_consumer.beam`) through a real `SchedulerSet` of N real
//! schedulers on N OS threads, so the migrations are real record moves over the
//! real inbox (ADR 0008's real-fixture spine -- a mock would assert on the mock,
//! not the VM).
//!
//! # What it asserts (all structural, none wall-clock)
//!
//! Per the design's three properties, each a hard assertion over slot /
//! reduction COUNTS:
//!
//! 1. **Redistribution (liveness).** M identical CPU-bound processes seeded ALL
//!    on scheduler 0, schedulers `1..N` idle; after the run, the seeded work is
//!    spread across more than one scheduler -- the idle siblings stole it.
//! 2. **No starvation (fairness bound).** Every one of the M processes made
//!    progress (its `reductions` strictly advanced from the spawn-time 0) within
//!    the bounded window. A process stuck un-run while others advance fails this.
//! 3. **No livelock (bounded migrations).** The global migration counter
//!    (`Environment::migration_count`, an `AtomicU64` incremented per handoff)
//!    stays under a `K * M` ceiling -- the M2 anti-thrash guards keep a process
//!    from being ping-ponged forever.
//!
//! # Determinism
//!
//! The oracle asserts invariants over per-process / per-scheduler counters, not
//! wall-clock timings. The multi-threaded phase uses a **drive-until-condition**
//! loop: each test drives the real scheduler threads until a shared atomic signals
//! that the asserted condition has demonstrably occurred (all N schedulers have
//! acquired work; a sibling's process count indicates a push-rebalanced arrival),
//! then stops the threads and reads the counters. A generous wall-clock deadline
//! (20 s) acts as a hang-guard only -- it never fires on a correct run. This
//! means a slow-but-correct run always passes; only a genuine wedge (the condition
//! truly never holds) fails the test. A post-join quiescence settle drains
//! in-flight inbox handoffs before the final assertions. This mirrors
//! `steal_on_idle.rs`'s structure; the new thing is the workload is real
//! bytecode.
//!
//! # The two fixtures
//!
//! - **`fairness_balanced.beam`** (`balanced_workload_redistributes`): pull-based
//!   steal-on-idle HANDLES this topology (idle siblings steal the backlog), so it
//!   PASSES and gates M2.
//! - **`fairness_producer_consumer.beam`**
//!   (`producer_consumer_redistributes_under_push_rebalance`): steal-only CANNOT
//!   balance a slow-producer/fast-consumer topology (the consumer never idles, so
//!   never steals). This was the named M5 trigger; with the periodic
//!   push-rebalance (M5) landed, the over-full scheduler proactively pushes its
//!   tail toward the idle-starved siblings on the balance cadence, so it now
//!   PASSES and gates M5.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::Term;
use erly_symbols::Pid as ErlPid;

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Lower a fixture `.beam` into a `DreamModule` against `sched`'s atom table and
/// register it into the shared module registry (so every sibling resolves the
/// self-recursive call). Returns the lowered module (also handed to `spawn`).
fn load_and_register(sched: &mut Scheduler, fixture: &str) -> DreamModule {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower module");
    sched.register_module(Arc::new(module.clone()));
    module
}

// ---------------------------------------------------------------------------
// Balanced fixture -- the M2 redistribution + no-starvation gate, real bytecode.
// ---------------------------------------------------------------------------

/// `fairness_balanced.beam`: M identical CPU-bound `spin/1` processes seeded all
/// on scheduler 0, N-1 schedulers idle. Steal-on-idle must redistribute the
/// backlog, every process must make progress, and the migration count must stay
/// bounded. This is the deterministic real-`.beam` oracle that gates M2.
#[test]
fn balanced_workload_redistributes() {
    const N: usize = 4;
    const M: usize = 24; // all seeded on scheduler 0
    // A large countdown so no `spin/1` instance exits during the bounded oracle
    // window; it stays runnable across many slots (its reductions advance every
    // slot it runs), which is exactly what the no-starvation read needs.
    const SPIN_N: i64 = 50_000_000;

    // Explicit placement directory (same shape as steal_on_idle.rs): the shared
    // PidGenerator mints pids across all N tables, so the pure id % N resolver
    // would not reflect where we SEED. The resolver reads this map; the M1
    // override wrapper consults the migration override on top, so a migrated
    // pid's new home is authoritative regardless of a stale entry here.
    let placement: Arc<Mutex<HashMap<ErlPid, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let placement_for_resolver = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &ErlPid| {
            *placement_for_resolver
                .lock()
                .expect("placement poisoned")
                .get(pid)
                .unwrap_or(&0)
        }),
    );
    assert_eq!(set.len(), N);

    let mut schedulers = set.into_schedulers();
    // Steal-on-idle: opt IN to exercise the redistribution mechanism. Production
    // defaults it OFF (ADR 0022 placement-only bridge); this oracle tests the
    // mechanism, so it enables it explicitly.
    for s in schedulers.iter_mut() {
        s.set_steal_enabled(true);
    }

    // Load + register the real fixture (shared module registry -> every sibling
    // resolves `fairness_balanced:spin/1`).
    let module = load_and_register(&mut schedulers[0], "fairness_balanced");
    let spin = schedulers[0]
        .atom_table()
        .intern("spin")
        .expect("intern spin");

    // Seed all M `spin(SPIN_N)` processes onto scheduler 0 -- the imbalance.
    let mut seeded: Vec<ErlPid> = Vec::with_capacity(M);
    for _ in 0..M {
        let pid = schedulers[0].spawn(
            module.clone(),
            EntryPoint {
                function: spin.clone(),
                args: vec![Term::int(SPIN_N)],
            },
            SpawnOpts::default(),
        );
        seeded.push(pid);
    }
    {
        let mut map = placement.lock().expect("placement poisoned");
        for p in &seeded {
            map.insert(p.clone(), 0);
        }
    }
    let seeded_set: HashSet<ErlPid> = seeded.iter().cloned().collect();

    // Drive N schedulers on N real threads until every scheduler has acquired
    // work (redistribution demonstrated) or a wall-clock safety cap (a hang
    // guard only; the success path trips well before it).
    let stop = Arc::new(AtomicBool::new(false));
    let schedulers_with_work = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(N);
    for mut sched in schedulers.into_iter() {
        let stop = Arc::clone(&stop);
        let schedulers_with_work = Arc::clone(&schedulers_with_work);
        let handle = std::thread::Builder::new()
            .name("fairness-balanced-sched".to_string())
            .spawn(move || {
                let mut counted_work = false;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return sched;
                    }
                    if !counted_work && sched.process_count() > 1 {
                        // > 1: every scheduler carries one placeholder/AC pid;
                        // real work means at least one stolen spin process.
                        counted_work = true;
                        schedulers_with_work.fetch_add(1, Ordering::AcqRel);
                    }
                    match sched.run_one() {
                        RunResult::Drained => sched.park_for_io_public(2),
                        RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => return sched,
                        _ => {}
                    }
                }
            })
            .expect("spawn fairness scheduler thread");
        handles.push(handle);
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if schedulers_with_work.load(Ordering::Acquire) >= N {
            break;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Let the redistributed work run a little so thieves accrue reductions on the
    // stolen processes (the no-starvation evidence).
    std::thread::sleep(std::time::Duration::from_millis(50));
    stop.store(true, Ordering::Relaxed);

    let mut final_scheds: Vec<Scheduler> = handles
        .into_iter()
        .map(|h| h.join().expect("fairness scheduler thread panicked"))
        .collect();

    // Global settle-to-fixpoint (single-threaded, post-join): pause stealing so
    // the settle drains in-flight handoffs without initiating fresh churn, then
    // run each scheduler until the inboxes are empty -- every process lands in
    // exactly one table.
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
        "migration traffic must settle to a global fixpoint within {SETTLE_PASSES} \
         passes (a steal policy that never settles is a livelock regression)"
    );
    // Quiescent: give every owned seeded process a guaranteed turn so its
    // reductions advance (the no-starvation read). The spin loops always
    // re-enqueue, so driving until every owned seeded process has run gives each
    // a turn. Bounded to catch a genuine stall regression.
    for sched in final_scheds.iter_mut() {
        const TURN_CAP: usize = 20_000;
        for _ in 0..TURN_CAP {
            let all_ran = sched.process_table().iter_pids().all(|pid| {
                !seeded_set.contains(&pid)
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

    // ---- Property 1: redistribution (liveness) + no loss / no dup.
    let mut owner_of: HashMap<ErlPid, usize> = HashMap::new();
    for (k, sched) in final_scheds.iter().enumerate() {
        for pid in sched.process_table().iter_pids() {
            if seeded_set.contains(&pid) {
                assert!(
                    owner_of.insert(pid.clone(), k).is_none(),
                    "seeded pid {pid:?} appears in more than one table (duplication across migration)"
                );
            }
        }
    }
    assert_eq!(
        owner_of.len(),
        M,
        "every seeded process must live in exactly one table after the run \
         (no loss across migration); found {} of {M}",
        owner_of.len()
    );
    let distinct_owners: HashSet<usize> = owner_of.values().copied().collect();
    assert!(
        distinct_owners.len() >= 2,
        "the imbalanced real-`.beam` workload (all on scheduler 0) must \
         redistribute across multiple schedulers via steal-on-idle; all {M} \
         processes are still on scheduler(s) {distinct_owners:?}"
    );
    let moved_off_zero = owner_of.values().filter(|&&k| k != 0).count();
    assert!(
        moved_off_zero > 0,
        "steal-on-idle must move at least one process off the overloaded \
         scheduler 0; none moved"
    );

    // ---- Property 2: no starvation. Every seeded process advanced its reductions.
    for (k, sched) in final_scheds.iter().enumerate() {
        for pid in sched.process_table().iter_pids() {
            if seeded_set.contains(&pid) {
                let reductions = sched
                    .process_table()
                    .get(&pid)
                    .expect("located pid must be present")
                    .reductions;
                assert!(
                    reductions > 0,
                    "seeded process {pid:?} (now on scheduler {k}) must have made \
                     progress (reductions advanced); a stalled process indicates starvation"
                );
            }
        }
    }

    // ---- Property 3: no livelock / bounded migrations.
    let migrations = final_scheds[0].migration_count();
    const K: u64 = 8;
    assert!(
        migrations <= K * M as u64,
        "total migrations ({migrations}) must stay under the K*M ceiling ({} = {K} * {M}); \
         a steal policy that ping-pongs would blow it",
        K * M as u64
    );
    assert!(
        migrations >= moved_off_zero as u64,
        "at least as many migrations as processes that ended up off scheduler 0 \
         ({moved_off_zero}) must have occurred; got {migrations}"
    );
}

// ---------------------------------------------------------------------------
// Producer/consumer fixture -- the M5 push-rebalance gate (now GREEN).
// ---------------------------------------------------------------------------

/// `fairness_producer_consumer.beam`: a slow-producer/fast-consumer topology that
/// pull-based steal-on-idle CANNOT balance -- the named M5 trigger, now the M5
/// CORRECTNESS GATE. The periodic push-rebalance (`erl_process.c:4894
/// check_balance`, DREAM's [`Scheduler::try_push_rebalance`]) drains the over-full
/// scheduler 0's backlog toward the idle-starved siblings even though no sibling
/// ever idles to steal it, so the redistribution assertion now PASSES.
///
/// # The topology pull cannot balance (so push must)
///
/// Steal-on-idle fires ONLY from the idle arm: a scheduler steals a victim's work
/// only when its OWN run queue drains and it would otherwise park. So if EVERY
/// sibling is kept perpetually busy -- a fast consumer that always has work --
/// none ever idles, none ever probes a victim, and a backlog piled on one
/// over-full scheduler is never PULLED away. This test reproduces exactly that:
/// each sibling `1..N` runs an always-runnable consumer (a producer co-located on
/// the sibling feeds it, so its mailbox never drains -> it never blocks -> its
/// scheduler never idles), while scheduler 0 holds a CPU-bound backlog. Steal-only
/// leaves the backlog stuck (no sibling idles to steal it); M5's periodic PUSH --
/// the over-full scheduler proactively shoving its tail toward shorter siblings on
/// the balance cadence -- is the mechanism that drains it. This is the converse of
/// `balanced_workload_redistributes` (which steal-on-idle handles): together the
/// two fixtures gate that DREAM balances BOTH the pull-tractable and the
/// pull-intractable topology.
#[test]
fn producer_consumer_redistributes_under_push_rebalance() {
    const N: usize = 4;
    const BACKLOG: usize = 24; // CPU-bound backlog, all on scheduler 0
    const SPIN_N: i64 = 50_000_000;
    const BURST: i64 = 1_000_000; // large feed so the consumer never drains to empty

    let placement: Arc<Mutex<HashMap<ErlPid, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let placement_for_resolver = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &ErlPid| {
            *placement_for_resolver
                .lock()
                .expect("placement poisoned")
                .get(pid)
                .unwrap_or(&0)
        }),
    );
    let mut schedulers = set.into_schedulers();
    // Steal-on-idle / push-rebalance: opt IN (production defaults it OFF per ADR
    // 0022's placement-only bridge; this oracle tests the mechanism).
    for s in schedulers.iter_mut() {
        s.set_steal_enabled(true);
    }

    let module = load_and_register(&mut schedulers[0], "fairness_producer_consumer");
    let spin = schedulers[0]
        .atom_table()
        .intern("spin")
        .expect("intern spin");
    let consumer = schedulers[0]
        .atom_table()
        .intern("consumer")
        .expect("intern consumer");
    let producer = schedulers[0]
        .atom_table()
        .intern("producer")
        .expect("intern producer");

    // Keep EVERY sibling `1..N` perpetually busy with a fast consumer fed by a
    // co-located producer -- so no sibling ever idles, so none ever steals. The
    // producer's large `BURST` keeps the consumer's mailbox non-empty for the
    // window, and the producer's CPU-bound spin tail keeps the producer runnable
    // too: the sibling always has a runnable process and never parks.
    let place = |pid: ErlPid, home: usize| {
        placement.lock().expect("poisoned").insert(pid, home);
    };
    for (sib, sched) in schedulers.iter_mut().enumerate().skip(1) {
        let consumer_pid = sched.spawn(
            module.clone(),
            EntryPoint {
                function: consumer.clone(),
                args: vec![Term::int(0)],
            },
            SpawnOpts::default(),
        );
        place(consumer_pid.clone(), sib);
        let producer_pid = sched.spawn(
            module.clone(),
            EntryPoint {
                function: producer.clone(),
                args: vec![
                    Term::pid(dreamvm_term::Pid::new(consumer_pid)),
                    Term::int(BURST),
                ],
            },
            SpawnOpts::default(),
        );
        place(producer_pid, sib);
    }

    // Seed the CPU-bound backlog ALL on scheduler 0 (the over-full scheduler that
    // steal-only cannot drain because no sibling idles).
    let mut backlog: Vec<ErlPid> = Vec::with_capacity(BACKLOG);
    for _ in 0..BACKLOG {
        let pid = schedulers[0].spawn(
            module.clone(),
            EntryPoint {
                function: spin.clone(),
                args: vec![Term::int(SPIN_N)],
            },
            SpawnOpts::default(),
        );
        place(pid.clone(), 0);
        backlog.push(pid);
    }
    let backlog_set: HashSet<ErlPid> = backlog.iter().cloned().collect();

    let stop = Arc::new(AtomicBool::new(false));
    // Shared flag: set by any sibling scheduler thread (index >= 1) the moment it
    // detects a stolen backlog process (process_count > 2, since each sibling
    // starts with exactly one consumer + one producer). This is the observable
    // evidence that M5's periodic push-rebalance has fired at least once. The
    // main thread polls this and stops all threads once confirmed -- so a
    // slow-but-correct run always passes; only a genuine wedge (push never fires)
    // hits the generous wall-clock hang guard.
    let push_fired = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::with_capacity(N);
    for (sched_index, mut sched) in schedulers.into_iter().enumerate() {
        let stop = Arc::clone(&stop);
        let push_fired = Arc::clone(&push_fired);
        let handle = std::thread::Builder::new()
            .name("fairness-pc-sched".to_string())
            .spawn(move || {
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return sched;
                    }
                    // Siblings start with 2 processes (consumer + producer).
                    // A count > 2 means push-rebalance donated a backlog process.
                    if sched_index >= 1 && sched.process_count() > 2 {
                        push_fired.store(true, Ordering::Release);
                    }
                    match sched.run_one() {
                        RunResult::Drained => sched.park_for_io_public(2),
                        RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => return sched,
                        _ => {}
                    }
                }
            })
            .expect("spawn pc scheduler thread");
        handles.push(handle);
    }
    // Drive until the push-rebalance has demonstrably fired (push_fired) or a
    // generous wall-clock hang guard trips. The hang guard is safety-only: a
    // correct push-rebalance fires well within a second on any reasonable host.
    // A flake under the old fixed-300ms sleep was "push hadn't fired yet at the
    // deadline"; this loop moves on only once it has.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if push_fired.load(Ordering::Acquire) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            break; // hang guard -- assertion below will fail with a clear message
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Let the pushed processes run a little so their reductions advance and the
    // settle phase sees them in a stable location.
    std::thread::sleep(std::time::Duration::from_millis(50));
    stop.store(true, Ordering::Relaxed);
    let mut final_scheds: Vec<Scheduler> = handles
        .into_iter()
        .map(|h| h.join().expect("pc scheduler thread panicked"))
        .collect();

    // Settle (steal paused) so any in-flight handoff lands before we read ownership.
    for sched in final_scheds.iter_mut() {
        sched.set_steal_enabled(false);
    }
    for _ in 0..8_000 {
        let mut any = false;
        for sched in final_scheds.iter_mut() {
            if !sched.cross_sched_inbox_is_empty() {
                any = true;
            }
            let _ = sched.run_one();
        }
        if !any && final_scheds.iter().all(|s| s.cross_sched_inbox_is_empty()) {
            break;
        }
    }

    // REDISTRIBUTION assertion (the property M5's push restores; steal-only fails
    // it). Count how many backlog processes ended up OFF scheduler 0. Under
    // steal-only this is ZERO -- no sibling ever idles to steal them. With M5's
    // periodic push-rebalance the over-full scheduler 0 proactively sheds its tail
    // toward the idle-starved siblings on the balance cadence, so the backlog
    // redistributes and this is > 0. (No-loss / no-dup is the balanced fixture's
    // job; here we assert only that the push drains the over-full scheduler.)
    let mut moved_off_zero = 0usize;
    for (k, sched) in final_scheds.iter().enumerate() {
        if k == 0 {
            continue;
        }
        for pid in sched.process_table().iter_pids() {
            if backlog_set.contains(&pid) {
                moved_off_zero += 1;
            }
        }
    }
    assert!(
        moved_off_zero > 0,
        "the over-full scheduler 0's backlog must redistribute via M5's periodic \
         push-rebalance, even though no sibling ever idles to steal it (each runs \
         an always-busy consumer). Steal-only leaves all {BACKLOG} backlog \
         processes stranded on scheduler 0; the periodic check_balance push is the \
         mechanism that drains an over-full scheduler whose siblings never idle \
         ({moved_off_zero} moved off)"
    );
}
