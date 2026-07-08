# FxHash Internal Indexes and Borrowed Process-BIF Args, 2026-07-08

## Question

After process-BIF call-site hints, the `gen_server` profile still had repeated
hashing and ownership rows:

- `DreamModule::resolve_exported_function`
- `BifTable::lookup` and `ProcessBifTable::lookup`
- `Term::clone`, `Term::drop`, `SmallVec`, `Vec`, and allocator rows

Can the hot internal lookup maps stop paying SipHash, and can the process-BIF
dispatch arm avoid cloning its argument slice before calling the shim?

## Change

- Switched internal trusted lookup maps in `dreamvm-ir` and
  `dreamvm-bif-erlang` to `rustc_hash`:
  - `DreamModule` function, export, and lambda indexes.
  - `BifTable` MFA resolver maps and pdict BIF set.
  - `ProcessBifTable` MFA map and duplicate-origin map.
- Kept `AtomIndex` canonical key semantics. The IR regression test constructs
  the same canonical atom with different packed index/generation bits and
  verifies export lookup still hits.
- Changed the process-BIF arm in `dispatch_resolved_mfa` to pass
  `&self.process.x_regs[..arity]` directly into `ProcessBifTable::dispatch`.
  The cold exception arm still clones args when it needs a synthetic BIF
  stack frame.

## Focused A/B

Baseline was `dbe9aa4d` (`feat(dreamvm-interp): cache process BIF call sites`)
in a detached worktree. Current was this change. Both binaries were release
builds.

```bash
hyperfine --warmup 1 -r 11 \
  -n base-gen '/home/devuser/dreamvm-fxhash-baseline-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam "ping_pong_bench:run/1" 100000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp' \
  -n fxargs-gen 'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam "ping_pong_bench:run/1" 100000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp' \
  -n base-mutual '/home/devuser/dreamvm-fxhash-baseline-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36' \
  -n fxargs-mutual 'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36' \
  -n base-callext-bif '/home/devuser/dreamvm-fxhash-baseline-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[]"' \
  -n fxargs-callext-bif 'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[]"'
```

| workload | baseline mean | current mean | delta |
| --- | ---: | ---: | ---: |
| `ping_pong_bench:run/1 100000` | 843.849 ms | 801.987 ms | -5.0% |
| `rec_mutual:mf/1 36` | 149.339 ms | 151.089 ms | neutral |
| `callext_bif_loop:run/2 5000000 []` | 53.492 ms | 50.294 ms | -6.0% |

Status-size `gen_server` input also moved in paired A/B:

| workload | baseline mean | current mean | delta |
| --- | ---: | ---: | ---: |
| `ping_pong_bench:run/1 1000` | 36.370 ms | 32.302 ms | -11.2% |

## Hardware Counters

`perf stat -x, -r 7` on `ping_pong_bench:run/1 100000`:

| counter | baseline | current | delta |
| --- | ---: | ---: | ---: |
| cycles:u | 4.056968B | 3.999078B | -1.4% |
| instructions:u | 11.813270B | 11.205147B | -5.1% |
| branches:u | 2.076752B | 1.995277B | -3.9% |
| branch-misses:u | 2.604M | 2.862M | +9.9% |

The instruction and branch reductions are the cleanest signal on this busy box.
Elapsed time also moved positive in the interleaved A/B.

## Profile Check

Post-change `gen_server(100000)` filtered flat rows:

| row | sample share |
| --- | ---: |
| `Term::clone` | 4.73% |
| `DreamModule::resolve_exported_function` | 2.73% |
| `Term::drop` | 2.60% |
| `BuildHasher::hash_one` | 1.42% + smaller rows |
| `BifTable::lookup` | 0.90% |
| `SmallVec::drop` | 0.76% |
| `malloc` | 0.70% |
| `ProcessBifTable::lookup` | 0.46% |

The process-BIF `SmallVec::from_iter` row that appeared before the borrowed-args
change no longer appears in the filtered report. `SmallVec::drop` is lower than
the pre-change 1.86% row. `ProcessBifTable::lookup` is also lower than the
pre-change 0.90% row, though direct call-site hints should already bypass most
direct process-BIF calls.

## Integrated Status

Two full `perf-throughput.sh` status runs were taken after the change. Both were
correctness-clean. The status `gen_server` input is only `N=1000`, so startup
subtraction and host noise move that row much more than the focused paired
A/B.

Rerun used for the status page:

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 22.18 | 114.25 | 2.98 | 1.35 | 2.20x | FAIL |
| sieve | 23.86 | 113.71 | 4.65 | 0.51 | 9.05x | FAIL |
| factorial | 244.24 | 694.13 | 225.03 | 578.51 | 0.39x | PASS |
| fib | 93.68 | 166.29 | 74.47 | 51.36 | 1.45x | PASS |
| gen_server | 30.06 | 111.48 | 10.85 | 1.70 | 6.40x | FAIL |
| mutual | 35.09 | 123.07 | 15.88 | 11.05 | 1.44x | PASS |
| tailchain | 21.79 | 118.96 | 2.58 | 5.29 | 0.49x | PASS |
| callext | 52.97 | 136.91 | 33.76 | 28.29 | 1.19x | PASS |
| callext_bif | 50.19 | 146.13 | 30.99 | 32.24 | 0.96x | PASS |

The immediately prior full status run in the same shell had `gen_server` at
7.68x and `mutual` at 1.62x, confirming that these tiny rows are noisy on the
busy machine. Use the paired A/B and hardware counters above as the change
signal.

## Interpretation

Keep the change. It removes real hot-path instructions from the message/BIF
dispatch path, preserves canonical atom identity semantics, and does not hurt
the recursion row or the static-BIF control in paired timing.

Remaining `gen_server` cost is now dominated by the dispatch loop, term
clone/drop, exported-function resolution itself, monitor/demonitor work, and
scheduler slot overhead. Further progress likely needs either:

- a cross-module call-site export cache with code-version validation, or
- a process-BIF ABI pass that avoids the inner shim argument clones too.

## Validation

- `cargo check -p dreamvm-interp -p dreamvm-bif-erlang -p dreamvm-ir`
- `cargo test -p dreamvm-ir exported_resolution_is_canonical_not_packed`
- `cargo test -p dreamvm-bif-erlang process_bif_index_resolution_matches_process_table_slots`
- `cargo build --release -p dreamvm-cli`
- Focused interleaved A/B above
- `perf stat -x, -r 7` hardware counters above
- `DREAM_BIN=target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh`
- `just gate`
