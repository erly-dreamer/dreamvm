# dreamvm-node-substrate rejected performance changes

## Immediate parking on the first full bounded ingress reservation

- **Idea:** Replace the unbounded `try_reserve` / gate-check / `thread::yield_now` loop in `SelectedBoundedHostOpSender::blocking_send` with one retained asynchronous reservation driven by a thread-unparking waker. A gate-close notification wakes blocked senders even while the physical receiver remains alive.
- **Verdict:** `slower` on the populated four-producer steady control. The saturation finding is genuine and remains active; this rejects the immediate-parking variant, not the need to stop indefinite spinning.
- **Evidence:** Measured 2026-10-15 against the then-current ordinary normal library, with identical source, toolchain, dependency state and profiles; only direct `blocking-ingress-parking` differs. The baseline uses the original unlimited yield loop. Both libraries and the private executable are opt-level 3, debug 0, assertions/overflow checks off, `test=false`, with no observers or scheduler test dependency. Rust is 1.95.0. The host is Intel(R) Core(TM) Ultra 9 285HX. Each row has two warm observations, seven A/A baseline pairs and seven interleaved A/B pairs. One producer uses CPU 2; four producers use CPUs 2–5. All 360 records validate their original receipts. All 720 usable hardware instruction/cycle counters and 360 software task-clock counters are 100% scheduled.

The populated four-producer control regresses CPU from 79.499 to 100.070 ms (+25.876%), with disjoint ranges and all seven pairs adverse (+18.740% to +40.884%). Instructions rise 7.352%, disjoint and all seven adverse (+2.623% to +9.829%); user cycles rise 0.794% inside overlapping ranges. A/A CPU changes −2.026%. The unchanged source API/control is a real capacity-64 channel with 32 existing messages, four OS producers and one concurrent OS consumer sharing four CPUs. It is short-lived contention, not a calibrated hold. This common steady cost outweighs selecting this variant despite its saturation CPU benefit.

All six deliberately held pressure rows cut whole-command CPU 99.663–99.772%, with disjoint CPU/cycle/instruction ranges and all seven pairs favorable. The declared 200 ms hold remains; these are CPU savings while waiting, not reduced waiting duration. All other steady CPU/cycle ranges overlap. Small disjoint instruction increases in fast blocking, one-producer populated and async controls are retained below rather than treated as throughput gains or ignored.

### Workload and custody

`blocking_ingress_consumer` is a private normal executable in the owning crate. It transports genuine owned `HostOp::OffVmSendSource` values over the actual bounded sender and shutdown gate. Typed payload encoders never run here: exact source IDs and once-only destruction qualify ingress ownership, not downstream VM execution. Every accepted/recovered operation is checked; each producer’s FIFO is checked in threaded steady controls. No mock VM, private test hooks, second HostOp queue, replacement allocator or algorithmic unsafe participates. Public SDK blocking-context rules separately passed seven real guard tests.

Six steady rows perform a fixed 65536 operations, chosen before the first build. Single-producer blocking/async/try rows send then consume; one-producer populated retains a 32-message prefix in capacity 64. Four-producer empty work has capacity 65537 and drains after all producers finish; populated work uses capacity 64 with its real concurrent consumer. Async fast work uses one current-thread Tokio runtime. Pressure rows hold a capacity-one prefilled lane for a declared 200 ms, then release capacity, physically drop the receiver, or close only the gate while the receiver stays open. One/four producers each retain one original operation. All starts precede release, completions follow it, and no producer completes while capacity is held. Thread scheduling and hold overshoot are included.

Whole-command CPU is child user+system time from wait4; PMU scope includes the frozen Python wait4 wrapper and inherited workload. Construction, source creation, barriers, verification and destruction are included. Peak RSS is child peak RSS. This is bounded-ingress component evidence, not application throughput, SDK end-to-end latency, or a VM memory-saving claim.

### Full comparison

Values are medians with `[minimum,maximum]` over seven observations per leg. Signs are adverse/favorable/equal pairs (`+/−/=`); higher values are adverse. A/A is baseline against itself. Warm observations are retained in the external raw packet but excluded from these medians.

#### CPU time (ms)

