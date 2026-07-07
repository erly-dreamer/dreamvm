# `callext_bif` nil-RHS append fast lane

Date: 2026-07-07

## Question

After the direct `CallExt erlang:++/2` opcode path landed, the residual focused
profile still showed real append allocation work on the `callext_bif_loop`
fixture:

| symbol | self |
| --- | ---: |
| `Dispatcher<P>::run` | 38.70% |
| `tagged::view` | 12.17% |
| `drop_in_place<DispatchStep>` | 6.96% |
| `Region::bump` | 4.20% |
| `store_register` | 3.48% |
| `dispatch_append_op_direct` | 2.90% |
| `op_gc_bif2` | 2.90% |
| `append_lists_metered` | 2.03% |

The fixture executes `Acc ++ []` each iteration. OTP handles this as an
append-specific fast lane: `erts/emulator/beam/erl_bif_lists.c` routes nil RHS
through `append_empty_rhs`, validates the LHS, charges the walked-list cost,
and returns the original LHS instead of copying it.

Can DREAM follow that shape for this narrow append path without weakening
proper-list validation, reduction accounting, trace/error behavior, or
diagnostic reroutes?

## Change

`erlang:++/2` now has an owned append helper and a borrowed direct-helper
result. Both validate the LHS when RHS is nil. The owned BIF body returns the
owned left operand after validation; the borrowed direct helper returns
`KeepLeft`, so the interpreter can charge reductions and advance without
rewriting `X[0]`.

For non-nil RHS, the existing copy-building append path remains in use. The
error path still reports the raw walked prefix cost and constructs the same
`badarg` exception.

## Focused A/B

Built current main as `base` and the branch binary as `fast`, then ran:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-append-nil-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  --command-name fast \
  '/tmp/dreamvm-append-nil-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

| binary | mean | range |
| --- | ---: | ---: |
| base | 714.5ms +- 15.5ms | 689.5ms to 750.2ms |
| fast | 618.4ms +- 10.3ms | 601.2ms to 637.7ms |

`fast` ran 1.16x +- 0.03 faster than `base`.

## Branch Throughput Smoke

```bash
DREAM_BIN=/tmp/dreamvm-append-nil-fast REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

The branch throughput oracle matched OTP on every covered workload and
reported:

| workload | ratio |
| --- | ---: |
| ring | 6.20x |
| sieve | 9.17x |
| factorial | 0.43x PASS |
| fib | 9.83x |
| gen_server | 5.72x |
| mutual | 10.86x |
| tailchain | 11.32x |
| callext | 6.40x |
| callext_bif | 18.16x |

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
| ring | 11.78x |
| sieve | 10.02x |
| factorial | 0.44x PASS |
| fib | 8.56x |
| gen_server | 7.01x |
| mutual | 10.00x |
| tailchain | 11.05x |
| callext | 6.61x |
| callext_bif | 17.91x |

`callext_bif` remains the largest row after this change.

## Residual Profile

The branch profile removed `Region::bump` from the hot list and pushed append
itself to minor self-time:

| symbol | self |
| --- | ---: |
| `Dispatcher<P>::run` | 42.60% |
| `tagged::view` | 9.32% |
| `drop_in_place<DispatchStep>` | 7.65% |
| `op_gc_bif2` | 4.49% |
| `dispatch_cold` | 3.83% |
| `store_register` | 3.66% |
| `Term::drop` | 2.83% |
| `Term::clone` | 2.33% |
| `Term::cmp` | 2.16% |
| `Term::eq` | 2.16% |
| `append_lists_metered_borrowed` | 1.16% |
| `dispatch_append_op_direct` | 0.83% |

The next `callext_bif` lane should come from this residual profile, not from
older append allocation evidence.

## Checks

- `cargo fmt --all --check`
- `cargo check -p dreamvm-interp`
- `cargo test -p dreamvm-bif-erlang append_lists_metered -- --nocapture`
- `cargo test -p dreamvm --test bif_reduction_cost -- --nocapture`
- `cargo xtask check-trace-oracle`
- `cargo build --release -p dreamvm-cli`
- Branch `just gate`
- Integrated main `just gate`
- Integrated main release build and throughput oracle

## v0.8 Check

Clear. The change stays inside `erlang:++/2` BIF body and direct interpreter
dispatch result handling. It does not freeze the `Term` representation, touch
`#[bif]` macro codegen, expand `ProcessBifCtx`, or alter `BifReturn` /
apply-fun shape.
