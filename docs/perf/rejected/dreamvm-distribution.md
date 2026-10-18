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
measured or accepted in that comparison.

**Reopen when:** A bounded small/large-table policy is proposed with a
measured empty/singleton control and a real grow-to-populated, drain-to-small
or post-burst workload. It must account for promotion/demotion, memory, and
oscillation costs. This entry does not preapprove a hybrid, and no
population-frequency weighting or whole-application speedup is inferred.


## Hysteretic keyed local-monitor table: promotion at eight, demotion at two

**Idea:** Keep small local-monitor collections in an ordered `Vec`, promote to
an insertion-ordered `IndexMap` at eight entries, and demote at two. The
candidate replaces the same ordered-vector membership, lookup, and removal
paths as the uniform table above while attempting to avoid its empty and
singleton representation cost. This records rejection of the measured 8/2
policy only; the repeated-scan finding remains open.

**Verdict:** `not worth its complexity`. The policy wins the 64- and
1024-entry workloads, but incurs a large cost when a live table crosses from
two to eight and smaller measured costs in singleton middle churn and
64-entry drain/reuse. The workload has no application-population weighting,
so these results do not establish a whole-application effect. The result does
show that the 8/2 transition policy is not a sound default for the tested
lifecycle mix.

**Evidence:** Measured 2026-10-18 against the ordered-`Vec` implementation.
Both arms used default features; B added only the direct
`dreamvm-distribution/keyed-local-monitors` feature and its optional IndexMap
dependency closure. The owned harness-free `dreamvm-distribution` release
bench was `local_monitor_table`, built at opt-level 3 with the bench profile
(`test=true`), debug info/assertions/overflow checks off. The audited Cargo
artifact graphs contained 156 A and 158 B library/proc-macro records; all
runtime libraries were opt-level 3 and test-observability, fault-injection,
and diagnostic features were absent. The only graph delta was the candidate
feature and its `indexmap`/`equivalent` closure.

The benchmark ran on an Intel Core Ultra 9 285HX, x86-64, Linux 7.2.2 with
glibc 2.44; `perf` was version 7.2.2-1. It pinned the measured process to
CPU 2 and kept the host observer on CPU 3. Counters were userspace
instructions, cycles, and `perf-task-clock`; `TMPDIR` was the slot's on-disk
scratch directory. The shared fixed comparator used two warm runs followed
by A/A and interleaved A/B pairs, seven pairs per block. The initial block
was retained when rows were extended: empty-tail, singleton-tail,
singleton-middle, seven-middle, 2↔8 conversion, 64-entry drain/reuse, and
64-entry post-burst each received a second seven-pair block. The other ten
rows have seven pairs. In total, all 17 rows contain 720 raw records: 48
warm, 168 A/A pairs, and 168 A/B pairs, with no exclusions. A/A is reported
separately and is not subtracted. Paired percentage is the median of each
pair's `100 * (B/A - 1)`. CPU intervals are paired 95% bootstrap intervals
from 20,000 resamples with seed 20261018. Each measured invocation includes
table setup, workload operations, oracle updates, assertions, full drain or
snapshot validation, and output formatting.

Peers were built with:

```text
cargo build --release --locked -p dreamvm-distribution --bench local_monitor_table --message-format=json
cargo build --release --locked -p dreamvm-distribution --bench local_monitor_table --features keyed-local-monitors --message-format=json
```

The frozen comparison protocol ran the baseline and candidate executables
with the same row arguments, pinned to CPU 2, using seven repetitions per
phase. The invocation shape was:

```text
python3 perf-fixed-compare.py --baseline <A ELF> --candidate <B ELF> --cpu 2 --reps 7 --output <result.json> --env TMPDIR=<slot-on-disk-scratch> -- <population> <mode>
```

The population/mode rows were 0, 1, 7, 8, 9, 64, and 1024 for `tail`;
1, 7, 8, 9, 64, and 1024 for `middle-churn`; plus `7 retained-index-boundary`,
`2 cross-threshold`, `64 drain-reuse`, and `64 post-burst-one`. The tail and
middle operations run 4096 rounds. The two-to-eight row repeatedly promotes
from two entries to eight and removes back to two. The retained-index row
checks behavior immediately around the candidate threshold; drain/reuse and
post-burst rows control a formerly populated table's lifecycle. Full stdout
was validated against each arm's expected result; logical contents and digest
matched across arms. `table_size_bytes` is an intentional arm-specific output.