| Work | A median [range] | B median [range] | A/B Δ%; signs | A/A medians [ranges]; Δ%; signs |
| --- | ---: | ---: | ---: | ---: |
| blocking-1 | 10.925 [10.816,12.039] | 10.858 [10.785,11.962] | -0.613%; 4/3/0 | 10.953 [10.931,11.331]→11.002 [10.821,11.523]; +0.447%; 3/3/1 |
| blocking-4 | 60.298 [55.506,61.360] | 59.720 [48.379,63.499] | -0.959%; 4/3/0 | 59.371 [56.383,62.015]→59.394 [57.935,62.837]; +0.039%; 4/3/0 |
| populated-1 | 10.973 [10.895,11.083] | 11.057 [10.897,11.314] | +0.766%; 6/1/0 | 10.955 [10.863,11.961]→11.060 [10.834,12.177]; +0.958%; 5/2/0 |
| populated-4 | 79.499 [75.733,82.786] | 100.070 [95.252,110.767] | +25.876%; 7/0/0 | 79.718 [78.432,82.114]→78.103 [75.220,80.183]; -2.026%; 2/5/0 |
| async-1 | 20.398 [19.844,20.735] | 20.253 [19.992,21.281] | -0.711%; 4/3/0 | 20.072 [19.823,20.346]→20.305 [20.116,20.410]; +1.161%; 6/1/0 |
| try-1 | 10.979 [10.798,11.524] | 11.137 [10.847,11.449] | +1.439%; 5/2/0 | 11.003 [10.757,11.378]→11.191 [10.752,11.339]; +1.709%; 4/3/0 |
| release-1 | 200.355 [200.149,200.380] | 0.658 [0.569,0.702] | -99.672%; 0/7/0 | 200.324 [200.159,200.379]→200.303 [200.169,200.347]; -0.010%; 3/4/0 |
| release-4 | 792.323 [724.394,800.190] | 1.809 [1.549,1.948] | -99.772%; 0/7/0 | 792.934 [725.550,799.643]→767.741 [726.485,798.901]; -3.177%; 3/4/0 |
| physical-close-1 | 200.352 [200.260,200.393] | 0.676 [0.610,0.707] | -99.663%; 0/7/0 | 200.335 [200.286,200.383]→200.281 [200.217,200.332]; -0.027%; 0/7/0 |
| physical-close-4 | 790.541 [680.995,799.966] | 1.821 [1.538,2.117] | -99.770%; 0/7/0 | 790.620 [722.236,801.180]→793.663 [724.862,800.554]; +0.385%; 3/4/0 |
| gate-close-1 | 200.348 [200.207,200.396] | 0.643 [0.615,0.704] | -99.679%; 0/7/0 | 200.310 [200.211,200.337]→200.314 [200.188,200.393]; +0.002%; 4/3/0 |
| gate-close-4 | 785.579 [746.903,797.409] | 1.946 [1.684,2.106] | -99.752%; 0/7/0 | 779.033 [726.274,798.364]→769.141 [724.271,793.777]; -1.270%; 3/4/0 |

#### User cycles (millions)

