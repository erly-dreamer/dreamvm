# Unconditional pending FIFO deque comparison

The first deque shape is rejected for small-queue costs. Real deferred service
at 64 entries costs 13.536%/13.709% more CPU for one/four owners, with A/A
+0.271%/+0.294%. Singleton completion costs +4.268%/+3.988%. Large deferred
10000-entry cohorts improve 81.726%/81.280% CPU, but those gains do not erase
the common-path costs. This does not reject another concrete FIFO shape.

The owning [rejection entry](../rejected/dreamvm-sched.md#unconditional-vecdeque-rotation-for-pending-resident-fifos)
contains the source sketch, replay inputs and reopening condition. The
[index](sched-pending-fifo-unconditional-2026-10-15.json) binds all fifty rows
to exact source/feature/binary identities. The immutable
[raw packet](sched-pending-fifo-unconditional-2026-10-15.json.zst) embeds samples,
host snapshots, source snapshots, builds, smoke output and unit controls.
Binary executables remain on disk under the recorded identities; recovering
the frozen source/input snapshot is required before rebuilding this shape.

Normal-library decision builds use the default BEAM features plus the same
private bench entry, with System allocation, opt-level 3, cfg(test) false and
no optional observers. Only the candidate enables the private container flag.
The unit binaries retain an existing validation counter and provide no timing
evidence. Each pinned final worker owns an independent kernel and real bare
residents. These are actual Service and primitive-index consumers, not a
shared-VM application or bytecode-throughput measurement.

CPU is wait4 child user+system time; userspace instruction/cycle counts include
the common launcher. Each row has seven alternating A/A and seven interleaved
A/B pairs after symmetric warmups. No builds or reviewer CPU work ran during
timing; CPUs2-5 were approximately 1% busy in the pre-run sample. Governors,
background host processes and per-sample CPU statistics are recorded, rather
than inferred constant frequency or perfect quiet. PMU scheduling is validated
by the runner. Whole-command setup, assertions and destruction are included.

All four peers passed fifty smoke rows with matching work digests. The unit
FIFO/deadline guard passed. An additional candidate release unit invocation
reported 465 passes, three failures and two ignored tests: a debug-assertion
expectation fails on both frozen release peers; two lifecycle failures pass
isolated on both. Those controls are preserved, not called a green entire
unit run. Debug tests and production-selection qualification remain required
for any retained revision; no whole-suite sweep was run.

The deque header grows from 72 to 80 bytes per index, or 48 bytes across six
indices. Requested order capacity and membership capacity remain stable within
each workload. Peak process RSS is separately retained with its noise controls;
these header and capacity observations do not establish usable-byte or RSS
savings. Custody transfers actual index storage but is not the full pending_pids
consumer. Constructed eligibility prefixes do not replay physical migration.

Median deltas below are relative to Vec; positive is worse. Ranges, absolute
medians, peak RSS and all raw samples are in the index and packet.

| Work | Population per owner | Prefix | Owners | Instructions % | Cycles % | CPU % | A/A cycles % | A/A CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| deferred | 0 | 0 | 1 | -7.569 | -1.889 | -2.561 | +0.756 | +0.600 |
| deferred | 0 | 0 | 4 | -9.465 | -2.779 | -3.069 | +0.014 | +0.031 |
| deferred | 1 | 0 | 1 | +20.772 | +26.939 | +34.366 | +0.037 | +0.115 |
| deferred | 1 | 0 | 4 | +23.963 | +33.110 | +35.060 | -0.010 | -0.109 |
| deferred | 64 | 0 | 1 | -9.409 | +9.527 | +13.536 | +0.005 | +0.271 |
| deferred | 64 | 0 | 4 | -11.072 | +12.222 | +13.709 | -0.097 | +0.294 |
| deferred | 1024 | 0 | 1 | -67.408 | -44.411 | -55.048 | +0.095 | +0.278 |
| deferred | 1024 | 0 | 4 | -73.820 | -54.419 | -56.517 | +0.027 | -0.035 |
| deferred | 10000 | 0 | 1 | -82.639 | -80.351 | -81.726 | +0.178 | +0.232 |
| deferred | 10000 | 0 | 4 | -84.745 | -82.712 | -81.280 | -0.003 | -0.131 |
| due | 0 | 0 | 1 | +1.253 | +2.548 | +5.473 | +0.282 | -0.284 |
| due | 0 | 0 | 4 | +1.557 | +2.721 | +3.538 | -0.159 | +1.996 |
| due | 1 | 0 | 1 | +1.322 | +3.529 | +4.268 | +0.170 | -0.061 |
| due | 1 | 0 | 4 | +1.446 | +3.489 | +3.988 | -0.118 | -0.077 |
| due | 64 | 0 | 1 | -4.232 | +0.558 | +0.891 | -0.106 | +0.115 |
| due | 64 | 0 | 4 | -4.540 | +0.434 | +0.545 | +0.286 | +0.126 |
| due | 1024 | 0 | 1 | -43.696 | -24.769 | -29.196 | -0.065 | +0.312 |
| due | 1024 | 0 | 4 | -46.797 | -28.795 | -29.425 | -0.034 | +0.201 |
| due | 10000 | 0 | 1 | -82.402 | -71.374 | -72.817 | -0.149 | +0.167 |
| due | 10000 | 0 | 4 | -83.811 | -73.576 | -72.212 | -0.136 | -0.195 |
| rotate | 1 | 0 | 1 | +107.706 | +133.836 | +208.862 | -0.210 | -0.571 |
| rotate | 1 | 0 | 4 | +120.295 | +194.383 | +221.844 | +0.142 | +0.204 |
| rotate | 1024 | 0 | 1 | -76.846 | -58.919 | -77.129 | -0.211 | -0.331 |
| rotate | 1024 | 0 | 4 | -85.177 | -74.473 | -78.677 | +0.030 | -0.477 |
| rotate | 10000 | 0 | 1 | -84.157 | -81.965 | -83.441 | +0.048 | +0.330 |
| rotate | 10000 | 0 | 4 | -86.340 | -84.332 | -82.945 | -0.027 | -0.242 |
| restore | 1 | 0 | 1 | +2.617 | +1.784 | +2.554 | -2.383 | -3.318 |
| restore | 1 | 0 | 4 | +2.799 | +2.311 | +2.726 | -0.684 | -0.493 |
| restore | 1024 | 0 | 1 | -92.617 | -84.235 | -91.957 | -0.211 | +0.181 |
| restore | 1024 | 0 | 4 | -95.183 | -91.165 | -92.606 | +0.051 | +0.259 |
| restore | 10000 | 0 | 1 | -94.605 | -90.654 | -91.513 | -0.126 | -0.813 |
| restore | 10000 | 0 | 4 | -95.412 | -92.008 | -91.188 | +0.127 | +0.032 |
| cancel | 1 | 0 | 1 | +6.579 | +3.070 | +4.238 | -0.483 | -0.341 |
| cancel | 1 | 0 | 4 | +7.026 | +3.004 | +3.254 | -0.596 | -1.056 |
| cancel | 1024 | 0 | 1 | -87.472 | -77.110 | -86.063 | +0.089 | -0.213 |
| cancel | 1024 | 0 | 4 | -90.558 | -84.921 | -86.608 | +0.069 | -0.005 |
| custody | 1 | 0 | 1 | +20.370 | +7.944 | +12.136 | -0.068 | +0.076 |
| custody | 1 | 0 | 4 | +22.457 | +12.015 | +13.187 | -0.011 | +0.199 |
| custody | 1024 | 0 | 1 | +1.895 | -0.687 | -1.320 | -1.161 | -1.203 |
| custody | 1024 | 0 | 4 | +2.328 | -0.834 | -1.599 | +1.366 | +1.296 |
| deferred | 64 | 3 | 1 | -4.905 | +12.830 | +17.867 | +0.030 | -0.161 |
| deferred | 64 | 3 | 4 | -5.681 | +16.601 | +18.231 | +0.002 | -0.164 |
| deferred | 1024 | 3 | 1 | -63.681 | -43.397 | -53.633 | +0.289 | +0.024 |
| deferred | 1024 | 3 | 4 | -69.560 | -52.788 | -54.996 | -0.052 | +0.057 |
| deferred | 64 | 64 | 1 | -0.480 | -0.115 | -1.581 | -0.091 | +1.636 |
| rotate | 64 | 3 | 1 | -13.913 | -5.476 | -10.905 | +0.154 | -0.764 |
| rotate | 64 | 3 | 4 | -18.638 | -9.904 | -14.340 | +0.113 | +0.225 |
| rotate | 1024 | 3 | 1 | -73.401 | -55.613 | -72.802 | -0.172 | +0.460 |
| rotate | 1024 | 3 | 4 | -81.247 | -70.645 | -74.327 | +0.069 | -0.176 |
| rotate | 64 | 64 | 1 | -1.017 | -1.820 | -3.223 | -0.143 | -0.096 |
