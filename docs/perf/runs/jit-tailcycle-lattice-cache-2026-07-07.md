# JIT tail-cycle lattice cache, 2026-07-07

## Summary

After the immediate store and move fast paths, `jit_tailchain` was dominated by
the generated `ping/2` and `pong/2` bodies. The remaining hot shape was the
multi-function tail cycle:

```erlang
ping(0, Acc) -> Acc;
ping(N, Acc) when N > 0 -> pong(N - 1, Acc + 1).

pong(0, Acc) -> Acc;
pong(N, Acc) when N > 0 -> ping(N - 1, Acc + 1).
```

The recursion-segment lattice was already active inside each member, but it
started empty. In each member body, `X0` was loaded and fixnum-guarded for
`N =:= 0`, then loaded and guarded again for `N >= 1`, then loaded and guarded
again for `N - 1`.

The landed change lets an active lattice cache a successfully guarded X operand,
but only for admitted multi-function tail cycles. Non-tail recursion keeps the
old behavior.

## Rejected Shapes

- Burst sweep: the default `DREAM_JIT_RECURSION_BURST=4096` was already the
  best point within noise on `jit_tailchain:run/1 100000000`.
- Broad guarded-X caching for all recursion segments improved tailchain, but
  regressed `fib:fib/1 37` by roughly 8 to 9 percent on the first large A/B.
  The final change gates the cache to multi-function tail cycles only.

Burst sweep:

| burst | mean |
|------:|-----:|
| 512 | 1.024 s |
| 1024 | 1.004 s |
| 2048 | 988.1 ms |
| 4096 | 976.1 ms |
| 8192 | 980.7 ms |

## Focused A/B

Both binaries were frame-pointer release builds. Baseline was copied before the
source edit; `tailcycle-cache` was rebuilt after the final narrowed change.

Command:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-lattice-cache-base run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000' \
  --command-name tailcycle-cache \
  '/tmp/dreamvm-tailcycle-cache-fast run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'
```

Result:

| binary | mean | sigma |
|--------|-----:|------:|
| base | 972.4 ms | 6.8 ms |
| tailcycle-cache | 938.2 ms | 27.9 ms |

`tailcycle-cache` ran 1.04x +/- 0.03 faster.

Adjacent checks:

| workload | result |
|----------|--------|
| `fib:fib/1 37` | neutral within noise (`base` 1.04x +/- 0.10) |
| `rec_mutual:mf/1 36` | neutral positive (`cache` 1.01x +/- 0.02) |

## Profile

Command:

```bash
perf record -e task-clock:u -F 999 --call-graph fp \
  -o /tmp/dreamvm-tailcycle-cache-tailchain.data -- \
  /tmp/dreamvm-tailcycle-cache-fast run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 300000000
```

Post-change top symbols:

| self | symbol |
|-----:|--------|
| 40.86% | `jit_ping_2_0` |
| 38.84% | `jit_pong_2_1` |
| 4.70% | `dreamvm_sched::run_loop::<impl dreamvm_sched::Scheduler>::run_one` |
| 0.71% | `dreamvm_interp::Dispatcher<P>::run_slot` |
| 0.50% | `<dreamvm_jit_cranelift::compiler::CraneliftLeafJit as dreamvm_interp::LeafJitHook>::try_call` |

The row is still generated-body dominated. This change removes repeated
guard/load work inside each member, but it does not solve the larger
cross-member boxed-argument ABI. The next larger lever remains fused
multi-member tail-cycle lowering or an explicit raw-argument path.

## Validation

- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`
