# JIT tail-cycle return calls, 2026-07-07

## Summary

`jit_tailchain` remained dominated by the generated `ping/2` and `pong/2`
bodies after guarded-X operand caching. The remaining member-edge cost was a
real Cranelift call followed by a return on every `ping` to `pong` and `pong`
to `ping` hop. That bounded native stack depth through the recursion burst, but
it still paid call/return overhead in the hottest loop.

The landed change compiles admitted multi-function tail-cycle SCC members as
hidden Cranelift `tail` calling-convention bodies, then exposes normal-ABI
wrappers as the public JIT entry points. Recursion-mode member `CallOnly` edges
inside those hidden bodies lower to `return_call`.

Cranelift's x86_64 backend requires frame pointers for `return_call`, so the
JIT builder now sets `preserve_frame_pointers=true`. That is a global codegen
cost, so the A/B includes `fib` and `rec_mutual` checks.

## Focused A/B

Baseline was the previous committed tail-cycle cache build. Candidate was the
same tree plus hidden `tail`-ABI SCC bodies, normal-ABI wrappers, `return_call`
member edges, and frame pointers enabled.

Command shape:

```bash
hyperfine --warmup 2 --runs 12 \
  -n base '/tmp/dreamvm-tail-return-base run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000' \
  -n tail '/tmp/dreamvm-tail-return-fp run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'
```

Results:

| workload | baseline | candidate | result |
|----------|---------:|----------:|--------|
| `jit_tailchain:run/1 100000000` | 929.9 ms +/- 18.0 ms | 436.4 ms +/- 19.0 ms | 2.13x +/- 0.10 faster |
| `fib:fib/1 37` | 1.154 s +/- 0.101 s | 1.181 s +/- 0.105 s | neutral within noise |
| `rec_mutual:mf/1 36` | 795.0 ms +/- 5.9 ms | 797.1 ms +/- 9.0 ms | neutral |

## Profile

Command:

```bash
perf record -F 999 -g \
  -o /tmp/dreamvm-tail-return-tailchain.data -- \
  /tmp/dreamvm-tail-return-fp run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 300000000
```

Post-change top self symbols:

| self | symbol |
|-----:|--------|
| 29.70% | `jit_pong_2_tail_2` |
| 27.27% | `jit_ping_2_tail_0` |
| 13.00% | `dreamvm_sched::run_loop::<impl dreamvm_sched::Scheduler>::run_one` |
| 1.87% | `__vdso_clock_gettime` |
| 1.85% | `dreamvm_jit_cranelift::compiler::execute_jit` |

The wall-time win confirms the native call/return edge was a major part of the
remaining tail-cycle cost. The row is still generated-body dominated, and the
next large lever remains raw accumulator propagation across SCC member edges.

## Validation

- `cargo fmt --check --all`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`
