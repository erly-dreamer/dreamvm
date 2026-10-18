# Yielding BIF slices continue in the open slot, 2026-10-18

Fix A of the [slot-exit reduction design](slot-exit-reduction-design.md): a
yielding BIF slice that ends with reduction budget left resumes in the same
slot, as in OTP, instead of surrendering the scheduler after every bounded
slice.

## Change

- `run_one_slot` continues the `RunningYieldingSlice::Yielded` arm while
  `fcalls > 0`. The signal check at the top of the in-slot loop still runs
  before every resume.
- A continuation that reports no work for two consecutive slices spends one
  reduction on each further slice, so it cannot spin a slot. The first
  no-work slice is free: OTP charges nothing for `erlang:phash2/2` on a small
  term, and the reduction-model differential pins that row.
- Tests: `dream_yielding_bif_slot_exit_diff` (slot openings against OTP, a kill
  during a long `maps:from_list/1`, a second process making progress) and the
  scheduler law `yielding_slice_tests` (the budget falls at least every second
  resumed slice within one slot; red with the arm change reverted). Four oracle tests that
  inspect a parked continuation between slices use the test-observability seam
  `test_surrender_slot_per_yielded_slice`.

## Method

- Executable: `--release` `dreamvm-cli`, default features, separate target
  directory. Before numbers are the design record's, taken on its clean tree
  before the change.
- Compile workload: `compile:file("orddict.erl", [to_kernel, binary])` on the
  614-line OTP `orddict.erl`; slots from `statistics(context_switches)`,
  instructions from `perf stat -e instructions:u` over the whole process.
  `erlang:phash2` of the compiled binary equals OTP's.
- Per-call rows: `scripts/perf-rigs/map_bif_cost_probe.erl`, slot openings per
  call from `statistics(context_switches)`.

## Results

| | Before | After | OTP 29.0.5 |
|---|---:|---:|---:|
| orddict compile, slot openings | 41,932 | 10,835 | 1,633 to 1,645 |
| orddict compile, `instructions:u` | 43.81G | 43.08G | |
| orddict compile, reductions | 24,540,808 | 24,548,307 | 2,130,570 |

| Row (slots per call) | Before | After | OTP |
|---|---:|---:|---:|
| `maps:from_list/1`, 3 pairs | 3.001 | 0.251 | 0.001 |
| `maps:next(maps:iterator(M))`, 3 | 2.002 | 0.289 | 0.003 |
| `A < B`, lists of 3 two-tuples | 12.001 | 0.028 | 0.001 |
| `A < B`, lists of 10 two-tuples | 19.001 | 0.071 | 0.001 |

## Reading the result

The remaining slot openings are budget exhaustion. These BIFs still charge
250 to 2,000 times OTP's reductions (`maps:from_list/1` on 3 pairs: 1,014
against 1.03), and 4,000 reductions is a slot, so slots per call follow the
reduction overcharge: 1,014 reductions a call is 0.25 slots a call. The slot
rule is now OTP's; the counts follow once fix B charges OTP's rates. About one
slot in ten of the `maps:next/1` loop ends for a root-inventory retry, a
separate exit.
