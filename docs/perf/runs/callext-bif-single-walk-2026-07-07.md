# `callext_bif` direct append single-walk cost

Date: 2026-07-07

## Question

After the call-profile gate landed, the `callext_bif` profile no longer showed
the generic intercept chain or `BifTable::dispatch`, but the direct
`erlang:++/2` path still paid the generated `len(arg1) / 32` cost function
before calling `append_lists`, then built an argument array even when tracing
was disabled and the BIF succeeded.

Can the direct append path compute the same raw cost during the append walk and
build argument arrays only for trace/error paths?

## Change

`append_lists` now delegates to a metered helper that walks the left operand
once, keeps the existing short-prefix buffer, and returns the raw
`len(arg1) / 32` cost with either the result or the exception. The direct
`call_ext erlang:++/2` entry catches panics around that helper and returns the
same metered shape.

The interpreter direct append path now borrows `X[0]` and `X[1]`, builds the
two-term argument array only when trace emission or exception wrapping needs
it, and policy-scales the raw cost directly. Generic BIF-table dispatch keeps
the existing metadata cost path.

## Focused A/B

Built current main as `base` and the branch binary as `fast`, then ran:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-append-cost-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  --command-name fast \
  '/tmp/dreamvm-append-cost-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

| binary | mean | range |
| --- | ---: | ---: |
| base | 785.2ms +- 7.9ms | 771.8ms to 801.2ms |
| fast | 744.0ms +- 13.4ms | 726.7ms to 770.9ms |

`fast` ran 1.06x +- 0.02 faster than `base`.

The post-change profile no longer shows `bif_append_op_cost_slice`; the visible
residuals are generic interpreter dispatch, `DispatchStep` drop glue,
`store_register`, and the real append/list allocation work.

## Full Throughput Smoke

```bash
DREAM_BIN=/tmp/dreamvm-append-cost-fast REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

The full throughput oracle matched OTP on every covered workload. In that run,
`callext_bif` moved to 21.98x. Other rows were load-sensitive and are not the
headline evidence for this narrow change.

Integrated main check after cherry-pick:

```bash
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

That run also matched OTP on every covered workload and reported
`callext_bif` at 22.23x.

## Checks

- `cargo fmt --all`
- `cargo fmt --all --check`
- `cargo check -p dreamvm-bif-erlang -p dreamvm-interp`
- `cargo test -p dreamvm-bif-erlang append_lists_ --lib`
- `cargo test -p dreamvm --test bif_reduction_cost -- --nocapture`
- fresh-eyes review: no correctness findings
- integrated main `just gate`
- integrated main `cargo build --release -p dreamvm-cli`

## v0.8 Check

Clear. The change stays inside the existing `erlang:++/2` direct BIF path. It
does not freeze `Term` representation, touch `#[bif]` macro codegen, expand
`ProcessBifCtx`, or alter `BifReturn` / apply-fun shape.
