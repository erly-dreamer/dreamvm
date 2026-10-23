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
The benchmark was pinned to the selected CPU on an x86-64 system running
x86-64 Linux with glibc 2.44; `perf` was version 7.2.2-1. Counters were
userspace instructions, cycles, and `perf-task-clock` for the benchmark
process, with a separate the selected CPU host observer.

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
`--baseline <A ELF> --candidate <B ELF> --cpu <work-cpus> --reps 7 -- <population> <mode>`.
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

The benchmark ran on Linux x86-64 with
glibc 2.44; `perf` was version 7.2.2-1. It pinned the measured process to
a work core and kept the host observer on a separate core. Counters were userspace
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
with the same row arguments, pinned to the selected CPU, using seven repetitions per
phase. The invocation shape was:

```text
python3 perf-fixed-compare.py --baseline <A ELF> --candidate <B ELF> --cpu <work-cpus> --reps 7 --output <outside-repo-work/result.json> --env TMPDIR=<slot-on-disk-scratch> -- <population> <mode>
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


## Uniform indexed distribution-link set

**Idea:** Replace the per-peer ordered `Vec<(DreamPid, ErlPid)>` in
`DistLinkTable` with an insertion-ordered `IndexSet` of exact local/remote
PID pairs. The index targets repeated membership and position scans, but
makes the indexed representation unconditional even for empty and tiny
tables.

**Verdict:** `slower` for empty lookup and singleton/eight-entry lookup
and steady mutation workloads; reject the uniform-default candidate. The
empty no-op and short cohort-drain rows are uncertain, while the 64- and
1024-entry rows show substantial gains. This is not an application-wide
performance verdict and does not close the broader repeated-scan finding.

**Evidence:** Measured on 2026-10-18 against the then-current ordered-Vec
implementation. Both arms used Cargo default features; the candidate
added only the direct `dreamvm-distribution/indexed-dist-links` feature.
The ordinary artifact graphs each contained 180 artifacts and 158
library/proc-macro records: 118 libraries at opt-level 3, 29 libraries
at opt-level 0, and 11 proc macros at opt-level 0. Production DREAM
libraries were opt-level 3 and `test=false`; test-observability,
fault-injection, and diagnostic features were absent. Erasing the
candidate feature made the complete artifact counters equal across
arms. The benchmark target itself uses the normal bench profile.

The peers were built with:

```text
CARGO_BUILD_JOBS=2 cargo build --release --locked -p dreamvm-distribution --bench dist_link_table --message-format=json
CARGO_BUILD_JOBS=2 cargo build --release --locked -p dreamvm-distribution --bench dist_link_table --features indexed-dist-links --message-format=json
```

The maintained `harness = false` `dist_link_table` consumer ran on an
x86-64 Linux with glibc 2.44;
`perf` was 7.2.2-1. The command was pinned to the selected CPU and a separate host observer
used a separate observer CPU. Each of the 20 rows combines a population of 0, 1, 8, 64, or
1024 with `lookup`, `stable-middle`, `swap-exit`, or `cohort-drain`.
Lookup, stable-middle, and swap-exit run 4096 rounds; cohort-drain
walks the seeded local-owner cohorts once. Setup, seeding, complete
operation checks, expected-order maintenance, final full-order digest,
and output formatting are included in the measured child command. The
controls validate duplicate insertion, hits/misses and transient pairs,
stable removal/reinsertion order, exact exit-message identities and
swap-removal order, and full cohort drain. All 40 arm invocations exited
successfully with empty stderr and exact full expected output; semantic
fields and complete order digests matched. Table size and feature labels
are intentionally arm-specific. This measures the owning public table
consumer, not `PeerConnection`, a network path, or an application.

The fixed comparison used two warm calls followed by seven A/A and seven
interleaved A/B pairs per block. The initial and one extra seven-pair
block were pooled for 13 rows; the other seven rows remain at seven
pairs. This produced 33 blocks, 990 raw records, 924 measured records, 66
warm records, 231 A/A pairs, and 231 A/B pairs. No records were excluded.
A/A is reported
separately and never subtracted from A/B. For A/B, the paired value is
the median of per-pair `100 * (B/A - 1)`; absolute arm medians are shown
alongside it. The CPU interval is a paired 95% percentile bootstrap
from 20,000 resamples with seed 20261018. Instructions and cycles are
userspace counters; task-clock is whole-command milliseconds. Each row
used the fixed comparison command:

```text
python3 perf-fixed-compare.py --baseline <A ELF> --candidate <B ELF> --cpu <work-cpus> --reps 7 --output <outside-repo-work/result.json> --env TMPDIR=<slot-on-disk-scratch> -- <population> <workload>
```

The host observer recorded 69 samples. the selected CPU steal deltas were zero;
CPU PSI `some avg10` stayed at 0.00, one-minute load ranged from 0.08
to 0.39, and observed the selected CPU frequency ranged from 800,000 to
5,369,279 kHz. Sampling was every 250 ms, and short phases usually had
only two samples, so this cannot exclude unobserved activity or attribute
differences causally to host load.

The table gives A/B absolute medians as `instructions / cycles /
task-clock ms`, followed by paired A/B changes and the paired CPU 95%
interval. Negative values favor the IndexSet candidate.

| Population / workload | N pairs | A medians (I / C / ms) | B medians (I / C / ms) | A/B paired Δ% (I / C / ms) | CPU 95% interval |
| --- | ---: | --- | --- | --- | --- |
| 0 / lookup | 14 | 1,671,575 / 1,151,382 / 0.42 | 4,318,257.5 / 1,767,171.5 / 0.55 | +158.337003 / +53.444010 / +28.587635 | +25.000000 to +35.714286 |
| 0 / stable-middle | 14 | 331,282.5 / 441,279 / 0.28 | 331,423 / 444,568 / 0.285 | +0.050892 / +1.199350 / +0.000000 | +0.000000 to +3.703704 |
| 0 / swap-exit | 14 | 331,582.5 / 446,672 / 0.285 | 331,737.5 / 458,566.5 / 0.29 | +0.034356 / +4.481560 / +0.000000 | +0.000000 to +5.357143 |
| 0 / cohort-drain | 14 | 332,609 / 444,322.5 / 0.29 | 332,961.5 / 453,567 / 0.29 | +0.093201 / +2.243875 / +3.390805 | -1.724138 to +6.896552 |
| 1 / lookup | 14 | 3,203,237.5 / 1,680,750.5 / 0.53 | 12,145,754 / 3,393,602.5 / 0.85 | +279.181812 / +102.146708 / +60.744235 | +59.052975 to +63.461538 |
| 1 / stable-middle | 14 | 1,518,820 / 1,248,147 / 0.45 | 4,125,296 / 1,830,257 / 0.55 | +171.608356 / +46.655075 / +23.333333 | +18.750000 to +28.888889 |
| 1 / swap-exit | 14 | 4,607,543 / 3,047,646 / 0.79 | 7,123,673 / 3,634,494 / 0.9 | +54.607795 / +18.701591 / +14.646219 | +10.714286 to +16.883117 |
| 1 / cohort-drain | 14 | 335,133 / 447,249 / 0.285 | 336,566.5 / 461,284 / 0.295 | +0.404471 / +4.090070 / +3.448276 | +0.000000 to +6.896552 |
| 8 / lookup | 14 | 5,711,527.5 / 1,871,530 / 0.56 | 18,633,293.5 / 4,306,775.5 / 1.04 | +226.246142 / +130.301814 / +85.584416 | +80.560777 to +89.090909 |
| 8 / stable-middle | 14 | 3,298,362.5 / 1,371,272.5 / 0.47 | 9,333,757.5 / 2,562,681 / 0.705 | +182.986514 / +86.540949 / +49.468085 | +44.215426 to +54.347826 |
| 8 / swap-exit | 14 | 5,481,631 / 3,111,808 / 0.805 | 9,559,099.5 / 4,077,201 / 1 | +74.384099 / +30.195484 / +23.313761 | +19.277108 to +25.000000 |
| 8 / cohort-drain | 14 | 350,239 / 468,682 / 0.29 | 357,555.5 / 477,026.5 / 0.31 | +2.051822 / +2.261638 / +1.666667 | +0.000000 to +10.344828 |
| 64 / lookup | 7 | 25,262,540 / 8,393,075 / 1.84 | 19,035,726 / 4,571,246 / 1.1 | -24.649293 / -45.904610 / -39.226519 | -43.085106 to -38.121547 |
| 64 / stable-middle | 7 | 17,511,671 / 4,983,314 / 1.18 | 15,712,794 / 3,547,249 / 0.91 | -10.271529 / -27.669203 / -21.929825 | -22.881356 to -16.521739 |
| 64 / swap-exit | 7 | 11,556,222 / 4,586,135 / 1.1 | 9,961,776 / 4,169,029 / 1.03 | -13.795339 / -9.004910 / -8.108108 | -8.695652 to -3.738318 |
| 64 / cohort-drain | 14 | 491,528.5 / 534,976.5 / 0.31 | 511,248.5 / 565,954.5 / 0.325 | +4.059917 / +6.061026 / +4.737903 | +0.000000 to +8.333333 |
| 1024 / lookup | 7 | 368,435,991 / 114,802,907 / 21.87 | 25,865,189 / 7,008,729 / 1.6 | -92.979742 / -93.876955 / -92.645698 | -92.775492 to -92.542844 |
| 1024 / stable-middle | 7 | 267,774,314 / 78,015,895 / 14.94 | 108,946,783 / 27,395,609 / 5.43 | -59.313953 / -64.884580 / -63.654618 | -65.335139 to -57.648631 |
| 1024 / swap-exit | 7 | 123,714,171 / 39,547,222 / 7.9 | 16,790,700 / 6,562,681 / 1.55 | -86.427825 / -83.382028 / -80.303030 | -80.636943 to -80.253165 |
| 1024 / cohort-drain | 7 | 10,892,059 / 4,209,419 / 1.06 | 2,992,409 / 1,977,775 / 0.63 | -72.527483 / -53.129608 / -40.000000 | -42.201835 to -38.679245 |


The separate A/A table uses the same units and reports both labeled
arm medians and paired effects. These calibration pairs are not
subtracted from A/B.

| Population / workload | N pairs | A/A A medians (I / C / ms) | A/A B-labeled medians (I / C / ms) | A/A paired Δ% (I / C / ms) |
| --- | ---: | --- | --- | --- |
| 0 / lookup | 14 | 1,671,664 / 1,163,812 / 0.43 | 1,671,645.5 / 1,142,343 / 0.43 | -0.000269 / -1.276605 / +0.000000 |
| 0 / stable-middle | 14 | 331,264 / 462,510 / 0.3 | 331,231 / 457,581 / 0.305 | -0.035585 / -0.867811 / +0.000000 |
| 0 / swap-exit | 14 | 331,428.5 / 442,325 / 0.28 | 331,349 / 439,314 / 0.28 | -0.001961 / -1.318068 / +0.000000 |
| 0 / cohort-drain | 14 | 332,617 / 436,976.5 / 0.285 | 332,368.5 / 437,254.5 / 0.28 | -0.085837 / -0.053524 / +0.000000 |
| 1 / lookup | 14 | 3,203,280 / 1,669,125.5 / 0.525 | 3,203,194.5 / 1,660,130 / 0.525 | -0.003231 / -0.776129 / +0.000000 |
| 1 / stable-middle | 14 | 1,518,989.5 / 1,256,545.5 / 0.44 | 1,519,132 / 1,246,407.5 / 0.44 | +0.008262 / -0.760769 / +0.000000 |
| 1 / swap-exit | 14 | 4,607,462 / 3,032,475.5 / 0.79 | 4,607,446.5 / 3,034,511.5 / 0.795 | -0.000098 / -0.158795 / -0.602410 |
| 1 / cohort-drain | 14 | 335,096 / 444,186.5 / 0.28 | 334,953.5 / 443,928 / 0.285 | -0.044161 / -0.343445 / +0.000000 |
| 8 / lookup | 14 | 5,711,586 / 1,879,123 / 0.56 | 5,711,739 / 1,871,556.5 / 0.565 | +0.002364 / -0.385888 / +0.877193 |
| 8 / stable-middle | 14 | 3,298,308.5 / 1,356,636 / 0.47 | 3,298,353 / 1,350,090.5 / 0.46 | +0.002213 / -0.660645 / -2.105496 |
| 8 / swap-exit | 14 | 5,481,615.5 / 3,118,047 / 0.81 | 5,481,780.5 / 3,105,727 / 0.815 | +0.001432 / +0.051740 / +1.242284 |
| 8 / cohort-drain | 14 | 350,370 / 459,490 / 0.29 | 350,559 / 456,991.5 / 0.29 | +0.026843 / -0.212913 / -1.666667 |
| 64 / lookup | 7 | 25,262,491 / 8,357,217 / 1.82 | 25,262,626 / 8,355,401 / 1.8 | +0.000586 / +0.313333 / -0.552486 |
| 64 / stable-middle | 7 | 17,511,311 / 4,983,410 / 1.19 | 17,511,527 / 4,998,316 / 1.17 | +0.001159 / +0.230425 / -1.680672 |
| 64 / swap-exit | 7 | 11,556,276 / 4,595,276 / 1.1 | 11,556,239 / 4,569,116 / 1.1 | -0.000320 / -0.474553 / +0.000000 |
| 64 / cohort-drain | 14 | 491,343.5 / 533,228 / 0.315 | 491,437.5 / 528,447 / 0.305 | +0.000405 / -0.539622 / -3.128055 |
| 1024 / lookup | 7 | 368,435,948 / 113,016,196 / 21.87 | 368,436,214 / 112,994,782 / 21.89 | +0.000054 / -0.230324 / +0.045641 |
| 1024 / stable-middle | 7 | 267,774,223 / 77,899,384 / 14.92 | 267,774,189 / 78,005,820 / 14.97 | +0.000064 / +0.397121 / +0.398671 |
| 1024 / swap-exit | 7 | 123,713,894 / 39,422,428 / 7.85 | 123,713,905 / 39,350,346 / 7.88 | +0.000048 / -0.161186 / -0.764331 |
| 1024 / cohort-drain | 7 | 10,891,904 / 4,208,541 / 1.06 | 10,892,068 / 4,210,952 / 1.06 | -0.001570 / +0.103752 / +0.000000 |


The costs are not confined to one operation: empty, singleton, and
eight-entry lookup increased task-clock by 28.587635%, 60.744235%, and
85.584416%, respectively, while the 64- and 1024-entry lookup rows
decreased by 39.226519% and 92.645698%. Stable-middle and swap-exit
follow the same broad small-versus-large split. Cohort-drain is a
separate case: it rose by 1.666667% at eight and 4.737903% at 64, but
fell by 40.000000% at 1024. The empty/singleton cohort drains are short
and their CPU intervals include zero. The component rows do not establish
how often an application has each number of links, so they do not support
an aggregate application-speed claim.

The table reports 24 bytes for the Vec-backed `DistLinkTable` and 72
bytes for the indexed representation: a +48-byte inline increase,
including when empty. The reported 56 logical bytes per link describe
the pair type and are not a measurement of allocated heap, spare
capacity, total memory, or RSS.

**Source:** The baseline stores exact `(local_pid, remote_pid)` pairs in
a Vec. Insert is idempotent by a linear exact-pair scan;
`try_reserve_insert` checks membership then reserves before
`insert_prepared` publishes, preserving the existing refusal boundary.
`remove` and `remove_local` use stable `retain`; `take_exit` finds the
pair and uses `swap_remove`, so the last entry fills the removed slot.
The candidate uses an `IndexSet` and a borrowed `LinkPairRef` whose hash
stream matches the stored tuple and whose equality checks both canonical
PID identities. Its `try_reserve_insert` uses `IndexSet::try_reserve(1)`
before the caller publishes the relation; the feature-selected reserve error
is still returned before publication. `insert_prepared` rechecks for a
duplicate before inserting. `remove` uses `shift_remove` for stable unlink,
`remove_local` uses `retain`, and `take_exit` uses `swap_take` to preserve
the baseline swap-removal order. The ordinary functional run did not inject
allocator reservation failure, so this refusal contract is established by
source inspection, not a fault-injection result. The named table controls
are `lookup`, `stable-middle`, `swap-exit`, and `cohort-drain`; the focused
source ordering control is
`link_table_preserves_stable_and_swap_removal_order`. The default
implementation remains Vec-backed and this private candidate has no facade
forwarding.

**Reopen when:** A separately reviewed bounded small-table policy is
ready with explicit empty/singleton and tiny-table controls, a real
small-to-large transition, large-cohort work, and drain/reuse behavior.
That candidate must preserve exact pair identity, reserve-before-publish
refusal, stable unlink/local-retirement order, and swap-exit order; it
must price its own representation and transition costs. This entry
rejects the uniform IndexSet default, not the broader repeated-scan
finding or every future policy.

## 32/2 distribution-link set with standard hasher

**Idea:** Keep each peer's exact `(DreamPid, ErlPid)` links in an ordered
`Vec` and best-effort promote at 32 or more entries to an insertion-ordered
standard-hasher `IndexSet`; best-effort demote at two or fewer. A failed
reservation retains the current representation. Sizes 3 through 31 are
history-dependent, and reservation failure can also leave a Vec at 32 or
more or an IndexSet at two or fewer. This tests the 32/2 hysteresis policy on
the same repeated link-table scans as the uniform-index comparison above.

**Verdict:** `slower` on the confirmed empty/small lookup rows and the named
mutation and conversion rows below; reject this standard-hasher 32/2 policy
as the default. The 64- and 1024-entry lookup, stable-middle, and swap-exit
rows improve substantially. Several short no-op and cohort-drain rows remain
uncertain, so the result does not say that every sparse workload is slower.
These component workloads have no observed application population mix, and
neither side supports an aggregate application-speed claim. The broader
repeated-scan finding remains open.

**Evidence:** Measured on 2026-10-18 against the then-current Vec-backed
`DistLinkTable`. Both release peers used Cargo defaults; the candidate added
only the direct `dreamvm-distribution/indexed-dist-links` feature. The
`harness = false` `dist_link_table` bench was built at opt-level 3, with
debug info, assertions, and overflow checks off; its bench profile has
test=true. Full compiler-artifact graphs and copied executables were bound to
the same source and dependency checkout; removing the candidate feature made
the graphs equal. The candidate changes the table's standard `IndexSet`
representation, not the hasher to `FxBuildHasher`.

Each arm produced 158 library and proc-macro artifact records (29 `lib`
opt-level 0, 118 `lib` opt-level 3, and 11 `proc-macro` opt-level 0); the
full artifact graphs matched after erasing only the owning candidate feature.
Production DREAM libraries used the ordinary opt-level 3, tests-off profile,
with observer, fault, diagnostic, and acceptance features absent. Across 135
monitor samples, one-minute load ranged from 0.12 to 0.51, no builder processes
were observed, and the selected CPU steal deltas were zero. The observer sampled every
250 ms and captured only two samples in most short phases, so it cannot rule
out activity between samples.

The peers were built with:

```text
CARGO_BUILD_JOBS=2 cargo build --release --locked -p dreamvm-distribution --bench dist_link_table --message-format=json
CARGO_BUILD_JOBS=2 cargo build --release --locked -p dreamvm-distribution --bench dist_link_table --features indexed-dist-links --message-format=json
```

The 36-row matrix keeps the original populations 0, 1, 8, 64, and 1024 for
`lookup`, `stable-middle`, `swap-exit`, and `cohort-drain`; adds populations
31, 32, and 33 for those same four workloads; and adds
`32-retained-index-31`, `2-threshold-cross`, `64-post-burst-one`, and
`64-drain-reuse`. Each row passed both-arm functional validation with exact
stdout, empty stderr, and successful exit status. Logical contents and the
complete order digest matched across arms; `table_size_bytes` and feature
labels are intentionally arm-specific. The table consumer validates exact
PID-pair identity, idempotent insert, lookup/miss behavior, stable removals,
swap-exit order, and full drain. It is a whole-command owning-table workload,
not a network or node benchmark.

For `lookup`, `stable-middle`, and `swap-exit`, ordinary rows perform 4096
rounds. `cohort-drain` consumes the seeded owner cohort. The policy controls
use 4096 rounds: `32-retained-index-31` ends at 31 after exercising an
indexed table retained below the promotion point; `2-threshold-cross`
repeatedly grows from two to 32 and removes back to two, with 118,784
interior removals; `64-post-burst-one` leaves one link after a populated
burst; and `64-drain-reuse` drains and reuses the table. Setup, seeding,
operations, reference-oracle updates, assertions, final order validation,
and output formatting are all included in the measured invocation.

The fixed comparison used two warm calls and seven A/A plus seven interleaved
A/B pairs per block. Twenty-nine rows received an extra seven-pair block;
seven rows retained one block. This produced 65 blocks, 1,950 raw records,
1,820 measured records, 130 warm records, 455 A/A pairs, and 455 A/B pairs.
No records were excluded. A/A is reported separately and never subtracted
from A/B. A/B paired values are medians of each pair's `100 * (B/A - 1)`;
absolute arm medians are also shown. CPU intervals are paired 95% percentile
bootstrap intervals from 20,000 resamples with seed 20261018. Instructions
and cycles are userspace counters; task-clock is whole-command milliseconds.
The command was pinned to the selected CPU on an x86-64 system running
x86-64 Linux with glibc 2.44; `perf` was version 7.2.2-1, and
a separate host observer used a separate CPU. These measurements do not establish a
causal host-load explanation.

Each row used the fixed comparator in this form:

```text
python3 perf-fixed-compare.py --baseline <A ELF> --candidate <B ELF> --cpu <work-cpus> --reps 7 --output <outside-repo-work/result.json> --env TMPDIR=<slot-on-disk-scratch> -- <population> <workload>
```

The tables report absolute arm medians as `instructions / cycles /
task-clock milliseconds`, then paired A/B percent changes in the same metric
order. A negative percentage favors the candidate. The CPU interval is for
task-clock.

| Row | N pairs | A medians (I / C / ms) | B medians (I / C / ms) | A/B paired Δ% (I / C / ms) | CPU 95% interval |
| --- | ---: | --- | --- | --- | --- |
| `cpu-0-lookup` | 14 | 1,672,234.5 / 1,155,635 / 0.43 | 2,270,107.5 / 1,235,116 / 0.46 | +35.759224 / +7.067962 / +6.897463 | +4.761905 to +7.059801 |
| `cpu-0-stable-middle` | 14 | 331,903.5 / 447,433.5 / 0.285 | 331,726.5 / 460,568 / 0.3 | -0.025753 / +3.026492 / +3.509852 | -3.333333 to +7.142857 |
| `cpu-0-swap-exit` | 14 | 332,022.5 / 447,444 / 0.29 | 331,916 / 458,844 / 0.29 | -0.040191 / +3.320327 / +0.000000 | -1.724138 to +3.571429 |
| `cpu-0-cohort-drain` | 14 | 333,240 / 446,169.5 / 0.28 | 333,204 / 465,529 / 0.29 | +0.007219 / +5.054830 / +3.509852 | +0.000000 to +3.571429 |
| `cpu-1-lookup` | 14 | 3,203,619 / 1,647,954.5 / 0.515 | 3,719,974 / 1,706,445 / 0.54 | +16.120917 / +3.541654 / +4.845400 | +2.884615 to +7.692308 |
| `cpu-1-stable-middle` | 14 | 1,544,097.5 / 1,264,458 / 0.45 | 2,055,903 / 1,359,139 / 0.47 | +33.149158 / +7.432701 / +4.494949 | +2.222222 to +6.818182 |
| `cpu-1-swap-exit` | 14 | 4,620,126.5 / 3,064,978 / 0.785 | 4,792,374.5 / 3,078,532.5 / 0.795 | +3.730825 / +0.655265 / +1.273937 | -1.234568 to +2.597403 |
| `cpu-1-cohort-drain` | 14 | 335,560 / 456,639.5 / 0.29 | 335,755.5 / 473,244.5 / 0.295 | +0.065134 / +3.693288 / +0.000000 | +0.000000 to +3.571429 |
| `cpu-8-lookup` | 14 | 5,711,963.5 / 1,867,763.5 / 0.56 | 6,199,741.5 / 1,944,004 / 0.58 | +8.540236 / +4.165064 / +3.540670 | +1.770050 to +6.481481 |
| `cpu-8-stable-middle` | 14 | 3,323,242 / 1,364,538 / 0.47 | 3,512,205 / 1,418,508 / 0.48 | +5.682603 / +3.596663 / +2.173913 | +0.000000 to +5.434783 |
| `cpu-8-swap-exit` | 14 | 5,494,569.5 / 3,116,474 / 0.81 | 5,679,046.5 / 3,144,346.5 / 0.815 | +3.359341 / +0.775874 / +1.859756 | +0.000000 to +3.773734 |
| `cpu-8-cohort-drain` | 14 | 351,106.5 / 475,203 / 0.295 | 351,578 / 483,703.5 / 0.29 | +0.140311 / -0.102312 / -1.428571 | -3.448276 to +0.000000 |
| `cpu-64-lookup` | 7 | 25,263,145 / 8,408,941 / 1.79 | 19,620,405 / 4,564,305 / 1.08 | -22.336257 / -45.879494 / -40.109890 | -40.449438 to -39.664804 |
| `cpu-64-stable-middle` | 7 | 17,536,729 / 5,010,227 / 1.16 | 16,022,870 / 3,604,435 / 0.89 | -8.632260 / -28.058449 / -23.275862 | -24.137931 to -21.951220 |
| `cpu-64-swap-exit` | 7 | 11,569,267 / 4,574,274 / 1.08 | 10,182,203 / 4,097,989 / 0.99 | -11.988702 / -10.036530 / -9.174312 | -12.612613 to -3.773585 |
| `cpu-64-cohort-drain` | 14 | 493,836 / 536,286 / 0.31 | 521,706 / 573,066 / 0.32 | +5.668176 / +7.278950 / +3.279570 | -1.562500 to +6.666667 |
| `cpu-1024-lookup` | 7 | 368,436,756 / 112,951,166 / 21.58 | 26,463,586 / 7,050,340 / 1.6 | -92.817320 / -93.740356 / -92.519869 | -92.632067 to -92.304104 |
| `cpu-1024-stable-middle` | 7 | 267,799,151 / 78,223,477 / 15.01 | 109,291,332 / 29,931,764 / 5.92 | -59.189112 / -61.648735 / -61.231172 | -64.725569 to -58.310992 |
| `cpu-1024-swap-exit` | 7 | 123,726,741 / 39,493,448 / 7.72 | 17,026,022 / 6,579,273 / 1.51 | -86.239012 / -83.377499 / -80.415045 | -80.598958 to -80.181347 |
| `cpu-1024-cohort-drain` | 7 | 10,923,826 / 4,234,016 / 1.06 | 3,052,317 / 2,004,656 / 0.66 | -72.058445 / -52.649534 / -37.735849 | -39.622642 to -36.111111 |
| `cpu-31-lookup` | 14 | 13,581,921.5 / 4,260,157 / 1.01 | 19,383,143 / 4,504,722 / 1.06 | +42.712039 / +5.863243 / +3.980198 | +2.884615 to +7.975248 |
| `cpu-31-stable-middle` | 14 | 9,236,264 / 2,721,069.5 / 0.73 | 8,247,254.5 / 2,613,747.5 / 0.715 | -10.707487 / -4.033877 / -4.110360 | -5.337129 to -1.388889 |
| `cpu-31-swap-exit` | 14 | 7,920,543.5 / 3,446,721.5 / 0.87 | 8,105,977.5 / 3,451,909 / 0.875 | +2.340824 / +0.049229 / +1.142894 | -2.853971 to +1.162791 |
| `cpu-31-cohort-drain` | 14 | 405,975 / 498,969 / 0.3 | 407,830 / 512,630.5 / 0.3 | +0.422358 / +2.648639 / +3.279570 | -3.279570 to +3.448276 |
| `cpu-32-lookup` | 14 | 14,084,652 / 4,402,241.5 / 1.055 | 19,391,070 / 4,497,625.5 / 1.06 | +37.676115 / +2.485095 / +0.000000 | +0.000000 to +1.442308 |
| `cpu-32-stable-middle` | 14 | 9,455,320 / 2,783,317.5 / 0.73 | 12,507,608.5 / 2,979,443 / 0.785 | +32.279063 / +8.968003 / +6.849315 | +3.444444 to +10.350076 |
| `cpu-32-swap-exit` | 14 | 8,091,437.5 / 3,487,461 / 0.885 | 9,953,124.5 / 4,085,138.5 / 1 | +23.009017 / +16.734628 / +12.501614 | +8.827638 to +13.793103 |
| `cpu-32-cohort-drain` | 14 | 408,589 / 503,315.5 / 0.295 | 433,775 / 530,459.5 / 0.31 | +6.174074 / +5.028210 / +1.724138 | +0.000000 to +6.896552 |
| `cpu-33-lookup` | 14 | 14,365,711.5 / 4,478,832 / 1.06 | 19,398,378.5 / 4,601,903 / 1.105 | +35.030541 / +2.777622 / +3.722149 | +1.851852 to +5.238095 |
| `cpu-33-stable-middle` | 14 | 9,727,077 / 2,933,148.5 / 0.785 | 12,674,513 / 3,010,613.5 / 0.81 | +30.299418 / +2.699748 / +3.173701 | +2.352941 to +5.617978 |
| `cpu-33-swap-exit` | 14 | 8,209,112.5 / 3,508,310.5 / 0.88 | 9,960,200 / 4,086,703.5 / 0.98 | +21.332067 / +16.553271 / +11.939817 | +8.391608 to +13.953488 |
| `cpu-33-cohort-drain` | 14 | 409,112.5 / 515,337 / 0.31 | 435,750.5 / 551,077 / 0.325 | +6.484734 / +6.918059 / +3.337041 | -3.041475 to +13.333333 |
| `cpu-32-retained-index-31` | 14 | 3,737,258.5 / 1,431,280.5 / 0.485 | 5,575,258.5 / 1,374,159 / 0.47 | +49.178728 / -4.875505 / -2.062075 | -5.973813 to +0.000000 |
| `cpu-2-threshold-cross` | 14 | 160,881,338 / 63,186,951.5 / 12.17 | 378,348,294 / 103,757,906 / 19.86 | +135.172481 / +63.445923 / +62.197761 | +61.276949 to +64.297659 |
| `cpu-64-post-burst-one` | 14 | 1,135,904.5 / 639,181.5 / 0.325 | 1,218,373.5 / 642,629 / 0.33 | +7.265028 / +0.745647 / +1.470588 | -1.515152 to +3.125000 |
| `cpu-64-drain-reuse` | 14 | 1,804,901 / 1,246,246 / 0.44 | 2,389,821.5 / 1,348,743.5 / 0.48 | +32.405783 / +8.332050 / +8.989899 | +4.545455 to +9.302326 |


The separate A/A control results are paired medians, shown in the same metric
order and units. They are not subtracted from A/B.

| Row | N pairs | A/A paired Δ% (I / C / ms) |
| --- | ---: | --- |
| `cpu-0-lookup` | 14 | +0.009120 / -0.517798 / +0.000000 |
| `cpu-0-stable-middle` | 14 | -0.023233 / +0.263516 / +0.000000 |
| `cpu-0-swap-exit` | 14 | +0.019141 / +0.239064 / +0.000000 |
| `cpu-0-cohort-drain` | 14 | +0.017411 / -0.274987 / +0.000000 |
| `cpu-1-lookup` | 14 | +0.006087 / +0.614484 / +0.000000 |
| `cpu-1-stable-middle` | 14 | -0.011430 / +0.712605 / +0.000000 |
| `cpu-1-swap-exit` | 14 | -0.000530 / -0.366616 / +0.000000 |
| `cpu-1-cohort-drain` | 14 | -0.003875 / -0.474805 / -3.448276 |
| `cpu-8-lookup` | 14 | -0.003948 / +0.256362 / +0.000000 |
| `cpu-8-stable-middle` | 14 | -0.000783 / -0.822393 / +1.063830 |
| `cpu-8-swap-exit` | 14 | -0.002466 / +0.026238 / +0.000000 |
| `cpu-8-cohort-drain` | 14 | +0.007684 / -0.416852 / +0.000000 |
| `cpu-64-lookup` | 7 | -0.001223 / -0.184844 / -1.098901 |
| `cpu-64-stable-middle` | 7 | -0.000160 / +1.547921 / +0.000000 |
| `cpu-64-swap-exit` | 7 | +0.002550 / -0.442821 / -0.900901 |
| `cpu-64-cohort-drain` | 14 | -0.011644 / -0.406907 / +1.666667 |
| `cpu-1024-lookup` | 7 | +0.000101 / -0.009836 / -0.276625 |
| `cpu-1024-stable-middle` | 7 | -0.000054 / +0.564151 / +0.526662 |
| `cpu-1024-swap-exit` | 7 | +0.000401 / -0.573760 / -0.760456 |
| `cpu-1024-cohort-drain` | 7 | -0.000220 / +0.335901 / +0.877193 |
| `cpu-31-lookup` | 14 | -0.000044 / -0.014638 / +0.000000 |
| `cpu-31-stable-middle` | 14 | -0.000254 / +0.083882 / +1.398670 |
| `cpu-31-swap-exit` | 14 | +0.001585 / +0.618604 / +0.000000 |
| `cpu-31-cohort-drain` | 14 | -0.002954 / +0.210827 / +1.724138 |
| `cpu-32-lookup` | 14 | -0.000355 / -0.104777 / +0.000000 |
| `cpu-32-stable-middle` | 14 | -0.000328 / +0.241665 / +0.000000 |
| `cpu-32-swap-exit` | 14 | +0.001199 / +0.218928 / +0.574713 |
| `cpu-32-cohort-drain` | 14 | +0.005627 / +0.518338 / +0.000000 |
| `cpu-33-lookup` | 14 | +0.000000 / -0.044120 / -0.934579 |
| `cpu-33-stable-middle` | 14 | -0.001285 / -0.031401 / +1.342342 |
| `cpu-33-swap-exit` | 14 | -0.000938 / -0.358463 / +0.000000 |
| `cpu-33-cohort-drain` | 14 | -0.067217 / +0.543055 / +0.000000 |
| `cpu-32-retained-index-31` | 14 | -0.002422 / -0.340826 / +0.000000 |
| `cpu-2-threshold-cross` | 14 | -0.000023 / -0.078047 / -0.411198 |
| `cpu-64-post-burst-one` | 14 | -0.023151 / -0.457516 / +0.000000 |
| `cpu-64-drain-reuse` | 14 | -0.001551 / +0.225021 / +1.136364 |


The empty, one-, eight-, 31-, and 33-entry lookup rows have confirmed CPU
increases. The one-, 32-, and 33-entry stable-middle rows, the 32- and
33-entry swap-exit rows, and 64-entry drain/reuse also have positive CPU
intervals. The two-to-32 conversion is the clearest policy cost: instructions rose
135.172481%, cycles 63.445923%, and CPU 62.197761%, with a CPU interval of
+61.276949% to +64.297659% and all 14 pairs adverse. The 64-entry drain/reuse
control rose 8.989899% in CPU; its interval was +4.545455% to +9.302326%.
At population 32, stable-middle rose 6.849315% and swap-exit 12.501614% in
CPU; their intervals were +3.444444% to +10.350076% and +8.827638% to
+13.793103%. The 33-entry lookup, stable-middle, and swap-exit rows rose
3.722149%, 3.173701%, and 11.939817% in CPU, each with a positive interval.
The 64- and 1024-entry lookup, stable-middle, and swap-exit rows improved by
about 9% to 93% in CPU. Empty no-op, short cohort-drain, and post-burst rows
have mixed or short-duration evidence; their intervals are left as measured
and are not generalized. The separate A/A table is retained as a calibration
control, not used as a correction.

The measured table reports 24 bytes for the Vec-backed representation and
72 bytes for the hybrid enum, a +48-byte inline increase. This is the table
value reported by the consumer; it is not allocated-heap size, RSS, or an
allocation-count measurement. No RSS comparison was run for this policy.

**Source:** The baseline stores ordered `(DreamPid, ErlPid)` pairs in a
`Vec`. The candidate uses one authoritative
`Small(Vec<(DreamPid, ErlPid)>)` or
`Indexed(IndexSet<(DreamPid, ErlPid)>)` representation. It promotes at 32
only after reservation succeeds; failed reservation leaves the Vec in place.
It attempts to demote at most two after reserving vector capacity; a failed
reservation leaves the indexed set authoritative. It uses the standard
`IndexSet` hasher. The candidate preserves exact pair identity, insertion
order, stable unlink order, swap-exit order, and reserve-before-publication
refusal ordering. The table controls cover empty through large lookup,
stable-middle removal, swap-exit, full cohort drain, retained indexed state
at 31, repeated 2-to-32 conversion, post-burst sparse state, and drain/reuse.

**Reopen when:** One separately measured hasher choice is proposed for this
same bounded 32/2 policy, using the workspace's trusted internal `FxBuildHasher`
choice and the same small, transition, populated, retained-index, drain/reuse,
and post-burst controls. Do not use this result to start a threshold grid.
This entry rejects the standard-hasher 32/2 policy; it does not reject the
broader repeated-scan finding or claim that every indexed policy is slower.
