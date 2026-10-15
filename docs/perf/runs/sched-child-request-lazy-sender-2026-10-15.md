# Lazy scheduler child-request cleanup sender

Selected one call-local OnceCell, initialized after the first successful dequeue. The original sender and shutdown gate remain owned by the kernel; existing accepted-child cleanup captures, FIFO, cutoff, admission and requeue contracts are unchanged. The experimental selector and eager peer are deleted.

Empty-drain component CPU falls **34.466% / 34.101%** for one/four shared-VM owners; cutoff CPU falls **55.976% / 55.738%**. Instructions, cycles and CPU ranges are disjoint in these four rows. The abandoned-request trade is explicit: abandoned-request instructions rise **2.262% / 2.258%**, cycles **1.970% / 1.871%**, and CPU **2.157% / 2.021%**. All seven paired abandoned CPU comparisons are adverse in both owner counts despite overlapping pooled CPU ranges. Keep the small readable local admission change for the recurring empty path, while retaining that cost explicitly.

Accepted-request and compute CPU ranges overlap. Mixed four-owner CPU has a +7.052% point delta, but its A/A median is −3.208%, paired signs split four/three, and ranges overlap: no stable 7% slowdown is established. Complete-slot CPU point reductions also overlap pooled ranges. These are component and fixed-work controls, not demonstrated application-throughput or compute gains. All RSS ranges overlap; no runtime memory saving is established. Candidate ELF bytes fall 2664 and allocated sections fall four bytes, fixed executable observations only.

Both peers’ owning scheduler libraries are ordinary release opt-level 3, debug 0, assertions/overflow checks off, test=false, no observers, same System allocator, source, toolchain, erly state, inputs and explicit runtime environment. Only the private candidate feature differs. Sixteen workloads cover empty/cutoff, accepted one/sixteen, mixed/abandoned batches, complete slots and committed jit_tailchain BEAM execution. Four pinned sibling homes share real VM registries and divide aggregate work; factory order, receipts, resident cleanup and exact destructor counts are asserted. Whole-command setup, validation and destruction remain included.

After worker quiet acknowledgements, no active compiler/test/workload processes and below-5% selected-CPU utilization, each row ran two warm observations, seven A/A pairs and seven interleaved A/B pairs on CPU 2 or CPUs 2–5. All **480 records**, **960 usable user instructions/cycles counts** and **480 task-clock counts** are retained; usable counters are 100% scheduled. Inactive hybrid entries are not counts. CPU is actual child user+system time from wait4; RSS is child peak RSS; PMU counts include the frozen wrapper and inherited child. Root and an independent reviewer recomputed every median/range and checked bindings. Archived selected ordinary-source thirty focused tests, both observer/all-target and normal-library/bench Clippy checks, formatter and sixteen reduced smokes are separate validation, not another comparative replay. No full workspace suite is claimed.

[Raw records, profiles, inputs, frozen helper sources, independent review and selected-source qualification](sched-child-request-lazy-sender-2026-10-15.json.zst)

| Workload | Instructions M A→B (%) | Cycles M A→B (%) | CPU ms A→B (%) | RSS KiB A→B | AA CPU % |
| --- | ---: | ---: | ---: | ---: | ---: |
| helper-empty-batch0-owners1 | 2975.283→2820.098 (-5.216) | 1075.236→718.568 (-33.171) | 192.499→126.152 (-34.466) | 33740→34160 | -0.483 |
| helper-cutoff-batch0-owners1 | 1238.881→1075.305 (-13.204) | 680.838→322.527 (-52.628) | 118.912→52.350 (-55.976) | 34272→33924 | -0.633 |
| helper-accepted-batch1-owners1 | 851.708→852.633 (+0.109) | 447.960→447.316 (-0.144) | 77.675→77.188 (-0.627) | 35348→35320 | +0.408 |
| helper-accepted-batch16-owners1 | 859.342→860.036 (+0.081) | 458.093→456.950 (-0.249) | 80.410→80.126 (-0.353) | 35136→35588 | -0.251 |
| helper-mixed-batch16-owners1 | 432.697→433.509 (+0.188) | 237.194→237.827 (+0.267) | 37.311→37.217 (-0.252) | 35112→35048 | -0.138 |
| helper-abandoned-batch16-owners1 | 322.082→329.367 (+2.262) | 187.323→191.013 (+1.970) | 30.185→30.836 (+2.157) | 33784→34164 | +0.027 |
| slot-empty-batch0-owners1 | 887.122→884.577 (-0.287) | 597.274→583.355 (-2.330) | 115.598→112.525 (-2.658) | 34808→35088 | -0.396 |
| compute-empty-batch0-owners1 | 6038.748→6038.772 (+0.000) | 1114.678→1111.553 (-0.280) | 200.257→200.639 (+0.191) | 37092→37444 | -0.072 |
| helper-empty-batch0-owners4 | 2975.681→2820.506 (-5.215) | 1077.717→720.099 (-33.183) | 200.912→132.400 (-34.101) | 35160→35452 | -0.047 |
| helper-cutoff-batch0-owners4 | 1239.406→1075.817 (-13.199) | 686.449→321.946 (-53.100) | 126.039→55.787 (-55.738) | 35380→35648 | -0.081 |
| helper-accepted-batch1-owners4 | 1036.995→1038.212 (+0.117) | 1272.804→1265.029 (-0.611) | 242.127→239.396 (-1.128) | 36904→36996 | -0.415 |
| helper-accepted-batch16-owners4 | 1050.073→1050.790 (+0.068) | 1293.048→1278.601 (-1.117) | 245.393→242.439 (-1.204) | 37808→37964 | +2.587 |
| helper-mixed-batch16-owners4 | 502.902→503.549 (+0.129) | 536.642→568.748 (+5.983) | 97.847→104.747 (+7.052) | 37028→37148 | -3.208 |
| helper-abandoned-batch16-owners4 | 322.518→329.801 (+2.258) | 189.594→193.142 (+1.871) | 33.006→33.673 (+2.021) | 35360→35788 | -0.081 |
| slot-empty-batch0-owners4 | 891.710→888.967 (-0.308) | 1296.844→1274.144 (-1.750) | 261.621→256.200 (-2.072) | 37316→37584 | -1.196 |
| compute-empty-batch0-owners4 | 6040.544→6040.545 (+0.000) | 1109.541→1108.501 (-0.094) | 208.090→207.784 (-0.147) | 39552→40360 | -0.038 |

Decompressed evidence SHA-256: `cbf1e8223cc76ef89230e6f70d3bab773ba7e00a4cc841e913271e568ad785d1`.