The table reports absolute arm medians as `instructions / cycles /
task-clock milliseconds`, followed by paired A/B percentage changes and the
paired CPU 95% interval. A negative value favors the candidate.

| Population / mode | A medians (I / C / ms) | B medians (I / C / ms) | Paired A/B Δ% (I / C / ms) | Paired CPU 95% interval |
| --- | --- | --- | --- | --- |
| 0 / tail | 5,247,195.5 / 3,643,526.5 / 0.97 | 5,565,631 / 3,686,886.5 / 0.965 | 6.059176 / 1.249398 / 0.531915 | -1.030928 to +2.637411 |
| 1 / tail | 7,272,801.5 / 3,747,460 / 0.98 | 7,593,865.5 / 3,782,658.5 / 0.985 | 4.431777 / 0.762703 / 0.505051 | -1.020408 to +1.557244 |
| 7 / tail | 20,254,987 / 6,785,746 / 1.58 | 15,733,652 / 5,722,429 / 1.38 | -22.370392 / -15.963223 / -12.658228 | -13.291139 to -10.389610 |
| 8 / tail | 20,403,898 / 6,835,944 / 1.59 | 16,312,751 / 6,043,083 / 1.44 | -20.04767 / -11.483247 / -8.860759 | -10.691824 to -7.189542 |
| 9 / tail | 22,329,493 / 7,204,458 / 1.68 | 16,351,859 / 6,106,120 / 1.47 | -26.764416 / -15.538201 / -13.068182 | -14.772727 to -9.815951 |
| 64 / tail | 128,224,443 / 32,635,306 / 6.49 | 17,499,246 / 6,427,774 / 1.52 | -86.34179 / -80.283902 / -76.589147 | -77.575758 to -76.271186 |
| 1024 / tail | 2,016,998,191 / 474,449,874 / 89.34 | 37,601,712 / 13,760,665 / 3.14 | -98.135395 / -97.098472 / -96.44864 | -96.575266 to -96.417979 |
| 1 / middle / churn | 6,985,566.5 / 3,448,499.5 / 0.86 | 7,322,005 / 3,491,378.5 / 0.88 | 4.816018 / 1.436354 / 2.906977 | +1.730821 to +4.188181 |
| 7 / middle / churn | 22,933,368 / 6,208,410.5 / 1.39 | 23,280,637.5 / 6,270,653 / 1.42 | 1.311487 / 1.659505 / 2.179278 | -0.706793 to +5.797101 |
| 8 / middle / churn | 23,314,720 / 6,283,975 / 1.39 | 19,299,155 / 5,942,158 / 1.33 | -17.224851 / -5.208575 / -5.035971 | -5.714286 to -2.919708 |
| 9 / middle / churn | 25,491,879 / 6,777,418 / 1.5 | 19,408,833 / 5,986,992 / 1.35 | -23.803753 / -11.451587 / -8.783784 | -11.258278 to -8.666667 |
| 64 / middle / churn | 150,042,338 / 37,261,196 / 7.27 | 24,500,112 / 8,983,587 / 1.93 | -83.648127 / -75.761992 / -73.177442 | -73.763736 to -72.510519 |
| 1024 / middle / churn | 2,367,542,793 / 559,172,889 / 106.57 | 117,808,012 / 52,486,948 / 10.42 | -95.026101 / -90.820289 / -90.514243 | -90.629256 to -89.100559 |
| 7 / retained / index / boundary | 25,980,342 / 6,559,211 / 1.47 | 21,548,447 / 5,742,953 / 1.33 | -17.05801 / -11.975905 / -10.884354 | -12.500000 to -6.293706 |
| 2 / cross / threshold | 84,109,092 / 21,540,903.5 / 4.33 | 122,905,678 / 33,222,087.5 / 6.525 | 46.132327 / 54.486144 / 52.683059 | +48.970252 to +54.609929 |
| 64 / drain / reuse | 6,481,425 / 2,871,187.5 / 0.77 | 6,719,952 / 2,920,093.5 / 0.79 | 3.561106 / 1.691864 / 1.925676 | +0.632911 to +2.739726 |
| 64 / post / burst / one | 5,368,679.5 / 1,897,906 / 0.57 | 5,202,001.5 / 1,881,420.5 / 0.575 | -3.099633 / -0.928982 / 0.029735 | -3.508772 to +3.703704 |


