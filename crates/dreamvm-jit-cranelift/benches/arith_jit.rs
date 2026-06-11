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
//! Run with: `cargo bench -p dreamvm-jit-cranelift --bench arith_jit --features unsafe-jit`

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, lower};
use dreamvm_jit_cranelift::{JitCache, JitCompiler, run_or_interpret};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Repr, Term};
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
                &[Term(Repr::Int(black_box(3))), Term(Repr::Int(black_box(4)))],
                &bif_table,
            );
            assert!(result.is_ok());
            assert_eq!(result.unwrap(), Term(Repr::Int(7)));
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
        &[Term(Repr::Int(3)), Term(Repr::Int(4))],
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
                &[Term(Repr::Int(black_box(3))), Term(Repr::Int(black_box(4)))],
                &bif_table,
            );
            assert!(result.is_ok());
            assert_eq!(result.unwrap(), Term(Repr::Int(7)));
        });
    });
}

criterion_group!(benches, bench_arith_add_interp, bench_arith_add_jit);
criterion_main!(benches);
