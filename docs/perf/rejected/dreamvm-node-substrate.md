# dreamvm-node-substrate rejected performance changes

## Entering the reservation adapter on the first full ingress reservation

- **Idea:** Replace the unbounded `try_reserve` / gate-check / `thread::yield_now` loop in `SelectedBoundedHostOpSender::blocking_send` with one retained asynchronous reservation driven by a thread-unparking waker. A gate-close notification wakes blocked senders even while the physical receiver remains alive.
- **Verdict:** `slower` on the populated four-producer steady control. The saturation finding is genuine and remains active; this rejects the immediate-parking variant, not the need to stop indefinite spinning.
- **Evidence:** Measured 2026-10-15 against the then-current ordinary normal library, with identical source, toolchain, dependency state and profiles; only direct `blocking-ingress-parking` differs. The baseline uses the original unlimited yield loop. Both libraries and the private executable are opt-level 3, debug 0, assertions/overflow checks off, `test=false`, with no observers or scheduler test dependency. Rust is 1.95.0. The host is Intel(R) Core(TM) Ultra 9 285HX. Each row has two warm observations, seven A/A baseline pairs and seven interleaved A/B pairs. One producer uses CPU 2; four producers use CPUs 2–5. All 360 records validate their original receipts. All 720 usable hardware instruction/cycle counters and 360 software task-clock counters are 100% scheduled.

The populated four-producer control regresses CPU from 79.499 to 100.070 ms (+25.876%), with disjoint ranges and all seven pairs adverse (+18.740% to +40.884%). Instructions rise 7.352%, disjoint and all seven adverse (+2.623% to +9.829%); user cycles rise 0.794% inside overlapping ranges. A/A CPU changes −2.026%. The unchanged source API/control is a real capacity-64 channel with 32 existing messages, four OS producers and one concurrent OS consumer sharing four CPUs. It is steady contention without a calibrated hold. An initial Full enters the adapter, whose first future poll can still find ready capacity without parking. The comparison does not count actual parks or isolate the regression solely to wakes; extra scheduling/wakeup work is a hypothesis. This common steady cost outweighs selecting this variant despite its saturation CPU benefit.

All six deliberately held pressure rows cut whole-command CPU 99.663–99.772%, with disjoint CPU/cycle/instruction ranges and all seven pairs favorable. The declared 200 ms hold remains; these are CPU savings while waiting, not reduced waiting duration. All other steady CPU/cycle ranges overlap. Small disjoint instruction increases in fast blocking, one-producer populated and async controls are retained below rather than treated as throughput gains or ignored.

### Workload and custody

`blocking_ingress_consumer` is a private normal executable in the owning crate. It transports genuine owned `HostOp::OffVmSendSource` values over the actual bounded sender and shutdown gate. Typed payload encoders never run here: exact source IDs and once-only destruction qualify ingress ownership, not downstream VM execution. Every accepted/recovered operation is checked; each producer’s FIFO is checked in threaded steady controls. No mock VM, private test hooks, second HostOp queue, replacement allocator or algorithmic unsafe participates. Public SDK blocking-context rules separately passed seven real guard tests.

Six steady rows perform a fixed 65536 operations, chosen before the first build. Single-producer blocking/async/try rows send then consume; one-producer populated retains a 32-message prefix in capacity 64. Four-producer empty work has capacity 65537 and drains after all producers finish; populated work uses capacity 64 with its real concurrent consumer. Async fast work uses one current-thread Tokio runtime. Pressure rows hold a capacity-one prefilled lane for a declared 200 ms, then release capacity, physically drop the receiver, or close only the gate while the receiver stays open. One/four producers each retain one original operation. All starts precede release, completions follow it, and no producer completes while capacity is held. Thread scheduling and hold overshoot are included.

Whole-command CPU is child user+system time from wait4; PMU scope includes the frozen Python wait4 wrapper and inherited workload. Construction, source creation, barriers, verification and destruction are included. Peak RSS is child peak RSS. This is bounded-ingress component evidence, not application throughput, SDK end-to-end latency, or a VM memory-saving claim.

