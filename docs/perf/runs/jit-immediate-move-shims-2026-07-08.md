# JIT immediate move shims, 2026-07-08

## Question

After native recursion yield, the recursion rows moved below the user-module
`CallExt` row. A fresh `jit_callext_a:run/2` profile showed the boxed boundary
paying ownership traffic on values that own nothing:

| symbol | self |
| --- | ---: |
| `shim_move_x_x` | 16.34% |
| `jit_run_2_1` | 15.78% |
| `jit_add_2_0` | 14.31% |
| `Term::clone` | 13.72% |
| `Term::drop` | 10.98% |
| `shim_move_x_y` | 3.25% |
| `shim_move_y_x` | 2.33% |

The question was whether the generic move shims were still hiding enough
clone/drop work to be worth removing before the larger raw `CallExt` ABI work.

## Change

The `X -> Y` shim already had an immediate-over-immediate path. This follow-up
made the hot move shims symmetric:

- `X -> X` returns immediately for self-moves and writes the tagged word
  directly when both source and destination are immediates.
- literal -> `X`, literal -> `Y`, and `Y -> X` use the same direct tagged-word
  path when the source and previous destination values are immediates.
- Heap values still use normal clone/assignment so the previous occupant is
  dropped correctly.
- The old `y_read` and `y_write` helpers became dead and were removed.

This does not change BEAM semantics. It only skips clone/drop for fixnums,
atoms, nil, and other immediate terms.

## Validation

```bash
cargo fmt --all --check
cargo test -p dreamvm-jit-cranelift --features unsafe-jit
cargo clippy -p dreamvm-jit-cranelift --features unsafe-jit --all-targets -- -D warnings
cargo build --release -p dreamvm-cli
```

The release build still reports the existing unrelated `dreamvm-term`
`arena_kernel.rs` unused-variable warning.

## Interleaved timing

Baseline is the previous committed binary. Current is this patch.

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base_ext=/tmp/dreamvm-callext-move-base run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'cur_ext=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'base_bif=/tmp/dreamvm-callext-move-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'cur_bif=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

| workload | base min ms | base median ms | current min ms | current median ms | verdict |
| --- | ---: | ---: | ---: | ---: | --- |
| `jit_callext_a:run/2 5M` | 191 | 193 | 128 | 132 | 1.46x median win |
| `callext_bif_loop:run/2 5M` | 160 | 166 | 159 | 163 | neutral positive |

Round 0 result checks matched: `12500002500000` for `callext` and `[0]` for
`callext_bif`.

## Hardware counters

`perf stat -r 5 -e cycles,instructions,branches,branch-misses`.

| workload | variant | cycles | instructions | branches | branch misses | elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `callext` | base | 921,654,623 | 3,045,897,498 | 672,078,608 | 496,699 | 0.1953s |
| `callext` | current | 600,975,544 | 2,771,092,971 | 567,135,967 | 479,856 | 0.1318s |
| `callext_bif` | base | 760,455,945 | 3,066,871,025 | 621,932,963 | 475,535 | 0.1642s |
| `callext_bif` | current | 746,595,088 | 3,071,931,018 | 646,958,049 | 465,952 | 0.1618s |

The `callext` row is a real counter win: cycles dropped about 35% and retired
instructions about 9%. `callext_bif` is counter-neutral, which matches the
interleaved timing result.

## Current profile

Current binary, `jit_callext_a:run/2 20000000 0`, 503 samples:

| symbol | self |
| --- | ---: |
| `jit_run_2_1` | 17.25% |
| `shim_move_x_x` | 11.23% |
| `jit_add_2_0` | 10.53% |
| `Term::drop` | 9.32% |
| `shim_is_integer` | 8.27% |
| `shim_move_x_y` | 7.97% |
| `Term::clone` | 6.44% |
| `Scheduler::run_one` | 5.46% |
| `code_load_epoch` | 2.26% |
| `shim_move_y_x` | 2.22% |

## Conclusion

The immediate move cleanup was worth doing, but it is not the full answer.
Residual `callext` cost is still boxed-boundary state management: generated
caller/callee bodies, integer guards, remaining move shims, clone/drop, and the
epoch guard. The next high-impact `CallExt` step should be typed raw hot state
across simple admitted user-module callees, with cold reboxing on guard miss,
overflow, reload, or external visibility boundaries.
