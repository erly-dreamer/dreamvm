// Criterion benchmark: ring process topology (spawn + send + receive).
//
// Workload: N processes arranged in a ring; a token message is passed K times
// around the ring. Exercises the scheduler's spawn / send / receive hot path
// across N concurrent processes.
//
// Fixture: `crates/dreamvm-test-fixtures/sources/ring.erl`
//   ring:run(N, K) -> HopCount
//   N = number of processes in the ring (>= 1)
//   K = number of laps (>= 0); total hops = N * K
//
// Sizes measured:
//   ring/n100_k1000  -- 100 processes, 1000 laps  (100k hops total)
//   ring/n1000_k100  -- 1000 processes, 100 laps  (100k hops total)
//   ring/n10_k10000  -- 10 processes, 10000 laps  (100k hops total)
//
// Performance budget: within 1.5x C BEAM on each variant.
//   C BEAM baseline: TODO -- add `scripts/perf-throughput.sh` ring timer.
//   See `docs/perf/status.md`.
//
// Note: `Vm::run_scheduled` constructs a fresh Scheduler per call (per its
// current contract). The setup cost is measured by criterion's per-iteration
// overhead and should be small vs. the ring execution itself.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm::{OwnedTerm, Vm};

// ---------------------------------------------------------------------------
// Vm setup (outside the timed region)
// ---------------------------------------------------------------------------

fn build_ring_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ring"))
        .expect("ring.beam must load");
    vm
}

// ---------------------------------------------------------------------------
// Benchmark
// ---------------------------------------------------------------------------

fn bench_ring(c: &mut Criterion) {
    let vm = build_ring_vm();

    let mut group = c.benchmark_group("ring");

    // Each case keeps total hops (N * K) at ~100k so wall-clock time is
    // comparable across process-count variants.
    let cases: &[(i64, i64, &str)] = &[
        (10, 10_000, "n10_k10000"),
        (100, 1_000, "n100_k1000"),
        (1_000, 100, "n1000_k100"),
    ];

    for &(n, k, label) in cases {
        let args = [
            OwnedTerm::portable_small(n).expect("ring size is a portable small integer"),
            OwnedTerm::portable_small(k).expect("lap count is a portable small integer"),
        ];
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let result = vm
                        .run_scheduled(black_box("ring"), black_box("run"), black_box(&args))
                        .expect("ring:run/2 must not fail");
                    let _ = black_box(result);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_ring);
criterion_main!(benches);
