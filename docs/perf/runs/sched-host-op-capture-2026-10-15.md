# Materialize scheduler host senders only when used

Select the scope-local lazy sender capture. Ordinary BEAM drive entry retains its original PID-directory snapshot and borrows the unchanged wiring; the first actual Port, ETS or monitor consumer constructs the same checked sender. One scope-local OnceCell shares that sender during the original lease. No resident field, persistent cache or second ingress authority is added. The experiment selector and duplicate eager body are deleted from ordinary source.

Ordinary-source replay reduces empty-drive child CPU 75.880% with one owner and 64.927% with four, cycles 72.496% and 64.462%, and instructions 47.216% and 47.189%. Peer ranges are disjoint. Initial feature-peer CPU reductions were 75.747% and 71.914%; four-owner contention varies. The empty row measures the actual private drive helper, not whole scheduler service or application throughput.

Compute and real-effect CPU ranges overlap in both campaigns; their cycle ranges overlap in ordinary replay. Single-owner compute changes from an initial CPU reduction of 1.327% to a replay increase of 0.416%; no attributed compute, effect or application-throughput improvement follows. Monitor-one instructions increase 0.198% in replay, consistent with the positive-use materialization cost. Fewer instructions alone do not establish a speed improvement.

The active scope grows 440→496 bytes (+56); the borrowed capture is 56 bytes and capture plus cell is 128 bytes versus the original 72-byte owning sender. This is active stack scope, not retained per-process storage. First materialization adds one directory Arc retain/release pair because the exact captured snapshot remains owned by the scope. The ordinary ELF file grows 58140784→58148048 bytes (+7264); text +3360, data +72, BSS +696, total allocated sections +4128 bytes. The initial feature peer instead reduced the ELF file by 240 and sections by 4076 bytes; the ordinary-source footprint governs selection.

Replay peak-RSS median differences span −576 to +176 KiB; every peer range overlaps. Initial median differences span −60 to +284 KiB, also with overlapping ranges. There is no qualified process-memory or per-resident memory-saving claim.

Each row has two warm samples, seven A/A pairs and seven interleaved A/B pairs on CPUs2–5. Both campaigns use ordinary optimized libraries (test=false, opt-level3, debug0, assertions/overflow checks off), System allocator and no observers. The bench executable's Cargo test=true profile is separate from its ordinary library dependency. Initial peers differ only by the direct-crate lazy feature; replay uses the original frozen baseline and selected source with identical nonexperimental features. Its approved complete production-code diff contains only the three cutover files. Original baseline bytes and helpers remain untouched.

Instructions/cycles are user-mode PMU counts over the frozen Python wait4 wrapper and inherited child; CPU is actual child user+system time and RSS is child peak RSS. All 960 usable instruction/cycle counts across 480 raw observations are 100% scheduled; unused hybrid PMU entries are not counted as usable events. Root obtained all worker quiet acknowledgements and checked for compiler/test/OTP jobs and less than 5% selected-CPU activity before each campaign.

Empty rows perform 2097152 drives; compute rows perform 4194304 fixed fixture iterations. Real monitor/Port producers use unchanged committed system_monitor_large_heap and trace_port_lifecycle fixtures, exact receipts and normal peer retirement. Four-owner rows use sibling homes sharing one VM. Effect rows include one producer and three fixed 4194304-iteration compute peers kept alive by a terminal barrier. One actively driven current-thread Tokio runtime serves every row; its driver shares CPU2 with owner0, so four-owner rows have five serving threads on four CPUs. Whole-command setup and teardown remain included. Effects-four is dominated by compute peers; variable producer slots and service polls are retained in raw stdout and are not claimed identical busy-service work. Replay monitor-four owner3 polls are baseline27 versus production27–52 (median27); producer slots are 9138–10692 versus8174–10618. Fixed receipt counts remain equal.

Qualification passed the focused metrics test, 27 monitor/cross-home tests and four fiber tests, ordinary library/bench and observer all-target Clippy with warnings denied, native-only library compilation, and eight smoke cases for each peer. Native-only compilation retains eight existing warnings; it is not a native-only Clippy result. Real four-home monitoring exposed a preexisting off-VM sibling-delivery bug during initial qualification; the canonical prepared-delivery fix and failing-before/passing-after regression were integrated before both measured peers. Failed earlier smoke packets are not timing evidence. No full workspace suite was run for this change. Documentation effect: internal implementation/performance evidence; public behavior and APIs are unchanged.

[Complete medians and ranges](sched-host-op-capture-2026-10-15.json) · [Raw samples, source/configuration bindings, checks and frozen scripts](sched-host-op-capture-2026-10-15.json.zst)

