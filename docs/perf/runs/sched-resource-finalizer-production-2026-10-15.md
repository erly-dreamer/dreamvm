# Ordinary scheduler finalizer guard qualification

Select the existing pending-bit guard for empty slot-boundary finalizer drains.
It removes two empty shared-queue mutex acquisitions while retaining positive
bounded drains, publication/wakes, callback ordering, stopping and last-detach
authority. No queue layout, allocation path or retained owner is added. The
experiment selector is deleted. The maintained workload remains private to the
owning crate behind its direct default-off bench feature.

The [initial comparison](sched-resource-finalizer-gate-2026-10-15.md) retains
18 shapes and six targeted repetitions. Two later ordinary-source replays below
retain twelve representative shapes each. Both source boundaries were committed
before measurement. Every row has seven pinned A/A pairs, seven interleaved A/B
pairs and two warm samples. The baseline is the frozen original unconditional
drain; both ordinary candidates have the same non-experimental feature set.
All called libraries are release optimization 3, test=false, no optional observers,
System allocator. The bench main's Cargo artifact is test=true; its library is
not test-configured. CPU is wait 4 child user+system; userspace PMUs include the
common launcher. All counters have 100% scheduling.

The workload uses one/four actual SchedulerSet siblings sharing one VM resource
domain. Populated cases admit and finally release real resources; every
production callback must finish before cleanup. Compute executes committed
jit_tailchain.beam and checks its result. All twelve smoke shapes agree with the
baseline. Default scheduler tests pass 479, with one skipped; seven focused
candidate tests additionally cover chained callbacks crossing batch bounds,
Running/Stopping, shared-domain DOWN, late enqueue during timer parking and
other wakes. Formatting and all-target Clippy with required integration-test
observers pass, as does ordinary library/bench Clippy. An initial observer-free
all-target command could not compile existing observer-dependent integration
helpers; its log is retained. The bench-entry items-after-test-module lint was
fixed before these final builds. These are owning-crate checks, not a workspace
suite or release acceptance.

Empty helper CPU is -94.150%/-99.467% in the first ordinary replay and
-94.133%/-99.477% in the final replay (one/four siblings). Complete idle-entry
CPU is -2.113%/-2.174%, then -0.555%/-2.851%; instructions fall about 0.55%.
This qualifies removing empty auxiliary work, not a corresponding application
speedup. Populated results vary: four-sibling batch 64 complete-entry CPU is
+3.122% then -2.934%, with initial experimental results +3.185%/-4.559% also
retained. One-job complete entries improve -1.558% then -4.390%. Saturated helper
costs remain mixed, including possible small positive costs. Compute CPU stays
near zero with both signs; no attributable compute gain or exact parity claim.

**The measured component RSS cost is accepted explicitly.** Peak RSS increases
19.833–32.315% in the first ordinary replay and 18.628–32.455% in the final one.
Two paired compute smaps repetitions on the final source observe executable-file
RSS 20,256→29,172 KiB and 20,376→29,188 KiB, while anonymous memory differs by at most
4 KiB. Both peers run exactly 4,199 compute slots and the same digest. The earlier
pair reproduces the same file-page effect. This is actual observed component
footprint, not noise or a memory saving. It does not establish application RSS
cost, permanent algorithmic storage growth, or harmlessness under pressure.
The linked section total is +4 bytes against the original binary; initial private
experiment total +40 bytes. Exact size output is retained.

A benchmark source-placement hypothesis was tested by restoring the private
module declaration after production inclusion while keeping its public entry
before the included tests for linting. The rebuilt binary is bit-identical, so
that hypothesis is refuted. It did not cure RSS. The source boundary still got
its own full replay, and neither earlier measurements nor the footprint cost
are discarded. Acceptance rests on the demonstrated empty-drain CPU savings,
small readable existing-flag guard and unchanged storage ownership, with this
component image footprint cost disclosed.

Separate heaptrack diagnostics retain all eight traces. The initial runs finish
the application/trace, then their automatic GUI launch aborts; record-only reruns
complete cleanly. Empty allocation counts are 16,659/16,660 initially and
16,662/16,657 on repeat; populated counts 33,051/33,049 and 33,053/33,050. Every
rounded peak is 3.26M. These similar counts/rounded peaks are not exact equality
or allocation-saving evidence. Profiler timings/RSS are not ordinary timings.

