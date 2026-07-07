# `callext_bif` local guard dispatch

Date: 2026-07-07

## Question

After the nil-RHS append fast lane, the fresh integrated profile for
`callext_bif_loop:run/2` still showed guard and comparison work inside the
interpreter hot loop:

| symbol | self |
| --- | ---: |
| `Dispatcher<P>::run` | 38.00% |
| `drop_in_place<DispatchStep>` | 12.64% |
| `tagged::view` | 8.21% |
| `op_gc_bif2` | 5.28% |
| `store_register` | 3.07% |
| `dispatch_append_op_direct` | 2.99% |
| `append_lists_metered_borrowed` | 2.73% |
| `Term::drop` | 2.53% |
| `is_eq_exact` | 2.05% |
| `Term::clone` | 1.90% |
| `is_integer` | 1.89% |
| `Term::cmp` | 1.88% |
| `Term::eq` | 1.66% |
| `dispatch_cold` | 1.45% |
| `is_ge` | 1.30% |

The hot guard opcodes still crossed the `with_canonical_state` bridge, flushing
the loop-local `ip` and `fcalls` into `ProcessImpl` before calling the shared
guard helpers. Can DREAM keep the BEAM semantics while branching locally for the
hot guard set?

## Change

The hot dispatch match now handles `IsEqExact`, `IsNeExact`, `IsGe`, `IsLt`,
`IsInteger`, `IsNil`, and `IsNonemptyList` with residency-local helpers. These
helpers update the loop-local `ip` directly on fallthrough or branch. They flush
`process.ip` only before guard errors, preserving the error-site position for
`Label::NO_FAIL` and register faults.

Exact and arithmetic comparison guards first compare raw small integers when
both operands are small ints. Mixed numeric values, bignums, floats, boxed
terms, and list/tuple/map equality still route through the existing `Term`
APIs, so BEAM-visible comparison semantics remain unchanged. The shared
`dispatch::guards` module remains in place for the colder guard opcodes and
cold dispatch.

## Focused A/B

Built the previous main-tip binary as `base` and the branch binary as
`guard-local`, then ran:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-guard-local-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  --command-name guard-local \
  '/tmp/dreamvm-guard-local-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

| binary | mean | range |
| --- | ---: | ---: |
| base | 608.5ms +- 15.4ms | 596.5ms to 654.3ms |
| guard-local | 559.0ms +- 9.0ms | 549.1ms to 581.8ms |

`guard-local` ran 1.09x +- 0.03 faster than `base`.

Adjacent smoke checks were neutral or positive:

| workload | base | guard-local | result |
| --- | ---: | ---: | ---: |
| `jit_callext_a:run/2` | 211.5ms +- 4.4ms | 206.5ms +- 4.1ms | 1.02x +- 0.03 |
| `fib:fib/1 35` | 513.7ms +- 6.7ms | 512.3ms +- 7.8ms | 1.00x +- 0.02 |
| `sieve:run/1 2000` smoke | 25.8ms +- 1.6ms | 24.4ms +- 2.8ms | 1.06x +- 0.14 |

## Branch Throughput Smoke

```bash
DREAM_BIN=/tmp/dreamvm-guard-local-fast REPS=5 scripts/perf-throughput.sh
```

The branch throughput oracle matched OTP on every covered workload and
reported:

| workload | ratio |
| --- | ---: |
| ring | 7.90x |
| sieve | 18.76x |
| factorial | 0.44x PASS |
| fib | 9.43x |
| gen_server | 9.52x |
| mutual | 10.88x |
| tailchain | 10.88x |
| callext | 6.57x |
| callext_bif | 16.87x |

## Integrated Main Check

After fast-forwarding to main:

```bash
just gate
cargo build --release -p dreamvm-cli
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

The integrated throughput oracle matched OTP on every covered workload and
reported:

| workload | ratio |
| --- | ---: |
| ring | 9.61x |
| sieve | 9.33x |
| factorial | 0.44x PASS |
| fib | 9.34x |
| gen_server | 10.03x |
| mutual | 10.85x |
| tailchain | 11.74x |
| callext | 6.93x |
| callext_bif | 16.81x |

`callext_bif` remains the largest row after this change.

## Residual Profile

Fresh integrated profile:

```bash
perf record -F 999 -g -o /tmp/dreamvm-guard-local-callext.data -- \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam \
  'callext_bif_loop:run/2' 20000000 '[0]'
perf report --stdio --no-children --sort symbol \
  -i /tmp/dreamvm-guard-local-callext.data
```

| symbol | self |
| --- | ---: |
| `Dispatcher<P>::run_slot` | 43.88% |
| `drop_in_place<DispatchStep>` | 11.84% |
| `tagged::view` | 8.50% |
| `dispatch_append_op_direct` | 5.76% |
| `store_register` | 5.36% |
| `Term::drop` | 3.57% |
| `op_gc_bif2` | 3.36% |
| `LocalKey<T>::with` | 2.40% |
| `Dispatcher<P>::run` | 2.06% |
| `FnOnce::call_once` | 1.81% |
| `local_call_trace` | 1.79% |
| `Term::clone` | 1.75% |
| `append_lists_metered_borrowed` | 1.54% |
| `op_line_marker` | 1.05% |
| `CaughtDispatch::default` | 0.94% |

The exact guard helpers and `Term::eq` / `Term::cmp` no longer appear in the
top self-time list. The next `callext_bif` lane should start from the residual
profile above, not from older guard-helper or append-allocation evidence.

## Checks

- `cargo fmt --all`
- `cargo fmt --all --check`
- `cargo check -p dreamvm-interp`
- `cargo test -p dreamvm-interp --lib is_ -- --nocapture`
- `cargo test -p dreamvm --test bif_reduction_cost -- --nocapture`
- `cargo xtask check-trace-oracle`
- `cargo build --release -p dreamvm-cli`
- Branch `just gate`
- Fresh-eyes review of `crates/dreamvm-interp/src/lib.rs`, no findings
- Integrated main `just gate`
- Integrated main release build and throughput oracle

## v0.8 Check

Clear. The change stays inside interpreter dispatch and guard branching. It
does not freeze the `Term` representation, touch `#[bif]` macro codegen,
expand `ProcessBifCtx`, or alter `BifReturn` / apply-fun shape. The small-int
fast checks use existing `Term` APIs and avoid tag-bit/layout assumptions.
