//! RA-1 shadow execution-word benchmark.
//!
//! Each arm performs the same complete structural operation: it projects a
//! process tuple, folds a 256-cell process list, projects an eight-slot literal
//! tuple, then projects and folds one attached 64-cell fragment. Construction,
//! allocation, and observation counters stay outside the timed loop.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use dreamvm_term::address_tournament::AddressTournament;

fn bench_common_graph_fold(c: &mut Criterion) {
    let tournament = AddressTournament::common_graph();
    let mut group = c.benchmark_group("term_address/common_graph_fold");
    group.throughput(Throughput::Elements(329));

    group.bench_function("tagged_pointer", |b| {
        b.iter(|| black_box(black_box(&tournament).tagged_pointer_fold()));
    });
    group.bench_function("relative_offset", |b| {
        b.iter(|| black_box(black_box(&tournament).relative_offset_fold()));
    });
    group.bench_function("hybrid", |b| {
        b.iter(|| black_box(black_box(&tournament).hybrid_fold()));
    });
    group.finish();
}

criterion_group!(benches, bench_common_graph_fold);
criterion_main!(benches);
