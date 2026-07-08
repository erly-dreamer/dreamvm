# JIT fused cold-exit outliner, 2026-07-08

## Question

After native recursion seam state sharing, the hot rows were still dominated
by generated fused bodies with scheduler `run_one` as the shared second row.
The generated bodies still carried a lot of duplicated cold-exit work:
materializing typed X/Y state, spilling the current activation, and returning
from arity-1 and arity-2 raw tail-cycle budget exits.

Can the fused-recursion cold exits move that reboxing work into cold shims
without disturbing the hot typed state path?

## Change

- Add `shim_typed_current_spill` for typed fused non-tail recursion exits.
  Generated code stores the live `fcalls` and continuation length, then the
  shim materializes raw X0/Y0 and spills the current frame.
- Add `shim_raw_tail_unwind` for arity-1 and arity-2 raw tail-cycle budget
  exits. It materializes raw X args, spills the empty-Y tail frame, and returns
  `JITFRAME_UNWIND`.
- Split the fused non-tail shared unwind block into a current-frame spill block
  and a continuation-drain block, so typed-current exits can jump straight to
  the shared drain after the cold shim.
- Keep the existing generated fallback for other raw-tail arities and ordinary
  boxed unwind shapes.

## Commands

Release build and dumps:

```bash
cargo build --release -p dreamvm-cli --features unsafe-jit

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-cold-outline-fib-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-cold-outline-mutual-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-cold-outline-tail-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 1000000
```

Hardware counters:

```bash
perf stat -r 3 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

perf stat -r 3 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36

perf stat -r 3 -e cycles,instructions,branches,branch-misses,task-clock \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 100000000
```

Integrated status check:

```bash
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 \
  scripts/perf-throughput.sh
```

Profiles:

```bash
perf record -m 8 -F 999 -g \
  -o /tmp/dreamvm-cold-outline-fib.data \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam \
  'fib:fib/1' 37

perf record -m 8 -F 999 -g \
  -o /tmp/dreamvm-cold-outline-mutual.data \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam \
  'rec_mutual:mf/1' 36

perf record -m 8 -F 999 -g \
  -o /tmp/dreamvm-cold-outline-tail.data \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 300000000
```

## Dump Shape

Compared against the native recursion seam state sharing baseline:

| Dump | Baseline | Current |
| --- | ---: | ---: |
| `fib` CLIF bytes | 16377 | 11750 |
| `fib` mapped bytes | 4096 | 4096 |
| `rec_mutual` shared-body CLIF bytes | 31237 | 21782 |
| `rec_mutual` shared-body mapped bytes | 8192 | 4096 |
| `jit_tailchain` ping CLIF bytes | 17122 | 14276 |
| `jit_tailchain` pong CLIF bytes | 17549 | 14703 |
| `jit_tailchain` ping mapped bytes | 4096 | 4096 |
| `jit_tailchain` pong mapped bytes | 2176 | 2656 |

The outliner substantially shrinks the generated IR. Mutual also drops a native
mapping page for the shared fused body. Tail pong grows in native bytes despite
smaller CLIF, so tailchain needs the counter check rather than a code-size-only
verdict.

## CLIF Operation Counts

Compared against the same baseline:

| Row | Operation | Baseline | Current |
| --- | --- | ---: | ---: |
| `fib` | call refs | 18 | 12 |
| `fib` | `load.i64` | 36 | 24 |
| `fib` | stores | 42 | 34 |
| `fib` | `brif` | 52 | 34 |
| `fib` | jumps | 33 | 22 |
| `rec_mutual` | call refs | 34 | 22 |
| `rec_mutual` | `load.i64` | 63 | 39 |
| `rec_mutual` | stores | 80 | 64 |
| `rec_mutual` | `brif` | 101 | 65 |
| `rec_mutual` | jumps | 62 | 39 |
| `tailchain` ping | call refs | 34 | 30 |
| `tailchain` ping | `load.i64` | 20 | 12 |
| `tailchain` ping | stores | 28 | 24 |
| `tailchain` ping | `brif` | 36 | 24 |
| `tailchain` ping | jumps | 20 | 12 |
| `tailchain` pong | call refs | 34 | 30 |
| `tailchain` pong | `load.i64` | 24 | 16 |
| `tailchain` pong | stores | 28 | 24 |
| `tailchain` pong | `brif` | 38 | 26 |
| `tailchain` pong | jumps | 20 | 12 |

