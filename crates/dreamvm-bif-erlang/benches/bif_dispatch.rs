// Criterion benchmarks for dreamvm-bif-erlang BIF dispatch throughput.
//
// Three workloads:
//
//   add_tight   -- `erlang:+/2` called in a tight loop via BifTable::dispatch.
//                  Measures the hand-written v0.1 BIF path. B3 will rewrite
//                  this onto the #[bif] macro; this benchmark detects any
//                  regression or improvement from that rewrite.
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
// Performance budget (from `docs/crates/dreamvm-bif-erlang.md`):
//   Arith BIF dispatch: O(10 ns) per call at v0.2 baseline.
//   Lookup: O(100 ns) per call (HashMap with owned-String keys; acceptable
//   at v0.1; B3 rewrite to static str keys may improve this).

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::AtomInterner;
use dreamvm_term::{AtomIndex, Term};

// ---------------------------------------------------------------------------
// Minimal AtomInterner stub for bench use.
//
// Arithmetic BIFs on valid integer arguments never call the interner (the
// error path is never reached). A panic stub is correct for the happy-path
// benchmarks here. If benchmarking error-path behaviour, swap in AtomTable.
// ---------------------------------------------------------------------------

struct PanicInterner;

impl AtomInterner for PanicInterner {
    fn intern(&self, _name: &str) -> AtomIndex {
        panic!("AtomInterner::intern called unexpectedly in BIF dispatch bench")
    }
}

// ---------------------------------------------------------------------------
// Setup (outside the timed region)
// ---------------------------------------------------------------------------

const ITERS: u64 = 1_000;

fn bench_add_throughput(c: &mut Criterion) {
    let bif_table = BifTable::new();
    let interner = PanicInterner;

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
                let _ = bif_table
                    .dispatch(black_box(add_ref), black_box(&args), &interner)
                    .expect("add must not fail");
            }
        });
    });

    group.finish();
}

fn bench_mul_throughput(c: &mut Criterion) {
    let bif_table = BifTable::new();
    let interner = PanicInterner;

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
                let _ = bif_table
                    .dispatch(black_box(mul_ref), black_box(&args), &interner)
                    .expect("mul must not fail");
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

    let mut group = c.benchmark_group("bif_dispatch");

    group.bench_function("lookup_add", |b| {
        b.iter(|| {
            let r = bif_table.lookup(black_box("erlang"), black_box("+"), black_box(2_u32));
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
