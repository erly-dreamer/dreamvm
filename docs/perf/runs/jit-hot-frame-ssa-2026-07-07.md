# JIT typed hot-frame SSA, 2026-07-07

## Summary

Typed fused non-tail recursion now carries the hot frame bookkeeping as raw SSA
state. The typed labels, continuation blocks, return block, and budget-unwind
blocks carry:

- raw `X0`
- raw `Y0` when the label has a live one-slot Y frame
- raw `fcalls`
- raw continuation-stack length

The frame fields are written back only at final return and budget unwind. This
keeps exact reduction accounting and live-hook reconstruction behavior while
removing hot `JitFrame` load/store traffic from the generated recursion body.

## Correctness

Focused validation:

```bash
cargo check -p dreamvm-jit-cranelift --features unsafe-jit
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test recursion_live
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence
```

All passed. `reduction_accounting` is the key guard for raw `fcalls`;
`recursion_live` is the key guard for raw continuation length because unwind
must store the exact length before the cold drain loop rebuilds frames.

## Focused Timing

Command:

```bash
scripts/perf-ab-interleaved.sh 7 \
  'fib37=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  'mf36=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36'
```

| workload | min ms | median ms |
|---|---:|---:|
| fib:fib/1 37 | 656 | 673 |
| rec_mutual:mf/1 36 | 392 | 404 |

Compared with the typed-hot-state run:

| workload | typed hot state | hot-frame SSA |
|---|---:|---:|
| fib:fib/1 37 | 783 ms | 673 ms |
| rec_mutual:mf/1 36 | 615 ms | 404 ms |

## Hardware Counters

Commands used `perf stat -r 5 -x , -e
cycles,instructions,branches,branch-misses,L1-dcache-loads,L1-dcache-load-misses,cache-references,cache-misses`.

| workload | cycles | instructions | branches | branch misses |
|---|---:|---:|---:|---:|
| fib:fib/1 37 | 3.2804B | 11.2296B | 1.9637B | 5.4874M |
| rec_mutual:mf/1 36 | 1.9317B | 6.8462B | 1.2027B | 3.5628M |

Compared with typed hot state, `fib(37)` cycles moved 3.9193B to 3.2804B.
`rec_mutual:mf(36)` cycles moved 3.0931B to 1.9317B.

## Throughput Rows

Command:

```bash
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

Fresh rows:

| workload | D-cmp ms | C-cmp ms | ratio |
|---|---:|---:|---:|
| fib(35) | 244.63 | 49.09 | 4.98x |
| rec_mutual:mf(32) | 60.32 | 11.16 | 5.41x |
| tailchain(5M) | 21.94 | 5.39 | 4.07x |

The correctness guard passed for every throughput row.

## Generated Code Shape

CLIF token counts after this change:

```text
fib fused body:
  fcalls refs           4
  continuation refs    11
  branches             50
  shim calls           18

rec_mutual shared body:
  fcalls refs           6
  continuation refs    17
  branches             97
  shim calls           34
```

Before hot-frame SSA, typed hot state still had 40 `fcalls` references in the
`fib` body and 82 in the mutual shared body. This change removes the hot
frame-budget memory dependency that dominated the remaining generated-body
cost.

## Interpretation

This was the right follow-up to typed hot state. The hardware-counter signal is
large and stable, especially on `rec_mutual`, where the previous typed-state
run removed instructions but did not move cycles.

The next target is no longer frame-budget traffic. The remaining fused-body
shape is branch/control-flow heavy:

- `fib`: 50 branches, 18 shim calls, and visible seam/cache overhead.
- `rec_mutual`: 97 branches, 34 shim calls, and an 8KB shared body.

Next work should inspect branch layout and continuation dispatch shape before
returning to shim cleanup.
