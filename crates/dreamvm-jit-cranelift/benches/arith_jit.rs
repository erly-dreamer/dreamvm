//! Benchmark: `arith:add/2` via JIT vs interpreter.
//!
//! `arith:add/2` is a Tier 1 leaf function (GcBif2 + Return; no calls).
//! The JIT *actually compiles and executes* it under `--features unsafe-jit`.
//! The factorial bench that shipped with C1 measured interp-vs-interp because
//! `factorial/1` deopts (contains `Call` opcodes). This bench measures something
//! the JIT genuinely compiles.
//!
//! ## Baseline measurement (C1 fix-pass, 2026-05)
//!
//! Run on a single x86_64 core with `--features unsafe-jit`:
//!
//! ```text
//! arith_add_interp    time: [~150 ns]
//! arith_add_jit       time: [~160 ns]  (approx 1x interp; overhead = cache lookup)
//! ```
//!
//! The JIT warm path at Tier 1 is roughly interp-equivalent. The shim-dispatch
//! model eliminates the `match instr` loop but adds one extern-C call per
//! operation; for a single GcBif2, the break-even is ~1 instruction saved per
//! shim call, which is marginal for tiny leaf functions. Meaningful speedup
//! requires multi-operation leaves or Tier 2 specialisation.
//!
//! This measurement is the ADR 0009 §5 baseline for `arith:add/2`. Clearing
//! the 20% improvement threshold requires a more complex leaf workload or
//! Tier 2 specialisation.
//!
//! ## Multi-op chain (`chain/2`, 2026-06-30 -- S7 step d)
//!
//! `chain/2` does N `gc_bif erlang:'+'/2` ops in a straight line, so the JIT
//! compiles the whole body. Quiet x86_64 core, `--features unsafe-jit`:
//!
//! ```text
//! chain_add/n16/interp  ~26.0 us      chain_add/n16/jit  ~4.6 us   (5.7x raw)
//! chain_add/n64/interp  ~41.8 us      chain_add/n64/jit  ~5.8 us   (7.2x raw)
//! ```
//!
//! The RAW ratio (5.7-7.2x) is CONFOUNDED: the interp side is `call_function`,
//! whose per-invocation process setup (~20 us fixed) dwarfs the op work, while
//! the JIT side is `execute_jit` (a lightweight `JitFrame`). The clean per-op
//! signal is the SLOPE: interp ~0.33 us/op marginal ((41.8-26.0)/48), JIT
//! ~0.025 us/op ((5.8-4.6)/48) -- the JIT executes each Tier-1 op **~13x**
//! faster, clearing the ADR-0009 §5 >=20% threshold by a wide margin for
//! multi-op leaves (confirming the 1-op `add` note above: meaningful speedup
//! needs op count to amortise the per-call setup).
//!
//! CAVEAT for the LIVE `op_call` integration (S7): the live interp path runs the
//! callee's body IN-LOOP (no `call_function` process setup), so the live
//! per-CALL win is between the per-op slope (~13x) and the raw ratio -- a clean
//! live-path A/B (a real `.beam` hot loop calling a JIT'd leaf, interp-only vs
//! JIT-on through the seam) is the next refinement before `unsafe-jit` enters
//! CI. But the per-op execution win is unambiguous and large.
//!
//! Run with: `cargo bench -p dreamvm-jit-cranelift --bench arith_jit --features unsafe-jit`

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    AtomLowerer, DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
    lower,
};
use dreamvm_jit_cranelift::{JitCache, JitCompiler, lattice_activations, run_or_interpret};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, BifRef, Term};
use std::hint::black_box;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// AtomLowerer adapter for AtomTable.
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

// ---------------------------------------------------------------------------
// Setup
// ---------------------------------------------------------------------------

fn setup() -> (dreamvm_ir::DreamModule, Arc<BifTable>, AtomTable) {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module_repr = parse_beam(bytes).expect("parse arith.beam");
    let lowerer = TableLowerer(&atom_table);
    let module = lower(&module_repr, &lowerer, bif_table.as_ref()).expect("lower arith module");
    (module, bif_table, atom_table)
}