### Full comparison

A/B values are seven-run medians; deltas are relative to baseline. I/C are user instructions/cycles in millions, CPU is child user+system milliseconds and RSS is KiB. A/A deltas below are I/C/CPU against the same baseline binary. All raw warm observations, A/A and A/B ranges and paired signs remain in the external packet.

| Work | Instructions M A→B (%) | Cycles M A→B (%) | CPU ms A→B (%) | A/A I/C/CPU % | RSS KiB A→B |
| --- | ---: | ---: | ---: | ---: | ---: |
| blocking-1 | 168.013→168.144 (+0.078) | 106.264→106.007 (-0.242) | 10.925→10.858 (-0.613) | -0.001/+0.715/+0.447 | 11816→11816 |
| blocking-4 | 193.134→193.317 (+0.095) | 213.821→214.475 (+0.306) | 60.298→59.720 (-0.959) | +0.098/+0.375/+0.039 | 16912→16932 |
| populated-1 | 168.063→168.194 (+0.078) | 106.480→106.576 (+0.090) | 10.973→11.057 (+0.766) | +0.000/+0.558/+0.958 | 11812→11812 |
| populated-4 | 202.713→217.617 (+7.352) | 352.819→355.618 (+0.794) | 79.499→100.070 (+25.876) | -0.268/-0.168/-2.026 | 11812→11812 |
| async-1 | 251.520→253.551 (+0.807) | 156.008→156.649 (+0.411) | 20.398→20.253 (-0.711) | +0.001/+0.526/+1.161 | 11816→11816 |
| try-1 | 166.063→166.062 (-0.001) | 106.153→106.343 (+0.178) | 10.979→11.137 (+1.439) | -0.000/+0.242/+1.709 | 11812→11812 |
| release-1 | 163.244→84.085 (-48.491) | 286.391→50.765 (-82.274) | 200.355→0.658 (-99.672) | +0.069/-0.172/-0.010 | 11812→11816 |
| release-4 | 332.819→84.132 (-74.721) | 1505.927→51.182 (-96.601) | 792.323→1.809 (-99.772) | -0.956/-6.645/-3.177 | 11816→11812 |
| physical-close-1 | 163.418→84.093 (-48.541) | 282.244→51.245 (-81.844) | 200.352→0.676 (-99.663) | -0.003/-0.633/-0.027 | 11808→11812 |
| physical-close-4 | 325.847→84.136 (-74.179) | 1506.547→50.883 (-96.623) | 790.541→1.821 (-99.770) | -1.261/+1.398/+0.385 | 11816→11816 |
| gate-close-1 | 163.020→84.091 (-48.417) | 282.416→50.894 (-81.979) | 200.348→0.643 (-99.679) | +0.071/+0.071/+0.002 | 11812→11816 |
| gate-close-4 | 324.092→84.145 (-74.037) | 1505.174→51.310 (-96.591) | 785.579→1.946 (-99.752) | -2.838/+3.526/-1.270 | 11816→11796 |

The critical populated-four CPU ranges are A [75.733,82.786] / B [95.252,110.767] ms; instructions A [201.307,210.106] / B [214.690,223.332] million. Both are disjoint and all seven pairs adverse. User cycles A [336.326,368.596] / B [353.410,364.705] million overlap; five cycle pairs are adverse. The baseline A/A CPU ranges overlap. All six pressure rows have disjoint favorable CPU/cycle/instruction ranges and seven favorable pairs in each metric. All other steady CPU/cycle ranges overlap.

The following smaller steady instruction increases are disjoint and adverse in all seven pairs, while their CPU/cycle ranges overlap:

| Work | A instruction range M | B instruction range M | Adverse/favorable/equal |
| --- | ---: | ---: | ---: |
| blocking-1 | [168.011,168.015] | [168.069,168.146] | 7/0/0 |
| populated-1 | [167.987,168.066] | [168.121,168.197] | 7/0/0 |
| async-1 | [251.520,251.522] | [253.479,253.554] | 7/0/0 |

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
