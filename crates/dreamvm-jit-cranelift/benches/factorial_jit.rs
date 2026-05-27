//! Benchmark: `factorial(20)` via JIT vs interpreter.
//!
//! Success criterion (v0.4 C1): JIT must be faster than the interpreter for
//! the factorial(20) path. The 2x C BEAM target is aspirational; JIT > interp
//! is the hard requirement to ship this chunk.
//!
//! Run with: `cargo bench -p dreamvm-jit-cranelift --bench factorial_jit --features unsafe-jit`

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
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module_repr = parse_beam(bytes).expect("parse factorial.beam");
    let lowerer = TableLowerer(&atom_table);
    let module = lower(&module_repr, &lowerer, bif_table.as_ref()).expect("lower factorial module");
    (module, bif_table, atom_table)
}

fn bench_factorial_interp(c: &mut Criterion) {
    let (module, bif_table, atom_table) = setup();
    let fact_atom = atom_table.intern("fact").expect("intern fact");

    c.bench_function("factorial_20_interp", |b| {
        b.iter(|| {
            let result = dreamvm_interp::call_function(
                &module,
                fact_atom.clone(),
                &[Term(Repr::Int(black_box(20)))],
                &bif_table,
            );
            assert!(result.is_ok());
        });
    });
}

fn bench_factorial_jit(c: &mut Criterion) {
    let (module, bif_table, atom_table) = setup();
    let fact_atom = atom_table.intern("fact").expect("intern fact");

    // Pre-build the cache and compiler; compilation happens lazily on
    // first call inside run_or_interpret.
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    // Warm up: run once to trigger JIT compilation.
    let _ = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        fact_atom.clone(),
        1,
        &[Term(Repr::Int(20))],
        &bif_table,
    );

    c.bench_function("factorial_20_jit", |b| {
        b.iter(|| {
            let result = run_or_interpret(
                &mut cache,
                &mut compiler,
                &module,
                fact_atom.clone(),
                1,
                &[Term(Repr::Int(black_box(20)))],
                &bif_table,
            );
            assert!(result.is_ok());
        });
    });
}

criterion_group!(benches, bench_factorial_interp, bench_factorial_jit);
criterion_main!(benches);