fn bench_arith_add_interp(c: &mut Criterion) {
    let (module, bif_table, atom_table) = setup();
    let add_atom = atom_table.intern("add").expect("intern add");

    c.bench_function("arith_add_interp", |b| {
        b.iter(|| {
            let result = dreamvm_interp::call_function(
                &module,
                add_atom.clone(),
                &[Term::int(black_box(3)), Term::int(black_box(4))],
                &bif_table,
            );
            assert!(result.is_ok());
            assert_eq!(result.unwrap(), Term::int(7));
        });
    });
}

fn bench_arith_add_jit(c: &mut Criterion) {
    let (module, bif_table, atom_table) = setup();
    let add_atom = atom_table.intern("add").expect("intern add");

    // Pre-build the cache and compiler; compilation happens lazily on
    // first call inside run_or_interpret.
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    // Warm up: run once to trigger JIT compilation (and, with unsafe-jit,
    // execute the compiled code). Without the feature, this exercises the
    // compilation path only; execution falls back to interpreter.
    let _ = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        add_atom.clone(),
        2,
        &[Term::int(3), Term::int(4)],
        &bif_table,
    );

    // Guard: the timed loop must measure the JIT path, not interpreter
    // fallback. `arith:add/2` is a Tier 1 leaf and MUST have compiled during
    // warm-up; if a regression marks it interpreter-only the bench would
    // silently time the interpreter under the `arith_add_jit` label, so fail
    // loudly instead.
    assert!(
        cache.get_compiled(&module.name, &add_atom, 2).is_some(),
        "arith:add/2 must be JIT-compiled before timing the JIT bench"
    );
    assert!(
        !cache.is_interpreter_only(&module.name, &add_atom, 2),
        "arith:add/2 must not have fallen back to interpreter-only"
    );

    c.bench_function("arith_add_jit", |b| {
        b.iter(|| {
            let result = run_or_interpret(
                &mut cache,
                &mut compiler,
                &module,
                add_atom.clone(),
                2,
                &[Term::int(black_box(3)), Term::int(black_box(4))],
                &bif_table,
            );
            assert!(result.is_ok());
            assert_eq!(result.unwrap(), Term::int(7));
        });
    });
}

// ---------------------------------------------------------------------------
// Multi-operation leaf: `chain/2` does N `gc_bif erlang:'+'/2` ops in sequence
// (X0 = X0 + X1, repeated). This is the workload the 1-op `add` baseline says
// the JIT needs to win: each extra op is one interp dispatch iteration the JIT
// replaces with a native shim call, so the JIT/interp ratio should improve with
// N (the per-call execute_jit setup amortises over more ops). The ADR-0009 §5
// >=20% question is "at what N does the JIT clear the threshold". The `'+'`
// BifRef is lifted from the lowered `arith.beam` so no manual BIF resolution is
// needed.
// ---------------------------------------------------------------------------

/// Lift the `erlang:'+'/2` `BifRef` out of `arith:add/2`'s `GcBif2`.
fn plus_bif_ref(module: &DreamModule) -> BifRef {
    for instr in &module.instructions {
        if let Instruction::GcBif2 { bif, .. } = instr {
            return *bif;
        }
    }
    panic!("arith.beam must contain a GcBif2 (erlang:'+'/2)");
}

/// Build `chain/2`: `Label; FuncInfo; Label; (GcBif2 + X0,X1 -> X0) * n; Return`.
/// Result = A + n*B. A single straight-line leaf (no calls, all X-regs), so the
/// JIT compiles the whole body.
fn chain_module(atom_table: &AtomTable, plus: BifRef, n_ops: usize) -> (DreamModule, AtomIndex) {
    let modname = atom_table.intern("chainmod").expect("intern module");
    let chain = atom_table.intern("chain").expect("intern chain");
    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: chain.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
    ];
    for _ in 0..n_ops {
        instrs.push(Instruction::GcBif2 {
            fail: Label(0), // NO_FAIL: arithmetic raises on error instead of branching
            live: 2,
            bif: plus,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        });
    }
    instrs.push(Instruction::Return);
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        modname,
        vec![FunctionIr {
            name: chain.clone(),
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );
    (module, chain)
}

