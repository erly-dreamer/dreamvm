# JIT frame shim fast paths, 2026-07-07

## Summary

The post-return-call profiles still showed fixed-frame overhead in the
non-tail recursion rows. Earlier generated-code allocate/deallocate attempts
regressed, so this pass stayed inside the existing Rust shims and tightened
their invariants instead.

The JIT scratch Y stack is recycled with every non-live slot restored to nil.
That means `shim_allocate` can expose pre-initialized nil slots by bumping
`y_len`; it does not need to write nil again. `shim_deallocate` still restores
nil before shrinking the live range, but now skips `Term::drop` for immediate
terms.

## Focused A/B

Baseline was the current return-call tip. Candidate was the same tree plus the
frame-shim invariant cleanup.

Command shape:

```bash
hyperfine --warmup 3 --runs 20 \
  -n base-fib '/tmp/dreamvm-isint-base run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  -n frame-fib '/tmp/dreamvm-frame-shim-fast run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  -n base-mutual '/tmp/dreamvm-isint-base run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36' \
  -n frame-mutual '/tmp/dreamvm-frame-shim-fast run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36'
```

Results:

| workload | baseline | candidate | result |
|----------|---------:|----------:|--------|
| `fib:fib/1 37` | 1.239 s +/- 0.031 s | 1.193 s +/- 0.043 s | 1.04x faster, noisy |
| `rec_mutual:mf/1 36` | 788.4 ms +/- 7.1 ms | 787.3 ms +/- 10.6 ms | neutral |
| `jit_tailchain:run/1 100000000` | 427.2 ms +/- 11.0 ms | 433.8 ms +/- 21.8 ms | neutral within noise |

## Profile Check

Candidate `fib:fib/1 37`:

| self | symbol |
|-----:|--------|
| 2.61% | `shim_deallocate` |
| 0.62% | `shim_allocate` |
| 1.07% | `Term::drop` |

Candidate `rec_mutual:mf/1 36`:

| self | symbol |
|-----:|--------|
| 1.95% | `shim_deallocate` |
| 0.82% | `shim_allocate` |
| 1.40% | `Term::drop` |

The `mutual` profile moved the targeted frame shims down compared with the
fresh pre-change profile (`shim_deallocate` 3.02%, `shim_allocate` 2.11%).
The `fib` profile is noisier, but the wall-time A/B is positive and the
guardrail rows did not regress.

## Validation

- `cargo fmt --all`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `just gate`