## Hardware Counters

Baseline is the native recursion seam state sharing run. Current is
`perf stat -r 3` after the outliner.

| workload | build | cycles | instructions | branches | branch misses |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.8521B | 6.5436B | 1.1365B | 3.342M |
| `fib:fib/1 37` | current | 1.8022B | 6.4620B | 1.0965B | 3.237M |
| `rec_mutual:mf/1 36` | baseline | 1.1089B | 4.3020B | 0.7361B | 1.840M |
| `rec_mutual:mf/1 36` | current | 1.1067B | 4.2214B | 0.7412B | 1.847M |
| `jit_tailchain:run/1 100000000` | baseline | 1.3551B | 5.3537B | 0.8384B | 0.961M |
| `jit_tailchain:run/1 100000000` | current | 1.3565B | 5.2008B | 0.8373B | 0.923M |

`fib` is clearly positive. `rec_mutual` is instruction-positive and
cycle-neutral. `tailchain` is instruction-positive and cycle-neutral, which is
acceptable because this pass is mostly removing cold generated structure rather
than changing the steady-state fused member loop.

## Status Run

The integrated status harness stayed correctness-clean:

| workload | D-cmp ms | C-cmp ms | ratio |
| --- | ---: | ---: | ---: |
| `ring` | 18.53 | 1.91 | 9.70x |
| `sieve` | 4.11 | 0.50 | 8.16x |
| `factorial` | 227.05 | 537.90 | 0.42x |
| `fib` | 135.02 | 49.78 | 2.71x |
| `gen_server` | 8.77 | 1.70 | 5.17x |
| `mutual` | 28.54 | 11.61 | 2.46x |
| `tailchain` | 11.51 | 5.37 | 2.15x |
| `callext` | 39.21 | 29.03 | 1.35x |
| `callext_bif` | 39.75 | 33.43 | 1.19x |

On this busy host, the direct hardware counters remain the better A/B signal.
The status table is still useful as a correctness and whole-suite trend check.

## Profile Check

Current `fib:fib/1 37` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_fib_1_fusedcall_0` | 47.16% |
| scheduler `run_one` | 16.28% |
| `__vdso_clock_gettime` | 3.15% |
| `execute_jit` | 2.71% |
| `ProcessTable::get` | 2.09% |
| `resume_native_recursion` | 1.91% |

Current `rec_mutual:mf/1 36` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_mf_1_fusedbody_0` | 43.21% |
| scheduler `run_one` | 15.43% |
| `resume_native_recursion` | 7.13% |
| `drop_in_place<NativeRecursionYieldState>` | 3.98% |
| `execute_jit` | 3.75% |

Current `jit_tailchain:run/1 300000000` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_pong_2_fused_1` | 24.49% |
| `jit_ping_2_fused_0` | 21.30% |
| scheduler `run_one` | 18.80% |
| `CraneliftLeafJit::try_call` | 3.66% |
| `Dispatcher::run_slot` | 2.47% |
| `execute_jit` | 1.82% |

The new cold shims do not appear in the hot rows.

## Decision

Keep.

The change removes duplicated cold generated code and gives a modest but real
counter win where the non-tail recursion bodies were bloated by cold unwind
materialization. It also creates a cleaner single cold reboxing point for later
typed-continuation payload work.

This does not replace the next high-impact target. After this pass, profiles
still rank generated fused bodies first and scheduler `run_one` second. The
next work should either reduce the remaining generated-body control-flow cost
inside fused recursion, or attack the remaining scheduler handoff if fresh
profiles keep `run_one` above roughly 15%.

## Validation

- `cargo fmt --all`
- `cargo check -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`
