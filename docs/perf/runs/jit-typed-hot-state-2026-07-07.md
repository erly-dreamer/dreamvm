# JIT typed hot state for fused recursion, 2026-07-07

## Summary

Fused non-tail recursion now has a typed hot-state mode for admitted arity-1
fixnum SCCs. The hot path carries `X0` and the single continuation payload as
raw `i64` block parameters. Recursive member calls push a continuation id plus
raw payload, then jump to the member label directly. Final return and budget
unwind are the reboxing points.

The first live-hook run exposed a correctness bug: branch labels inside the
typed body still reloaded boxed `X0` from the process register bank. That was
stale because typed mode deliberately keeps the hot state out of boxed X/Y
slots. The fix makes typed label blocks carry raw `X0` and, when the label has
a live Y frame, raw `Y0`. Small integer `select_val` and fixnum guard branches
pass those raw values into label blocks.

## Correctness

Focused validation:

```bash
cargo check -p dreamvm-jit-cranelift --features unsafe-jit
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test recursion_live
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test recursion_fairness
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting
```

All passed. `recursion_live` is the important regression guard for this change
because it drives the real live hook and `reconstruct_unwind_and_resume`.

## Throughput

Command:

```bash
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

Fresh rows:

| workload | D-cmp ms | C-cmp ms | ratio |
|---|---:|---:|---:|
| fib(35) | 289.50 | 49.27 | 5.88x |
| rec_mutual:mf(32) | 87.03 | 11.38 | 7.65x |
| tailchain(5M) | 18.50 | 5.35 | 3.46x |

Focused raw wall-time checks:

```bash
scripts/perf-ab-interleaved.sh 7 \
  'fib35=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 35' \
  'mf32=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 32' \
  'tailchain=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'
```

| workload | min ms | median ms |
|---|---:|---:|
| fib(35) | 307 | 318 |
| rec_mutual:mf(32) | 102 | 113 |
| tailchain(100M) | 391 | 397 |

Compared with the prior store-int run artifact, `fib(35)` moved from 526 ms to
318 ms and `rec_mutual:mf(32)` moved from 144 ms to 113 ms. Tailchain stayed in
the same post-continuation class, as expected.

Historical exact rows:

| workload | prior median | fresh median |
|---|---:|---:|
| fib(37) | 978 ms | 783 ms |
| rec_mutual:mf(36) | 618 ms | 615 ms |

## Hardware Counters

Commands used `perf stat -r 5 -x , -e
cycles,instructions,branches,branch-misses,L1-dcache-loads,L1-dcache-load-misses,cache-references,cache-misses`.

Fresh counters:

| workload | cycles | instructions | branches | branch misses |
|---|---:|---:|---:|---:|
| fib(35) | 1.5357B | 4.5864B | 0.7644B | 2.1086M |
| fib(37) | 3.9193B | 11.7997B | 1.9615B | 5.2471M |
| rec_mutual:mf(32) | 0.5010B | 1.1678B | 0.1935B | 0.8174M |
| rec_mutual:mf(36) | 3.0931B | 7.3351B | 1.2162B | 3.5812M |

The `fib(37)` counter row agrees with wall time: prior cycles were 4.8898B
after fused continuations and are now 3.9193B. The mutual `mf(36)` row is more
interesting: retired instructions fell from the previous 13.4276B class to
7.3351B, but cycles stayed near 3.1B. Typed hot state removed boxed work, but
the deeper mutual row is now cycle-bound somewhere else.

## Generated Code Shape

CLIF inspection after the fix:

```text
fib fused body:
  fcalls refs          40
  x_regs base loads    12
  tag masks            12
  immediate compares   17
  shim calls           18
  continuation refs    14

rec_mutual shared body:
  fcalls refs          82
  x_regs base loads    23
  tag masks            23
  immediate compares   30
  shim calls           34
  continuation refs    22
```

Before this work the hot rows still had 40 or more boxed frame references in
`fib` and over 80 in the mutual body. The remaining hot structure is now mostly
reduction accounting, continuation-stack traffic, and generated-body control
flow, not boxed X/Y recursion state.

## Interpretation

This was the right next lever. It materially moves the status-table recursion
rows and has a strong hardware-counter signal.

Next work should not return to isolated shim cleanup yet. The fresh shape says:

- For `fib`, continue inside the fused generated body: reduce reduction-counter
  memory traffic and continuation-stack traffic without changing the BEAM
  reduction contract.
- For `rec_mutual`, investigate why cycles stay flat after the instruction drop:
  branch layout, code size, and the shared-body entry/continuation dispatch are
  more likely than boxed term traffic now.
- For `tailchain`, keep it parked unless a fresh profile moves it above the
  recursive rows again.
