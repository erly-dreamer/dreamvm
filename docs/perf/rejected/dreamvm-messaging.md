# Rejected dreamvm-messaging performance candidates

## Reuse envelope-role scratch storage across selected gen_server calls

**Idea:** The direct `dreamvm-messaging` candidate retained and recycled
`OwnedTermRolePath` scratch across selected gen-server envelope probes. It added
an `EnvelopeRoleScratch` helper and feature-specific `get`, `get_reference`,
`draft`, and `selected_plan` bodies in `selected_delivery.rs`. A guard took
and cleared the path vector for each attempt, then returned the storage on drop.

**Verdict:** Reject this implementation as not worth its added complexity. The
matched maintained consumer shows no established CPU win or loss across these
rows; this does not claim CPU parity. The 4096-call row has a pooled
whole-child peak-RSS reduction; that is credited below, but it does not identify allocation count or
retained scratch storage.

**Evidence and workload (2026-10-19):** The comparison used the maintained
`dreamvm` `gen_server_ping_pong` consumer under ordinary release defaults. A
used the candidate source with the direct feature off; B enabled only
`dreamvm-messaging/selected-envelope-role-scratch-reuse`. The command is
`cargo build --release --locked -p dreamvm --bench gen_server_ping_pong
--message-format=json-render-diagnostics` for A, with
`--features dreamvm-messaging/selected-envelope-role-scratch-reuse` added for
B. Both full Cargo artifact graphs contained 549 records and differed only in
the owning library's selector. The measured source freeze includes the four isolated candidate changes and
the bench/test repairs; A and B share that source, lockfile, and release
profile. The packet records the exact source and toolchain bindings. Frozen peer A is
89,216,120 bytes (SHA-256
`4dbb992ea2eb43262d68b26e3f82b87326d1472c0e096e200ca5f1eca8245a56`); peer B
is 89,228,632 bytes (SHA-256
`5c26963a989f438a21ef9e3d2131c024403afd6db0aac8df7ef52cd50d8e6e66`). The
raw records and build, functional, environment, and peer-binding receipts are
retained under
`/home/dhedlund/audrey/dreamvm/orchestration/messaging-f0002-selected-envelope-role-scratch-reuse-2026-10-19/release-comparison/`.

All six rows passed both functional arms with exact two-line output, status 0,
and empty stderr. Each starts the same VM and native typed service, checks the
fixed final counters, and verifies normal typed-stop completion and drained
scheduler shutdown. Rows are `call-1`, `call-64`, `call-4096`, `cast-64`,
`foreign-cast-64`, and `foreign-info-64`, selected through the
`DREAM_GEN_SERVER_ROW` environment variable (the supervisor takes the row as
its first argument). The measured command includes VM and
service startup and shutdown; it does not isolate envelope parsing.

Seven timing phases retained 210 raw records: 14 warm and 196 measured, with
49 paired A/A controls and 49 paired A/B comparisons, no exclusions. The
pooled `call-4096` summary combines the `confirm-7` block before `initial-7`. Each phase used CPU 2, seven pairs, the fixed row argument, the matched quiet-host
gate, a CPU 6 observer on a different physical core sampled every 250 ms, and
the direct-child wait4 CPU plus peak-RSS collector. Instructions and cycles
count the measured shim/C supervisor plus workload context; they exclude the
outer comparator process. The host was an Intel Core Ultra 9 285HX running x86_64 Linux 7.2.2
(glibc 2.44), with perf 7.2.2. `call-4096` has two seven-pair blocks (N=14); each other row has one (N=7). Reproduce a phase with
`python3 /home/dhedlund/audrey/dreamvm/orchestration/messaging-f0002-selected-envelope-role-scratch-reuse-2026-10-19/release-comparison/run-row.py ROW RUN_ID`,
for example `call-4096 initial-7` and `call-4096 confirm-7`. The runner checks
the frozen source, peer, comparator and collector bindings before and after the
phase and retains full records and host observations. The comparator runs with
`--cpu 2 --reps 7 --peak-rss --task-cpu wait4-total`; wait4 task CPU is the
direct workload child's user+system time. Peak RSS is the whole direct
child's peak across the full command, including setup and shutdown.

AB medians are shown as A→B. Each paired percentage is the median of
`100 * (B/A - 1)` over individual matched pairs. The reported 95% interval is
a paired median bootstrap using 10,000 `Random(20261018).choices` resamples
per metric and phase; sorted elements 249 and 9749 are the endpoints. Units
are instructions, cycles, milliseconds of direct child CPU, and KiB of
whole-child peak RSS.

