# callext_bif append local state, 2026-07-07

## Summary

After the dispatch-continue split, the residual `callext_bif_loop`
profile still showed `Dispatcher<P>::run_slot` dominating, with
`dispatch_append_op_direct`, `op_gc_bif2`, and `store_register` still
visible below it. The branch keeps the already-specialized static
`erlang:++/2` `CallExt` path on the loop-local `ip` and `fcalls` state for
the untraced, no-`save_calls` hot case. Debugger, breakpoint, tracing,
`save_calls`, dynamic BIF, process-BIF, user-module, and autoload cases still
fall through the canonical `op_call_ext` path.

The change preserves the direct append helper's existing semantics: it keeps
the caught-dispatch guard, dispatch trace marker, call-count profile entry,
scaled append reduction charge, BIF-frame exception wrapping, and post-call
advance. The difference is that successful hot calls charge the loop-local
reduction counter and advance the loop-local instruction pointer instead of
flushing through `with_canonical_dispatch` for every append.

## Focused A/B

Branch: `perf/append-local-state`

Baseline: main after the dispatch-continue split.

Command:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-append-local-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  --command-name append-local \
  '/tmp/dreamvm-append-local-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

Result:

| binary | mean | sigma |
|--------|-----:|------:|
| base | 516.6 ms | 12.8 ms |
| append-local | 474.0 ms | 6.3 ms |

`append-local` ran 1.09x +/- 0.03 faster.

Amplified command:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-append-local-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 10000000 "[0]"' \
  --command-name append-local \
  '/tmp/dreamvm-append-local-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 10000000 "[0]"'
```

Result:

| binary | mean | sigma |
|--------|-----:|------:|
| base | 1.016 s | 0.014 s |
| append-local | 949.7 ms | 19.2 ms |

`append-local` ran 1.07x +/- 0.03 faster.

## Adjacent Smokes

| workload | base | append-local | result |
|----------|-----:|-------------:|--------|
| `fib:fib/1 35` | 523.7 ms | 525.2 ms | neutral |
| `jit_callext_a:run/2` | 215.6 ms | 215.1 ms | neutral |
| `sieve:run/1 2000` | 23.6 ms | 23.2 ms | noisy neutral |

The `jit_callext_a` smoke used `--pa crates/dreamvm-test-fixtures/fixtures`
so the callee module could autoload, matching the throughput harness.

## Throughput Oracle

Branch command:

```bash
DREAM_BIN=/tmp/dreamvm-append-local-fast REPS=5 scripts/perf-throughput.sh
```

Branch result: all covered workloads matched OTP 29.0.1.

| workload | ratio |
|----------|------:|
| ring | 8.97x |
| sieve | 4.72x |
| factorial | 0.43x PASS |
| fib | 10.25x |
| gen_server | 7.09x |
| mutual | 11.14x |
| tailchain | 11.72x |
| callext | 6.57x |
| callext_bif | 14.24x |

## Validation

- `cargo check -p dreamvm-interp`
- `cargo test -p dreamvm --test bif_reduction_cost -- --nocapture`
- `cargo test -p dreamvm-interp --test oracle interp_oracle_passes -- --nocapture`

Fresh-eyes review found no correctness findings. The review specifically
checked fallback coverage for non-static BIFs, `save_calls`, trace flags,
debugger and breakpoint reroutes, reduction accounting against loop-local
`fcalls`, local `ip` advance, call-count profiling without trace flags, and
exception wrapping. The remaining review risk was layout sensitivity; the
focused release A/B and adjacent `fib` / `sieve` smokes above cover that risk.
