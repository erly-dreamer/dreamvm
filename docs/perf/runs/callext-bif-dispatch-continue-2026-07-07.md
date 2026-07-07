# callext_bif dispatch continue split, 2026-07-07

## Summary

After local hot-guard dispatch, the `callext_bif_loop` profile still showed
`DispatchStep` drop glue as a top self-time cost. The branch changes the hot
successful interpreter-dispatch path to return `Ok(())` instead of building and
dropping `DispatchStep::Continue` for every local opcode. Terminal steps and
interpreter errors leave through a private stop enum, preserving the existing
boundary flushing and `finalize_step` behavior.

The win is modest and code-layout sensitive, but the branch carries on the
target row and removes the measured drop-glue hotspot. Same-run profiles on the
amplified row moved `drop_in_place<DispatchStep>` from 10.16% self time to
1.05% self time.

## Focused A/B

Branch: `perf/dispatch-continue-unit`

Baseline: main after local hot-guard dispatch.

Command:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-dispatch-unit-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  --command-name dispatch-unit \
  '/tmp/dreamvm-dispatch-unit-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

Result:

| binary | mean | sigma |
|--------|-----:|------:|
| base | 546.4 ms | 11.1 ms |
| dispatch-unit | 531.9 ms | 19.2 ms |

`dispatch-unit` ran 1.03x +/- 0.04 faster.

Amplified command:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-dispatch-unit-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 10000000 "[0]"' \
  --command-name dispatch-unit \
  '/tmp/dreamvm-dispatch-unit-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 10000000 "[0]"'
```

Result:

| binary | mean | sigma |
|--------|-----:|------:|
| base | 1.104 s | 0.032 s |
| dispatch-unit | 1.054 s | 0.044 s |

`dispatch-unit` ran 1.05x +/- 0.05 faster.

## Adjacent Smokes

| workload | base | dispatch-unit | result |
|----------|-----:|--------------:|--------|
| `fib:fib/1 35` | 509.8 ms | 517.7 ms | base 1.02x +/- 0.03 faster |
| `jit_callext_a:run/2` | 202.6 ms | 202.3 ms | neutral |
| `sieve:run/1 8000` | 72.8 ms | 68.3 ms | dispatch-unit 1.07x +/- 0.06 faster |

The `fib` result is a noisy small negative, consistent with layout sensitivity
rather than a clear semantic or performance regression. `jit_callext` is neutral,
and broader interpreter dispatch in `sieve` is positive.

## Throughput Oracle

Branch command:

```bash
DREAM_BIN=/tmp/dreamvm-dispatch-unit-fast REPS=5 scripts/perf-throughput.sh
```

Branch result: all covered workloads matched OTP 29.0.1.

| workload | ratio |
|----------|------:|
| ring | 5.15x |
| sieve | 4.00x |
| factorial | 0.42x PASS |
| fib | 10.06x |
| gen_server | 4.69x |
| mutual | 10.52x |
| tailchain | 10.62x |
| callext | 6.56x |
| callext_bif | 15.51x |

Integrated main command:

```bash
REPS=5 scripts/perf-throughput.sh
```

Integrated result: all covered workloads matched OTP 29.0.1.

| workload | ratio |
|----------|------:|
| ring | 7.20x |
| sieve | 9.28x |
| factorial | 0.44x PASS |
| fib | 9.85x |
| gen_server | 10.87x |
| mutual | 10.68x |
| tailchain | 11.08x |
| callext | 6.59x |
| callext_bif | 16.17x |

## Profile Check

Base:

```text
Dispatcher<P>::run_slot                         46.95%
tagged::view                                    11.41%
drop_in_place<DispatchStep>                     10.16%
op_gc_bif2                                       3.70%
store_register                                   3.47%
dispatch_append_op_direct                        3.03%
```

Dispatch-unit:

```text
Dispatcher<P>::run_slot                         61.45%
tagged::view                                    11.37%
store_register                                   3.70%
FnOnce::call_once                                2.39%
Dispatcher<P>::run                               2.34%
LocalKey<T>::with                                1.84%
op_gc_bif2                                       1.68%
Term::drop                                       1.62%
append_lists_metered_borrowed                    1.60%
op_line_marker                                   1.41%
dispatch_append_op_direct                        1.29%
drop_in_place<DispatchStep>                      1.05%
```

## Validation

- `cargo fmt --all --check`
- `cargo check -p dreamvm-interp`
- `cargo test -p dreamvm-interp --lib is_ -- --nocapture`
- `cargo test -p dreamvm --test bif_reduction_cost -- --nocapture`
- `cargo xtask check-trace-oracle`
- `just gate`
- `cargo test -p dreamvm-interp --test erl_debugger_autohit -- --nocapture`
- `cargo test -p dreamvm-sched --test hibernate -- --nocapture`
- `cargo test -p dreamvm-sched --test autoload_code_path -- --nocapture`
- `cargo test -p dreamvm-sched --test halt_drain -- --nocapture`
- `cargo test -p dreamvm-interp --test meck_apply_fun_trap -- --nocapture`
- `cargo test -p dreamvm-interp --test oracle interp_oracle_passes -- --nocapture`

Fresh-eyes review found no correctness findings. The review specifically checked
terminal-step flushing, exception flushing, apply-fun requested handling, generic
error IP ownership, and line-breakpoint delivery through the new stop channel.
