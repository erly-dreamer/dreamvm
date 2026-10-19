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
  `maps:from_list/1` one reduction per association read; `phash2` one per
  64 iterations, with a slice no longer ending at every stack growth.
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

`perf stat -e instructions:u`, 5 interleaved repeats, release binaries.

| row | | base | after |
|---|---|---|---|
| `binary:split` global, 300 calls | instructions:u | 152.44G..152.69G | 110.96G..111.23G (-27%) |
| | reductions | 987,479,222 | 1,530,313 (OTP: 1.32M) |
| | context switches | 96,905 | 366 |
| ETF `run(500)` | instructions:u | 197.26G..198.35G | 197.46G..198.35G |
| | reductions | 618,100,692 | 48,701,808 (OTP: 4.0M) |
| | context switches | 12,511 | 11,645 |
| `maps:from_list`, 1500 calls | instructions:u | 722.2G..724.3G | 717.4G..721.5G (-0.6%) |
| | reductions | 1,578,389,602 | 33,125,784 |
| | context switches | 204,004 | 8,104 |

Where billing used to split a call into one slice per match, the saved
instructions are real: the split row runs a quarter faster. Where it did not,
instructions do not move and the gain is slots.

## The rest of the ETF row

Per iteration of `run/1` on this host, reductions by phase, base / after / OTP:

| phase | base | after | OTP |
|---|---|---|---|
| `term_to_binary` | 5,664 | 1,085 | 1,040 |
| `binary_to_term` | 1,132,539 | 1,599 | 557 |
| `Back =:= Term` with the decode | 1,268,254 | 87,756 | 709 |
| `erlang:crc32` over 85 KB | 8,535 | 8,535 | 8,005 |

The 12x left on the row is the `=:=` on a large term: about 86,000 of the
97,000 reductions an iteration, 43M of the 48.7M. That is the equality engine,
which is designed separately. `binary_to_term` is exact in a process with a
heap large enough that nothing collects; at the default heap it bills 1,599
against OTP's 557, and a 10,000-deep decode bills 61,262 against 26,931. That
is garbage-collection billing, not the codec.

## Open

- OTP's Aho-Corasick cost is not linear in the subject (200 KB bills 4,004,
  800 KB bills 8,006); DREAM bills fifty bytes a reduction.
- Small `maps:from_list` calls bill one reduction an association where OTP
  bills a flat two up to 32 associations.
- Garbage-collection billing at the default heap, above.
- Other yielding BIFs were not measured: `binary:copy`,
  `binary:longest_common_*`, `re`, `zlib`, jiffy.
