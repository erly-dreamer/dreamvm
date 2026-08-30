// Criterion benchmark: multi-scheduler throughput as scheduler count scales.
//
// PURPOSE: this is a MEASUREMENT rig, not a pass/fail test. It answers one
// question with numbers: as DREAM runs N real scheduler threads (N=1,2,4) over
// one shared `Arc<Environment>`, do the multi-scheduler runtime's contention
// guards hold up? The current guards are the per-scheduler MPSC inbox,
// owner-local run queue, and cross-scheduler send routing. This rig drives them
// under fixed process residency and reports the scaling.
//
// It informs the CONTENTION-CLASS triggers in `docs/process/backlog.md` (the
// "Multi-scheduler contention rig" entry): a workload whose aggregate
// throughput FAILS to scale with N, meaning wall-clock for fixed per-thread work
// RISES as threads are added, it exposes a contention guard that does not hold
// (inbox lock thrash or a shared atomic on the hot path).
// Flat per-thread wall-clock as N rises = the guards hold and throughput scales.
//
// # The two contended workloads
//
//   cpu_storm: M always-runnable busy loops (`Label; Jump Label`) seeded one
//                 batch per scheduler. Each scheduler drives its OWN run queue;
//                 no task transfers between queues. Aggregate reductions should
//                 scale approximately linearly
//                 with N (each thread is a core doing independent BEAM work). If
//                 it does NOT, the owner-local run queue is the bottleneck.
//
//   msg_storm: every scheduler hosts receivers AND sends a storm of messages
//                 to receivers owned by OTHER schedulers, so every send takes the
//                 cross-scheduler arm (routes onto a sibling's MPSC inbox, which
//                 the sibling drains at slot entry). This is the inbox + routing
//                 contention case. The per-scheduler inbox is the structure
//                 that would thrash if cross-scheduler delivery does not scale.
//
// # What is timed
//
// Each scheduler thread runs a FIXED number of `run_one()` slots, then parks.
// The timed region is the wall-clock for all N threads to complete their slots
// and join. Because total work = N * SLOTS_PER_THREAD, FLAT wall-clock as N
// rises means aggregate throughput scaled linearly (the ideal). RISING
// wall-clock means the guards introduced contention that ate the parallelism.
// Criterion stores its own baselines across runs; do NOT hard-code numbers.
//
// HOW TO READ IT: run `cargo bench -p dreamvm --bench sched_contention`. For
// each workload compare `n1` / `n2` / `n4`. Near-equal times across N =
// contention guards hold (throughput scales with cores). Times that climb with
// N = a contention guard is the bottleneck, the signal that fires the
// contention-class trigger and would justify a guard rework.
//
// DISCIPLINE: this drives REAL `Scheduler`s built by the production
// `SchedulerSet` over real OS threads running real `.beam`-shaped bytecode
// (constructed `DreamModule`s, the same fixture shape the multi-scheduler
// stress tests use). No mock scheduler: a bench
// over a mock would measure the mock, not the runtime.

#![allow(missing_docs)]

use std::collections::HashMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
};
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Term, VmIdentityDomain};
use erly_symbols::Atom;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

// ---------------------------------------------------------------------------
// Tunables: kept modest so the bench COMPILES + runs fast (inner-loop cost
// matters; a bench nobody runs informs nothing).
// ---------------------------------------------------------------------------

/// Scheduler counts to sweep. 1 is the byte-identical single-scheduler baseline;
/// 2 and 4 reveal whether throughput scales. (`available_parallelism` is not
/// used so the sweep is deterministic across machines.)
const SCHED_COUNTS: &[usize] = &[1, 2, 4];

/// `run_one()` slots each scheduler thread executes per timed iteration. Fixed
/// per-thread work so total work = N * this; flat wall-clock as N rises = scaling.
const SLOTS_PER_THREAD: usize = 200;

/// CPU-bound busy loops seeded PER scheduler in the cpu_storm workload.
const BUSY_LOOPS_PER_SCHED: usize = 8;

/// Receivers hosted per scheduler + messages each sibling sends to each, for the
/// msg_storm workload.
const RECEIVERS_PER_SCHED: usize = 4;
const MSGS_PER_PAIR: usize = 16;

