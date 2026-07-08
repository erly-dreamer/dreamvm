# JIT Native Recursion Seam State, 2026-07-08

## Question

After fused tail-cycle cold reboxing, the three hot JIT rows were bunched:
`fib`, `mutual`, and `tailchain` all sat around the 2.5x class in the fresh
status run. Flat profiles still showed generated JIT bodies first, but the
entry and resume seam remained visible:

- `fib`: generated body 52.22%, scheduler `run_one` 14.40%,
  `resume_native_recursion` 2.85%, `execute_jit` 2.55%.
- `rec_mutual`: generated body 46.45%, scheduler `run_one` 16.27%,
  `execute_jit` 4.57%, `resume_native_recursion` 1.70%.
- `tailchain`: generated bodies 44.42%, scheduler `run_one` 19.06%,
  `try_call` 3.60%, `execute_jit` 2.51%.

The question was whether the native-entry seam still had easy retired work:
cloning continuation-site metadata on every typed recursion yield and resume,
and heap-allocating saved argument vectors for arity-1 and arity-2 JIT entries.

## Change

- Store typed native-recursion continuation metadata as
  `Arc<[NativeRecursionSite]>` in `NativeRecursionYieldState`.
- Store the same metadata as shared immutable data in compiled functions.
- On resume, use the parked state's shared metadata instead of cloning the
  compiled function's metadata table again.
- Pass continuation metadata to `execute_jit` only when native yield can happen.
- Save JIT entry arguments in `SmallVec<[Term; 4]>`, which keeps the hot
  arity-1 and arity-2 rows off the heap while preserving the defensive deopt
  rerun path.

## Commands

Release build:

```bash
cargo build --release -p dreamvm-cli --features unsafe-jit
```

Status harness:

```bash
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 \
  scripts/perf-throughput.sh
```

Hardware counters:

```bash
perf stat -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

perf stat -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36

perf stat -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 100000000
```

Profiles:

```bash
perf record -m 8 -F 999 -g \
  -o /tmp/dreamvm-post-seam-fib.data \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

perf record -m 8 -F 999 -g \
  -o /tmp/dreamvm-post-seam-mutual.data \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36

perf record -m 8 -F 999 -g \
  -o /tmp/dreamvm-post-seam-tail.data \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 300000000
```

## Status Run

The integrated status harness remained correctness-clean, but wall-clock rows
were noisy on the busy dev box:

| workload | D-cmp ms | C-cmp ms | ratio |
| --- | ---: | ---: | ---: |
| `fib` | 143.82 | 50.48 | 2.85x |
| `mutual` | 32.90 | 11.07 | 2.97x |
| `tailchain` | 17.80 | 5.51 | 3.23x |
| `callext` | 39.87 | 28.55 | 1.40x |
| `callext_bif` | 40.63 | 32.45 | 1.25x |

Treat the hardware counters below as the A/B signal for this change.

## Hardware Counters

Baseline is the post-cold-rebox binary immediately before this change.

| workload | build | task-clock | cycles | instructions | branches | branch misses |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 395.44 ms | 1.8716B | 6.6051B | 1.1531B | 3.726M |
| `fib:fib/1 37` | current | 373.49 ms | 1.8521B | 6.5436B | 1.1365B | 3.342M |
| `rec_mutual:mf/1 36` | baseline | 248.63 ms | 1.1205B | 4.3453B | 0.7474B | 1.892M |
| `rec_mutual:mf/1 36` | current | 240.48 ms | 1.1089B | 4.3020B | 0.7361B | 1.840M |
| `jit_tailchain:run/1 100000000` | baseline | 292.51 ms | 1.3727B | 5.3745B | 0.8443B | 1.094M |
| `jit_tailchain:run/1 100000000` | current | 293.97 ms | 1.3551B | 5.3537B | 0.8384B | 0.961M |

The counter movement is positive but small: roughly 1% cycles on all three rows,
with a clearer branch-miss reduction on `fib` and `tailchain`. This is a seam
cleanup, not a new dominant lever.

## Profile Check

Current `fib:fib/1 37` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_fib_1_fusedcall_0` | 51.88% |
| scheduler `run_one` | 16.87% |
| `execute_jit` | 2.82% |
| `__vdso_clock_gettime` | 2.20% |
| `serve_pending_introspect` | 2.07% |
| `resume_native_recursion` | 1.65% |

Current `rec_mutual:mf/1 36` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_mf_1_fusedbody_0` | 40.94% |
| scheduler `run_one` | 20.55% |
| `resume_native_recursion` | 4.04% |
| `serve_pending_introspect` | 2.33% |
| `execute_jit` | 2.32% |

Current `jit_tailchain:run/1 300000000` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_pong_2_fused_1` | 25.66% |
| `jit_ping_2_fused_0` | 23.69% |
| scheduler `run_one` | 18.41% |
| `CraneliftLeafJit::try_call` | 3.92% |
| `execute_jit` | 3.42% |
| `__vdso_clock_gettime` | 1.94% |

`Vec::from_iter` disappeared from the visible `fib` profile. The remaining
state-drop and drain rows are below the generated-body and scheduler seam.

## Decision

Keep.

The patch removes real retired work and simplifies the typed native-recursion
state ownership model. It does not change the next major target. Generated JIT
bodies remain the first row, and scheduler `run_one` remains the shared second
row. The next high-impact work should be either generated-body control-flow
layout for fused recursion or another scheduler slot-boundary collapse if
fresh profiles keep `run_one` above roughly 15%.

## Validation

- `cargo check -p dreamvm-interp -p dreamvm-jit-cranelift --features dreamvm-jit-cranelift/unsafe-jit`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test callext_epoch_guard`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`
- `just gate`
