# JIT native recursion yield, 2026-07-08

## Summary

The cache-collapse profile showed that fused recursion still paid a broad
native-entry and scheduler resume seam. Budget-spent typed fused recursion
unwound to boxed interpreter frames, yielded, then immediately re-entered the
same JIT region on the next slot.

This pass adds a process-owned typed native recursion continuation for admitted
local fused-recursion SCCs. On a budget-spent typed member call, the generated
body records raw fixnum state, raw continuation words, the target member label,
and logical MFA identity. The next slot resumes through the JIT hook directly
from that state. If an observability boundary is pending, or if compiled code is
gone after a code-load epoch change, the continuation materializes into the old
interpreter `UnwoundFrame` shape before execution continues.

Cross-module recursion stays on the existing boxed unwind path for now.

## Correctness

Validation:

```bash
cargo fmt --all --check
cargo check -p dreamvm-jit-cranelift --features unsafe-jit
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
| fib:fib/1 37 | 404 | 428 |
| rec_mutual:mf/1 36 | 244 | 252 |

Compared with the cache lookup collapse run:

| workload | cache lookup collapse | native recursion yield |
|---|---:|---:|
| fib:fib/1 37 | 613 ms | 428 ms |
| rec_mutual:mf/1 36 | 363 ms | 252 ms |

## Hardware Counters

Command:

```bash
perf stat -r 5 -e cycles,instructions,branches,branch-misses \
  target/release/dreamvm run <fixture> '<mfa>' <arg>
```

| workload | cycles | instructions | branches | branch misses |
|---|---:|---:|---:|---:|
| fib:fib/1 37 | 2.0185B | 6.8764B | 1.2089B | 4.0517M |
| rec_mutual:mf/1 36 | 1.2016B | 4.5155B | 0.7823B | 1.8551M |

Compared with cache lookup collapse:

| workload | cycles before | cycles after | instructions before | instructions after |
|---|---:|---:|---:|---:|
| fib:fib/1 37 | 3.0199B | 2.0185B | 10.6811B | 6.8764B |
| rec_mutual:mf/1 36 | 1.7844B | 1.2016B | 6.5874B | 4.5155B |

## Throughput Rows

Command:

```bash
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

Fresh rows:

| workload | D-cmp ms | C-cmp ms | ratio |
|---|---:|---:|---:|
| fib(35) | 147.05 | 53.52 | 2.75x |
| rec_mutual:mf(32) | 33.05 | 11.07 | 2.99x |
| tailchain(5M) | 18.49 | 5.32 | 3.48x |
| callext(5M) | 181.60 | 27.94 | 6.50x |
| callext_bif(5M) | 139.65 | 32.23 | 4.33x |

The correctness guard passed for every throughput row.

## Residual Profile

Fresh `perf record` samples show the old reconstruction path is out of the hot
set. The visible seam is now the direct native resume hook:

| workload | generated body | resume_native_recursion | execute_jit | run_slot | scheduler |
|---|---:|---:|---:|---:|---:|
| fib:fib/1 37 | 45.49% | 1.26% | 1.88% | 1.84% | 18.50% |
| rec_mutual:mf/1 36 | 49.73% | 3.11% | 1.61% | 1.37% | 11.92% |

`fib` was recorded with:

```bash
perf record -o /tmp/dreamvm-fib-native-yield.data -F 999 -g -- \
  target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37
```

`rec_mutual` needed a smaller perf mmap buffer on this box:

```bash
perf record -m 64 -o /tmp/dreamvm-mutual-native-yield.data -F 999 -g -- \
  target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam 'rec_mutual:mf/1' 36
```

## Interpretation

This is the largest fused-recursion movement since typed hot-frame SSA. It also
validates the earlier support work: carrying typed hot state and raw continuation
length made it possible to suspend without boxing, and the shared cold unwind
block remains the fallback for visibility and code-reload cases.

The next recursion target should come from the new profile, not from the old
reconstruction row. Generated bodies are now near half of samples. The remaining
high-impact choices are inside generated control flow and the scheduler slot
boundary, with `rec_mutual` showing a larger direct resume seam than `fib`.
