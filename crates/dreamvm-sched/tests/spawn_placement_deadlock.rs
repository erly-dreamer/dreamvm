//! Spawn-placement re-home wakeup-loss regression (multi-scheduler M6 / K-A chunk 2).
//!
//! THE BUG: with spawn-placement enabled (`set_spawn_placement_enabled(true)`) but
//! steal-on-idle DISABLED, a pure-CPU fan-out DEADLOCKS at N>1. The parent BEAM-
//! spawns K children on scheduler 0; M6 re-homes them round-robin across the N
//! schedulers via the M1 migration handoff (`pack_and_route_migration` ->
//! `route_migration_to`). But the wakeup poke for that handoff was issued through
//! the OPTIONAL steal state:
//!
//! ```ignore
//! if let Some(steal) = &self.steal {
//!     steal.notify_home(dest_home);
//! }
//! ```
//!
//! When steal is disabled, `self.steal` is `None`, so the poke is SILENTLY DROPPED.
//! The `Migrate` signal lands on the destination sibling's inbox, but the sibling --
//! parked on its cross-scheduler inbox `Notify` -- is never woken. It sleeps out its
//! full park interval (and, in the daemon, parks effectively unboundedly), so the
//! re-homed children never run: a pure-CPU compute fan-out hangs.
//!
//! Crucially, the existing placement oracles (`spawn_placement_balancing.rs`,
//! `spawn_placement_rehoming.rs`) mask the bug: they drive the schedulers single-
//! threaded with a 1 ms bounded `park_for_io_public(1)` re-poll, so a lost wake
//! costs only 1 ms of latency, never a hang. THIS test reproduces the deadlock
//! deterministically by parking each scheduler thread on a LONG interval (mimicking
//! the daemon's near-unbounded idle park): a lost wake then stalls a sibling for the
//! whole interval, which a much shorter watchdog deadline catches as a hang.
//!
//! # The fix
//!
//! `ProcessTable::route_migration_to` pokes the SAME unconditionally-installed
//! cross-scheduler waker (`wake_home`) that the ordinary `Send`/signal route uses
//! (`try_route_cross_sched`), instead of relying on the optional steal state. That
//! waker is installed at every N>1 wiring (`set_cross_sched_waker`), so the
//! migration/placement handoff wakes its destination on the proven, always-present
//! edge -- independent of whether steal is enabled.
//!
//! # Determinism
//!
//! The conclusion is structural: every spawned child must make progress (its
//! `reductions` advance from the spawn-time 0) on whatever scheduler ends up owning
//! it. With the bug, the re-homed children sit un-run on a parked sibling and never
//! advance -> the watchdog deadline trips and the test fails. With the fix, every
//! sibling wakes within one loop trip of the handoff and the fan-out converges in
//! well under a second -- far inside the watchdog window. The long park interval vs
//! the short watchdog cleanly separates the two outcomes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// The interval a thread parks for when its run queue is empty. Deliberately LONG
/// (seconds) so a LOST wakeup poke stalls the sibling well past the watchdog
/// deadline -- the daemon parks effectively unboundedly, and this approximates that
/// while still letting the test terminate (rather than hang the harness) if the bug
/// is present. With the fix the poke arrives, so a sibling never actually waits this
/// long.
const PARK_INTERVAL_MS: u64 = 10_000;

/// How long the watchdog waits for the fan-out to converge before declaring a
/// deadlock. Far shorter than [`PARK_INTERVAL_MS`]: with the fix, convergence is
/// sub-second; with the bug, a parked sibling cannot wake before `PARK_INTERVAL_MS`,
/// so this deadline trips first and the test fails loud.
const WATCHDOG_SECS: u64 = 8;