| Row (AB N) | Instructions | Cycles | Child CPU (ms) | Peak RSS (KiB) |
| --- | --- | --- | --- | --- |
| call-1 (7) | 120.939M→120.950M; +0.040% [−0.123,+0.193] | 77.696M→77.832M; +0.167% [−0.210,+1.090] | 6.387→6.470; +0.697% [−2.597,+3.992] | 49,564→49,392; +0.024% [−0.864,+1.519] |
| call-64 (7) | 173.212M→173.157M; −0.052% [−0.223,+0.073] | 137.038M→136.611M; −0.776% [−1.486,+1.478] | 21.307→21.436; +1.048% [−2.575,+3.417] | 50,128→49,760; −0.418% [−1.465,−0.080] |
| call-4096 (14) | 3,528.944M→3,525.467M; −0.067% [−0.441,+0.136] | 3,845.069M→3,841.120M; +0.251% [−1.126,+1.015] | 945.751→951.833; +0.234% [−1.305,+1.963] | 50,610→49,750; −1.385% [−2.188,−0.373] |
| cast-64 (7) | 145.210M→145.351M; +0.061% [+0.001,+0.167] | 89.896M→90.051M; +0.399% [−0.225,+1.303] | 9.174→9.132; +0.154% [−1.531,+1.243] | 49,888→49,808; −0.863% [−1.163,+0.534] |
| foreign-cast-64 (7) | 143.751M→143.702M; −0.066% [−0.106,+0.090] | 88.945M→89.044M; +0.194% [−0.320,+0.670] | 9.070→9.010; −1.047% [−2.436,+0.912] | 50,176→50,008; −0.959% [−1.628,+0.973] |
| foreign-info-64 (7) | 139.645M→139.810M; +0.115% [+0.021,+0.159] | 86.421M→86.685M; +0.014% [−0.642,+0.783] | 8.730→8.456; −2.623% [−4.639,+1.366] | 50,232→49,388; −2.731% [−3.653,+0.065] |

The A/A controls are separate and are not subtracted from AB. Values below are
first→second control-leg medians followed by the paired change and interval, in
the same units and metric order as above; both legs use the baseline executable.

| Row (AA N) | Instructions | Cycles | Child CPU (ms) | Peak RSS (KiB) |
| --- | --- | --- | --- | --- |
| call-1 (7) | 120.878M→120.866M; −0.014% [−0.066,+0.071] | 77.669M→77.304M; −0.416% [−0.646,+0.072] | 6.415→6.294; −2.302% [−3.732,+0.531] | 50,052→49,960; −0.024% [−1.857,+1.547] |
| call-64 (7) | 173.298M→173.144M; −0.036% [−0.208,+0.304] | 135.597M→136.487M; +0.313% [−0.909,+1.345] | 21.224→21.374; +0.668% [−3.433,+3.697] | 50,664→49,004; −2.037% [−3.535,−0.189] |
| call-4096 (14) | 3,523.030M→3,529.769M; +0.104% [−0.093,+0.337] | 3,813.619M→3,830.701M; +0.427% [−0.840,+1.667] | 941.228→942.155; +0.381% [−0.668,+1.198] | 49,696→50,082; +0.325% [−1.038,+1.518] |
| cast-64 (7) | 145.270M→145.339M; +0.071% [−0.089,+0.146] | 89.567M→90.324M; +0.257% [−0.084,+1.010] | 9.072→9.209; +2.337% [−0.374,+2.919] | 50,020→50,192; +0.186% [−0.672,+0.608] |
| foreign-cast-64 (7) | 143.760M→143.711M; −0.030% [−0.048,+0.073] | 88.978M→89.201M; +0.363% [+0.054,+0.577] | 8.960→9.059; +1.150% [−0.815,+1.322] | 50,536→49,756; −1.140% [−2.301,+1.834] |
| foreign-info-64 (7) | 139.762M→139.776M; +0.024% [−0.084,+0.053] | 86.774M→86.581M; +0.160% [−0.485,+0.561] | 8.619→8.605; −0.197% [−1.251,+1.392] | 49,732→49,940; +0.564% [−1.078,+0.631] |

The pooled 4096-call AB peak-RSS medians were 50,610→49,750 KiB, a paired
−1.385% [−2.188,−0.373]. This whole-child result is a resource observation,
not evidence of fewer allocations or lower retained heap. CPU intervals span
zero on the 4096-call row, and the rows do not establish an overall CPU win or
loss. No application-wide speedup is claimed.

**Source disposition:** The measured candidate has been removed. Its direct
default-off feature, scratch field, helper, ON implementations, and
candidate-only unit test are gone. The original OFF `get`, `get_reference`,
`draft`, and `selected_plan` implementations are restored as the sole path.
Keep the common `gen_server_ping_pong` benchmark, its dependencies, its six
workloads, and its counter/termination checks as the current owning consumer
baseline. The underlying avoidable-work
finding remains open; this rejection is specific to this scratch-storage
implementation.

**Reopen when:** A simpler candidate or a materially different complete
consumer demonstrates a worthwhile, repeatable CPU or resource benefit while
preserving the current publication, refusal, retry, exact-result, and
termination controls.