| Work | A median [range] | B median [range] | A/B Δ%; signs | A/A medians [ranges]; Δ%; signs |
| --- | ---: | ---: | ---: | ---: |
| blocking-1 | 106.264 [105.429,112.498] | 106.007 [105.467,112.023] | -0.242%; 4/3/0 | 106.238 [106.137,108.409]→106.998 [105.728,109.592]; +0.715%; 5/2/0 |
| blocking-4 | 213.821 [202.775,218.059] | 214.475 [197.178,223.685] | +0.306%; 5/2/0 | 212.583 [205.463,218.958]→213.381 [209.520,218.554]; +0.375%; 3/4/0 |
| populated-1 | 106.480 [105.979,106.733] | 106.576 [105.644,109.720] | +0.090%; 5/2/0 | 106.352 [105.555,111.727]→106.946 [105.824,112.840]; +0.558%; 4/3/0 |
| populated-4 | 352.819 [336.326,368.596] | 355.618 [353.410,364.705] | +0.794%; 5/2/0 | 355.853 [349.495,364.185]→355.254 [335.451,371.811]; -0.168%; 4/3/0 |
| async-1 | 156.008 [153.925,158.785] | 156.649 [155.040,161.853] | +0.411%; 5/2/0 | 155.257 [154.708,156.167]→156.074 [154.711,158.092]; +0.526%; 4/3/0 |
| try-1 | 106.153 [105.562,109.399] | 106.343 [105.520,108.898] | +0.178%; 4/3/0 | 106.252 [105.471,108.794]→106.510 [105.428,108.449]; +0.242%; 5/2/0 |
| release-1 | 286.391 [277.632,288.307] | 50.765 [50.409,51.091] | -82.274%; 0/7/0 | 281.657 [276.414,282.580]→281.172 [276.044,283.278]; -0.172%; 5/2/0 |
| release-4 | 1505.927 [1296.734,1546.940] | 51.182 [50.692,52.835] | -96.601%; 0/7/0 | 1572.894 [1311.575,1880.741]→1468.368 [1338.598,1574.635]; -6.645%; 2/5/0 |
| physical-close-1 | 282.244 [280.218,285.798] | 51.245 [50.772,52.671] | -81.844%; 0/7/0 | 281.254 [276.648,282.090]→279.475 [278.607,283.425]; -0.633%; 3/4/0 |
| physical-close-4 | 1506.547 [1158.784,1599.449] | 50.883 [50.594,52.801] | -96.623%; 0/7/0 | 1522.702 [1350.000,1565.564]→1543.993 [1301.673,1866.447]; +1.398%; 5/2/0 |
| gate-close-1 | 282.416 [276.799,286.889] | 50.894 [50.348,51.602] | -81.979%; 0/7/0 | 283.823 [282.420,285.131]→284.024 [283.108,286.366]; +0.071%; 4/3/0 |
| gate-close-4 | 1505.174 [1368.519,1777.577] | 51.310 [50.737,52.275] | -96.591%; 0/7/0 | 1471.832 [1356.932,1763.494]→1523.735 [1334.251,1719.832]; +3.526%; 3/4/0 |

#### User instructions (millions)

| Work | A median [range] | B median [range] | A/B Δ%; signs | A/A medians [ranges]; Δ%; signs |
| --- | ---: | ---: | ---: | ---: |
| blocking-1 | 168.013 [168.011,168.015] | 168.144 [168.069,168.146] | +0.078%; 7/0/0 | 168.014 [168.012,168.016]→168.013 [168.011,168.015]; -0.001%; 2/5/0 |
| blocking-4 | 193.134 [192.680,193.214] | 193.317 [191.834,193.556] | +0.095%; 4/3/0 | 193.040 [192.766,193.317]→193.229 [193.100,193.335]; +0.098%; 7/0/0 |
| populated-1 | 168.063 [167.987,168.066] | 168.194 [168.121,168.197] | +0.078%; 7/0/0 | 168.064 [167.993,168.065]→168.064 [167.990,168.066]; +0.000%; 4/3/0 |
| populated-4 | 202.713 [201.307,210.106] | 217.617 [214.690,223.332] | +7.352%; 7/0/0 | 202.429 [201.912,203.614]→201.886 [201.189,202.753]; -0.268%; 1/6/0 |
| async-1 | 251.520 [251.520,251.522] | 253.551 [253.479,253.554] | +0.807%; 7/0/0 | 251.521 [251.456,251.541]→251.522 [251.466,251.523]; +0.001%; 3/4/0 |
| try-1 | 166.063 [166.059,166.064] | 166.062 [166.011,166.064] | -0.001%; 3/4/0 | 166.061 [165.990,166.064]→166.061 [166.059,166.063]; -0.000%; 5/2/0 |
| release-1 | 163.244 [161.275,163.681] | 84.085 [83.984,84.089] | -48.491%; 0/7/0 | 163.418 [162.184,163.724]→163.531 [162.034,163.801]; +0.069%; 5/2/0 |
| release-4 | 332.819 [297.590,338.193] | 84.132 [84.131,84.134] | -74.721%; 0/7/0 | 323.621 [299.898,330.656]→320.528 [293.230,334.824]; -0.956%; 3/4/0 |
| physical-close-1 | 163.418 [163.122,163.724] | 84.093 [84.015,84.095] | -48.541%; 0/7/0 | 163.260 [162.523,163.566]→163.256 [162.467,163.503]; -0.003%; 3/4/0 |
| physical-close-4 | 325.847 [272.679,336.647] | 84.136 [84.067,84.140] | -74.179%; 0/7/0 | 327.413 [290.321,335.857]→323.285 [291.300,334.648]; -1.261%; 2/5/0 |
| gate-close-1 | 163.020 [161.639,163.877] | 84.091 [84.089,84.093] | -48.417%; 0/7/0 | 163.838 [163.390,164.040]→163.954 [163.282,164.129]; +0.071%; 4/3/0 |
| gate-close-4 | 324.092 [300.612,335.893] | 84.145 [84.143,84.146] | -74.037%; 0/7/0 | 322.095 [292.913,331.334]→312.954 [293.127,331.172]; -2.838%; 4/3/0 |

