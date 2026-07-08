# JIT inline immediate Y frame - 2026-07-07

## Summary

Fused non-tail recursion now emits a generated immediate fast path for the hot
one-slot Y-frame shape. The generated body bumps `y_len` for `Allocate 1`, stores
immediate `X -> Y` words directly when both old and new occupants are immediate,
and clears/decrements the top Y slot directly for `Deallocate 1`. Heap or bignum
cases fall back to the existing shims, so the real Y stack remains authoritative
for unwind and interpreter resume.

This is not the full typed continuation-payload stack. It keeps the boxed Y slab
as the activation store, but removes the Rust shim calls that dominated the
post-continuation profile for immediate recursion rows.

## Commands

```bash
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run
cargo build --release -p dreamvm-cli --features unsafe-jit

hyperfine --warmup 2 --runs 10 \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36' \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'

perf stat -x, -r 5 \
  -e task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37
```

The same `perf stat` shape was used for `rec_mutual` and `jit_tailchain`.
Flat profiles used `perf record -F 999 -g --call-graph fp`.

## Timings

Compared against the post-continuation reprofile:

```text
fib:fib/1 37                  972.8 ms -> 930.3 ms
rec_mutual:mf/1 36            620.1 ms -> 546.2 ms
jit_tailchain:run/1 100000000 392.9 ms -> 397.2 ms
```

`fib` improved about 1.05x and `rec_mutual` improved about 1.14x. `tailchain`
is neutral, as expected, because it does not use non-tail Y frames.

## Hardware Counters

```text
fib task-clock       938.66 ms
fib cycles           4.6600B
fib instructions    19.3313B
fib branches         3.6430B
fib branch-misses    7.4825M

mutual task-clock    567.08 ms
mutual cycles        2.7709B
mutual instructions 11.6543B
mutual branches      2.1765B
mutual branch-misses 4.8844M

tail task-clock      407.16 ms
tail cycles          1.9575B
tail instructions   10.1276B
tail branches        1.6985B
tail branch-misses   1.1255M
```

The counter signal is stronger than wall time on this host. `fib` retired
instructions fell from 22.2000B to 19.3313B. `rec_mutual` fell from 13.4271B
to 11.6543B. Branch misses also fell materially on both rows.

## Flat Profiles

`fib:fib/1 37` no longer shows `shim_move_x_y` or `shim_deallocate` in the
visible top profile:

```text
40.52% jit_fib_1_fusedcall_0
 7.11% Scheduler::run_one
 6.61% Dispatcher::run_slot
 5.25% Dispatcher::try_jit_local_leaf
 3.30% CraneliftLeafJit::try_call
 3.15% Term::drop
 3.14% JitCache::get_compiled
 3.03% Term::clone
 2.84% JitCache::is_known
 2.71% JitCache::is_interpreter_only
 2.36% shim_is_integer
 2.32% execute_jit
 1.71% shim_spill_frame
```

`rec_mutual:mf/1 36` shows the same shift:

```text
40.18% jit_mf_1_fusedbody_0
 8.33% Scheduler::run_one
 6.59% Dispatcher::run_slot
 4.50% CraneliftLeafJit::try_call
 3.79% JitCache::get_compiled
 2.70% Dispatcher::try_jit_local_leaf
 2.31% execute_jit
 2.06% shim_spill_frame
 1.97% SocketDeliveryRegistry::drain_where
 1.87% JitCache::is_interpreter_only
 1.74% Term::drop
 1.50% Term::clone
 1.44% JitCache::is_known
```

## Interpretation

The measured win comes from removing hot shim crossings and immediate clone/drop
work from the fused non-tail recursion body while preserving the existing
unwind model. The remaining samples have moved to generated fused-body code,
JIT cache/seam overhead, `shim_is_integer`, and cold unwind spill machinery.

A true typed continuation-payload stack remains possible, but it now has to beat
this generated immediate Y-frame baseline and carry its own cold unwind reboxing
design. The next decision should come from the fresh post-change profile, not
from the older shim-heavy symbol list.