/// Run one fan-out trial and assert it converges (every child makes progress)
/// without deadlock. Returns the number of children that advanced their reductions
/// so the caller can sanity-check the spread.
fn run_placement_fanout_trial(n: usize, k: i64) -> usize {
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let domain = primary.vm_identity_domain().clone();
    // Production `pid.id() % N` resolver, steal-on-idle DISABLED. This is the exact
    // configuration that exposes the bug: placement re-homes children across
    // schedulers, but with no steal state installed the handoff's wakeup poke was
    // dropped. (Enabling steal would mask the bug -- a parked sibling would also be
    // pokeable via the steal path -- which is why the daemon's placement-without-
    // steal posture deadlocked.)
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        n,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            home_index(pid, &domain, n).expect("spawned pids belong to the scheduler VM")
        }),
    );
    assert_eq!(set.len(), n);
    let mut schedulers = set.into_schedulers();

    // Enable M6 spawn-placement on every scheduler (the serving daemon's posture).
    for s in schedulers.iter_mut() {
        s.set_spawn_placement_enabled(true);
    }

    // Load + register the spawn-burst fixture on the shared registry so every
    // sibling resolves `fairness_spawn_burst:child/0` (the re-homed children run it).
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

    // Spawn the parent on scheduler 0; it BEAM-spawns K children. M6 fans those
    // children out round-robin across the N schedulers as their spawn intents drain.
    let parent = schedulers[0].spawn(
        module.clone(),
        EntryPoint {
            function: run,
            args: vec![Term::int(k)],
        },
        SpawnOpts::default(),
    );

    // Per-scheduler inbox notifies, so the watchdog can release threads parked on a
    // long interval once it has reached a verdict (clean join, no harness hang).
    let notifies: Vec<Arc<tokio::sync::Notify>> = schedulers
        .iter()
        .map(|s| s.scheduler_inbox_notify())
        .collect();

    let stop = Arc::new(AtomicBool::new(false));
    // Per-scheduler count of resident children whose reductions have advanced.
    // Each thread publishes its own slot after every slot it runs, so the watchdog
    // can detect convergence EARLY (and exit sub-second on a correct run) instead of
    // burning the full deadlock-detection window. Reading the live tables from the
    // main thread is impossible (the threads own them by value), so the threads
    // export this lock-free summary.
    let progressed: Arc<Vec<std::sync::atomic::AtomicUsize>> = Arc::new(
        (0..n)
            .map(|_| std::sync::atomic::AtomicUsize::new(0))
            .collect(),
    );

    // Production scheduler threads enter one concurrently-driven multithreaded
    // Tokio runtime. Keep that runtime alive while the scheduler threads park
    // so their notify/timer select has workers available to drive it.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(n.max(2))
        .enable_all()
        .build()
        .expect("build placement test runtime");
    let runtime_handle = runtime.handle().clone();

    // Run N real threads, each driving one scheduler. On `Drained` a thread parks
    // on its cross-scheduler inbox notify for up to PARK_INTERVAL_MS -- the wakeup
    // edge the placement handoff must poke. A LOST poke leaves a re-homed child's
    // owner asleep for the whole interval; the watchdog catches that as a hang.
    let mut handles = Vec::with_capacity(n);
    for (home, mut sched) in schedulers.into_iter().enumerate() {
        let stop = Arc::clone(&stop);
        let progressed = Arc::clone(&progressed);
        let parent = parent.clone();
        let runtime_handle = runtime_handle.clone();
        let handle = std::thread::Builder::new()
            .name(format!("placement-deadlock-sched-{home}"))
            .spawn(move || {
                // Match the daemon: each synchronous scheduler thread enters the
                // shared multithreaded runtime while it drives `run_one`.
                let _enter = runtime_handle.enter();
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return sched;
                    }
                    match sched.run_one() {
                        RunResult::Drained => {
                            // Idle: park on the cross-scheduler inbox notify. This is
                            // the edge a placement re-home handoff must wake. The long
                            // cap is the correctness lever -- if the handoff's poke is
                            // lost, this thread sleeps the full interval and the child
                            // it should run never advances.
                            sched.park_for_io_public(PARK_INTERVAL_MS);
                        }
                        RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {
                            return sched;
                        }
                        _ => {}
                    }
                    // Publish how many resident children have advanced (the watchdog
                    // reads the sum to detect early convergence). Cheap: a table scan
                    // bounded by this scheduler's process count, once per slot.
                    let count = sched
                        .process_table()
                        .iter_pids()
                        .filter(|p| {
                            sched.has_task(p)
                                && *p != parent
                                && sched
                                    .process_table()
                                    .get(p)
                                    .map(|proc| proc.reductions > 0)
                                    .unwrap_or(false)
                        })
                        .count();
                    progressed[home].store(count, Ordering::Relaxed);
                }
            })
            .expect("spawn placement-deadlock scheduler thread");
        handles.push(handle);
    }

    // Watchdog: poll the published per-scheduler progress until the fan-out has
    // CONVERGED -- every child has advanced AND the work spread across >=2
    // schedulers -- or the deadlock deadline trips. On a correct run this exits
    // sub-second; on the deadlock (a sibling parked PARK_INTERVAL_MS on a lost poke)
    // the re-homed children never advance, so convergence is never reached and the
    // deadline fires -> the post-join assertions report the stranded children.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(WATCHDOG_SECS);
    loop {
        let total: usize = progressed.iter().map(|c| c.load(Ordering::Relaxed)).sum();
        let spread = progressed
            .iter()
            .filter(|c| c.load(Ordering::Relaxed) > 0)
            .count();
        if total >= k as usize && spread >= 2 {
            break; // converged: all children progressed, spread across schedulers.
        }
        if std::time::Instant::now() >= deadline {
            break; // deadline: fall through to the assertions, which report the gap.
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // Verdict reached: stop the threads and release any parked on the long interval.
    stop.store(true, Ordering::Relaxed);
    for nfy in &notifies {
        nfy.notify_one();
    }

    let final_scheds: Vec<Scheduler> = handles
        .into_iter()
        .map(|h| {
            h.join()
                .expect("placement-deadlock scheduler thread panicked")
        })
        .collect();

    // Convergence read: count children (every fixture process except the parent)
    // that advanced their reductions, across every scheduler's table. A re-homed
    // child stranded on a parked sibling (the deadlock) shows reductions == 0.
    let mut children_total = 0usize;
    let mut children_progressed = 0usize;
    let mut per_sched_progressed = vec![0usize; n];
    for (k_idx, sched) in final_scheds.iter().enumerate() {
        for pid in sched.process_table().iter_pids() {
            if !sched.has_task(&pid) || pid == parent {
                continue;
            }
            children_total += 1;
            let reductions = sched
                .process_table()
                .get(&pid)
                .map(|p| p.reductions)
                .unwrap_or(0);
            if reductions > 0 {
                children_progressed += 1;
                per_sched_progressed[k_idx] += 1;
            }
        }
    }

    // No child may be stranded: every spawned-and-resident child must have run.
    assert!(
        children_total > 0,
        "the spawn burst must produce children; saw none (N={n}, K={k})"
    );
    assert_eq!(
        children_progressed, children_total,
        "every re-homed child must make progress on its owning scheduler; \
         {children_progressed}/{children_total} advanced reductions \
         (per-scheduler progressed: {per_sched_progressed:?}). A child with \
         reductions == 0 was stranded on a scheduler that parked on a LOST \
         placement-handoff wakeup -- the M6 spawn-placement deadlock."
    );

    // Spread sanity: with placement on + N>1, the children must not all be on one
    // scheduler (otherwise the re-home never happened and the test is not actually
    // exercising the cross-scheduler wake edge).
    let schedulers_with_children = per_sched_progressed.iter().filter(|&&c| c > 0).count();
    assert!(
        schedulers_with_children >= 2,
        "M6 placement must spread the burst across schedulers so the re-home wake \
         edge is exercised; all children landed on one ({per_sched_progressed:?})"
    );

    children_progressed
}

/// +S4 pure-CPU fan-out with spawn-placement ON (steal OFF): the children must
/// re-home across schedulers and every one must run. With the wakeup-loss bug a
/// re-homed child's owner parks on a dropped poke and the fan-out deadlocks; the
/// watchdog deadline trips and this fails. With the fix it converges sub-second.
#[test]
fn s4_placement_fanout_converges_without_deadlock() {
    const N: usize = 4;
    const K: i64 = 32;
    let progressed = run_placement_fanout_trial(N, K);
    assert!(
        progressed as i64 >= K - 1,
        "expected ~all {K} children to progress; only {progressed} did"
    );
}

/// +S8 widens the fan-out: more siblings means more re-home destinations that can be
/// parked when their handoff lands, so the wakeup-loss has more chances to strand a
/// child. Same convergence requirement.
#[test]
fn s8_placement_fanout_converges_without_deadlock() {
    const N: usize = 8;
    const K: i64 = 48;
    let progressed = run_placement_fanout_trial(N, K);
    assert!(
        progressed as i64 >= K - 1,
        "expected ~all {K} children to progress; only {progressed} did"
    );
}