#### Peak RSS (KiB)

| Work | A median [range] | B median [range] | A/B Δ%; signs | A/A medians [ranges]; Δ%; signs |
| --- | ---: | ---: | ---: | ---: |
| blocking-1 | 11816 [11636,11816] | 11816 [11640,11816] | +0.000%; 2/1/4 | 11808 [11636,11816]→11816 [11644,11820]; +0.068%; 3/2/2 |
| blocking-4 | 16912 [16876,17132] | 16932 [16740,17192] | +0.118%; 4/3/0 | 16912 [16892,17100]→16948 [16844,17200]; +0.213%; 3/4/0 |
| populated-1 | 11812 [11640,11816] | 11812 [11792,11820] | +0.000%; 4/3/0 | 11816 [11636,11816]→11816 [11812,11820]; +0.000%; 1/1/5 |
| populated-4 | 11812 [11636,11824] | 11812 [11644,11816] | +0.000%; 3/2/2 | 11816 [11796,11816]→11816 [11640,11816]; +0.000%; 2/3/2 |
| async-1 | 11816 [11776,11816] | 11816 [11636,11816] | +0.000%; 2/1/4 | 11812 [11644,11816]→11816 [11636,11820]; +0.034%; 4/3/0 |
| try-1 | 11812 [11636,11816] | 11812 [11780,11816] | +0.000%; 3/3/1 | 11816 [11780,11816]→11816 [11780,11816]; +0.000%; 2/2/3 |
| release-1 | 11812 [11788,11816] | 11816 [11644,11824] | +0.034%; 3/2/2 | 11816 [11780,11816]→11816 [11788,11816]; +0.000%; 3/2/2 |
| release-4 | 11816 [11776,11816] | 11812 [11792,11816] | -0.034%; 1/3/3 | 11816 [11780,11816]→11812 [11776,11816]; -0.034%; 2/2/3 |
| physical-close-1 | 11808 [11636,11816] | 11812 [11788,11824] | +0.034%; 4/2/1 | 11816 [11644,11824]→11816 [11640,11816]; +0.000%; 2/3/2 |
| physical-close-4 | 11816 [11792,11816] | 11816 [11788,11816] | +0.000%; 0/3/4 | 11800 [11640,11816]→11816 [11640,11816]; +0.136%; 3/2/2 |
| gate-close-1 | 11812 [11780,11816] | 11816 [11780,11816] | +0.034%; 3/3/1 | 11816 [11640,11816]→11808 [11640,11816]; -0.068%; 2/2/3 |
| gate-close-4 | 11816 [11636,11816] | 11796 [11636,11816] | -0.169%; 2/2/3 | 11792 [11644,11816]→11816 [11776,11816]; +0.204%; 5/2/0 |

All RSS ranges overlap; A/B median differences span −20 to +20 KiB. The candidate ELF file grows 5664 bytes (2182400→2188064). Allocated sections grow 4078 bytes: text +3358, data +144, BSS +576. These fixed executable costs do not establish a memory saving.

### Completion after release

The value below is the median of each command’s maximum producer completion delay after the consumer starts its release/close action, in microseconds; brackets give the full seven-command range. It includes wake and scheduling costs, not just the library’s final publication. A/A uses the same maximum-delay statistic.

| Work | A median [range] µs | B median [range] µs | A/B adverse/favorable/equal | A/A A→B medians µs |
| --- | ---: | ---: | ---: | ---: |
| release-1 | 12.959 [10.096,16.135] | 33.287 [30.213,42.414] | 7/0/0 | 12.354→11.297 |
| release-4 | 47.615 [25.218,167.010] | 896.103 [791.032,980.565] | 7/0/0 | 40.287→34.816 |
| physical-close-1 | 7.398 [5.831,10.783] | 34.485 [23.194,39.698] | 7/0/0 | 6.720→6.408 |
| physical-close-4 | 9.534 [6.132,16.808] | 266.721 [209.826,336.934] | 7/0/0 | 14.992→8.956 |
| gate-close-1 | 3.534 [2.353,5.206] | 21.890 [18.678,31.257] | 7/0/0 | 3.604→4.093 |
| gate-close-4 | 5.295 [3.886,262.690] | 287.111 [196.034,332.560] | 7/0/0 | 5.421→4.627 |

