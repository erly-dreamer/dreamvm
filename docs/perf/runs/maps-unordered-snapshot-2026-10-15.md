# Large unordered map snapshot schedule removal

The selected maps continuation requests a representation-order snapshot for a
large unordered producer. Its existing hash-route and exact-collision sort still
determines every final association. This removes the redundant initial ExactKey
schedule; the canonical cleanup removes the private decision feature and keeps
exactly that measured policy. Ordered/custom-key and small-enumeration paths
retain their original policy. Documentation effect: private implementation and
maintainer evidence; no public API or BEAM-visible behavior change.

The owning normal release libraries use opt3, debug0, `test=false`, with debug
assertions and overflow checks off. Both 379-artifact graphs contain no
`test-observability` feature and normalize identically after removing only the
owning maps decision flag. The frozen executables are 70,139,560 bytes before
and 70,123,504 bytes after. Full identities, source/configuration/environment
bindings, helpers and raw records remain in the external packet:
`/home/dhedlund/dream-slot-1-disk/perf/maps-unordered-snapshot-current-2026-10-15`.

The ordinary source subsequently passed the maps differential (33 probes), all
eight original-root laws, formatter, docs compilation and affected Clippy. Its
normal release executable passed all twelve full-work order replays and matched
all 379 normalized artifacts from the measured candidate. That executable is
70,139,496 bytes; the feature-peer sizes above describe the measured builds.
These later replays add semantic qualification, with no new comparative timing.

Twelve fixed inputs ran on CPU 2 with one symmetric warm pair, seven A/A pairs
and seven interleaved A/B pairs each: 360 successful records. CPU is wait4 child
user plus system time, in milliseconds. User instructions and cycles include
both the wait4 Python wrapper and workload; all 720 usable I/C counters and
360 perf task-clock counters were 100% scheduled. The 720 unused hybrid-PMU
I/C rows were uncounted and excluded. The workload includes runtime/module
construction, the real BEAM map builder and traversals, complete graph checks,
ETF projection, stdout and teardown; it does not isolate the initial sort.

Percentages compare A/B medians; adverse counts are positive paired deltas out
of seven, listed as instructions/cycles/CPU. A/A CPU is its median shift.

| Input | CPU ms A → B | Instructions | Cycles | CPU | A/A CPU | Adverse I/C/CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| mutated-scalar33-list | 72.078 → 51.521 | -23.426% | -25.842% | -28.520% | -0.490% | 0/0/0 |
| mutated-scalar1024-list | 330.811 → 172.549 | -45.291% | -47.065% | -47.841% | -0.072% | 0/0/0 |
| mutated-scalar10000-list | 771.049 → 485.070 | -34.022% | -37.109% | -37.090% | -0.258% | 0/0/0 |
| mutated-scalar1024-next | 353.271 → 196.291 | -41.472% | -43.989% | -44.436% | +0.353% | 0/0/0 |
| mutated-compound1024-list | 588.670 → 228.020 | -61.358% | -60.783% | -61.265% | +0.735% | 0/0/0 |
| mutated-compound1024-next | 599.123 → 244.833 | -59.340% | -59.109% | -59.135% | +0.403% | 0/0/0 |
| bulk-scalar1024-list | 155.531 → 157.097 | -0.005% | +0.385% | +1.007% | -0.022% | 3/6/5 |
| bulk-compound1024-list | 226.535 → 225.658 | -0.043% | +0.027% | -0.387% | +0.434% | 2/4/2 |
| bulk-scalar32-list | 39.600 → 39.302 | -0.002% | -0.281% | -0.753% | -0.400% | 4/2/3 |
| mutated-scalar1024-ordered | 529.653 → 528.381 | -0.005% | +0.025% | -0.240% | -0.621% | 2/2/3 |
| mutated-scalar1024-keys-values | 138.572 → 138.750 | +0.002% | +0.022% | +0.128% | -0.761% | 3/4/5 |
| bulk-empty-list | 13.365 → 13.195 | -0.010% | -1.117% | -1.272% | +0.127% | 2/1/2 |

All six mutated unordered target rows have disjoint full seven-run A/B ranges
for CPU, instructions and cycles, with every pair faster. All six control rows
have overlapping CPU/I/C ranges. In particular, retain bulk-scalar1024 CPU
+1.007% and keys/values CPU +0.128%, each adverse in five pairs; those controls
do not establish a gain. Across rows, A/A median shifts range from −0.761% to
+0.735% CPU, −0.046% to +0.025% instructions, and −0.182% to +1.039% cycles.
These are observed repeatability ranges, not confidence intervals. The packet’s
`resident-query-independent-statistical-audit.json` retains each metric’s full
A/A and A/B min/max and all seven paired deltas.

The compound1024-next row has a real whole-process peak-RSS cost:
59,940 KiB [59,760, 60,460] → 61,908 KiB [60,688, 62,156], +1,968 KiB
(+3.283%), with disjoint ranges and all seven pairs adverse. Its CPU improves
59.135%, instructions 59.340% and cycles 59.109%. The simpler pass removal is
selected with that memory cost explicitly accepted. All other RSS ranges
overlap. No per-map storage or allocation-count attribution, memory saving,
application throughput, concurrent scaling or whole-command wall-time gain
is established.

All 24 reduced and 24 full-work semantic replays passed, followed by exact full
association-order verification on every timed record: 547,710 association
indices checked across 360 outputs. Each real fixture also checks complete
key/value graphs, population and repeated order within its original VM map.
Scalar labels describe keys; values retain their compound graph.

The eight companion laws use the identical committed source/3 builder, its
original live dictionary root and a fresh original resident lease at each stage.
They establish Flat for bulk scalar 0/32/1024 and bulk compound1024, and Hamt
for mutated scalar33/1024/10000 and mutated compound1024, before and after
collection and traversal. The fixture explicitly requests major collection;
the accounting assertion counts all completed collections, not a major-only
counter. Exact same-map to_list/next/zipped keys-values order across collection
is specifically checked for scalar1024 with both builders. No exported/imported
map or synthetic equivalent supplies physical-kind evidence. The advanced
maps differential and pinned OTP execution cover the semantic controls.
