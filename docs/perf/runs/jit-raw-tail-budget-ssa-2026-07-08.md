# JIT Raw Tail Budget SSA, 2026-07-08

## Question

After typed fused recursion budget aggregation, `tailchain` was the remaining
generated-body row where hot reduction accounting still touched
`frame.fcalls` on every charged instruction. The post-budget CLIF showed the
problem directly:

- `jit_tailchain` ping: 22 `frame.fcalls` loads, 20 stores, 20 `iadd_imm`.
- `jit_tailchain` pong: 22 `frame.fcalls` loads, 20 stores, 20 `iadd_imm`.

The question was whether the same budget-SSA shape that helped typed fused
recursion would move the fused raw tail-cycle path.

## Change

Fused raw tail-cycle bodies now carry the hot reduction budget as SSA state
alongside raw tail arguments:

- entry dispatch loads `frame.fcalls` once and passes it into the selected
  fused member label,
- fused member labels and raw branch labels receive an extra `i32` budget
  block parameter,
- per-instruction charges accumulate during codegen and flush only when a
  control-flow edge observes the budget,
- fused `call_only` member jumps pass the budget with raw arguments,
- final return and budget-spent unwind materialize the budget back into
  `frame.fcalls`.

This is the raw tail-cycle version of the typed fused budget accumulator, not a
new calling convention. Boxed state is still materialized at the visible
boundaries.

## Commands

Baseline binary:

```bash
cp target/release/dreamvm /tmp/dreamvm-raw-tail-budget-base
```

Release build:

```bash
cargo build --release -p dreamvm-cli --features unsafe-jit
```

Focused hardware counters:

```bash
perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  /tmp/dreamvm-raw-tail-budget-base run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 100000000

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 100000000
```

Guardrail rows:

```bash
perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  /tmp/dreamvm-raw-tail-budget-base run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  /tmp/dreamvm-raw-tail-budget-base run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36
```

Dump check:

```bash
DREAM_JIT_DUMP_DIR=/tmp/dreamvm-raw-tail-budget-current-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 1000
```

Integrated status run:

```bash
DREAM_BIN=target/release/dreamvm REPS=11 WARMUP=1 \
  scripts/perf-throughput.sh
```

## Focused Hardware Counters

Baseline is the release binary immediately before this change.

| workload | build | elapsed | task-clock | cycles | instructions | branches | branch misses |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `jit_tailchain:run/1 100000000` | baseline | 271.66 ms | 269.57 ms | 1.2831B | 5.0742B | 0.8183B | 0.925M |
| `jit_tailchain:run/1 100000000` | current | 176.45 ms | 174.49 ms | 0.8336B | 3.8560B | 0.7363B | 0.743M |
| `fib:fib/1 37` | baseline | 277.35 ms | 275.29 ms | 1.3443B | 5.6013B | 1.0720B | 2.429M |
| `fib:fib/1 37` | current | 276.92 ms | 274.79 ms | 1.3434B | 5.6013B | 1.0720B | 2.448M |
| `rec_mutual:mf/1 36` | baseline | 196.55 ms | 194.56 ms | 0.8963B | 3.7704B | 0.7273B | 1.895M |
| `rec_mutual:mf/1 36` | current | 201.96 ms | 199.74 ms | 0.8915B | 3.7723B | 0.7280B | 1.877M |

The focused target row moved materially:

- `tailchain`: 1.54x faster elapsed, cycles down 35.0%, instructions down
  24.0%, branches down 10.0%.
- `fib`: neutral, as expected because typed fused budget aggregation already
  handled this path.
- `rec_mutual`: cycles neutral to slightly lower; elapsed is noisy on this busy
  host.

## Generated Shape

CLIF dumps confirm the intended mechanism:

| body | baseline CLIF bytes | current CLIF bytes | baseline `fcalls` loads | current `fcalls` loads | baseline `fcalls` stores | current `fcalls` stores | baseline `iadd_imm` | current `iadd_imm` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `jit_tailchain` ping | 14276 | 12487 | 22 | 1 | 20 | 4 | 20 | 5 |
| `jit_tailchain` pong | 14703 | 12927 | 22 | 1 | 20 | 4 | 20 | 5 |

The remaining `fcalls` stores are boundary stores, not per-instruction hot
frame traffic.

## Status Run

The integrated status run was correctness-clean on every covered workload.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 26.74 | 119.62 | 8.37 | 1.67 | 5.03x | FAIL |
| sieve | 22.81 | 119.39 | 4.44 | 0.53 | 8.43x | FAIL |
| factorial | 247.41 | 653.05 | 229.04 | 532.97 | 0.43x | PASS |
| fib | 119.24 | 167.30 | 100.87 | 49.45 | 2.04x | FAIL |
| gen_server | 36.97 | 118.69 | 18.60 | 1.92 | 9.70x | FAIL |
| mutual | 43.21 | 124.73 | 24.84 | 11.12 | 2.23x | FAIL |
| tailchain | 27.13 | 122.58 | 8.76 | 5.34 | 1.64x | FAIL |
| callext | 56.46 | 140.18 | 38.09 | 28.48 | 1.34x | PASS |
| callext_bif | 57.48 | 154.43 | 39.11 | 32.56 | 1.20x | PASS |

Against the previous 11-rep status run after typed fused budget aggregation,
`tailchain` moved 2.35x to 1.64x and is now just outside the 1.5x bar.
`mutual` moved 2.35x to 2.23x. `fib` stayed flat at 2.04x. The process-heavy
rows are noisy on this loaded host and should not be interpreted as regressions
from this JIT-local change.

## Decision

Keep.

This is a direct generated-body win on the raw tail-cycle path and it carries
into the integrated status run. The next work should reprofile the current
binary. If `tailchain` still shows generated ping/pong bodies first, the next
tailchain-specific move is likely raw comparison/control-flow cleanup. If
`run_one` is back near the top, switch to the scheduler seam.

## Validation

- `cargo check -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo nextest run -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `cargo nextest run -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo build --release -p dreamvm-cli --features unsafe-jit`
- `DREAM_BIN=target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh`