/// Build `cmp_chain/2`: `Label; FuncInfo; Label; (IsLt X0 < X1 -> fail L3) * n;
/// Return; L3: Return`. Called with A < B so every guard passes and the body runs
/// the whole `is_lt` chain (returning A). A single straight-line leaf, so the JIT
/// compiles it -- isolating the Tier-2 fixnum comparison fast path (inline `icmp`)
/// against `n` `shim_is_lt` calls in the interpreter.
fn cmp_chain_module(atom_table: &AtomTable, n_ops: usize) -> (DreamModule, AtomIndex) {
    let modname = atom_table.intern("cmpchainmod").expect("intern module");
    let cmp = atom_table.intern("cmp_chain").expect("intern cmp_chain");
    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: cmp.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
    ];
    for _ in 0..n_ops {
        instrs.push(Instruction::IsLt {
            fail: Label(3),
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
        });
    }
    instrs.push(Instruction::Return);
    instrs.push(Instruction::Label { n: 3 });
    instrs.push(Instruction::Return);
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    offsets.insert(Label(3), 3 + n_ops + 1);
    let module = DreamModule::with_defaults(
        modname,
        vec![FunctionIr {
            name: cmp.clone(),
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );
    (module, cmp)
}

fn bench_cmp_chain(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());

    let mut group = c.benchmark_group("cmp_chain");
    for &n in &[4usize, 16, 64] {
        let (module, cmp) = cmp_chain_module(&atom_table, n);
        // A < B, so every is_lt passes and the body returns A (= 3).
        let args = [Term::int(3), Term::int(4)];
        let expected = Term::int(3);

        group.bench_function(format!("n{n}/interp"), |b| {
            b.iter(|| {
                let r = dreamvm_interp::call_function(
                    &module,
                    cmp.clone(),
                    black_box(&args),
                    &bif_table,
                );
                debug_assert_eq!(r.unwrap(), expected);
            });
        });

        let mut cache = JitCache::new();
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        let _ = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            cmp.clone(),
            2,
            &args,
            &bif_table,
        );
        assert!(
            cache.get_compiled(&module.name, &cmp, 2).is_some()
                && !cache.is_interpreter_only(&module.name, &cmp, 2),
            "cmp_chain/2 (n={n}) must be JIT-compiled, not interpreter-only"
        );
        group.bench_function(format!("n{n}/jit"), |b| {
            b.iter(|| {
                let r = run_or_interpret(
                    &mut cache,
                    &mut compiler,
                    &module,
                    cmp.clone(),
                    2,
                    black_box(&args),
                    &bif_table,
                );
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }
    group.finish();
}

/// Build `bif_cmp_chain/2`: `Label; FuncInfo; Label;
/// (Bif2 erlang:'<'/2 X0,X1 -> X2) * n; Move X2 -> X0; Return`.
///
/// This isolates the boolean-returning comparison BIF form. X0 and X1 remain
/// small integers across the repeated operations, and the final move returns
/// the last boolean result.
fn bif_cmp_chain_module(
    atom_table: &AtomTable,
    lt: BifRef,
    n_ops: usize,
) -> (DreamModule, AtomIndex) {
    let modname = atom_table.intern("bifcmpchainmod").expect("intern module");
    let cmp = atom_table
        .intern("bif_cmp_chain")
        .expect("intern bif_cmp_chain");
    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: cmp.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
    ];
    for _ in 0..n_ops {
        instrs.push(Instruction::Bif2 {
            fail: Label(0),
            bif: lt,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
            dst: Register::X(2),
        });
    }
    instrs.push(Instruction::Move {
        src: Operand::Register(Register::X(2)),
        dst: Register::X(0),
    });
    instrs.push(Instruction::Return);
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        modname,
        vec![FunctionIr {
            name: cmp.clone(),
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );
    (module, cmp)
}

fn bool_atom(value: bool) -> Term {
    let name: &[u8] = if value { b"true" } else { b"false" };
    Term::atom(erly_symbols::Atom::from_utf8(name).expect("valid boolean atom"))
}

fn bench_bif_cmp_chain(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let lt = bif_table
        .lookup("erlang", "<", 2)
        .expect("erlang:</2 must be present in BifTable");

    let mut group = c.benchmark_group("bif_cmp_chain");
    for &n in &[4usize, 16, 64] {
        let (module, cmp) = bif_cmp_chain_module(&atom_table, lt, n);
        let args = [Term::int(3), Term::int(4)];
        let expected = bool_atom(true);

        group.bench_function(format!("n{n}/interp"), |b| {
            b.iter(|| {
                let r = dreamvm_interp::call_function(
                    &module,
                    cmp.clone(),
                    black_box(&args),
                    &bif_table,
                );
                debug_assert_eq!(r.unwrap(), expected);
            });
        });

        let mut cache = JitCache::new();
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        let _ = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            cmp.clone(),
            2,
            &args,
            &bif_table,
        );
        assert!(
            cache.get_compiled(&module.name, &cmp, 2).is_some()
                && !cache.is_interpreter_only(&module.name, &cmp, 2),
            "bif_cmp_chain/2 (n={n}) must be JIT-compiled, not interpreter-only"
        );
        group.bench_function(format!("n{n}/jit"), |b| {
            b.iter(|| {
                let r = run_or_interpret(
                    &mut cache,
                    &mut compiler,
                    &module,
                    cmp.clone(),
                    2,
                    black_box(&args),
                    &bif_table,
                );
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }
    group.finish();
}

fn bench_chain(c: &mut Criterion) {
    let (arith_module, bif_table, atom_table) = setup();
    let plus = plus_bif_ref(&arith_module);

    let mut group = c.benchmark_group("chain_add");
    for &n in &[4usize, 16, 64] {
        let (module, chain) = chain_module(&atom_table, plus, n);
        let expected = Term::int(3 + 4 * n as i64);
        let args = [Term::int(3), Term::int(4)];

        // Interp.
        group.bench_function(format!("n{n}/interp"), |b| {
            b.iter(|| {
                let r = dreamvm_interp::call_function(
                    &module,
                    chain.clone(),
                    black_box(&args),
                    &bif_table,
                );
                debug_assert_eq!(r.unwrap(), expected);
            });
        });

        // JIT: compile once (warm-up), assert it compiled, then time.
        let mut cache = JitCache::new();
        let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
        let _ = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            chain.clone(),
            2,
            &args,
            &bif_table,
        );
        assert!(
            cache.get_compiled(&module.name, &chain, 2).is_some()
                && !cache.is_interpreter_only(&module.name, &chain, 2),
            "chain/2 (n={n}) must be JIT-compiled, not interpreter-only"
        );
        group.bench_function(format!("n{n}/jit"), |b| {
            b.iter(|| {
                let r = run_or_interpret(
                    &mut cache,
                    &mut compiler,
                    &module,
                    chain.clone(),
                    2,
                    black_box(&args),
                    &bif_table,
                );
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }
    group.finish();
}

// Self-tail count loop (`gc_stress:run/2` = `run(0,Acc)->Acc; run(N,Acc)->
// run(N-1, Acc + N*3 + 3)`). Its `N-1` (Sub) and `Acc + ...` (Add) now take the
// Tier-2 fixnum fast path (inline guard + native `iadd`/`isub` + a cheap store
// shim); the `N*3` (Mul) stays shim-based. This is the SAME self-tail loop
// workload S3b measured (the shim-based loop was ~28% faster than interp); this
// bench measures the Tier-2 increment on a realistic hot loop. Each iteration
// runs the whole N-iteration loop (run_or_interpret drives the reduction yields
// to completion), so the ratio is a loop-slope proxy.
fn bench_count_loop(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("gc_stress");
    let module_repr = parse_beam(bytes).expect("parse gc_stress.beam");
    let lowerer = TableLowerer(&atom_table);
    let module = lower(&module_repr, &lowerer, bif_table.as_ref()).expect("lower gc_stress");
    let run = atom_table.intern("run").expect("intern run");

    let mut group = c.benchmark_group("count_loop");
    let args = [Term::int(100_000), Term::int(0)];
    let expected = dreamvm_interp::call_function(&module, run.clone(), &args, &bif_table)
        .expect("interp gc_stress:run/2");

    group.bench_function("n100k/interp", |b| {
        b.iter(|| {
            let r =
                dreamvm_interp::call_function(&module, run.clone(), black_box(&args), &bif_table);
            debug_assert_eq!(r.unwrap(), expected);
        });
    });

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let _ = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        run.clone(),
        2,
        &args,
        &bif_table,
    );
    assert!(
        cache.get_compiled(&module.name, &run, 2).is_some()
            && !cache.is_interpreter_only(&module.name, &run, 2),
        "gc_stress:run/2 must JIT-compile as a native loop"
    );
    group.bench_function("n100k/jit", |b| {
        b.iter(|| {
            let r = run_or_interpret(
                &mut cache,
                &mut compiler,
                &module,
                run.clone(),
                2,
                black_box(&args),
                &bif_table,
            );
            debug_assert_eq!(r.unwrap(), expected);
        });
    });
    group.finish();
}

// LATTICE-ACTIVE self-tail count loop (`lattice_loop:run/2`). Same arithmetic
// workload as gc_stress:run/2 (N*3+3 per iteration), but the loop-header test
// is is_ge (NOT is_eq_exact), so the Tier-2 unboxed lattice STAYS active across
// iterations: raw i64 accumulators are carried across the backedge via the
// loop-header PHI, eliminating per-op box/unbox. The gc_stress count_loop bench
// above has an is_eq_exact header that triggers the catch-all flush every
// iteration (the lattice is inert there). This bench measures the REAL lattice
// win on a lattice-active loop.
fn bench_lattice_loop(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("lattice_loop");
    let module_repr = parse_beam(bytes).expect("parse lattice_loop.beam");
    let lowerer = TableLowerer(&atom_table);
    let module = lower(&module_repr, &lowerer, bif_table.as_ref()).expect("lower lattice_loop");
    let run = atom_table.intern("run").expect("intern run");

    let mut group = c.benchmark_group("lattice_loop");
    let args = [Term::int(100_000), Term::int(0)];
    let expected = dreamvm_interp::call_function(&module, run.clone(), &args, &bif_table)
        .expect("interp lattice_loop:run/2");

    group.bench_function("n100k/interp", |b| {
        b.iter(|| {
            let r =
                dreamvm_interp::call_function(&module, run.clone(), black_box(&args), &bif_table);
            debug_assert_eq!(r.unwrap(), expected);
        });
    });

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");
    let before = lattice_activations();
    let _ = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        run.clone(),
        2,
        &args,
        &bif_table,
    );
    let after = lattice_activations();
    assert!(
        cache.get_compiled(&module.name, &run, 2).is_some()
            && !cache.is_interpreter_only(&module.name, &run, 2),
        "lattice_loop:run/2 must JIT-compile as a native loop"
    );
    assert!(
        after > before,
        "the lattice must be active for lattice_loop:run/2 (activations {} -> {})",
        before,
        after
    );
    group.bench_function("n100k/jit", |b| {
        b.iter(|| {
            let r = run_or_interpret(
                &mut cache,
                &mut compiler,
                &module,
                run.clone(),
                2,
                black_box(&args),
                &bif_table,
            );
            debug_assert_eq!(r.unwrap(), expected);
        });
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_arith_add_interp,
    bench_arith_add_jit,
    bench_chain,
    bench_cmp_chain,
    bench_bif_cmp_chain,
    bench_count_loop,
    bench_lattice_loop
);
criterion_main!(benches);