Four-producer release median maximum delay rises 47.615→896.103 µs; gate-only close rises 5.295→287.111 µs. Gate-close four-producer ranges overlap because of a baseline outlier; these point estimates are not universal latency bounds. No wake-latency improvement is claimed.

### Allocation diagnostics

Six separate heaptrack profiles use the exact frozen normal binaries, same input/environment bindings and original semantic receipts: fast blocking one producer, capacity release one producer, and capacity release four producers, each baseline/candidate. They do not supply timing or RSS comparison evidence. Raw allocation counts independently recompute and match heaptrack_print. All stacks, unresolved sites, source hashes and traces remain external; normal debug-0 inlining limits symbol attribution.

| Profile | Allocation calls A→B | Requested bytes A→B | Peak live requested bytes A→B |
| --- | ---: | ---: | ---: |
| blocking-1 | 65565→65565 | 1728259→1728323 | 677620→677684 |
| release-1 | 48→50 | 85554→85674 | 83221→83341 |
| release-4 | 84→92 | 88605→88893 | 85472→85752 |

Actual gate backing grows 8→40 bytes; its Arc allocation grows 24→56 bytes. Gate handles stay 8 bytes and senders 16 bytes. The component has two gates (one layout probe plus the real lane), explaining the fixed +64 requested bytes; production growth is +32 bytes per gate backing, not per process. Fast work has no additional allocation calls. Each freshly blocked producer shows one additional 24-byte allocation at blocking_send (the source-proven thread-waker Arc), plus one 32-byte TLS-destructor registration below Tokio semaphore Acquire::poll. The latter is first-use registration in these fresh producer threads, not a proven allocation on every later send. Release profiles therefore add 2/8 allocation calls for one/four producers, including that cold-thread cost. The candidate’s gate growth and waker remain real costs even when wait CPU falls.

### Source

- **Source:** The rejected safe implementation keeps one `Arc` gate owner whose backing contains the original recovered `Mutex<bool>` and a `Notify`. Closing writes false under that same mutex, unlocks, then notifies all registered waiters. Blocking send tries the original raw reservation once. Only Full enters the following private adapter; the original asynchronous path and final gate-fenced permit publication remain unchanged.

```text
on Full:
    reservation = pin(original reserve future)  // retained across all wakes
    closed = pin(gate.closed.notified())
    closed.enable()                             // before durable gate read
    waker = Arc(ThreadWake(current_thread))
    loop:
        if gate is closed or closed polls ready: recover original HostOp
        if reservation polls ready: publish through original final gate
        otherwise: park current thread
```

The original operation stays outside the future and every refusal returns that exact owner. The unpark token covers wake-before-park; retaining the reservation preserves Tokio FIFO position across spurious wakes. Physical close, gate-only close, capacity/close races, poison recovery, cancellation/drop and original source conservation passed nine deterministic candidate laws, alongside the original mechanism’s 92 default / 101 candidate owning tests, one doctest per configuration and seven SDK context guards. The private consumer separately passed normal library/executable Clippy in both configurations. Both frozen binaries passed all twelve full fixed-work controls (24 smokes). Correctness qualification does not negate the measured populated cost.

- **Reopen when:** One fixed initial scheduling opportunity and one additional `try_reserve` before creating/polling the retained parking future avoids transient Full costs while preserving long-wait CPU savings, gate-close recovery, exact HostOp ownership and the final publication fence. Compare that one bounded alternative against the current baseline with the same steady/pressure rows; do not infer success from the previous saturation gains or tune thresholds against these samples.

The immutable external run packet is `/home/dhedlund/dream-slot-1-disk/perf/node-substrate-blocking-ingress-2026-10-15-6642c1ea4/`; its qualification, tool/input/profile/dependency/quiet/source bindings and all 360 records are retained. The separate `node-substrate-blocking-ingress-alloc-2026-10-15-6642c1ea4/` sibling retains six heaptrack diagnostics. Executable bytes and complete source history remain outside this ledger; no source archive or duplicate raw archive is added here.
