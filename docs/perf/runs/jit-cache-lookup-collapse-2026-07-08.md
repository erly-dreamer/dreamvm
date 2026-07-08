# JIT cache lookup collapse, 2026-07-08

## Summary

After typed hot-frame SSA, the fused recursion profile shifted enough that the
live JIT entry seam became visible. The hot path through
`CraneliftLeafJit::try_call` still resolved the same MFA with separate
`is_interpreter_only`, `is_known`, and `get_compiled` cache probes.

This pass adds one `JitCacheLookup` result and threads a precomputed `CacheKey`
through the standalone and live paths. The compiled hot path now resolves
directly to the native entry metadata with one cache lookup.

## Rejected Branch Table Attempt

The first candidate in this pass replaced typed continuation ID dispatch with a
guarded Cranelift `br_table`. It looked good in CLIF, replacing the fib two-way
compare chain and the mutual four-way compare chain. It did not improve machine
counters:

| workload | median ms | cycles | instructions | branches | branch misses |
|---|---:|---:|---:|---:|---:|
| fib:fib/1 37 | 658 | 3.2938B | 11.8140B | 1.9975B | 4.7214M |
| rec_mutual:mf/1 36 | 405 | 1.9942B | 7.1654B | 1.1920B | 3.8951M |

Compared with the typed hot-frame SSA baseline, the branch table raised retired
instructions and was not worth keeping. It was reverted before the cache lookup
change landed.

## Correctness

Validation:

```bash
cargo check -p dreamvm-jit-cranelift --features unsafe-jit
cargo fmt --all --check
cargo test -p dreamvm-jit-cranelift --features unsafe-jit
cargo clippy -p dreamvm-jit-cranelift --features unsafe-jit --all-targets -- -D warnings
cargo build --release -p dreamvm-cli
```

All passed. The release build still reports the existing
`dreamvm-term/src/arena_kernel.rs:243` unused `map` warning.

## Focused Timing

Command:

```bash
scripts/perf-ab-interleaved.sh 7 \
  'fib37=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  'mf36=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36'
```

| workload | min ms | median ms |
|---|---:|---:|
| fib:fib/1 37 | 607 | 613 |
| rec_mutual:mf/1 36 | 359 | 363 |

Compared with the typed hot-frame SSA run:

| workload | hot-frame SSA | cache lookup collapse |
|---|---:|---:|
| fib:fib/1 37 | 673 ms | 613 ms |
| rec_mutual:mf/1 36 | 404 ms | 363 ms |

## Hardware Counters

Command:

```bash
perf stat -r 5 -e cycles,instructions,branches,branch-misses \
  target/release/dreamvm run <fixture> '<mfa>' <arg>
```

| workload | cycles | instructions | branches | branch misses |
|---|---:|---:|---:|---:|
| fib:fib/1 37 | 3.0199B | 10.6811B | 1.8871B | 5.4785M |
| rec_mutual:mf/1 36 | 1.7844B | 6.5874B | 1.1675B | 3.4212M |

Compared with typed hot-frame SSA:

| workload | cycles before | cycles after | instructions before | instructions after |
|---|---:|---:|---:|---:|
| fib:fib/1 37 | 3.2804B | 3.0199B | 11.2296B | 10.6811B |
| rec_mutual:mf/1 36 | 1.9317B | 1.7844B | 6.8462B | 6.5874B |

## Throughput Rows

Command:

```bash
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

Fresh rows:

| workload | D-cmp ms | C-cmp ms | ratio |
|---|---:|---:|---:|
| fib(35) | 224.75 | 50.03 | 4.49x |
| rec_mutual:mf(32) | 48.51 | 11.01 | 4.40x |
| tailchain(5M) | 20.67 | 5.34 | 3.87x |
| callext(5M) | 170.91 | 27.98 | 6.11x |
| callext_bif(5M) | 137.01 | 32.35 | 4.24x |

The correctness guard passed for every throughput row.

## Residual Profile

Fresh `perf record` samples show the separate cache-probe functions have fallen
out of the top rows. The remaining `JitCache::lookup` symbol is small:

| workload | generated body | try_call | try_jit_local_leaf | run_slot | scheduler | reconstruct |
|---|---:|---:|---:|---:|---:|---:|
| fib:fib/1 37 | 29.43% | 10.97% | 8.36% | 9.40% | 11.32% | 1.36% |
| rec_mutual:mf/1 36 | 23.56% | 9.30% | 6.50% | 10.22% | 12.72% | 2.93% |

`JitCache::lookup` itself is 0.28% in fib and 0.59% in mutual.

## Interpretation

The same cache-probe cleanup had been rejected earlier because generated-body
and boxed-frame costs dominated. After typed hot-frame SSA removed that larger
work, the entry seam became large enough for the cleanup to matter. This is a
good example of a previously neutral JIT support change becoming valuable once
the blocker above it was removed.

The next target should not be another cache lookup. The profile now points at
the broader native-entry and scheduler seam: `try_call`, `try_jit_local_leaf`,
`run_slot`, and scheduler accounting together outweigh the remaining individual
cache symbol. The next high-impact shape is a faster recursion resume path that
avoids reconstructing back to a normal BEAM call only to immediately ask the JIT
hook for the same compiled recursion region on the next slot.
