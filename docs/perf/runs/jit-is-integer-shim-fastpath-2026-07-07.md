# JIT is_integer shim fast path, 2026-07-07

## Summary

The fresh post-fused profiles showed `dreamvm_term::tagged::view` and
`shim_is_integer` still visible in the non-tail recursion rows. A previous
generated-code `is_integer` fast path regressed both `fib` and `mutual`, so
this pass kept the existing shim call boundary and only added a raw tagged-word
small-int check inside `shim_is_integer`.

Small integers now return true without projecting through `Term::view()`.
Non-small values still use the existing `view()` path, preserving bignum
integer semantics.

## Focused A/B

Baseline was the fused-tailcycle tip. Candidate was the same tree plus the
shim-local `is_integer` small-int fast path.

Command shape:

```bash
hyperfine --warmup 5 --runs 30 \
  -n base-fib '/tmp/dreamvm-current-tip run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  -n fast-fib '/tmp/dreamvm-isint-shim-fast run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  -n base-mutual '/tmp/dreamvm-current-tip run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36' \
  -n fast-mutual '/tmp/dreamvm-isint-shim-fast run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36'
```

Results:

- `fib:fib/1 37`: 1.241 s +/- 0.021 s baseline, 1.214 s +/-
  0.030 s candidate, 1.02x faster.
- `rec_mutual:mf/1 36`: 790.4 ms +/- 11.4 ms baseline, 797.1 ms
  +/- 17.3 ms candidate, neutral within noise.

Tailchain guardrail:

- `jit_tailchain:run/1 100000000`: 400.8 ms +/- 11.2 ms baseline,
  395.7 ms +/- 8.1 ms candidate, neutral to slight positive.

## Profile Check

Candidate `fib:fib/1 37` profile:

- `dreamvm_term::tagged::view`: 0.29% self.
- `shim_is_integer`: 1.13% self.

The baseline current-tip profile had `dreamvm_term::tagged::view` at 3.51%
and `shim_is_integer` at 1.83%, so the intended rows moved down. Other rows
remain noisy; `shim_move_x_y` was higher in the candidate profile sample.

## Validation

- `cargo fmt --all`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `cargo test -p dreamvm --features unsafe-jit --test jit_tailchain_activation`
- `just gate`
