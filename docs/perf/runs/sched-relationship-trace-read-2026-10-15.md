# Relationship-trace readiness without resident withdrawal

The scheduler observes the existing retained relationship-trace source through the same ordinary lease preflight. It keeps home, recovery, exact address, membership, generation-exhaustion and queue-gap validation; the read no longer extracts the body, unlinks/relinks a queued resident or advances the lease generation. No resident field or second queue authority is added.

Select this change with its measured exceptional-path trade. The initial experiment reduces successful parked/queued query child CPU 43.626–52.880%, cycles 36.394–43.192% and instructions 47.367–49.803%. Generation-exhaustion refusal instead costs CPU +4.475% and cycles +3.448%, with disjoint ranges despite fewer instructions. Keep that regression explicit; it is not evidence that fewer instructions always mean faster execution.

These are normal-library, System-allocator component workloads on CPU2. Each query command performs 262144 fixed observations of one or 129 real admitted BEAM tasks, rotating the original first/middle/last targets. A present-source row retains an actual empty trace header; it does not execute tracer callbacks. Constructed absent/exhaustion/recovery controls retain their original authorities and restore the fixture before teardown. Whole-command child CPU includes VM/module/task setup, queue checks and destruction. The separate committed tailchain fixture runs through actual scheduler entry. No application-throughput, shared-sibling-scaling, callback-performance or memory saving claim follows.

Each row has two warm observations, seven A/A pairs and seven interleaved A/B pairs. Instructions and cycles are user-mode PMU counters over the Python wait4 wrapper and inherited child; CPU is the actual benchmark child user+system time, and RSS is that child process peak RSS. Binary/source/tree/fixture/features/profile/toolchain/input/controller bindings, host snapshots and every raw sample live in the linked packet. The ordinary source has no experiment selector; its replay below is compared with the original frozen baseline under identical nonexperimental features.

Initial compute CPU +0.773% and recovery CPU −1.001% have overlapping peer ranges; absent CPU +0.005% is flat. Initial RSS median differences span −1.215% to +2.430% with overlapping peer ranges, including queued-129-empty 37700→38616KiB. Initial ELF/static footprint increases 36820 bytes (text 34324, data 64, BSS 2432). Static sections and process peak RSS are different observations, and neither establishes a per-resident heap change.

Ordinary-source replay preserves the result: successful query CPU falls 44.113–53.386%, cycles 36.372–43.199% and instructions 47.371–49.803%, with separated peer ranges. The exhaustion-error cost repeats at CPU +3.462% and cycles +2.688%, also with separated ranges. Absent CPU +0.679%, recovery CPU +1.239% and compute CPU −1.885% have overlapping ranges; none establishes an application gain. The ordinary-source fixed ELF/static cost is +24528 bytes (text +22544, data unchanged, BSS +1984).

Ordinary-source RSS median changes range −0.751% to +1.347%. Parked129empty has one disjoint sample range: baseline 37812–38232 KiB versus ordinary 38256–39000 KiB, a 24 KiB gap, with median 38056→38336 KiB (+280 KiB/+0.736%). Its A/A median shift is +0.643%; other RSS peer ranges overlap. Retain this observed footprint cost and uncertainty explicitly. No resident storage field or allocation policy changes, but source inspection alone does not establish invariant process RSS.

[Complete index](sched-relationship-trace-read-2026-10-15.json) · [Raw samples and source bindings](sched-relationship-trace-read-2026-10-15.json.zst)

## Initial experiment

| Workload | Instructions M A→B (%) | Cycles M A→B (%) | CPU ms A→B (%) | Peak RSS KiB A→B (%) | A/A deltas I/C/CPU/RSS % |
| --- | ---: | ---: | ---: | ---: | ---: |
| parked-1-retained0 | 581.707→303.555 (-47.817) | 206.080→124.435 (-39.618) | 30.641→15.548 (-49.258) | 32816.000→33020.000 (+0.622) | -0.004/-0.546/-0.603/+1.294 |
| parked-1-retained1 | 581.729→303.487 (-47.830) | 205.330→124.549 (-39.342) | 30.531→15.435 (-49.445) | 32988.000→33540.000 (+1.673) | -0.001/+0.492/+0.634/-0.302 |
| queued-1-retained0 | 635.657→319.203 (-49.784) | 221.941→126.081 (-43.192) | 33.574→15.820 (-52.880) | 32948.000→32672.000 (-0.838) | -0.000/-0.566/-1.239/+0.462 |
| queued-1-retained1 | 635.640→319.293 (-49.768) | 221.085→126.657 (-42.711) | 33.692→15.894 (-52.826) | 32924.000→33168.000 (+0.741) | +0.002/-1.341/-2.244/+0.121 |
| parked-129-retained0 | 587.091→309.005 (-47.367) | 220.181→139.122 (-36.814) | 34.221→19.215 (-43.850) | 38072.000→38488.000 (+1.093) | +0.005/-0.215/-0.135/-0.503 |
| parked-129-retained1 | 587.135→308.977 (-47.375) | 220.327→140.141 (-36.394) | 34.202→19.281 (-43.626) | 38192.000→38224.000 (+0.084) | -0.011/+0.229/+0.147/+0.178 |
| queued-129-retained0 | 656.032→329.306 (-49.803) | 235.683→140.656 (-40.320) | 37.031→19.381 (-47.663) | 37700.000→38616.000 (+2.430) | -0.003/+1.208/+1.162/-1.151 |
| queued-129-retained1 | 656.118→329.378 (-49.799) | 236.357→140.261 (-40.657) | 37.623→19.582 (-47.952) | 38140.000→38312.000 (+0.451) | -0.008/+0.049/-0.032/+0.759 |
| absent | 362.126→361.691 (-0.120) | 135.884→135.124 (-0.559) | 18.876→18.877 (+0.005) | 38252.000→38356.000 (+0.272) | +0.007/-0.088/-0.353/-0.512 |
| exhausted | 307.104→306.014 (-0.355) | 133.898→138.515 (+3.448) | 18.591→19.423 (+4.475) | 38064.000→38188.000 (+0.326) | -0.011/-0.590/+0.032/+0.335 |
| recovery | 215.674→213.811 (-0.864) | 103.944→104.127 (+0.176) | 12.987→12.857 (-1.001) | 37864.000→38036.000 (+0.454) | -0.017/-0.040/+0.016/-0.943 |
| compute-control | 6076.477→6076.563 (+0.001) | 1108.716→1113.925 (+0.470) | 199.724→201.267 (+0.773) | 36204.000→35764.000 (-1.215) | -0.001/-0.673/-0.273/-0.033 |

