# JIT static append CallExt, 2026-07-07

## Summary

The post-append-local `callext_bif` profile still spent most time in the
interpreter dispatch loop even after the static `erlang:++/2` path avoided the
generic intercept chain, `BifTable::dispatch`, repeated cost walks, and
canonical state flushing. The remaining high-impact move was to keep the
ordinary list-append self-tail loop native by admitting the static
`erlang:++/2` `CallExt` as a BIF-shaped opcode inside the JIT.

The compiler now recognizes only the cached static BIF form
`call_ext erlang:++/2` with arity 2 and a populated `bif_ref`. It lowers that
site to a narrow append shim over X0 and X1. Success writes the result to X0,
or keeps X0 unchanged for the nil-RHS lane, and charges the raw append reduction
cost against the live JIT frame. Failure deopts so the interpreter re-runs the
same `CallExt` and raises through the canonical exception and stacktrace path.

Two safety guards are load-bearing:

- Static append is treated as a local BIF operation, not as a foreign
  user-module `CallExt` target.
- S3b self-tail loops are not `ext_callable`, because they can return
  `JITFRAME_YIELD` and need the interpreter call-site continuation to resume.

The live interpreter leaf-JIT gateways also now step aside when tracing,
`save_calls`, global call-profile sessions, or breakpoints are active, so native
leaf execution does not bypass the call observability seams.

## Focused A/B

Branch: `perf/jit-static-bif-recursion`

Baseline: main after the append-local-state split.

Command:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-jit-static-bif-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  --command-name static-bif-jit \
  '/tmp/dreamvm-jit-static-bif-fast-final run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

Result:

| binary | mean | sigma |
|--------|-----:|------:|
| base | 489.2 ms | 20.9 ms |
| static-bif-jit | 181.0 ms | 11.9 ms |

`static-bif-jit` ran 2.70x +/- 0.21 faster.

Amplified command:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-jit-static-bif-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 10000000 "[0]"' \
  --command-name static-bif-jit \
  '/tmp/dreamvm-jit-static-bif-fast-final run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 10000000 "[0]"'
```

Result:

| binary | mean | sigma |
|--------|-----:|------:|
| base | 940.7 ms | 25.4 ms |
| static-bif-jit | 349.8 ms | 13.0 ms |

`static-bif-jit` ran 2.69x +/- 0.12 faster.

## Adjacent Smokes

| workload | base | static-bif-jit | result |
|----------|-----:|---------------:|--------|
| `fib:fib/1 35` | 521.7 ms | 525.2 ms | neutral |
| `jit_callext_a:run/2` | 212.1 ms | 207.6 ms | neutral |
| `sieve:run/1 2000` | 19.8 ms | 19.3 ms | noisy neutral |

The `jit_callext_a` smoke used `--pa crates/dreamvm-test-fixtures/fixtures`
so the callee module could autoload, matching the throughput harness.

## Throughput Oracle

Branch command:

```bash
DREAM_BIN=/tmp/dreamvm-jit-static-bif-fast-final REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

Branch result: all covered workloads matched OTP 29.0.1.

| workload | ratio |
|----------|------:|
| ring | 7.30x |
| sieve | 5.98x |
| factorial | 0.39x PASS |
| fib | 9.29x |
| gen_server | 6.41x |
| mutual | 10.89x |
| tailchain | 10.94x |
| callext | 6.63x |
| callext_bif | 4.91x |

The `callext_bif` row moved from 14.24x on the append-local branch oracle to
4.91x on this branch oracle.

## Validation

- `cargo fmt --all --check`
- `cargo check -p dreamvm-interp -p dreamvm-jit-cranelift --features dreamvm-jit-cranelift/unsafe-jit`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
- `cargo xtask check-trace-oracle`
- `cargo clippy -p dreamvm-interp -p dreamvm-jit-cranelift --all-targets --features dreamvm-jit-cranelift/unsafe-jit -- -D warnings`

Fresh-eyes review found two issues before integration and both were fixed:
S3b self-tail loops can yield, so they are now excluded from `ext_callable`;
and the leaf-JIT gateways now step aside for trace, `save_calls`, call-profile,
and breakpoint observability.
