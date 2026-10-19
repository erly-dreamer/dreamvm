# Yielding BIF reduction parity, 2026-10-18

## Finding

Every yielding BIF that returned a built term was billed for the memory the
result landed in: 8x the owner allocation size / 32 before each build, plus the
map snapshot's ordering work. OTP bills a BIF for its own work and nothing for
the build. A 10,000-element `binary_to_term` billed 853 codec reductions and
276,399 in total. The ETF basket row billed 612.9M reductions against OTP's
4.0M.

The precharge was added with the selected yielding build path as conservative
physical-work accounting. It was a DREAM policy, not a stand-in for work OTP
charges elsewhere, and it never bounded a slice: the build is one atomic step.

## Change

- The build precharge and the snapshot ordering charges are deleted from the
  sched destination. A codec opt-out flag was tried first and removed.
- `term_to_binary` and `binary_to_term` bill OTP's units (128 per reduction
  decoding, 32 encoding).
- Each BIF's own rate now matches the pinned OTP: md5 four bytes a reduction;
  `iolist_to_binary`/`list_to_binary` eight list cells a reduction plus a
  count per 32 bytes copied; single-pattern `binary:match*`/`split` eight
  bytes a unit and ten units a reduction; Aho-Corasick fifty bytes a
  reduction; `unicode:characters_to_binary` 1.2 units a character;
  `maps:from_list/1` one reduction per association read.
- A global `binary:split` or `matches` scans a window per slice instead of a
  slice per match, because a slice that bills nothing costs the scheduler one
  reduction.
- `dream_etf_reductions_diff` and `dream_yielding_bif_reductions_diff` compare
  against OTP 29.0.5 in a process with a heap large enough that neither VM
  collects.

## Reductions per call

| case | before | after | OTP |
|---|---|---|---|
| `binary:matches`, 200 KB, 20000 hits | 87,812,689 | 4,757 | 4,004 |
| `binary:split` global | 5,833,496 | 5,062 | 4,401 |
| `binary_to_list`, 200 KB | 37,558,678 | 782 | 783 |
| `lists:reverse`, 600k | 1,922,757 | 15,000 | 10,001 |
| `maps:from_list`, 20000 | 1,036,825 | 22,080 | 15,955 |
| `iolist_to_binary`, 20000 | 87,844 | 55,000 | 54,967 |
| `erlang:md5`, 200 KB | 200,124 | 50,000 | 51,995 |
| `unicode:characters_to_binary` | 4,088 | 6,008 | 6,593 |

`lists:reverse` bills 40 cells a reduction where OTP's allocating path bills
60 and its on-heap path 40; which path OTP takes depends on free heap.

## Measurement

`etf_row:run(500)`, 5 interleaved repeats, release binaries, same beams.

| | base | after |
|---|---|---|
| instructions:u (min..max) | 196.99G..197.39G | 193.56G..194.04G |
| reductions | 612,944,448 | 48,544,425 |
| context switches | 12,512 | 11,512 |

`maps:from_list` of 20000 pairs, 1500 calls, 5 interleaved repeats:

| | base | after |
|---|---|---|
| instructions:u (min..max) | 722.2G..724.3G | 717.4G..721.5G |
| reductions | 1,578,389,602 | 33,125,784 |
| context switches | 204,004 | 8,104 |

Instructions barely move; the cost of both rows is the work, not the billing.
The gain is slots: 25x fewer context switches on `maps:from_list`. The ETF row
still bills 12x OTP's 4.0M; the remainder is not codec or build billing and is
not attributed here.

## Open

- OTP's Aho-Corasick cost is not linear in the subject (200 KB bills 4,004,
  800 KB bills 8,006); DREAM bills fifty bytes a reduction.
- Small `maps:from_list` calls bill one reduction an association where OTP
  bills a flat two up to 32 associations.
- Other yielding BIFs were not measured: `binary:replace`, `binary:copy`,
  `binary:longest_common_*`, `lists:*`, `re`, `zlib`, jiffy.