## Ordinary-source replay

| Workload | Instructions M A→B (%) | Cycles M A→B (%) | CPU ms A→B (%) | Peak RSS KiB A→B (%) | A/A deltas I/C/CPU/RSS % |
| --- | ---: | ---: | ---: | ---: | ---: |
| parked-1-retained0 | 581.710→303.543 (-47.819) | 206.692→125.274 (-39.391) | 30.783→15.592 (-49.349) | 32644.000→32956.000 (+0.956) | +0.017/-0.023/+1.026/+1.923 |
| parked-1-retained1 | 581.648→303.547 (-47.813) | 205.802→125.312 (-39.111) | 30.701→15.719 (-48.800) | 32716.000→32924.000 (+0.636) | -0.007/-0.082/-0.233/-0.472 |
| queued-1-retained0 | 635.682→319.235 (-49.781) | 222.231→126.270 (-43.180) | 33.681→15.733 (-53.288) | 33072.000→32824.000 (-0.750) | -0.010/+0.711/+0.345/-1.736 |
| queued-1-retained1 | 635.643→319.279 (-49.771) | 221.086→125.579 (-43.199) | 33.552→15.640 (-53.386) | 33100.000→33152.000 (+0.157) | +0.002/-0.250/-0.024/+0.280 |
| parked-129-retained0 | 587.075→308.951 (-47.375) | 220.768→138.179 (-37.410) | 34.280→19.082 (-44.335) | 38056.000→38336.000 (+0.736) | +0.003/-0.153/-0.312/+0.643 |
| parked-129-retained1 | 587.090→308.981 (-47.371) | 220.199→140.108 (-36.372) | 34.480→19.270 (-44.113) | 37948.000→38416.000 (+1.233) | -0.000/-0.803/-0.824/-0.517 |
| queued-129-retained0 | 656.068→329.330 (-49.803) | 238.457→141.419 (-40.694) | 38.170→19.970 (-47.681) | 38152.000→38332.000 (+0.472) | +0.004/+0.159/-1.310/-0.687 |
| queued-129-retained1 | 656.122→329.357 (-49.802) | 236.960→140.670 (-40.635) | 37.671→19.582 (-48.018) | 38188.000→38380.000 (+0.503) | +0.009/-0.066/-0.373/+0.262 |
| absent | 362.157→361.610 (-0.151) | 136.236→136.657 (+0.309) | 18.705→18.832 (+0.679) | 38352.000→38064.000 (-0.751) | +0.000/-0.562/-0.529/-0.285 |
| exhausted | 307.125→306.059 (-0.347) | 134.657→138.277 (+2.688) | 18.600→19.244 (+3.462) | 38416.000→38432.000 (+0.042) | +0.007/+0.077/-0.641/+0.294 |
| recovery | 215.601→213.840 (-0.817) | 104.590→105.625 (+0.990) | 12.909→13.069 (+1.239) | 38024.000→38536.000 (+1.347) | +0.011/+0.811/+0.079/+0.506 |
| compute-control | 6076.508→6076.524 (+0.000) | 1134.692→1114.826 (-1.751) | 204.102→200.254 (-1.885) | 36136.000→36052.000 (-0.232) | -0.620/+0.327/-0.477/+1.066 |

Root and worker reviewed source and initial evidence independently. Focused Store tests retain queue order/depth, exact enabled routes, retained source custody, wrong-home/recovery/closing/vacant/migration behavior, stale directory and exhaustion-before-gap error order. Default-source checks and replay provenance are retained with this packet; scope and limits above govern interpretation.
