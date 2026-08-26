// Criterion benchmarks for dreamvm-gc pause distribution.
//
// Two benchmark groups:
//
//   gc_minor  -- Minor GC (young-gen promotion) across young heap sizes of
//                100, 1000, and 10000 terms, at 0%, 50%, and 100% live.
//                Measures the clone-based promotion cost; the liveness check
//                is a HashSet lookup (O(1) per term, O(R) one-time build).
//
//   gc_major  -- Major (full) GC: both young and old generations collected.
//                Same heap sizes and live fractions as above.
//                Post-promotion heaps carry all survivors in old-gen; major GC
//                exercises the `gc_major_inner` path that merges young + old into
//                a fresh compacted old generation.
//
// Captures wall-clock pause distribution via criterion's sampler; `GcStats` is
// computed for correctness but its `elapsed` is not what's measured.
//
// Performance budget (from `docs/crates/dreamvm-gc.md`):
//   Minor pause: < 1 ms for heaps up to ~512 KB live data.
//   Major pause: < 10 ms for heaps up to ~4 MB live.
//
// These benchmarks measure the safe snapshot collector only, in every feature
// configuration. They are NOT the ADR 0009 section 5 comparison, and rebuilding
// them with `--features unsafe-arena` does not turn them into one: `gc_minor`
// and `gc_major` are the value-slice convenience entry points and always route
// to `gc_minor_refs` / `gc_major_refs`, the snapshot core. Only the
// `Rootset`-driven `gc_minor_roots` / `gc_major_roots` reach the arena
// collector, and only with an arena installed through the unsafe
// `ProcessHeap::install_arena`.
//
// The arena path therefore still owes ADR 0009 its >=20% evidence, on a
// workload of boxed and compound terms rather than the immediate integers used
// here (integers are immediates, so neither collector copies anything for
// them). See `docs/perf/status.md`.
#![allow(missing_docs)]

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::hint::black_box;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_gc::ProcessHeap;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Bench constants
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
const HEAP_SIZES: &[usize] = &[100, 1_000, 10_000];
#[cfg(not(feature = "term-heap-kernel-migration"))]
const LIVE_FRACTIONS: &[(&str, f64)] = &[("0pct", 0.0), ("50pct", 0.5), ("100pct", 1.0)];

// ---------------------------------------------------------------------------
// Workload builders
// ---------------------------------------------------------------------------

/// Build a young heap of `size` terms. `live_fraction` in [0.0, 1.0] controls
/// how many of those terms appear in the root set (i.e. are "live").
///
/// Terms are integers for cheapness; the liveness check is `Term::eq`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn make_heap_with_roots(size: usize, live_fraction: f64) -> (ProcessHeap, Vec<Term>) {
    let live_count = ((size as f64) * live_fraction).round() as usize;

    let mut heap = ProcessHeap::with_capacity(size + 1);
    let mut roots: Vec<Term> = Vec::with_capacity(live_count);

    for i in 0..size {
        let term = Term::from(i as i64);
        heap.alloc(term.clone());
        if roots.len() < live_count {
            roots.push(term);
        }
    }

    (heap, roots)
}

/// Build a heap primed for major GC: allocate `size` terms, run a minor GC
/// to populate old-gen with survivors, then allocate another `size` batch
/// into young-gen. The timed region only performs the major GC.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn make_heap_for_major_gc(size: usize, live_fraction: f64) -> (ProcessHeap, Vec<Term>) {
    let (mut heap, roots) = make_heap_with_roots(size, live_fraction);

    // Prime old generation: run a minor GC to promote survivors.
    // This gives the major GC both a non-empty young and old gen.
    // no Resource terms in scope at this site (bench inserts Int/Float only).
    let _ = heap.gc_minor(&roots, None);

    // Allocate another batch into young.
    for i in 0..size {
        heap.alloc(Term::from(-(i as i64) - 1));
    }

    (heap, roots)
}

// ---------------------------------------------------------------------------
// Benchmark group: minor GC
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bench_gc_minor(c: &mut Criterion) {
    let mut group = c.benchmark_group("gc_minor");

    for &size in HEAP_SIZES {
        for &(label, live_frac) in LIVE_FRACTIONS {
            let bench_id = BenchmarkId::new(format!("size_{size}"), label);

            group.bench_function(bench_id, |b| {
                b.iter_batched(
                    || make_heap_with_roots(size, live_frac),
                    |(mut heap, roots)| {
                        // no Resource terms in scope at this site (bench inserts Int only).
                        let stats = heap.gc_minor(black_box(&roots), None);
                        black_box(stats);
                    },
                    BatchSize::PerIteration,
                );
            });
        }
    }

    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark group: major GC
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bench_gc_major(c: &mut Criterion) {
    let mut group = c.benchmark_group("gc_major");

    for &size in HEAP_SIZES {
        for &(label, live_frac) in LIVE_FRACTIONS {
            let bench_id = BenchmarkId::new(format!("size_{size}"), label);

            group.bench_function(bench_id, |b| {
                b.iter_batched(
                    || make_heap_for_major_gc(size, live_frac),
                    |(mut heap, roots)| {
                        // no Resource terms in scope at this site (bench inserts Int only).
                        let stats = heap.gc_major(black_box(&roots), None);
                        black_box(stats);
                    },
                    BatchSize::PerIteration,
                );
            });
        }
    }

    group.finish();
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
criterion_group!(benches, bench_gc_minor, bench_gc_major);
#[cfg(not(feature = "term-heap-kernel-migration"))]
criterion_main!(benches);

#[cfg(feature = "term-heap-kernel-migration")]
fn main() {}
