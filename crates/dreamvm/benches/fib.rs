// Criterion benchmark: naive doubly-recursive Fibonacci.
//
// Workload: fib:fib(N) -- naive doubly-recursive Fibonacci, no memoisation.
// Exercises the function-call / recursion hot path with small-integer
// arithmetic and NO bignum. This is the bignum-free companion to the
// factorial bench (factorial mixes in growing bignum multiplies, which
// flatters DREAM and may mask a plain call/recursion regression).
//
// Fixture: `crates/dreamvm-test-fixtures/sources/fib.erl`
//   fib:fib(N) -> Integer   (all results are fixnum for N <= 92 on 64-bit)
//
// Sizes measured:
//   fib/n25  -- fib(25) = 75025    (~240k recursive calls)
//   fib/n30  -- fib(30) = 832040   (~2.7M recursive calls)
//   fib/n35  -- fib(35) = 9227465  (~29M recursive calls) -- matches perf-throughput.sh
//
// Performance budget: within 1.5x C BEAM.
//   C BEAM baseline: see `scripts/perf-throughput.sh` fib row.
//   See `docs/perf/status.md` for the current verdict.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm::{OwnedTerm, Vm};

// ---------------------------------------------------------------------------
// Vm setup (outside the timed region)
// ---------------------------------------------------------------------------

fn build_fib_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("fib"))
        .expect("fib.beam must load");
    vm
}

// ---------------------------------------------------------------------------
// Benchmark
// ---------------------------------------------------------------------------

fn bench_fib(c: &mut Criterion) {
    let vm = build_fib_vm();

    let mut group = c.benchmark_group("fib");

    let sizes: &[(i64, &str)] = &[(25, "n25"), (30, "n30"), (35, "n35")];

    for &(n, label) in sizes {
        let arg = OwnedTerm::portable_small(n).expect("fib input is a portable small integer");
        group.bench_with_input(BenchmarkId::new("run", label), label, |b, _| {
            b.iter_batched(
                || (),
                |_| {
                    let result = vm
                        .call(
                            black_box("fib"),
                            black_box("fib"),
                            black_box(std::slice::from_ref(&arg)),
                        )
                        .expect("fib:fib/1 must not fail");
                    let _ = black_box(result);
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_fib);
criterion_main!(benches);