## Initial experiment

| Workload | Instructions M A→B (%) | Cycles M A→B (%) | CPU ms A→B (%) | Peak RSS KiB A→B (%) | A/A I/C/CPU/RSS % |
| --- | ---: | ---: | ---: | ---: | ---: |
| empty-owners1 | 906.215→478.380 (-47.211) | 894.748→246.342 (-72.468) | 159.290→38.632 (-75.747) | 33656.000→33940.000 (+0.844) | -0.002/-0.094/-0.123/-0.071 |
| compute-owners1 | 24179.023→24027.910 (-0.625) | 4343.738→4276.667 (-1.544) | 803.524→792.865 (-1.327) | 38236.000→38336.000 (+0.262) | -0.000/-0.687/+0.003/-0.126 |
| monitor-owners1 | 6725.504→6738.925 (+0.200) | 1750.065→1736.803 (-0.758) | 335.124→332.458 (-0.796) | 64064.000→64180.000 (+0.181) | -0.000/+0.042/-0.956/-0.405 |
| port-owners1 | 265.214→264.706 (-0.192) | 191.740→189.813 (-1.005) | 32.827→32.602 (-0.685) | 45008.000→44948.000 (-0.133) | +0.007/-0.045/-1.307/-0.257 |
| empty-owners4 | 906.584→478.753 (-47.192) | 5618.234→1601.254 (-71.499) | 1077.442→302.610 (-71.914) | 35488.000→35672.000 (+0.518) | +0.001/+1.495/+1.500/-0.697 |
| compute-owners4 | 24183.238→24032.025 (-0.625) | 4252.177→4212.464 (-0.934) | 814.859→807.375 (-0.918) | 40772.000→40868.000 (+0.235) | +0.000/+0.108/-0.049/-0.157 |
| monitor-owners4 | 79386.298→78876.348 (-0.642) | 14623.034→14417.009 (-1.409) | 2840.457→2799.812 (-1.431) | 65908.000→66024.000 (+0.176) | -0.013/+0.204/+0.130/-0.722 |
| port-owners4 | 72514.397→72060.489 (-0.626) | 12675.208→12599.092 (-0.601) | 2444.690→2429.191 (-0.634) | 47188.000→47276.000 (+0.186) | +0.000/-0.052/-0.039/-0.518 |

## Ordinary-source replay

| Workload | Instructions M A→B (%) | Cycles M A→B (%) | CPU ms A→B (%) | Peak RSS KiB A→B (%) | A/A I/C/CPU/RSS % |
| --- | ---: | ---: | ---: | ---: | ---: |
| empty-owners1 | 906.184→478.322 (-47.216) | 896.550→246.586 (-72.496) | 160.330→38.672 (-75.880) | 33684.000→33644.000 (-0.119) | -0.006/+0.023/-0.392/-0.789 |
| compute-owners1 | 24179.081→24027.873 (-0.625) | 4262.948→4303.059 (+0.941) | 789.476→792.759 (+0.416) | 38016.000→38056.000 (+0.105) | +0.000/+1.270/+0.333/+0.000 |
| monitor-owners1 | 6725.496→6738.799 (+0.198) | 1764.328→1749.953 (-0.815) | 333.098→331.318 (-0.534) | 64136.000→64028.000 (-0.168) | -0.001/-0.063/-0.092/+0.573 |
| port-owners1 | 265.218→264.611 (-0.229) | 191.865→191.671 (-0.101) | 33.071→32.867 (-0.617) | 45100.000→44892.000 (-0.461) | +0.030/+0.486/-0.061/+0.355 |
| empty-owners4 | 906.589→478.775 (-47.189) | 5446.806→1935.700 (-64.462) | 1045.201→366.588 (-64.927) | 35476.000→35504.000 (+0.079) | +0.003/-2.720/-2.828/-0.438 |
| compute-owners4 | 24183.258→24032.065 (-0.625) | 4242.246→4205.678 (-0.862) | 812.853→811.896 (-0.118) | 40572.000→40748.000 (+0.434) | -0.000/+0.134/+0.249/+0.147 |
| monitor-owners4 | 79386.868→78916.376 (-0.593) | 14559.929→14438.984 (-0.831) | 2827.708→2806.770 (-0.740) | 65972.000→65900.000 (-0.109) | -0.029/-0.040/+0.036/+0.006 |
| port-owners4 | 72514.308→72060.275 (-0.626) | 12687.736→12559.004 (-1.015) | 2449.397→2420.895 (-1.164) | 47592.000→47016.000 (-1.210) | +0.000/-0.046/+0.136/+0.000 |
