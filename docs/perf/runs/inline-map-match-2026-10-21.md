# Inline one-value map match metadata

## Decision

Select inline `Option` metadata for the existing one-value GetMapElements
selection. The final ordinary release consumer uses 3.776% less scheduled
task CPU on repeated wide matches. Accept its additional 560 bytes per
interpreter Task. The single-key control remains within timing noise.

Admission still requires exactly one selected value. The escaping values Vec,
qualified sources, supplied indices, pin/import custody and completion
variants retain their existing contracts. The private experiment feature and
old metadata Vec are deleted.

## Frozen products and workload

The first two executables use source `3ae2c4d47e`, based on
`78667139189ec1010ea36a61965c11483ede3fda`. Baseline disables the experiment;
the first candidate enables its direct Term feature. Final source `858f37b432`
removes that selector and keeps the implementation directly. All use erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`.

The existing `dreamvm-sched` `get_map_elements_wide_consumer` bench loads the
committed BEAM fixture, selects from Map64 and checks its result. Each command
runs 4,096 rounds. `wide64` selects 64 values per round and reports digest
262144; `single1` selects one and reports digest 4096. Measurements include
consumer startup and teardown.

Build with `cargo build --release -p dreamvm-sched --bench
get_map_elements_wide_consumer --features get-map-elements-wide-consumer`.
Only the experiment candidate additionally enables
`dreamvm-term/single-map-match`. Observability features are disabled.
`scripts/perf-fixed-compare.py` pins each frozen command to CPU 0, warms both
products, records A/A, then alternates A/B order. The workload environment is
`DREAM_GET_MAP_ELEMENTS_WIDE_CASE={wide64,single1}` and
`DREAM_GET_MAP_ELEMENTS_WIDE_ROUNDS=4096`.
Task CPU uses `perf task-clock:u` for the full consumer command, including
startup and teardown.

Host: AMD RYZEN AI MAX+ 395, powersave governor, CPU 0 with SMT sibling 16.
All agent builds, tests and formatters are held during measurement. Raw
per-command CPU snapshots and host process observations accompany the results.

| Product | Executable SHA256 |
| --- | --- |
| Baseline | `3f12066bbcf32b8c89c26bb2834dcd748e831887a209a1efa94d1d2c7c637b87` |
| Experiment | `edddf8f03f3e07f7b0fd44761b3fbb63511a734e7cc9a3a2eaf29e5a324e68e4` |
| Final | `8e25ebe9faa36efe2f508bc590450be5a1db2ba266a5739c4827677b12f192fd` |

## Results

Percentages compare ratios of medians, with lower values better.

| Product and case | Paired samples | Task CPU delta | Instructions delta | Cycles delta | A/A CPU delta |
| --- | ---: | ---: | ---: | ---: | ---: |
| Experiment, wide64 | 21 | -8.798% | -0.0683% | -8.826% | -0.100% |
| Experiment, single1 | 21 | +0.221% | -0.0936% | -0.249% | -0.250% |
| Experiment, single1 extended | 63 | -0.196% | -0.1163% | +0.054% | +0.100% |
| Final, wide64 | 7 | -3.776% | -0.0697% | -3.760% | -0.082% |
| Final, single1 | 63 | -0.122% | -0.1011% | +0.346% | -0.125% |

Final wide CPU medians are 3,000.14 and 2,886.84 ms. All seven paired
samples improve; the paired median change is -4.041%, with a descriptive
95% bootstrap interval of [-4.545%, -2.945%]. The corresponding A/A paired
interval is [-0.717%, +1.040%]. Intervals use 5,000 resampled paired medians
with fixed seed 8021. Sibling busy time has median 0% and maximum
0.658% across final wide A/B command windows.

The final single-key paired interval spans [-2.115%, +2.024%], so its small
median change establishes no CPU improvement. Extended sampling follows the
initial small-case loss. Raw snapshots include occasional background activity;
the final single-key A/B sibling maximum is 20% in a short command window.

Removing the selector changes the executable and the observed gain. Use the
final 3.776% result for the selected code. The much smaller instruction change
does not explain the full CPU change; allocation, memory and code layout can
affect it. This evidence covers these fixed commands and compiled type sizes.

## Storage cost and validation

| Compiled type | Baseline bytes | Final bytes |
| --- | ---: | ---: |
| Match metadata | 80 | 80 |
| Live/inert selection state | 88 | 144 |
| Live/inert lexical workspace | 616 | 672 |
| Live/inert candidate workspace | 1800 | 1856 |
| Interpreter process | 37192 | 37752 |
| Interpreter Task | 39424 | 39984 |
| Process | 864 | 864 |

The Task increase is 1.420%. Its lazy pointer remains eight bytes; allocated
lexical and hybrid-schedule workspaces also carry the larger metadata. These
are type sizes, with heap backing and other owners accounted separately. The
removed one-slot allocation requests 80 payload bytes. The acceptance trades
per-Task storage for the observed wider-match CPU benefit and simpler
zero-or-one metadata.

The final Term library passes 993 tests with six skipped and strict library
Clippy. Owning selection controls cover capacity, cardinality, collection,
qualification, cancellation and custody. The integration with the separately
reviewed message-copy receipt fix passes 995 Term tests with six skipped and
strict library Clippy. Both fresh-eyes source reviews approve selector removal.

The [compressed evidence](inline-map-match-2026-10-21.json.zst) contains all
five campaigns, raw counters and outputs, frozen source diffs, exact build
arguments, type-layout probes and final and integrated implementation validation.
Its size is 126,152 bytes and SHA256 is
`dd8c9524c26f5a8e6f2bb43f6976cbd169ae651bd0e5e0e7118b92e0786ee0ae`.
