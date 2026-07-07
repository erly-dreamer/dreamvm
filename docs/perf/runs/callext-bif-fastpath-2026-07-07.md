# CallExt BIF fast path A/B, 2026-07-07

Purpose: verify the `erlang:++/2` static-BIF early path and trace fast-zero
cleanup against the `callext_bif` throughput row.

Host caveat: this is the campaign dev host under ordinary background load. Use
the interleaved A/B deltas as the signal, not absolute status-table numbers.

## Focused Release A/B

Baseline binary: `714e5574` (`fix(dreamvm-logging): suppress cranelift backend
noise`), copied to `/tmp/dreamvm-before-tracefast` before rebuilding.

Current binary: working tree with the trace fast-zero fix plus the
`erlang:++/2` early static-BIF path.

Command shape:

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base_bif=/tmp/dreamvm-before-tracefast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'cur_bif=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'base_ext=/tmp/dreamvm-before-tracefast run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'cur_ext=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures'
```

Result:

| label | min ms | median ms |
|---|---:|---:|
| `base_bif` | 1324 | 1335 |
| `cur_bif` | 892 | 913 |
| `base_ext` | 217 | 225 |
| `cur_ext` | 220 | 232 |

The `callext_bif` row moved by about 32% on median. The adjacent user-module
`callext` row was re-run separately because the four-way run showed noise:

```bash
scripts/perf-ab-interleaved.sh 17 \
  'base_ext=/tmp/dreamvm-before-tracefast run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'cur_ext=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures'
```

| label | min ms | median ms |
|---|---:|---:|
| `base_ext` | 216 | 222 |
| `cur_ext` | 216 | 222 |

Verdict: kept. The static `erlang:++/2` path improves the targeted BIF
call_ext row and is neutral on the adjacent user-module call_ext row.

## Full Throughput Smoke

Command:

```bash
REPS=7 scripts/perf-throughput.sh
```

Rows after the change:

| workload | D-cmp ms | C-cmp ms | ratio |
|---|---:|---:|---:|
| ring | 48.76 | 1.48 | 32.99 |
| sieve | 5.41 | 0.54 | 9.95 |
| factorial | 231.46 | 645.06 | 0.36 |
| fib | 561.11 | 52.14 | 10.76 |
| gen_server | 13.71 | 1.80 | 7.61 |
| mutual | 138.53 | 11.02 | 12.57 |
| tailchain | 75.24 | 5.32 | 14.14 |
| callext | 200.70 | 28.82 | 6.96 |
| callext_bif | 884.13 | 32.56 | 27.16 |

Prior same-session oracle before the change had `callext_bif` at 1307.64ms
D-cmp, 32.46ms C-cmp, ratio 40.29.

## Profile Check

Before the early path, `perf report` on a 20M-iteration `callext_bif_loop`
showed `try_intercept_runtime_bif`, its per-call `Vec<Term>` construction, and
`current_or_fallback` in the top symbols. After the change, the profile top is
the static BIF helper and `BifTable::dispatch`; the generic intercept chain is
gone from the hot row.
