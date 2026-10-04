// Criterion instrument for current canonical BIF name resolution.
//
// Measures a registered hit, a miss within a registered module, and an ordinary
// user-module miss through BifTable::lookup. Retired owning-term arithmetic
// dispatch measurements remain in Git history.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_bif_erlang::BifTable;

// ---------------------------------------------------------------------------
// Benchmark: BifTable::lookup round-trip cost
// ---------------------------------------------------------------------------

fn bench_lookup(c: &mut Criterion) {
    let bif_table = BifTable::new();

    assert!(
        bif_table
            .lookup("erlang", "not_a_registered_bif", 0)
            .is_none()
    );
    assert!(
        bif_table
            .lookup("ordinary_user_module", "loop", 1)
            .is_none()
    );

    let mut group = c.benchmark_group("bif_dispatch");

    group.bench_function("lookup_add", |b| {
        b.iter(|| {
            let r = bif_table.lookup(black_box("erlang"), black_box("+"), black_box(2_u32));
            black_box(r);
        });
    });

    group.bench_function("lookup_registered_module_miss", |b| {
        b.iter(|| {
            let r = bif_table.lookup(
                black_box("erlang"),
                black_box("not_a_registered_bif"),
                black_box(0_u32),
            );
            black_box(r);
        });
    });

    group.bench_function("lookup_ordinary_module_miss", |b| {
        b.iter(|| {
            let r = bif_table.lookup(
                black_box("ordinary_user_module"),
                black_box("loop"),
                black_box(1_u32),
            );
            black_box(r);
        });
    });

    group.finish();
}

criterion_group!(benches, bench_lookup);
criterion_main!(benches);