// ---------------------------------------------------------------------------
// Fixtures -- constructed `.beam`-shaped modules (mirrors the multi-scheduler
// integration tests' fixtures: a tight CPU loop and a parked receiver).
// ---------------------------------------------------------------------------

/// `Label(1); Jump Label(1)` -- a tight infinite CPU loop. Always runnable
/// (yields on reduction-budget exhaustion each slot, re-enqueues), so it keeps a
/// scheduler busy and is always a steal candidate.
fn busy_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_name = format!("busy_{suffix}");
    let func = atoms.intern("loop").expect("intern function name");
    let module_atom = Atom::from_utf8(module_name.as_bytes()).expect("module atom");
    let function_atom = Atom::from_utf8(b"loop").expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("synthetic module atoms are unique");
    let module_locus = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Jump { label: Label(1) },
    ];
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        module_locus,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        offsets,
    );
    (module, func)
}

/// A receive that never consumes: `LoopRec -> Wait` ping-ponging between two
/// labels. The process parks Waiting with a live mailbox that cross-scheduler
/// `Send` signals accumulate into -- a genuine table entry, not a mock.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_name = format!("recv_{suffix}");
    let func = atoms.intern("loop").expect("intern function name");
    let module_atom = Atom::from_utf8(module_name.as_bytes()).expect("module atom");
    let function_atom = Atom::from_utf8(b"loop").expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("synthetic module atoms are unique");
    let module_locus = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Wait { start: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 3);
    let module = DreamModule::with_defaults(
        atom_image,
        module_locus,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        offsets,
    );
    (module, func)
}

