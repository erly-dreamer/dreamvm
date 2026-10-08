//! Fixed-residency scheduler-count harness.
//!
//! Reproduces the shape of `scripts/perf-rigs/parscale.escript`: `M` independent
//! CPU-bound worker processes, ALL seeded on scheduler 0 (the escript-main clump),
//! then `N` real scheduler threads drive them to completion. Residents are
//! structurally pinned, so the idle siblings cannot spread the clump. We time
//! the wall-clock to drain all `M` workers and print ms so `perf record` and
//! `hyperfine` can compare scheduler counts without implying movement.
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
//! scaling restored). That historical movement experiment is no longer part of
//! the fixed-residency scheduler model.
//!
//! Usage:
//!   parscale <N> [M] [K]   run once at N schedulers, print ms
//!   parscale sweep [M] [K] run N=1,2,4,8,16 and print a table
//!
//! Defaults: M=16 workers, K=2_000_000 iterations each.

use std::env;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, ModuleValue, Operand,
    PortableModuleAtomImage, Register,
};
use dreamvm_sched::{RunResult, Scheduler, SchedulerSet, SpawnOpts};
use erly_etf::Term;
use erly_symbols::Atom;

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
    let module_name = format!("cd_{suffix}");
    let func = atoms.intern("loop").expect("intern func");
    let module_atom = Atom::from_utf8(module_name.as_bytes()).expect("module atom");
    let function_atom = Atom::from_utf8(b"loop").expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("synthetic module atoms are unique");
    let module_locus = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let instrs = vec![
        Instruction::Label { n: 1 },
        // if NOT (0 < X0) jump to done (Label 2)
        Instruction::IsLt {
            fail: Label(2),
            a: Operand::Literal(Box::new(ModuleValue::Small(0))),
            b: Operand::Register(Register::X(0)),
        },
        // X0 = X0 - 1
        Instruction::GcBif2 {
            fail: Label(0),
            live: 1,
            bif: minus,
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(Box::new(ModuleValue::Small(1))),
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
        atom_image,
        module_locus,
        vec![FunctionIr {
            name: function_locus,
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
fn run_scaling(n: usize, m: usize, k: i64) -> u128 {
    let primary = Scheduler::new(AtomTable::default(), BifTable::new())
        .expect("initialize benchmark VM clock");
    let set = SchedulerSet::build(primary, n);
    let mut schedulers = set.into_schedulers();

    // `-/2` ref -- BifTable::new() is deterministic, so the ref index matches the
    // scheduler's own table (the same assumption the jit fixtures rely on).
    let minus = BifTable::new()
        .lookup("erlang", "-", 2)
        .expect("erlang:-/2 present");

    // Clump all workers on scheduler 0.
    for i in 0..m {
        let (module, func) = countdown_module(schedulers[0].atom_table(), minus, &format!("w{i}"));
        let argument = if let Ok(value) = i32::try_from(k) {
            Term::Integer(value)
        } else {
            Term::BigInt(erly_etf::BigInt {
                sign: if k < 0 {
                    erly_etf::Sign::Negative
                } else {
                    erly_etf::Sign::Positive
                },
                digits: k.unsigned_abs().to_le_bytes().to_vec(),
            })
        };
        let entry = schedulers[0]
            .prepare_selected_direct_entry(func, &[argument])
            .expect("admit countdown input");
        schedulers[0].spawn(module, entry, SpawnOpts::default());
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
                            RunResult::ProcessCapacityWait(wait) => {
                                sched.park_for_process_capacity(wait);
                            }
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
    let positional: Vec<&String> = args.iter().skip(1).collect();

    let mode = positional.first().map(|s| s.as_str()).unwrap_or("sweep");
    let m: usize = positional.get(1).and_then(|s| s.parse().ok()).unwrap_or(16);
    let k: i64 = positional
        .get(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(2_000_000);

    if mode == "sweep" {
        println!("parscale fixed-residency sweep: M={m} workers, K={k} iters/worker");
        println!("{:>4}  {:>10}  {:>8}", "N", "ms", "vs +S1");
        let mut base = 0u128;
        for &n in &[1usize, 2, 4, 8, 16] {
            let ms = run_scaling(n, m, k);
            if n == 1 {
                base = ms.max(1);
            }
            let speedup = base as f64 / ms.max(1) as f64;
            println!("{n:>4}  {ms:>10}  {speedup:>7.2}x");
        }
    } else {
        let n: usize = mode.parse().expect("N must be an integer or 'sweep'");
        let ms = run_scaling(n, m, k);
        println!("N={n} M={m} K={k}: {ms} ms");
    }
}
