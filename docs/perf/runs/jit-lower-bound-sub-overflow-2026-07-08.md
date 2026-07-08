# JIT Lower-Bound Sub Overflow Cleanup, 2026-07-08

## Question

After the running-slot scheduler pass, the generated bodies were still the top
rows on the compute-recursion workloads. A fresh fib CLIF dump showed a direct
codegen proof:

- the generated body guarded `n >= 2`,
- then it still emitted a full signed-overflow deopt branch for `n - 1`,
- the continuation payload saved the same guarded `n`, and the second recursive
  call still emitted the same overflow branch for `n - 2`.

Those subtracts cannot underflow signed i64 after the `n >= 2` success edge.
The question was whether carrying that proof through the unboxed lattice would
move runtime and counters.

## Change

The unboxed lattice now carries lower-bound facts alongside raw `X` and `Y`
SSA values:

- successful generated fixnum comparisons record lower bounds on the success
  edge,
- raw `X` and `Y` moves propagate the facts with the raw values,
- typed fused-recursion continuation sites preserve the lower bound for the
  saved payload,
- every flush, label transition, unknown write, or boolean compare write clears
  the fact with the raw value,
- `Sub` omits the signed-overflow deopt branch only for `raw - literal` when a
  live lower-bound fact proves the raw value is at least the nonnegative literal.

This keeps bignum fallback intact for addition and for subtracts without a
control-flow proof.

## Commands

Baseline binary:

```bash
CARGO_TARGET_DIR=/home/devuser/dreamvm-native-resume-base-disk \
  cargo build --release -p dreamvm-cli
```

Current binary:

```bash
CARGO_TARGET_DIR=/home/devuser/dreamvm-range-sub-disk \
  cargo build --release -p dreamvm-cli
```

Focused A/B:

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base-fib=/home/devuser/dreamvm-native-resume-base-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37' \
  'range-fib=/home/devuser/dreamvm-range-sub-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37' \
  'base-mutual=/home/devuser/dreamvm-native-resume-base-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam rec_mutual:mf/1 36' \
  'range-mutual=/home/devuser/dreamvm-range-sub-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam rec_mutual:mf/1 36' \
  'base-tail=/home/devuser/dreamvm-native-resume-base-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam jit_tailchain:run/1 100000000' \
  'range-tail=/home/devuser/dreamvm-range-sub-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam jit_tailchain:run/1 100000000'
```

Hardware counters:

```bash
perf stat -r 5 -e cycles,instructions,branches,branch-misses -- \
  /home/devuser/dreamvm-range-sub-disk/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37
```

The same command shape was used for baseline and current across `fib`,
`rec_mutual`, and `jit_tailchain`.

Integrated status run:

```bash
DREAM_BIN=/home/devuser/dreamvm-range-sub-disk/release/dreamvm \
  REPS=11 WARMUP=1 scripts/perf-throughput.sh
```

## Focused A/B

All first-round outputs matched between baseline and current.

| workload | baseline min | baseline median | current min | current median |
| --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | 228 ms | 232 ms | 212 ms | 217 ms |
| `rec_mutual:mf/1 36` | 156 ms | 159 ms | 150 ms | 155 ms |
| `jit_tailchain:run/1 100000000` | 149 ms | 152 ms | 129 ms | 132 ms |

## Hardware Counters

| workload | build | cycles | instructions | branches | branch misses | elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.1203B | 5.1796B | 1.0046B | 2.494M | 235.97 ms |
| `fib:fib/1 37` | current | 1.0371B | 4.8286B | 0.9659B | 2.648M | 222.16 ms |
| `rec_mutual:mf/1 36` | baseline | 0.7562B | 3.5038B | 0.6846B | 1.876M | 163.44 ms |
| `rec_mutual:mf/1 36` | current | 0.7132B | 3.2987B | 0.6213B | 1.849M | 164.54 ms |
| `jit_tailchain:run/1 100000000` | baseline | 0.7167B | 3.6341B | 0.7007B | 0.781M | 155.97 ms |
| `jit_tailchain:run/1 100000000` | current | 0.6178B | 2.6830B | 0.5506B | 0.765M | 140.66 ms |

The elapsed column is noisier than counters on this host, especially for mutual,
but the retired-work signal is strong on all three rows.

## Generated Shape

The fib CLIF body no longer contains the overflow branches for the two proved
subtracts:

| body | baseline CLIF bytes | current CLIF bytes | selected hot operations |
| --- | ---: | ---: | ---: |
| `jit_fib_fib_1_f0` | 11337 | 11002 | 121 -> 111 |

The selected operation count covers `bxor`, `band`, `icmp_imm slt`, `brif`,
`isub`, `call`, `store`, and `load`. The remaining addition overflow guard is
intentional because fib results can grow beyond fixnum range.

## Status Run

The integrated status run was correctness-clean on every covered workload.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 24.29 | 122.67 | 5.73 | 1.50 | 3.83x | FAIL |
| sieve | 25.93 | 126.32 | 7.36 | 0.54 | 13.66x | FAIL |
| factorial | 247.91 | 768.33 | 229.35 | 635.33 | 0.36x | PASS |
| fib | 95.74 | 174.65 | 77.18 | 49.73 | 1.55x | FAIL |
| gen_server | 28.94 | 127.73 | 10.37 | 1.86 | 5.57x | FAIL |
| mutual | 37.90 | 124.88 | 19.33 | 11.23 | 1.72x | FAIL |
| tailchain | 22.95 | 118.63 | 4.38 | 5.37 | 0.82x | PASS |
| callext | 52.22 | 144.01 | 33.65 | 28.24 | 1.19x | PASS |
| callext_bif | 52.60 | 155.62 | 34.04 | 32.57 | 1.05x | PASS |

Against the previous status snapshot, fib moved 2.04x -> 1.55x, mutual moved
2.23x -> 1.72x, and tailchain moved 1.64x -> 0.82x.

## Fresh Profiles

The fresh profiles are short, so treat percentages as directional:

| workload | first row | scheduler helper | other visible rows |
| --- | ---: | ---: | --- |
| `fib:fib/1 37` | generated body 38.66% | 26.93% | `execute_jit` 7.39%, `resume_native_recursion` 4.70%, `Dispatcher::run_slot` 4.59% |
| `rec_mutual:mf/1 36` | generated body 44.07% | 30.02% | `execute_jit` 4.73%, allocation shim 3.49%, `Dispatcher::run_slot` 2.44% |
| `jit_tailchain:run/1 100000000` | generated pong 40.09% | 19.62% | `try_call` 6.81%, `try_jit_local_leaf` 5.37%, `clock_gettime` 3.03% |

Generated bodies remain first. Scheduler continuation handoff remains the shared
second row.

## Decision

Keep.

This is a direct generated-body reduction with matching wall-time, counter, and
status-table movement. The next pickup should start from fresh profiles on the
current binary. If a generated-body hot-offset proof is visible, continue there.
If not, the scheduler continuation seam is now large enough to justify the next
structural pass.

## Validation

- `cargo check -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo nextest run -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`
- `CARGO_TARGET_DIR=/home/devuser/dreamvm-range-sub-disk cargo build --release -p dreamvm-cli`
- `DREAM_BIN=/home/devuser/dreamvm-range-sub-disk/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh`
- `just gate`
