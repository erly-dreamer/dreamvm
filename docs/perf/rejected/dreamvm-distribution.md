# Rejected distribution performance candidates

## Uniform keyed local-monitor table

**Idea:** Replace the per-connection ordered `Vec<DistLocalMonitorEntry>` in
`dreamvm-distribution` with an insertion-ordered `IndexMap` keyed by the
monitor reference. This removes linear membership/position scans, but the
candidate's order-preserving `shift_remove` still shifts the suffix on removal
and makes the larger table representation the default even when a connection
has no monitors or only one.

**Verdict:** `slower` on the measured empty and singleton cases; reject this
uniform-default variant. The populated rows show substantial gains, so this
does not establish one aggregate application effect without an observed
population mix. The underlying repeated-scan finding remains genuine.

**Evidence:** Measured on 2026-10-18 against the then-current ordered-vector
table. Both peers used the default feature set and the same `harness = false`
release benchmark; the candidate added only the direct
`dreamvm-distribution/keyed-local-monitors` feature and its optional
`indexmap`/`equivalent` dependency closure. The audited compiler-artifact
graphs contained 156 baseline and 158 candidate library/proc-macro records;
all DREAM libraries were opt-level 3, with debug info, assertions, overflow
checks, test-observability, fault-injection and diagnostic features off.
The benchmark was pinned to CPU 2 on an Intel Core Ultra 9 285HX running
x86-64 Linux 7.2.2 with glibc 2.44; `perf` was version 7.2.2-1. Counters were
userspace instructions, cycles, and `perf-task-clock` for the benchmark
process, with a separate CPU 3 host observer.

The `dreamvm-distribution` `local_monitor_table` harness-free release bench
accepts a fixed population and optional mode, for example `1024 middle-churn`.
Each invocation performs 4096 rounds over a preseeded population of 0, 1, 8,
64, or 1024 entries. `tail` inserts and removes a fresh entry each round.
`middle-churn` removes and reinserts the expected-order midpoint when the
table is nonempty; at population 0 it uses the insert/remove operation
instead. Population 1 mutates its sole entry but has no interior removal,
while larger populations exercise interior shifts. The peers were built with
`cargo build --release --locked -p dreamvm-distribution --bench
local_monitor_table --message-format=json`; the candidate added
`--features keyed-local-monitors`. Measurements used the frozen
`perf-fixed-compare.py` protocol with
`--baseline <A ELF> --candidate <B ELF> --cpu 2 --reps 7 -- <population> <mode>`.
Each row had two warm runs and seven A/A and seven interleaved A/B pairs per
block. Setup, seeding, operations, oracle updates and assertions, complete
drain/snapshot validation, and formatting are inside each measured invocation.
Every arm's full output was checked against its own expected output; logical
snapshot contents and digest matched across arms. `table_size_bytes` and
`duplicate_key_bytes_lower_bound` intentionally differ. Twenty functional
controls passed. This is an exclusive table-component workload, not node
contention or whole-application throughput.

The fixed comparator used two warm runs followed by seven A/A and seven
interleaved A/B pairs per block. The three 0/1-entry rows received one
confirmation block, for 14 A/A and 14 A/B pairs each; the other six rows have
seven pairs each. No records were excluded: 360 raw records, including 24
warm runs, produced 84 A/A and 84 A/B pairs. A/A is reported separately and
was not subtracted from A/B. Entries below list absolute arm medians as
`instructions / cycles / task-clock milliseconds`; paired deltas are medians
of `100 * (B/A - 1)` for each pair. The CPU interval is the paired 95%
bootstrap interval from 20,000 resamples (seed 20261018; percentile indices
499 and 19499).

