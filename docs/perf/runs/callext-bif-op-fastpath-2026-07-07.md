# `callext_bif` direct `CallExt` append opcode path

Date: 2026-07-07

## Question

After the single-walk direct append change, the residual `callext_bif` profile
still showed the shared MFA-resolution funnel on the hot static
`CallExt erlang:++/2` path:

| symbol | self |
| --- | ---: |
| `Dispatcher<P>::run` | 34.43% |
| `tagged::view` | 9.60% |
| `drop_in_place<DispatchStep>` | 7.54% |
| `dispatch_resolved_mfa` | 5.62% |
| `dispatch_static_bif_call` | 3.43% |
| `op_gc_bif2` | 3.43% |
| `store_register` | 3.02% |
| `append_lists_metered` | 2.61% |

Can the direct `CallExt` opcode recognize this exact static BIF after the
`save_calls` hook and before the shared funnel, without changing the debugger,
breakpoint, trace, profile, reduction, or exception semantics?

## Change

`op_call_ext` now takes a narrow early path when the lowered `ExtFunc` has a
static BIF hint for `erlang:++/2` and no debugger or interpreted-module
breakpoint reroute is active. The check runs after `save_calls`, so the last
calls ring remains symmetric with the generic path.

The fast path keeps a `CaughtDispatch` guard around the same direct append
dispatch shape that previously ran under the shared MFA funnel's guard. It then
reuses `dispatch_static_append_call`, which owns call profiling, call tracing,
raw append-cost scaling, result storage, and exception wrapping. The direct
append wrapper is forced inline so this one opcode path does not retain an extra
non-inlined call layer.

## Focused A/B

Built current main as `base` and the branch binary as `fast`, then ran:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-append-op-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  --command-name fast \
  '/tmp/dreamvm-append-op-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

| binary | mean | range |
| --- | ---: | ---: |
| base | 761.7ms +- 14.9ms | 742.1ms to 797.6ms |
| fast | 717.7ms +- 23.7ms | 688.1ms to 760.8ms |

`fast` ran 1.06x +- 0.04 faster than `base`.

The branch profile removes `dispatch_resolved_mfa` from the focused row. The
largest remaining self-time is the generic interpreter loop, `tagged::view`,
`DispatchStep` drop glue, real append allocation, `store_register`, and the
direct append body.

## Full Throughput Smoke

```bash
DREAM_BIN=/tmp/dreamvm-append-op-fast REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

The full throughput oracle matched OTP on every covered workload. In that run,
`callext_bif` reported 20.92x.

## Integrated Main Check

After cherry-picking to main:

```bash
just gate
cargo build --release -p dreamvm-cli
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

The integrated throughput oracle matched OTP on every covered workload and
reported:

| workload | ratio |
| --- | ---: |
| ring | 6.91x |
| sieve | 12.21x |
| factorial | 0.44x PASS |
| fib | 9.45x |
| gen_server | 11.53x |
| mutual | 11.14x |
| tailchain | 11.72x |
| callext | 6.78x |
| callext_bif | 21.52x |

## Checks

- `cargo fmt --all`
- `cargo fmt --all --check`
- `cargo check -p dreamvm-interp`
- `cargo xtask check-trace-oracle`
- `cargo test -p dreamvm --test bif_reduction_cost -- --nocapture`
- `cargo test -p dreamvm --test tprof_probe -- --nocapture`
- `cargo test -p dreamvm --test tprof_differential_probe -- --nocapture`
- `cargo test -p dreamvm-sched trace_oracle -- --nocapture`
- `cargo build --release -p dreamvm-cli`
- Integrated main `just gate`

## v0.8 Check

Clear. The change stays inside existing `CallExt` interpreter dispatch and does
not freeze `Term` representation, touch `#[bif]` macro codegen, expand
`ProcessBifCtx`, or alter `BifReturn` / apply-fun shape.
