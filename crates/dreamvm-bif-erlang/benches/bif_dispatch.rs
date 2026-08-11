// Criterion benchmarks for dreamvm-bif-erlang BIF dispatch throughput.
//
// Three workloads:
//
//   add_tight   -- `erlang:+/2` called in a tight loop via BifTable::dispatch.
//                  Measures the `#[bif]`-macro dispatch path (the canonical BIF
//                  surface since v0.2); this benchmark detects any regression
//                  in that path.
//
//   mul_tight   -- `erlang:*/2` called in a tight loop. Arith BIFs share the
//                  same dispatch path; this confirms +/2 is not a special case.
//
//   lookup      -- BifTable::lookup(module, function, arity) round-trip.
//                  Isolates the HashMap lookup cost from the BIF body cost.
//                  Hot path in the interpreter's CallExt handler.
//
// All workloads use pre-resolved BifRef values where possible to keep the
// timed region focused on the cost being measured.
//
// Current release anchors (see the BIF and IR name-resolution run record):
//   Arith BIF dispatch: O(10 ns) per call.
//   Registered BIF lookup: O(9 ns) per call.
//   Registered-module miss: O(6 ns) per call.
//   Ordinary-module miss: O(5 ns) per call.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use dreamvm_bif_erlang::BifTable;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Setup (outside the timed region)
// ---------------------------------------------------------------------------

const ITERS: u64 = 1_000;

fn bench_add_throughput(c: &mut Criterion) {
    let bif_table = BifTable::new();

    let add_ref = bif_table
        .lookup("erlang", "+", 2)
        .expect("erlang:+/2 must be registered");

    let a = Term::from(42_i64);
    let b = Term::from(1_i64);
    let args = [a, b];

    let mut group = c.benchmark_group("bif_dispatch");
    group.throughput(Throughput::Elements(ITERS));

    group.bench_function("add_x1000", |b| {
        b.iter(|| {
            for _ in 0..ITERS {
                let _ = bif_table.dispatch(black_box(add_ref), black_box(&args));
            }
        });
    });

    group.finish();
}

fn bench_mul_throughput(c: &mut Criterion) {
    let bif_table = BifTable::new();

    let mul_ref = bif_table
        .lookup("erlang", "*", 2)
        .expect("erlang:*/2 must be registered");

    let a = Term::from(2_i64);
    let b = Term::from(3_i64);
    let args = [a, b];

    let mut group = c.benchmark_group("bif_dispatch");
    group.throughput(Throughput::Elements(ITERS));

    group.bench_function("mul_x1000", |b| {
        b.iter(|| {
            for _ in 0..ITERS {
                let _ = bif_table.dispatch(black_box(mul_ref), black_box(&args));
            }
        });
    });

    group.finish();
}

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

criterion_group!(
    benches,
    bench_add_throughput,
    bench_mul_throughput,
    bench_lookup
);
criterion_main!(benches);
