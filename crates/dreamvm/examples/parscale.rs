//! Compute-parallel scheduler-scaling harness.
//!
//! Reproduces the shape of `scripts/perf-rigs/parscale.escript`: `M` independent
//! CPU-bound worker processes, ALL seeded on scheduler 0 (the escript-main clump),
//! then `N` real scheduler threads drive them to completion. Steal-on-idle is the
//! only thing that can spread the clump across the idle siblings. We time the
//! wall-clock to drain all `M` workers and print ms -- so `perf record` and
//! `hyperfine` can A/B the scheduler count and the candidate fixes.
//!
//! FINDING (2026-07-02, `perf` now available): the doc's code-read hypothesis
//! (distribution quality / cache-cold landing) was WRONG. `perf record` of the
//! regressing +S8 point showed 85% of CPU in
//! `dreamvm_bif_erlang::vm_registries::current_or_fallback` -- the per-local-call
//! trace gate (`any_call_count_active` + siblings) was CLONING the shared
//! `Arc<VmRegistries>` (an atomic refcount RMW) three times per call, and every
//! scheduler thread shares the daemon's single `Arc`, so the refcount cache line
//! ping-ponged across cores. Reading the counter through a borrow instead
//! eliminated the regression (+S8 5522ms -> 687ms; +S16 6259 -> 478; monotonic
//! scaling restored). The `--placement` flag remains for future distribution-
//! quality experiments, but was not the fix.
//!
//! Usage:
//!   parscale <N> [M] [K] [--placement]   run once at N schedulers, print ms
//!   parscale sweep [M] [K] [--placement] run N=1,2,4,8,16 and print a table
//!
//! Defaults: M=16 workers, K=2_000_000 iterations each.

use std::collections::HashMap;
use std::env;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::{Pid as DreamPid, Term, VmIdentityDomain};

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

/// A terminating CPU-bound countdown: `loop(N)` runs `N` iterations then returns.
///
/// ```text
/// loop(N) when 0 < N -> loop(N - 1);   %% IsLt guard + decrement + self-tail call
/// loop(_)            -> ok.            %% N =< 0: return
/// ```
///
/// The backedge is a self-tail `CallOnly` (a LOCAL CALL per iteration), NOT a bare
/// `Jump` -- deliberately, because the per-local-call trace gate is exactly the hot
/// path that surfaced R6 #31's +S8 contention. A `Jump` loop makes zero local calls
/// and so never exercises the gate (an all-`Jump` version of this rig scaled
/// cleanly and HID the bug -- the escript that first caught it was call-dense).
/// Terminates via the `IsLt` guard, so it times compute-to-completion. The unsafe-
/// jit build is off here (default), so this stays in the interpreter -- the rig
/// measures SCHEDULER distribution + the per-call gate cost, not the JIT.
fn countdown_module(
    atoms: &AtomTable,
    minus: dreamvm_term::BifRef,
    suffix: &str,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("cd_{suffix}"))
        .expect("intern module");
    let func = atoms.intern("loop").expect("intern func");
    let instrs = vec![
        Instruction::Label { n: 1 },
        // if NOT (0 < X0) jump to done (Label 2)
        Instruction::IsLt {
            fail: Label(2),
            a: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::int(0))),
            b: Operand::Register(Register::X(0)),
        },
        // X0 = X0 - 1
        Instruction::GcBif2 {
            fail: Label(0),
            live: 1,
            bif: minus,
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::int(1))),
            dst: Register::X(0),
        },
        // self-tail call: one LOCAL CALL per iteration (exercises the trace gate)
        Instruction::CallOnly {
            arity: 1,
            label: Label(1),
        },
        Instruction::Label { n: 2 },
        Instruction::Return,
    ];
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 4);
    let module = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func.clone(),
            arity: 1,
            entry: Label(1),
        }],
        instrs,
        offsets,
    );
    (module, func)
}

/// Build `n` schedulers, clump `m` countdown workers (K iterations each) on
/// scheduler 0, drive to completion on `n` OS threads, return wall-clock ms.
fn run_scaling(n: usize, m: usize, k: i64, spawn_placement: bool) -> u128 {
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
    if spawn_placement {
        for s in &mut schedulers {
            s.set_spawn_placement_enabled(true);
        }
    }

    // `-/2` ref -- BifTable::new() is deterministic, so the ref index matches the
    // scheduler's own table (the same assumption the jit fixtures rely on).
    let minus = BifTable::new()
        .lookup("erlang", "-", 2)
        .expect("erlang:-/2 present");

    // Clump all workers on scheduler 0.
    for i in 0..m {
        let (module, func) = countdown_module(schedulers[0].atom_table(), minus, &format!("w{i}"));
        let pid = schedulers[0].spawn(
            module,
            EntryPoint {
                function: func,
                args: vec![Term::int(k)],
            },
            SpawnOpts::default(),
        );
        placement
            .lock()
            .expect("placement poisoned")
            .insert(local_pid_key(&pid, &domain), 0);
    }

    let completed = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let handles: Vec<_> = schedulers
        .into_iter()
        .map(|mut sched| {
            let completed = Arc::clone(&completed);
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("parscale".into())
                .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                .spawn(move || {
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        match sched.run_one() {
                            RunResult::Exited(..) => {
                                let c = completed.fetch_add(1, Ordering::Relaxed) + 1;
                                if c >= m {
                                    stop.store(true, Ordering::Relaxed);
                                    break;
                                }
                            }
                            RunResult::Drained => {
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                sched.park_for_io_public(1);
                            }
                            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => break,
                            _ => {}
                        }
                    }
                    sched // hand back so Drop runs off the timed thread
                })
                .expect("spawn parscale thread")
        })
        .collect();
    for h in handles {
        let _ = h.join().expect("parscale thread panicked");
    }
    start.elapsed().as_millis()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let placement = args.iter().any(|a| a == "--placement");
    let positional: Vec<&String> = args
        .iter()
        .skip(1)
        .filter(|a| !a.starts_with("--"))
        .collect();

    let mode = positional.first().map(|s| s.as_str()).unwrap_or("sweep");
    let m: usize = positional.get(1).and_then(|s| s.parse().ok()).unwrap_or(16);
    let k: i64 = positional
        .get(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(2_000_000);

    let tag = if placement { " (spawn-placement)" } else { "" };
    if mode == "sweep" {
        println!("parscale sweep: M={m} workers, K={k} iters/worker{tag}");
        println!("{:>4}  {:>10}  {:>8}", "N", "ms", "vs +S1");
        let mut base = 0u128;
        for &n in &[1usize, 2, 4, 8, 16] {
            let ms = run_scaling(n, m, k, placement);
            if n == 1 {
                base = ms.max(1);
            }
            let speedup = base as f64 / ms.max(1) as f64;
            println!("{n:>4}  {ms:>10}  {speedup:>7.2}x");
        }
    } else {
        let n: usize = mode.parse().expect("N must be an integer or 'sweep'");
        let ms = run_scaling(n, m, k, placement);
        println!("N={n} M={m} K={k}{tag}: {ms} ms");
    }
}
