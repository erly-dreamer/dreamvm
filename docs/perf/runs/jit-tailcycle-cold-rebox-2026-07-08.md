# JIT Tail-Cycle Cold Rebox, 2026-07-08

## Summary

The fused `jit_tailchain` ping/pong path was still storing raw accumulator
values back into `X[0]` and `X[1]` before every member budget check. That made
the rare budget-spent unwind edge interpreter-resumable, but it also put
reboxing work on the hot non-spent edge even though the next member label
already receives raw block parameters.

This pass moves that materialization to the cold spent-budget edge. The
non-spent member edge now jumps with raw `(N, Acc)` params only. The spent block
receives the same raw params, stores them back to `X[0..arity]`, then uses the
existing frame-less tail-call unwind path.

The first attempt exposed a hidden dependency: internal guard-fail labels inside
each fused member still reloaded the X slab. Once the hot edge stopped keeping
the slab coherent, those labels saw stale boxed values and the row became
pathological. The landed shape extends the raw label-param plumbing to those
supported internal branch labels, so both member entries and their clause guard
labels carry raw accumulator state.

## Commands

Baseline is `4104c814` built in a detached worktree:

```bash
git worktree add --detach /home/devuser/projects/dreamvm-tailcold-base 4104c814
CARGO_TARGET_DIR=/home/devuser/dream-tailcold-base-target \
  cargo build --release -p dreamvm-cli --features unsafe-jit
cp /home/devuser/dream-tailcold-base-target/release/dreamvm \
  /tmp/dreamvm-tailcold-base
```

Candidate:

```bash
cargo build --release -p dreamvm-cli --features unsafe-jit
cp target/release/dreamvm /tmp/dreamvm-tailcold-current
```

Wall-time A/B:

```bash
hyperfine --warmup 3 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-tailcold-base run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000' \
  --command-name current \
  '/tmp/dreamvm-tailcold-current run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'
```

Hardware counters:

```bash
perf stat -x, -r 5 \
  -e task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u \
  /tmp/dreamvm-tailcold-current run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 100000000
```

## Focused A/B

| workload | baseline | candidate | result |
|----------|---------:|----------:|--------|
| `jit_tailchain:run/1 100000000` | 360.6 ms +/- 5.6 ms | 275.5 ms +/- 6.3 ms | 1.31x +/- 0.04 faster |

The first broken intermediate shape returned correct answers on small smokes but
made `jit_tailchain:run/1 3000000` take 5.36 s while the baseline took 35 ms.
After raw internal branch labels were added, the same candidate completed
3000000 in 33 ms, 10000000 in 60 ms, and `DREAM_JIT_RECURSION_BURST=64`
1000000 in 44 ms.

## Hardware Counters

| workload | binary | task-clock | cycles | instructions | branches | branch misses |
|----------|--------|-----------:|-------:|-------------:|---------:|--------------:|
| `tailchain 100M` | baseline | 381.99 ms | 1.8191B | 9.8484B | 1.6441B | 0.998M |
| `tailchain 100M` | candidate | 298.81 ms | 1.3726B | 5.3748B | 0.8444B | 0.999M |
| `fib:fib/1 37` | baseline | 401.95 ms | 1.8836B | 6.6052B | 1.1531B | 4.273M |
| `fib:fib/1 37` | candidate | 405.66 ms | 1.8820B | 6.6054B | 1.1532B | 4.119M |
| `rec_mutual:mf/1 36` | baseline | 254.86 ms | 1.1243B | 4.3515B | 0.7493B | 1.892M |
| `rec_mutual:mf/1 36` | candidate | 249.48 ms | 1.1204B | 4.3453B | 0.7474B | 1.861M |

Tailchain retired instructions fell by about 45%, branches by about 49%, and
cycles by about 25%. Fib is counter-neutral. `rec_mutual` is slightly positive,
which matches the expectation that this pass is tail-cycle specific.

## Dump Shape

Current dump:

```text
jit_tailchain:{ping,pong}/2
  jit_jit_tailchain_ping_2_f0.bin 4096
  jit_jit_tailchain_ping_2_f0.clif 17122
  jit_jit_tailchain_pong_2_f1.bin 2176
  jit_jit_tailchain_pong_2_f1.clif 17549
```

The hot member edge now looks like `brif spent, cold(raw_n, raw_acc), hot`
followed by `jump target(raw_n, raw_acc)` on the non-spent path. The old
unconditional `store_int(X0)` / `store_int(X1)` sequence is only in the cold
spent block.

## Profile

Command:

```bash
perf record -F 999 -g --call-graph fp \
  -o /tmp/dreamvm-tailcold-current.data -- \
  /tmp/dreamvm-tailcold-current run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 300000000
```

Top self rows:

| self | symbol |
|-----:|--------|
| 23.30% | `jit_pong_2_fused_1` |
| 22.78% | `jit_ping_2_fused_0` |
| 20.74% | `dreamvm_sched::run_loop::<impl dreamvm_sched::Scheduler>::run_one` |
| 4.46% | `CraneliftLeafJit::try_call` |
| 2.25% | `Dispatcher::run_slot` |
| 2.16% | `execute_jit` |
| 1.76% | `__vdso_clock_gettime` |

## Validation

- `cargo check -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`
