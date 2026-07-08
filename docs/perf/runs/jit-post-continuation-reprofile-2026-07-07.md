# JIT post-continuation reprofile - 2026-07-07

## Summary

After fused non-tail recursion landed, the recursive-call status check is no
longer the main issue. The fresh profiles show the next non-tail recursion cost:
the fused body still represents each suspended BEAM activation with the boxed
Y-stack. That keeps `shim_move_x_y`, `shim_deallocate`, `Term::drop`,
`Term::clone`, and `shim_is_integer` visible on `fib` and `rec_mutual`.

`tailchain` remains generated-body dominated, but it is now the smallest of the
three focused rows. The next larger lever is typed continuation payloads for
admitted non-tail recursion shapes, not another isolated shim fast path.

## Commands

```bash
cargo build --release -p dreamvm-cli --features unsafe-jit

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-current-fib-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-current-mutual-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam 'rec_mutual:mf/1' 36

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-current-tail-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 1000000

hyperfine --warmup 2 --runs 10 \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36' \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'

perf stat -x, -r 5 \
  -e task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37

perf record -F 999 -g --call-graph fp \
  -o /tmp/dreamvm-current-fib.perf.data -- \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37
```

The same `perf stat` and `perf record` shape was used for `rec_mutual` and
`jit_tailchain`.

## Current timings

```text
fib:fib/1 37                  972.8 ms +/- 7.0 ms
rec_mutual:mf/1 36            620.1 ms +/- 13.8 ms
jit_tailchain:run/1 100000000 392.9 ms +/- 10.4 ms
```

Hardware counters:

```text
fib task-clock       990.83 ms
fib cycles           4.9115B
fib instructions    22.2000B
fib branches         4.1423B
fib branch-misses   10.3537M

mutual task-clock    617.89 ms
mutual cycles        3.1051B
mutual instructions 13.4271B
mutual branches      2.4845B
mutual branch-misses 6.8204M

tail task-clock      392.51 ms
tail cycles          1.9432B
tail instructions   10.1280B
tail branches        1.6987B
tail branch-misses   1.0609M
```

## Dump shape

```text
fib:fib/1
  jit_fib_fib_1_f0.bin             4096
  jit_fib_fib_1_f0.clif           42771

rec_mutual:mf/1
  jit_rec_mutual_mf_1_f0.bin      12288
  jit_rec_mutual_mf_1_f0.clif    118792
  jit_rec_mutual_mf_1_f1.bin       3936
  jit_rec_mutual_mg_1_f2.bin       3914

jit_tailchain:{ping,pong}/2
  jit_jit_tailchain_ping_2_f0.bin  4096
  jit_jit_tailchain_pong_2_f1.bin  4096
```

## Fresh flat profiles

`fib:fib/1 37`:

```text
28.57% jit_fib_1_fusedcall_0
 7.07% shim_move_x_y
 6.81% Scheduler::run_one
 4.97% Dispatcher::run_slot
 4.42% JitCache::is_interpreter_only
 4.25% Dispatcher::try_jit_local_leaf
 4.08% Term::drop
 3.45% shim_deallocate
 3.06% execute_jit
 3.05% CraneliftLeafJit::try_call
 2.57% JitCache::get_compiled
 2.40% Term::clone
 2.40% shim_is_integer
 2.07% JitCache::is_known
```

`rec_mutual:mf/1 36`:

```text
36.86% jit_mf_1_fusedbody_0
 6.96% shim_move_x_y
 5.37% Scheduler::run_one
 4.49% shim_deallocate
 3.68% Term::drop
 2.77% Dispatcher::try_jit_local_leaf
 2.77% CraneliftLeafJit::try_call
 2.74% Term::clone
 2.47% Dispatcher::run_slot
 2.26% shim_is_integer
 2.24% JitCache::get_compiled
 2.10% JitCache::is_interpreter_only
```

`jit_tailchain:run/1 100000000`:

```text
27.30% jit_pong_2_fused_1
25.31% jit_ping_2_fused_0
15.76% Scheduler::run_one
 2.63% JitCache::get_compiled
 1.51% drain_table_signal_wakeups
```

## Interpretation

The explicit-continuation SCC change removed the recursive native call edge,
but not the boxed activation representation. On non-tail recursion, the fused
body still uses ordinary BEAM Y slots for saved intermediates. On the hot
fixnum recursion rows, those Y values are immediate, but they still cross Rust
shim boundaries and retain normal `Term` ownership semantics.

The next implementation should model a typed continuation payload for the
admitted immediate/fixnum fused-recursion shape:

- push continuation ID plus saved immediate Y values into a compact native
  continuation payload stack;
- load payload values directly on return-continuation blocks;
- bypass `Allocate`, `Move X -> Y`, `Deallocate`, and most `Term` clone/drop on
  the hot path;
- on cold unwind, re-box payloads into `UnwoundFrame`s so interpreter resume
  remains identical.

This must be an admitted-shape optimization. If a member can put a heap term,
bignum, or unknown value into a live Y slot, keep the current boxed path. The
existing heap-in-Y recursion tests should stay on the boxed path and continue to
pass.

Tailchain still has a real generated-body problem, but previous raw-accumulator
attempts were pathological. The current data says to attack non-tail recursion's
boxed activation payload first, then return to broader tail-cycle raw
accumulators with fresh generated-code inspection.
