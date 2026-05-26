// Criterion benchmarks for the dreamvm-interp dispatch loop.
//
// Workload: `factorial(20)` and `factorial(5)` end-to-end via
// `call_function_with_policy::<LatencyPolicy>`. These exercise the full
// dispatch loop including:
//   - IR instruction fetch and decode
//   - Arithmetic BIF dispatch (erlang:*/2, erlang:-/2, erlang:=</2, erlang:=:=/2)
//   - Call / Return frame push and pop
//   - Reduction accounting
//
// The factorial fixture is compiled from `.erl` source against the mise-pinned OTP
// and committed under `dreamvm-test-fixtures`. Loading and lowering happen outside
// the timed region; each iteration exercises only the dispatch loop.
//
// Performance budget (from `docs/crates/dreamvm-interp.md`):
//   factorial(20) round-trip: O(10 us) target at v0.2 baseline.
//   B3 (bif-macro rewrite) must not regress this by more than 5%.
//   v0.3+ comparisons should exceed the v0.2 baseline after any unsafe-arena work.

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_interp::{AtomTableInterner, LatencyPolicy, call_function_with_policy};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Setup helpers (outside the timed region)
// ---------------------------------------------------------------------------

struct AtomTableLowerer<'a>(&'a AtomTable);

impl<'a> AtomLowerer for AtomTableLowerer<'a> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("atom table cap exceeded in bench setup")
    }
}

struct BenchFixture {
    module: DreamModule,
    bif_table: BifTable,
    atom_table: AtomTable,
    fact_atom: AtomIndex,
}

impl BenchFixture {
    fn new() -> Self {
        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module_repr = parse_beam(bytes).expect("parse_beam must succeed");
        let lowerer = AtomTableLowerer(&atom_table);
        let module = lower(&module_repr, &lowerer, &bif_table).expect("lower must succeed");
        let fact_atom = atom_table.intern("fact").expect("intern must succeed");
        Self {
            module,
            bif_table,
            atom_table,
            fact_atom,
        }
    }
}

// ---------------------------------------------------------------------------
// Benchmark: factorial(20) and factorial(5) end-to-end dispatch
// ---------------------------------------------------------------------------

fn bench_interp(c: &mut Criterion) {
    let fixture = BenchFixture::new();
    let interner = AtomTableInterner(&fixture.atom_table);

    let mut group = c.benchmark_group("interp");

    // factorial(20): exercises deep recursion; primary ADR 0009 data point.
    let arg20 = Term::from(20_i64);
    group.bench_function("factorial20/latency_policy", |b| {
        b.iter_batched(
            || fixture.fact_atom.clone(),
            |atom| {
                let result = call_function_with_policy::<LatencyPolicy>(
                    black_box(&fixture.module),
                    atom,
                    black_box(std::slice::from_ref(&arg20)),
                    &fixture.bif_table,
                    &interner,
                )
                .expect("factorial(20) must not fail");
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });

    // factorial(5): smaller recursion depth; isolates base overhead.
    let arg5 = Term::from(5_i64);
    group.bench_function("factorial5/latency_policy", |b| {
        b.iter_batched(
            || fixture.fact_atom.clone(),
            |atom| {
                let result = call_function_with_policy::<LatencyPolicy>(
                    black_box(&fixture.module),
                    atom,
                    black_box(std::slice::from_ref(&arg5)),
                    &fixture.bif_table,
                    &interner,
                )
                .expect("factorial(5) must not fail");
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

criterion_group!(benches, bench_interp);
criterion_main!(benches);
