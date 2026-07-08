# JIT Typed Fused Budget Aggregation, 2026-07-08

## Question

After the fused cold-exit outliner, fresh profiles still put generated fused
recursion bodies first:

- `fib:fib/1 37`: `jit_fib_1_fusedcall_0` 55.55%, scheduler `run_one`
  20.23%.
- `rec_mutual:mf/1 36`: `jit_mf_1_fusedbody_0` 46.51%, scheduler `run_one`
  22.09%.

The generated CLIF showed that hot typed state was already raw, but reduction
budget accounting still emitted a chain of `iadd_imm` operations inside hot
blocks. The question was whether batching those charges until a control-flow
edge needs the budget would move the generated-body row.

## Change

Typed fused recursion now carries a `TypedHotBudget` accumulator while emitting
straight-line Cranelift blocks. Instruction costs are accumulated in Rust during
codegen and flushed into one `fcalls` decrement only when an edge observes the
budget:

- branch arguments for typed hot labels,
- fused call budget checks,
- spent-budget native-yield and unwind edges,
- fused return continuation dispatch,
- entry to a new typed label block.

This preserves exact interpreter-equivalent reduction accounting because each
executed path still carries the same charged budget at the same visible
boundary. It removes repeated generated arithmetic from the interior of hot
typed blocks.

## Commands

Baseline binary:

```bash
cp target/release/dreamvm /tmp/dreamvm-typed-budget-base
```

Release build:

```bash
cargo build --release -p dreamvm-cli --features unsafe-jit
```

Focused hardware counters:

```bash
perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  /tmp/dreamvm-typed-budget-base run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  /tmp/dreamvm-typed-budget-base run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  /tmp/dreamvm-typed-budget-base run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 100000000

perf stat -r 7 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 100000000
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
| `fib:fib/1 37` | baseline | 350.79 ms | 348.85 ms | 1.6796B | 6.3104B | 1.0739B | 2.832M |
| `fib:fib/1 37` | current | 273.85 ms | 271.55 ms | 1.3362B | 5.6013B | 1.0720B | 2.510M |
| `rec_mutual:mf/1 36` | baseline | 221.26 ms | 219.39 ms | 1.0341B | 4.1250B | 0.7268B | 1.876M |
| `rec_mutual:mf/1 36` | current | 190.69 ms | 188.40 ms | 0.8899B | 3.7722B | 0.7280B | 1.866M |
| `jit_tailchain:run/1 100000000` | baseline | 262.29 ms | 260.52 ms | 1.2726B | 5.0729B | 0.8181B | 0.886M |
| `jit_tailchain:run/1 100000000` | current | 260.17 ms | 258.05 ms | 1.2779B | 5.0770B | 0.8187B | 0.915M |

The focused target rows moved materially:

- `fib`: 1.28x faster elapsed, cycles down 20.4%, instructions down 11.2%.
- `rec_mutual`: 1.16x faster elapsed, cycles down 13.9%, instructions down
  8.6%.
- `tailchain`: neutral, which is expected because the change targets typed
  non-tail fused recursion rather than the raw tail-cycle path.

## Generated Shape

CLIF dumps confirm the intended mechanism:

| body | baseline CLIF bytes | current CLIF bytes | baseline `iadd_imm` | current `iadd_imm` |
| --- | ---: | ---: | ---: | ---: |
| `jit_fib_fib_1_f0` | 11750 | 11337 | 27 | 13 |
| `jit_rec_mutual_mf_1_f0` | 21782 | 20985 | 51 | 24 |

The generated bodies are smaller because hot straight-line blocks no longer
carry one native `fcalls` decrement per charged BEAM instruction.

## Status Run

The integrated status run was correctness-clean on every covered workload.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 24.22 | 111.25 | 5.45 | 1.47 | 3.71x | FAIL |
| sieve | 22.55 | 112.35 | 3.78 | 0.52 | 7.35x | FAIL |
| factorial | 249.20 | 647.64 | 230.43 | 529.57 | 0.44x | PASS |
| fib | 120.87 | 162.66 | 102.10 | 50.00 | 2.04x | FAIL |
| gen_server | 30.56 | 114.48 | 11.79 | 1.70 | 6.95x | FAIL |
| mutual | 44.61 | 124.35 | 25.84 | 10.99 | 2.35x | FAIL |
| tailchain | 31.35 | 117.64 | 12.58 | 5.35 | 2.35x | FAIL |
| callext | 56.43 | 148.18 | 37.66 | 28.26 | 1.33x | PASS |
| callext_bif | 58.09 | 153.13 | 39.32 | 32.46 | 1.21x | PASS |

Against the previous 11-rep status run after scheduler pending-work indexing,
`fib` moved 2.37x to 2.04x and `mutual` moved 2.53x to 2.35x. `tailchain`
landed noisier at 2.35x, consistent with the focused neutral tailchain A/B.

## Decision

Keep.

This is the first generated-body cleanup in the current sequence with a large
focused runtime win on both fused non-tail recursion rows. The remaining
status misses are still `fib`, `mutual`, `tailchain`, `ring`, `sieve`, and
`gen_server`. For the next step, reprofile the post-change binary and choose
between another generated-body path that affects the top row, or scheduler
seam work if `run_one` remains the shared second row.

## Validation

- `cargo check -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo build --release -p dreamvm-cli --features unsafe-jit`
