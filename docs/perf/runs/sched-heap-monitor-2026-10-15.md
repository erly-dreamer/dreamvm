# Conditional GC-monitor heap capture: rejected peers

Retain the original scheduler implementation. The monitor-only post-slot heap
observation is genuinely unused on noncollecting slots, and assembly retains
its helper call before the later collection check. Neither a separate guard nor
sharing the existing self-GC completion branch establishes a target CPU/cycle
improvement in the matched comparisons. No fixed percentage threshold is used.
The [owning rejected ledger](../rejected/dreamvm-sched.md) carries both variants,
complete measurements, source sketches and reopen conditions.

## Work and evidence

The private owning driver uses actual bytecode through run_entry on one/four
fully wired SchedulerSet owners in one VM. Each scheduler is claimed and
retired on its final worker. The leader loads before the parent starts all
workers; all workers finish before any scheduler shuts down. Bounded channels
and failure reports prevent a peer panic from wedging a barrier.

Tail runs one jit_tailchain compute job per owner. Yield runs short processes
calling real selected erlang:yield/0. Allocation returns the length of a live
20000-element list; explicit self-GC calls real minor collection. Default-
release smokes and every comparison leg check exact results and logical slots.
The feature-enabled separate census proves target slots without collection and
actual collecting controls; its counters are absent from timed binaries. The
short allocation8/four row has two jobs per owner; it is not long steady state.
Long allocation32/four has eight per owner, still a bounded control.

Commands include construction, loading, spawning, result checks and teardown.
They do not measure an isolated header lookup, mutex, wake latency or application
throughput. CPU is wait4 child user+system time. Userspace instructions/cycles
include the common launcher; raw perf task-clock, ranges, complete outputs and
host snapshots are retained. All rows use seven alternating A/A pairs before
seven alternating A/B pairs, CPU2 or CPUs2–5, default release and System
allocation. No builds or other timing campaigns run concurrently. Pinned OTP
independently confirms compute results, yield=true, live-list length20000 and
minor self-GC=true. Erly and lock/toolchain identities are recorded.

The first smoke wrapper used the previous experiment's occupancy field in a
print label and stopped after one successful input. No decision timing ran;
its partial log and exclusion note are retained. The corrected full eight-input
smoke passes for each peer, and every longer input passes for both frozen
original and MERGED executables. Longer comparisons reuse those exact binaries
under a separately committed input revision; they never overwrite short rows.

## Outcome and limits

Separate-guard target yield CPU is -0.013%/-0.178%, cycles -0.064%/+0.796%;
compute CPU is +1.731%/+0.711%. MERGED short yield CPU is +0.402%/-0.292%,
cycles +0.379%/-0.062%. Longer MERGED yield removes 0.458%/0.387%
instructions but is +0.849%/+0.613% CPU and +0.394%/+0.656% cycles.
Four-owner A/A CPU +1.323% prevents calling the latter an established cost
or parity bound. Longer tail CPU is +0.772%/+0.505%, with A/A +0.785%/
+0.114%. Longer allocation4 costs +2.980% CPU/+3.013% cycles, with A/A
CPU -2.307%. Longer self-GC4 improves CPU1.682%/cycles1.864%; the complete
controls are mixed, rather than universally slower. No target or application
gain is established. Conditional zeros and coupling capture to completion do
not make the original easier to read, so an unqualified tie is not selected.

Both private peers, selectors and their temporary workload are deleted. The
production scheduler files match the source before this experiment byte for
byte. The [index](sched-heap-monitor-2026-10-15.json) and compressed packet bind
three frozen source trees/binaries, exact compile environments, all24 rows,
inspection scripts and output, guards and exclusions. Git retains historical
workload sources for replay. No public behavior or API changes; no backlog entry.

Private unit selection does not affect the production library used by separate
integration binaries. Thus no real monitor-event, max-heap or self-GC integration
qualification is falsely attributed to the peers. Their source reviews verify
capture-before-reply, predicates and refusal/order retention; production is
restored rather than promoted. Restoration is checked against the pre-experiment
files. Restored-source formatter and all-target clippy pass; owning library
nextest runs 481 tests successfully with one skipped. No whole-crate or
workspace green result is inferred from this focused check.

## All comparisons

Negative values mean less work/time. The index retains absolute medians and
ranges; this table retains every delta, including controls and noise.

| Campaign | Work | Owners | Instructions % | Cycles % | CPU % | A/A cycles % | A/A CPU % |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| separate | tail | 1 | -0.002 | +0.424 | +1.731 | -0.163 | +0.188 |
| separate | tail | 4 | +0.000 | +0.649 | +0.711 | -0.087 | -0.281 |
| separate | yield | 1 | -0.370 | -0.064 | -0.013 | +0.117 | +0.487 |
| separate | yield | 4 | -0.363 | +0.796 | -0.178 | +1.751 | +1.773 |
| separate | allocate | 1 | -0.000 | +0.185 | +0.084 | +0.317 | -0.252 |
| separate | allocate | 4 | +0.010 | +0.141 | -0.098 | -0.491 | -2.055 |
| separate | self-gc | 1 | -0.169 | -0.204 | -0.171 | -0.222 | +0.077 |
| separate | self-gc | 4 | -0.155 | -0.261 | -0.775 | +1.624 | +1.545 |
| merged | tail | 1 | -0.000 | +1.005 | +1.016 | +0.613 | +0.258 |
| merged | tail | 4 | +0.000 | +0.120 | -0.130 | -0.198 | -0.181 |
| merged | yield | 1 | -0.364 | +0.379 | +0.402 | -0.177 | -0.529 |
| merged | yield | 4 | -0.325 | -0.062 | -0.292 | -1.622 | -1.617 |
| merged | allocate | 1 | -0.004 | +0.326 | -0.123 | +0.078 | -0.264 |
| merged | allocate | 4 | +0.006 | -1.862 | +1.231 | +3.867 | +4.883 |
| merged | self-gc | 1 | -0.183 | -0.158 | -0.319 | -0.361 | -0.142 |
| merged | self-gc | 4 | -0.154 | -1.112 | -0.218 | +0.455 | -0.229 |
| merged-long | tail | 1 | -0.001 | +0.542 | +0.772 | +0.905 | +0.785 |
| merged-long | tail | 4 | -0.001 | +0.499 | +0.505 | +0.128 | +0.114 |
| merged-long | yield | 1 | -0.458 | +0.394 | +0.849 | +0.352 | +0.256 |
| merged-long | yield | 4 | -0.387 | +0.656 | +0.613 | +1.343 | +1.323 |
| merged-long | allocate | 1 | -0.001 | +0.253 | +0.566 | -0.081 | -0.010 |
| merged-long | allocate | 4 | +0.063 | +3.013 | +2.980 | -0.753 | -2.307 |
| merged-long | self-gc | 1 | -0.247 | +0.172 | +0.172 | -0.663 | -0.243 |
| merged-long | self-gc | 4 | -0.236 | -1.864 | -1.682 | -0.536 | -0.289 |
