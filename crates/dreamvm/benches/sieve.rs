// Criterion benchmark: Sieve of Eratosthenes (compute-bound, list-intensive).
//
// Workload: sieve:run(N) computes all primes up to N via a list-comprehension
// sieve. Exercises list allocation and recursive filtering -- a compute-bound,
// allocation-heavy workload with no process spawning.
//
// Fixture: `crates/dreamvm-test-fixtures/sources/sieve.erl`
//   sieve:run(N) -> [prime, ...]  (sorted ascending)
//
// Sizes measured:
//   sieve/n100   -- primes up to 100   (25 primes)
//   sieve/n1000  -- primes up to 1000  (168 primes)
//   sieve/n5000  -- primes up to 5000  (669 primes)
//
// Performance budget: within 1.5x C BEAM.
//   C BEAM baseline: TODO -- add `scripts/perf-throughput.sh` sieve timer.
//   See `docs/perf/status.md`.
//
// Note: sieve:run(N) uses `Vm::call` (single-process, no scheduler), which is
// the correct path since sieve has no spawn/receive. This matches the shape of
// the existing `dispatch.rs` factorial bench.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm::{OwnedTerm, Vm};

// ---------------------------------------------------------------------------
// Vm setup (outside the timed region)
// ---------------------------------------------------------------------------

fn build_sieve_vm() -> Vm {
    let mut vm = Vm::new();
    // lists.beam is needed for lists:seq/2 (called from sieve:run/1).
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/lists"))
        .expect("otp/lists.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("sieve"))
        .expect("sieve.beam must load");
    vm
}

// ---------------------------------------------------------------------------
// Benchmark
// ---------------------------------------------------------------------------

fn bench_sieve(c: &mut Criterion) {
    let vm = build_sieve_vm();

    let mut group = c.benchmark_group("sieve");

    let sizes: &[(i64, &str)] = &[(100, "n100"), (1_000, "n1000"), (5_000, "n5000")];

    for &(n, label) in sizes {
        let arg = OwnedTerm::portable_small(n).expect("sieve input is a portable small integer");
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let result = vm
                        .call(
                            black_box("sieve"),
                            black_box("run"),
                            black_box(std::slice::from_ref(&arg)),
                        )
                        .expect("sieve:run/1 must not fail");
                    let _ = black_box(result);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_sieve);
criterion_main!(benches);
