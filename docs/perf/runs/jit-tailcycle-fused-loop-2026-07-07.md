# JIT tail-cycle fused loop, 2026-07-07

## Summary

After the return-call pass, `jit_tailchain` was still dominated by generated
`ping/2` and `pong/2` bodies. The next scoped pass fused the narrow lowered
two-member tail-cycle shape into one generated function per public entry.

Each fused entry contains both member bodies. A member `CallOnly` still checks
the reduction budget and unwinds at the original source ip when spent, but the
non-spent edge now jumps to the target member label in the same Cranelift
function. The fused member labels carry raw accumulator block parameters, so
the hot `N` and `Acc` values stay unboxed across the member edge. Any
lattice-held raw value is stored back to X before the budget check so a spent
edge remains interpreter-resumable.

Admission is intentionally narrow: exactly two same-arity members, lowered
BEAM-style entry labels present as the first instruction, and no repeated labels
across the fused body. Broader hand-built IR tail-cycle tests continue through
the existing hidden-body `return_call` path.

## Focused A/B

Baseline was the frame-shim fast-path tip. Candidate was the same tree plus the
fused tail-cycle loop.

Command shape:

```bash
hyperfine --warmup 5 --runs 20 \
  -n base-tail '/tmp/dreamvm-frame-shim-fast run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000' \
  -n fused-tail '/tmp/dreamvm-fused-tail-final run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'
```

Results:

| workload | baseline | candidate | result |
|----------|---------:|----------:|--------|
| `jit_tailchain:run/1 100000000` | 431.0 ms +/- 10.9 ms | 398.5 ms +/- 11.4 ms | 1.08x +/- 0.04 faster |

Guardrails from the same candidate shape:

| workload | baseline | candidate | result |
|----------|---------:|----------:|--------|
| `fib:fib/1 37` | 1.232 s +/- 0.048 s | 1.227 s +/- 0.049 s | neutral |
| `rec_mutual:mf/1 36` | 795.2 ms +/- 14.3 ms | 794.4 ms +/- 7.1 ms | neutral |

## Profile Check

Candidate profile:

```bash
perf record -F 999 -g -o /tmp/dreamvm-tailchain-fused-raw.data -- \
  /tmp/dreamvm-fused-tail-raw run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 300000000
```

Top generated symbols:

| self | symbol |
|-----:|--------|
| 27.20% | `jit_ping_2_fused_0` |
| 26.68% | `jit_pong_2_fused_1` |

The remaining cost is still generated-body work, but the hidden tail-body call
symbols are gone from the hot path and wall time moved down.

## Validation

- `cargo fmt --all`
- `cargo check -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
