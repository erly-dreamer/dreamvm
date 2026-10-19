# PG member-list tail cursor

The PG membership-list cursor is the selected production path. In the matched
real host/Fiber consumer, it substantially reduced CPU work for batches of 64,
1,024, and 4,096 members. The single-member control does not establish a CPU
effect. The cursor changes only how the PG list is traversed: the previous
implementation repeatedly extended root-relative head and tail paths, while
the cursor keeps the current same-backing tail and selects each cell's head
and tail at constant path depth. It still visits every cell and PID and keeps
the same result vector. NodeInfo proplist decoding retains its existing
role-path traversal; it was not part of this change.

## Workload and source binding

The maintained `dreamvm-bif-pg` consumer sent real join/leave batches through
`PgHostHandle`, the installed `SelectedPgService`, Scheduler notification
delivery, and a Fiber's ordinary `recv`/PG classification. It checked the
initial membership, notification order, subscription and group identity,
ordered member lists, decoded PID totals, normal Fiber termination, resident
removal, and PgHost shutdown. Empty-batch controls checked that the host emits
no notification. Each fixed row selected through `DREAM_PG_TAIL_ROW` printed
the following checked work receipt:

| Row | Batch | Cycles | Events | Decoded PIDs | Checksum |
| --- | ---: | ---: | ---: | ---: | ---: |
| `single` | 1 | 256 | 512 | 512 | 7,886,077,034,074,449,152 |
| `batch64` | 64 | 16 | 32 | 2,048 | 905,529,925,422,393,104 |
| `batch1024` | 1,024 | 1 | 2 | 2,048 | 135,301 |
| `batch4096` | 4,096 | 1 | 2 | 8,192 | 540,805 |

All eight A/B functional invocations returned status 0, empty stderr, and the
exact expected receipt. A and B were built from the same clean DREAM and Erly
source snapshots and the same lockfile and toolchain. Their full Cargo graphs
each contained 445 artifact records; erasing the one direct
`dreamvm-messaging` selector from B made the graphs identical. Both builds
used the ordinary release profile for product libraries (opt level 3,
debug assertions off, debuginfo 0, overflow checks off). The benchmark target
was built with Cargo's bench profile (`test=true`).

The A command selected the maintained consumer without the candidate selector:

```sh
cargo build --release --locked -p dreamvm-bif-pg --bench selected_pg_fiber_tail_cursor \
  --features selected-pg-fiber-tail-consumer --message-format=json-render-diagnostics
```

B added only
`dreamvm-messaging/selected-metadata-list-tail-cursor` to that feature list.
The measured selector is now deleted; the B PG traversal is the sole
implementation. The exact source, lockfile, toolchain, full build graphs,
functional receipts, and timing records are retained in the external
qualification packet.

| Frozen benchmark executable | Size | SHA-256 |
| --- | ---: | --- |
| A | 77,152,096 bytes | `1bc09ce56ccefcb0c3e5936199f1419854d6106bb1a6812e948469e904640245` |
| B | 77,157,600 bytes | `189e18934f9001b6c73f55972abaa1ed1c49c9167d9a644bb570d600fa626a06` |

## Measurement method

The four rows each retained 30 invocations: two warm and 28 measured, with
seven paired A/A controls and seven interleaved A/B pairs. Across the run,
that is 120 raw records, eight warm invocations, 112 measured invocations,
28 A/A pairs, and 28 A/B pairs, with no exclusions. A/A controls are shown
separately and are not subtracted from A/B results.

The measured executable was pinned to CPU 2. A CPU 6 observer on a different
physical core sampled host state every 250 ms; the phase required a two-second
quiet gate at no more than 10% CPU busy fraction. Quiet-gate busy fractions
were 1.48% (`single`), 1.97% (`batch64`), 3.45% (`batch1024`), and 0.99%
(`batch4096`). No builders or workload CPU-steal ticks were observed; the
largest host-sample gap was 255 ms. Each invocation ran the whole consumer,
including VM/service setup and teardown.

