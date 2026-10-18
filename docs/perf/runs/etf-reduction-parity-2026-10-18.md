# term_to_binary / binary_to_term reduction parity, 2026-10-18

## Finding

The ETF basket row charged 612.9M reductions at 500 iterations. The ETF step
rates were not the cause. The shared yielding build path precharged 8x the
owner allocation size / 32 per build attempt, and the engine-work conversions
charged on top of the codec's own units. A 10,000-element `binary_to_term`
billed 853 codec reductions and 276,399 in total.

OTP bills `binary_to_term` at 128 units per reduction and `term_to_binary` at
32 (`external.c`: `B2T_BYTES_PER_REDUCTION`, `TERM_TO_BINARY_LOOP_FACTOR`).
Decode units: 1 per term in the size pass, 1 per term plus tuple arity, list
length, string chars and binary bytes/8 in the decode pass; bignum digits are
free.

## Change

- `YieldingResumeDestination::set_work_accounted` lets a continuation declare
  that it bills its own units; the sched destination then skips the build
  precharge and engine charges.
- The decoder reports OTP units; the encoder bills 32-unit reductions.
- `dream_etf_reductions_diff` compares per-shape reductions with OTP 29.0.5
  (decode within 15%, encode within 35%). Probes run with a large
  `min_heap_size` and `min_bin_vheap_size` so OTP's own GC billing is out of
  the way.

## Measurement

`etf_row:run(500)`, 5 interleaved repeats, release binaries, same beams.

| | base | after |
|---|---|---|
| instructions:u (min..max) | 197.01G..197.39G | 193.52G..194.19G |
| reductions | 612,944,448 | 48,589,121 |
| context switches | 12,512 | 11,512 |

Instructions drop about 1.7%. Reductions drop 12.6x but remain above the
4.0M OTP figure for the same row; the remainder is not codec billing and is
unattributed here.

## Follow-ups

`binary:split/matches/replace` and `list_to_binary` overcharge by roughly
1000x through the same precharge. OTP rates (`erl_bif_binary.c`):
`AC_LOOP_FACTOR` 10, `BM_LOOP_FACTOR` 10, `MC_LOOP_FACTOR` 8. The
`set_work_accounted` hook serves them.