The separate A/A paired median table uses the same metric order and units.
It is retained as the measurement control, not subtracted from A/B.

| Population / mode | A/A paired Δ% (I / C / ms) |
| --- | --- |
| 0 / tail | -0.044927 / -0.219968 / -0.515464 |
| 1 / tail | 0.000783 / -0.040379 / -1.490099 |
| 7 / tail | 0.024694 / 0.438432 / 1.290323 |
| 8 / tail | 0.017848 / -0.911115 / 0.641026 |
| 9 / tail | 0.018147 / 0.101011 / -1.162791 |
| 64 / tail | 0.027914 / 0.322888 / -1.047904 |
| 1024 / tail | 0.023592 / -3.120977 / -2.331234 |
| 1 / middle / churn | -0.005082 / 0.094439 / 0.588235 |
| 7 / middle / churn | -0.694881 / -0.840556 / -1.413445 |
| 8 / middle / churn | 0.12088 / -0.813145 / 0 |
| 9 / middle / churn | 0.065054 / 1.010269 / 0 |
| 64 / middle / churn | -0.043865 / 0.502527 / 0.690608 |
| 1024 / middle / churn | -0.098946 / 0.051249 / -0.225089 |
| 7 / retained / index / boundary | -0.047857 / -0.17619 / 1.360544 |
| 2 / cross / threshold | 0.00027 / 0.529608 / -0.796295 |
| 64 / drain / reuse | -0.005446 / 0.752393 / 2.667141 |
| 64 / post / burst / one | 0.015366 / -0.473274 / 1.740315 |


The clearest cost is the two-to-eight transition: instructions rose 46.132327%,
cycles 54.486144%, and task-clock 52.683059%; its paired CPU interval was
+48.970252% to +54.609929% (14 of 14 pairs adverse). Singleton middle-churn
rose 2.906977% in task-clock with a wholly positive interval (+1.730821% to
+4.188181%). The 64-entry drain/reuse control rose 1.925676% (+0.632911% to
+2.739726%). By contrast, the 64- and 1024-entry tail and middle-churn rows
showed large CPU reductions, approximately 73% to 96%. The empty and
singleton tail rows were mixed and their CPU intervals crossed zero;
singleton middle-churn had separate adverse evidence. Do not collapse these
component results into an application-speed claim.

The candidate reports 72 bytes for its inline storage enum versus 24 bytes
for the baseline `Vec`. It also retains a reference key alongside each
indexed entry: the reported 40 bytes per key is a hypothetical inline-byte
lower bound, not measured allocated heap bytes or RSS. The larger-table CPU
wins do not erase the observed transition, drain, and singleton costs.

**Source:** The baseline stores local monitors in an ordered `Vec`. The
candidate's private `LocalMonitorStorage` is either `Small(Vec<Entry>)` or
`Indexed(IndexMap<Ref, Entry>)`, with one authoritative representation and no
shadow table. It promotes at length eight after reserving the map; failed
reservation leaves the Vec authoritative. Indexed replacement removes the
old key with `shift_remove` and inserts the replacement in order. When indexed
storage has at most two entries, it attempts to reserve a Vec and demotes; if
reservation fails, it keeps the indexed table. This reduces repeated scans
while populated, but adds promotion/demotion and ordered-shift costs to
lifecycle transitions. This
entry rejects only the 8/2 policy.

**Reopen when:** A single alternative threshold policy is proposed with
explicit boundary, two-sided conversion, retained-index, drain/reuse, and
post-burst controls. The broader repeated-scan finding remains genuine; this
measurement rejects the 8/2 policy, not keyed storage or every possible
hysteresis policy.
