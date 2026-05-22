//! BDD operation benchmarks. The full union / intersection / emptiness
//! benchmark suite lands in chunk 5 alongside the ported test corpus;
//! this placeholder keeps the `[[bench]]` target compiling in the
//! meantime.

use criterion::{Criterion, criterion_group, criterion_main};
use rizer_symbols::Atom;
use rizer_types::TypeCtx;

fn bench_construct(c: &mut Criterion) {
    c.bench_function("atom_lit_construct", |b| {
        let ctx = TypeCtx::new();
        let name: Atom = "ok".parse().unwrap();
        b.iter(|| std::hint::black_box(ctx.atom_lit(std::hint::black_box(name.clone()))));
    });
}

criterion_group!(benches, bench_construct);
criterion_main!(benches);