No builds or active child-agent work ran during timing. Successful five-second
prechecks put selected cores below 3.9% activity, governors powersave held
constant. A boundary precheck at 5.0% stopped before timing; its snapshot is
retained. Contended A/A CPU variation reaches -13.567% on the first empty helper
and +5.876% in the final replay. The raw host/per-CPU snapshots retain background
activity; perfect quietness or sub-percent conclusions are not claimed.

The [index](sched-resource-finalizer-production-2026-10-15.json) and
[raw packet](sched-resource-finalizer-production-2026-10-15.json.zst) bind source,
input/fixture hashes, profiles, features, binaries, all samples, diagnostics,
heap traces, controllers and validation logs. Positive percentages mean more
work/time. These component ratios cannot be combined with earlier changes or
substituted for full application recovery.

| Work | Batch | Retained/worker | Owners | Replay | AB instructions % | AB cycles % | AB CPU % | AB RSS % | AA CPU % |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| helper | 0 | 0 | 1 | first_replay | -72.021 | -92.244 | -94.150 | +32.315 | +0.024 |
| slot | 0 | 0 | 1 | first_replay | -0.546 | -1.174 | -2.113 | +27.431 | +0.639 |
| compute | 0 | 0 | 1 | first_replay | +0.000 | +0.938 | +0.108 | +21.459 | +0.268 |
| compute | 0 | 1024 | 1 | first_replay | -0.002 | +0.668 | -0.268 | +20.754 | -0.160 |
| helper | 0 | 0 | 4 | first_replay | -69.583 | -97.979 | -99.467 | +30.463 | -13.567 |
| helper | 1 | 0 | 4 | first_replay | +0.398 | +0.264 | +0.867 | +30.268 | +0.458 |
| helper | 64 | 0 | 4 | first_replay | +0.095 | -2.824 | -4.801 | +28.672 | -5.462 |
| slot | 0 | 0 | 4 | first_replay | -0.563 | -1.771 | -2.174 | +25.660 | -1.319 |
| slot | 1 | 0 | 4 | first_replay | -1.440 | -0.393 | -1.558 | +26.203 | +1.429 |
| slot | 64 | 0 | 4 | first_replay | -0.052 | +0.737 | +3.122 | +25.753 | -0.826 |
| compute | 0 | 0 | 4 | first_replay | -0.000 | +0.108 | -0.693 | +20.044 | +0.152 |
| compute | 0 | 1024 | 4 | first_replay | -0.002 | -0.013 | -0.515 | +19.833 | +0.330 |
| helper | 0 | 0 | 1 | final_replay | -72.023 | -92.247 | -94.133 | +32.455 | +0.001 |
| slot | 0 | 0 | 1 | final_replay | -0.551 | -0.828 | -0.555 | +28.578 | +0.264 |
| compute | 0 | 0 | 1 | final_replay | -0.000 | +0.462 | -0.029 | +19.775 | +0.230 |
| compute | 0 | 1024 | 1 | final_replay | -0.001 | +0.514 | +0.556 | +20.765 | -0.166 |
| helper | 0 | 0 | 4 | final_replay | -69.805 | -98.010 | -99.477 | +30.332 | +5.876 |
| helper | 1 | 0 | 4 | final_replay | +0.248 | +0.109 | -0.251 | +30.071 | -1.020 |
| helper | 64 | 0 | 4 | final_replay | -0.104 | -0.840 | +1.842 | +30.420 | -1.389 |
| slot | 0 | 0 | 4 | final_replay | -0.557 | -2.519 | -2.851 | +26.777 | +0.581 |
| slot | 1 | 0 | 4 | final_replay | -1.156 | -3.947 | -4.390 | +26.595 | -0.464 |
| slot | 64 | 0 | 4 | final_replay | +0.564 | +0.079 | -2.934 | +26.077 | +5.134 |
| compute | 0 | 0 | 4 | final_replay | -0.001 | +0.150 | -0.565 | +19.743 | -0.137 |
| compute | 0 | 1024 | 4 | final_replay | -0.001 | +0.640 | +0.202 | +18.628 | -0.020 |