Instructions, cycles, and `perf-task-clock` include the common RSS shim/C
supervisor and the measured executable, but exclude the outer comparator
process. The reported child CPU is the executable's user-plus-system time from
`wait4`; peak RSS is the executable child's whole-command peak. CPU is in
milliseconds, RSS in KiB. The paired effect is the median of individual
`100 * (B/A - 1)` values, not a ratio of arm medians. The 95% interval uses
10,000 bootstrap resamples of the seven paired differences with
`Random(20261018).choices`, reset for each metric and phase; sorted offsets
249 and 9,749 give the endpoints.

## Results

Each cell gives the two arm medians, followed by the paired median percentage
and 95% interval. For A/A, the two values are successive baseline legs. For
A/B, they are baseline A then cursor B.

| A/A control row | Child CPU (ms) | Instructions | Cycles | Peak RSS (KiB) |
| --- | ---: | ---: | ---: | ---: |
| `single` | 109.242→108.840; −2.338% [−3.244,+0.179] | 1,480,297,604→1,478,253,518; −0.828% [−1.098,+0.110] | 608,799,422→605,192,728; −1.151% [−3.285,+0.363] | 51,380→51,336; −0.078% [−0.582,+0.841] |
| `batch64` | 43.071→42.535; −1.244% [−6.622,+0.255] | 577,371,525→572,622,646; −0.799% [−3.033,+0.120] | 261,939,518→259,341,229; −0.992% [−4.473,+0.362] | 54,828→55,208; +0.337% [−0.233,+0.755] |
| `batch1024` | 172.941→173.408; +0.321% [−0.762,+0.808] | 1,610,127,109→1,607,295,824; −0.048% [−0.241,+0.212] | 938,204,791→936,299,043; −0.071% [−1.388,+0.346] | 67,100→66,348; −1.228% [−1.705,+0.424] |
| `batch4096` | 2,267.143→2,268.987; −0.027% [−0.205,+0.191] | 19,476,919,251→19,477,966,701; +0.006% [−0.017,+0.044] | 12,062,488,058→12,067,472,751; +0.070% [+0.016,+0.114] | 124,664→124,160; +1.114% [−1.593,+1.757] |

| A/B comparison row | Child CPU (ms) | Instructions | Cycles | Peak RSS (KiB) |
| --- | ---: | ---: | ---: | ---: |
| `single` | 109.435→109.518; −0.272% [−0.702,+1.562] | 1,480,265,596→1,481,397,755; −0.006% [−0.729,+0.212] | 609,068,519→607,957,632; +0.160% [−0.443,+1.012] | 51,432→51,460; +0.462% [+0.054,+0.970] |
| `batch64` | 42.626→34.390; −19.239% [−19.854,−13.651] | 571,842,354→502,589,156; −12.148% [−12.311,−9.835] | 258,834,503→215,902,701; −16.369% [−17.356,−13.344] | 54,808→55,308; +1.038% [−0.343,+1.397] |
| `batch1024` | 174.811→42.168; −75.862% [−76.391,−74.977] | 1,608,303,636→509,602,960; −68.309% [−68.381,−68.008] | 936,632,684→240,143,352; −74.422% [−74.493,−73.946] | 65,968→66,124; −0.201% [−0.366,+0.455] |
| `batch4096` | 2,266.239→188.280; −91.683% [−91.734,−91.612] | 19,479,863,463→2,000,533,336; −89.732% [−89.736,−89.708] | 12,067,886,251→946,619,298; −92.155% [−92.204,−92.152] | 123,716→125,396; +1.180% [+0.883,+1.827] |

The batch64, batch1024, and batch4096 CPU intervals are below zero. The
single-member CPU interval crosses zero, so that control remains uncertain.
The whole-child peak-RSS increase is positive on `single`
(+0.462% [+.054,+.970]) and `batch4096`
(+1.180% [+.883,+1.827]); the other two RSS intervals cross zero. RSS is a
resource measurement, not an allocation-count or retained-memory result. These
four fixed workloads do not support an application-wide performance claim.
