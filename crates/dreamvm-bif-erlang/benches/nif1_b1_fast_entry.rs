// NIF-1 bench B1 -- fast-entry dispatch regression SKELETON.
//
// The NIF-1 boundary work reshapes the pure-BIF wrapper into a two-entry
// protocol (a fast bare-`Term` entry preserving today's codegen exactly + a
// full `NativeOutcome` entry carrying trap/await/apply). The zero-added-cost
// REQUIREMENT is that the fast entry's codegen does not regress. B1 is the
// gate: run this bench A/B (old wrapper vs new fast entry), interleaved, on a
// QUIET box; any measurable regression on any workload blocks the merge.
//
// This file lands the workloads only. It records NO verdict here: the box was
// saturated with parallel builds when the prototype landed, so the real NIF-1
// lane runs it on a quiet box and reads the numbers. The three workloads span
// the argument shapes the fast entry must handle without regression:
//
//   plus       -- erlang:+/2. Constant-cost, two-fixnum args. The cheapest
//                 possible body; the timed region is dominated by the ENTRY
//                 (arg extraction + cost charge + dispatch), which is exactly
//                 what NIF-1 reshapes. The most sensitive regression detector.
//
//   byte_size  -- erlang:byte_size/1. Binary-arg, constant body cost. Exercises
//                 a single boxed-term argument through the entry (vs two
//                 immediates), a different extraction shape.
//
//   length     -- erlang:length/1. Len-cost body (`cost = "len(arg1) / 16"`),
//                 list argument. Exercises the dynamic-cost slice path and a
//                 heap-walking body, so the entry cost is a smaller fraction --
//                 the control that shows a regression is entry-localized, not
//                 body-wide.
//
// `lists:seq/2` (the design's named len-cost example) lives in a different
// crate with the HO/generic dispatch path; `erlang:length/1` gives the same
// len-cost shape through the one uniform `BifTable::dispatch` entry B1 measures,
// keeping the skeleton self-contained and cleanly A/B-able on the fast entry.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use dreamvm_bif_erlang::BifTable;
use dreamvm_term::Term;

const ITERS: u64 = 1_000;
const LIST_LEN: usize = 64;

fn make_list(n: usize) -> Term {
    let mut list = Term::nil();
    for i in (0..n).rev() {
        list = Term::cons(Term::from(i as i64), list);
    }
    list
}

fn bench_plus(c: &mut Criterion) {
    let bif_table = BifTable::new();
    let plus_ref = bif_table
        .lookup("erlang", "+", 2)
        .expect("erlang:+/2 must be registered");
    let args = [Term::from(42_i64), Term::from(1_i64)];

    let mut group = c.benchmark_group("nif1_b1_fast_entry");
    group.throughput(Throughput::Elements(ITERS));
    group.bench_function("plus_const_x1000", |b| {
        b.iter(|| {
            for _ in 0..ITERS {
                let _ = bif_table
                    .dispatch(black_box(plus_ref), black_box(&args));
            }
        });
    });
    group.finish();
}

fn bench_byte_size(c: &mut Criterion) {
    let bif_table = BifTable::new();
    let bs_ref = bif_table
        .lookup("erlang", "byte_size", 1)
        .expect("erlang:byte_size/1 must be registered");
    let args = [Term::binary(vec![0u8; 128])];

    let mut group = c.benchmark_group("nif1_b1_fast_entry");
    group.throughput(Throughput::Elements(ITERS));
    group.bench_function("byte_size_binary_x1000", |b| {
        b.iter(|| {
            for _ in 0..ITERS {
                let _ = bif_table
                    .dispatch(black_box(bs_ref), black_box(&args));
            }
        });
    });
    group.finish();
}

fn bench_length(c: &mut Criterion) {
    let bif_table = BifTable::new();
    let len_ref = bif_table
        .lookup("erlang", "length", 1)
        .expect("erlang:length/1 must be registered");
    let args = [make_list(LIST_LEN)];

    let mut group = c.benchmark_group("nif1_b1_fast_entry");
    group.throughput(Throughput::Elements(ITERS));
    group.bench_function("length_lencost_x1000", |b| {
        b.iter(|| {
            for _ in 0..ITERS {
                let _ = bif_table
                    .dispatch(black_box(len_ref), black_box(&args));
            }
        });
    });
    group.finish();
}

criterion_group!(benches, bench_plus, bench_byte_size, bench_length);
criterion_main!(benches);