| Population / mode | A medians (I / C / ms) | B medians (I / C / ms) | A/B paired Δ% (I / C / ms) | A/B CPU 95% interval |
| --- | --- | --- | --- | --- |
| 0 / tail | 5,234,301 / 3,638,281 / 0.96 | 8,364,694 / 4,749,575.5 / 1.17 | +59.801481 / +30.520017 / +23.313641 | +20.618557 to +25.000000 |
| 1 / tail | 7,259,974.5 / 3,748,977 / 1.00 | 12,434,791.5 / 5,295,662 / 1.29 | +71.265369 / +40.755114 / +29.292929 | +27.725490 to +33.000000 |
| 1 / middle-churn | 6,961,053 / 3,413,816.5 / 0.86 | 9,804,679.5 / 4,560,528 / 1.09 | +40.851114 / +33.744590 / +25.290698 | +23.529412 to +29.761905 |
| 8 / tail | 22,391,339 / 7,222,671 / 1.65 | 15,271,744 / 5,674,975 / 1.36 | -31.791756 / -21.738764 / -17.073171 | -18.404908 to -14.545455 |
| 8 / middle-churn | 25,555,525 / 6,628,876 / 1.46 | 18,155,120 / 5,568,018 / 1.27 | -28.801286 / -15.305474 / -13.194444 | -15.068493 to -9.933775 |
| 64 / tail | 128,197,063 / 33,143,459 / 6.50 | 16,988,852 / 6,294,156 / 1.50 | -86.743639 / -80.942525 / -76.970634 | -77.384615 to -76.615385 |
| 64 / middle-churn | 150,063,789 / 36,493,231 / 7.16 | 24,090,570 / 7,843,972 / 1.71 | -83.949981 / -78.674196 / -76.569038 | -76.639344 to -75.214900 |
| 1024 / tail | 2,017,491,021 / 479,699,374 / 91.39 | 37,102,389 / 13,736,044 / 3.10 | -98.160795 / -97.123795 / -96.593515 | -96.629828 to -96.525541 |
| 1024 / middle-churn | 2,366,205,446 / 572,028,367 / 108.09 | 117,119,895 / 52,086,185 / 10.21 | -95.050645 / -90.721575 / -90.248566 | -90.632771 to -90.199395 |

The separate A/A paired medians (instructions / cycles / task-clock) were:

| Population / mode | A/A paired Δ% (I / C / ms) |
| --- | --- |
| 0 / tail | +0.028933 / +0.036280 / 0.000000 |
| 1 / tail | +0.003712 / -0.238793 / 0.000000 |
| 1 / middle-churn | -0.010472 / -0.205114 / 0.000000 |
| 8 / tail | -0.242794 / +0.069538 / +1.829268 |
| 8 / middle-churn | +0.000122 / +0.734799 / +1.388889 |
| 64 / tail | -0.024149 / +0.201229 / +1.846154 |
| 64 / middle-churn | -0.002993 / -0.644746 / -1.366120 |
| 1024 / tail | +0.001702 / -0.444287 / +0.570936 |
| 1024 / middle-churn | -0.107270 / +0.710118 / +0.633324 |

All three empty/singleton A/B rows were adverse in instructions, cycles, and
CPU, with CPU intervals wholly above zero. All six rows at population 8 and
above were favorable in those medians, with CPU intervals wholly below zero.
The A/A controls show why no aggregate adjustment is applied. The candidate
also changes the reported table size from 24 to 72 bytes and stores a second
reference key: at least 40 additional logical bytes per retained entry before
bucket and spare-capacity costs. These figures describe type and key sizes,
not allocation totals or RSS.

**Source:** The baseline stores entries in `Vec<LocalMonitorEntry>`, replaces
with `retain` followed by `push`, finds with a linear scan, and removes with
`Vec::remove`. The candidate used `IndexMap<Ref, LocalMonitorEntry>`:
replacement called `shift_remove(&entry.ref_)` then `insert(entry.ref_.clone(),
entry)`, keyed reads used `get`/`contains_key`, and the ordered nodedown
snapshot used `values().cloned()`. `drain_by_watcher` retained entries in order
while collecting removals. Removal used `shift_remove_entry`, which preserves
insertion order by shifting subsequent entries. This temporary uniform
variant is not in the current implementation; no small-table hybrid was
measured or accepted.

**Reopen when:** A bounded small/large-table policy is proposed with a
measured empty/singleton control and a real grow-to-populated, drain-to-small
or post-burst workload. It must account for promotion/demotion, memory, and
oscillation costs. This entry does not preapprove a hybrid, and no
population-frequency weighting or whole-application speedup is inferred.