fn spawn_one(
    sched: &mut Scheduler,
    module: DreamModule,
    func: dreamvm_term::AtomIndex,
) -> DreamPid {
    sched.spawn(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

// ---------------------------------------------------------------------------
// Driver -- spawn N threads, each runs SLOTS_PER_THREAD run_one() slots.
// ---------------------------------------------------------------------------

/// Drive `schedulers` on `schedulers.len()` real OS threads, each executing
/// `slots` `run_one()` calls (parking briefly when its queue drains), then
/// joining. This is the timed region's body.
fn drive_fixed_slots(schedulers: Vec<Scheduler>, slots: usize) {
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::with_capacity(schedulers.len());
    for mut sched in schedulers {
        let stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("bench-sched".into())
            .spawn(move || {
                let mut ran = 0usize;
                while ran < slots {
                    match sched.run_one() {
                        RunResult::ProcessCapacityWait(wait) => {
                            sched.park_for_process_capacity(wait);
                        }
                        RunResult::Drained => {
                            // Idle: brief park (also wakes on a routed signal).
                            sched.park_for_io_public(1);
                        }
                        RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => break,
                        _ => {}
                    }
                    ran += 1;
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
                // Hand the scheduler back so Drop runs off the timed thread.
                sched
            })
            .expect("spawn bench scheduler thread");
        handles.push(handle);
    }
    for h in handles {
        let _ = black_box(h.join().expect("bench scheduler thread panicked"));
    }
}

// ---------------------------------------------------------------------------
// Workload setup -- builds the SchedulerSet + seeds processes (OUTSIDE the
// timed region; only `drive_fixed_slots` is timed).
// ---------------------------------------------------------------------------

/// cpu_storm: N schedulers, each seeded with `BUSY_LOOPS_PER_SCHED` CPU loops.
/// Fixed residency keeps every loop on the scheduler where the benchmark
/// admitted it.
fn setup_cpu_storm(n: usize) -> Vec<Scheduler> {
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_map = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let domain = primary.vm_identity_domain().clone();
    let resolver_domain = domain.clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        n,
        Arc::new(move |pid: &DreamPid| {
            *resolver_map
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    let mut schedulers = set.into_schedulers();
    for (k, sched) in schedulers.iter_mut().enumerate() {
        for i in 0..BUSY_LOOPS_PER_SCHED {
            let (m, f) = busy_loop_module(sched.atom_table(), &format!("s{k}_{i}"));
            let pid = spawn_one(sched, m, f);
            placement
                .lock()
                .expect("placement poisoned")
                .insert(local_pid_key(&pid, &domain), k);
        }
    }
    schedulers
}

/// msg_storm: N schedulers, each hosting `RECEIVERS_PER_SCHED` parked receivers.
/// Pre-route `MSGS_PER_PAIR` cross-scheduler sends from every scheduler to every
/// OTHER scheduler's receivers, so the inbox is primed full and each `run_one`
/// drains a batch, measuring cross-scheduler inbox throughput under load. A
/// receiver stays on its admission scheduler, so a sibling's send always takes
/// the cross-scheduler arm measured here.
fn setup_msg_storm(n: usize) -> Vec<Scheduler> {
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_map = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let domain = primary.vm_identity_domain().clone();
    let resolver_domain = domain.clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        n,
        Arc::new(move |pid: &DreamPid| {
            *resolver_map
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );

    let mut schedulers = set.into_schedulers();

    // Seed receivers and drive each scheduler until its receivers park.
    let mut receivers: Vec<Vec<DreamPid>> = Vec::with_capacity(n);
    for (k, sched) in schedulers.iter_mut().enumerate() {
        let mut pids = Vec::with_capacity(RECEIVERS_PER_SCHED);
        for i in 0..RECEIVERS_PER_SCHED {
            let (m, f) = recv_loop_module(sched.atom_table(), &format!("s{k}_{i}"));
            let pid = spawn_one(sched, m, f);
            placement
                .lock()
                .expect("placement poisoned")
                .insert(local_pid_key(&pid, &domain), k);
            pids.push(pid);
        }
        // Drive until parked (run queue drains).
        for _ in 0..(RECEIVERS_PER_SCHED * 8 + 16) {
            if let RunResult::Drained = sched.run_one() {
                break;
            }
        }
        receivers.push(pids);
    }

    // Prime the storm: every scheduler routes MSGS_PER_PAIR sends to every
    // receiver owned by a DIFFERENT scheduler, via the exact `bif_send`
    // cross-scheduler routing arm, so each send
    // lands on the target's sibling inbox for that sibling to drain. At N=1 there
    // is no sibling and no outbox is installed, so the storm is empty -- the
    // baseline is the pure receiver-park CPU cost, the correct N=1 reference for
    // "did adding schedulers help or hurt cross-scheduler delivery."
    let targets: Vec<(usize, dreamvm_term::Pid)> = receivers
        .iter()
        .enumerate()
        .flat_map(|(k, pids)| pids.iter().map(move |p| (k, p.clone())))
        .collect();
    for (src, sched) in schedulers.iter().enumerate() {
        for (dst_home, target) in &targets {
            if *dst_home == src {
                continue; // skip self-owned receivers
            }
            for m in 0..MSGS_PER_PAIR {
                let routed = sched.test_try_route_cross_sched(CrossSchedSignal::Send {
                    target: target.clone(),
                    msg: OffHeapTerm::detach(&Term::int(m as i64)),
                    token: dreamvm_sched::StagedToken::Preserve,
                    priority: false,
                });
                debug_assert!(routed, "a sibling-owned send must route through the inbox");
            }
        }
    }

    schedulers
}

// ---------------------------------------------------------------------------
// Benchmarks
// ---------------------------------------------------------------------------

fn bench_cpu_storm(c: &mut Criterion) {
    let mut group = c.benchmark_group("sched_cpu_storm");
    for &n in SCHED_COUNTS {
        group.bench_with_input(BenchmarkId::from_parameter(format!("n{n}")), &n, |b, &n| {
            b.iter_batched(
                || setup_cpu_storm(n),
                |schedulers| drive_fixed_slots(schedulers, SLOTS_PER_THREAD),
                criterion::BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

fn bench_msg_storm(c: &mut Criterion) {
    let mut group = c.benchmark_group("sched_msg_storm");
    for &n in SCHED_COUNTS {
        group.bench_with_input(BenchmarkId::from_parameter(format!("n{n}")), &n, |b, &n| {
            b.iter_batched(
                || setup_msg_storm(n),
                |schedulers| drive_fixed_slots(schedulers, SLOTS_PER_THREAD),
                criterion::BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

criterion_group!(benches, bench_cpu_storm, bench_msg_storm);
criterion_main!(benches);
