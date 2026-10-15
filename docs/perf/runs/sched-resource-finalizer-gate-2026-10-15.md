# Scheduler resource-finalizer pending guard

The candidate uses the existing Acquire pending read to skip the slot-boundary
finalizer drain when no job is queued. It retains the same bounded drain for
pending jobs, queue publication, scheduler attachment, stopping/last-detach
protocol, and unconditional parking notification registration. No state,
allocation path or queue representation is added.

Both peers are ordinary release libraries (optimization 3, test=false, no
optional observers) from the same committed source, with only the private
candidate gate feature differing. The bench executable's Cargo artifact is
marked test=true; the called library is not test-configured. System allocator,
whole-command setup/assertions/destruction included. Workers claim and destroy
their actual SchedulerSet siblings on CPU2 or CPUs2–5, sharing one real VM
resource domain. Real allocation admission and final release enqueue every
populated job. Production callbacks must finish before retained-resource
cleanup. Compute executes committed jit_tailchain.beam and checks the exact
integer result. This is not a hosted application throughput measurement.

Each of 18 rows has seven pinned A/A pairs, then seven interleaved A/B pairs,
and two retained warm samples. CPU is wait4 child user+system; userspace PMUs
include the common Python launcher. All counter rows are fully scheduled.
Both peers pass all 18 smoke shapes with identical digests. Seven focused tests
pass: bounded chained callbacks in Running/Stopping, late enqueue while timer
parked, shared-domain resource DOWN and other scheduler wakes. Fresh-eyes source
review confirms queue publication, lifecycle and parking contracts.

Empty helper CPU falls 94.134%/99.464% for one/four siblings; retained-resource
empty helpers fall 93.985%/98.996%. Complete idle entries fall 2.474%/2.021%.
These support removing empty mutex work, not an equivalent application speedup.

All four populated four-sibling rows and two divergent compute rows were
repeated without changing source, binaries or inputs. Both runs remain below.
Batch64 complete-entry CPU changes +3.185% then -4.559%, with overlapping ranges
(initial baseline 1384.019–1538.914ms, candidate 1404.581–1494.098ms; repeat
1339.311–1565.199ms and 1349.626–1513.155ms). This does not establish a stable
batch64 slowdown or gain. One-job helper CPU is +0.170% then +2.615%, with
cycles +1.371% then -0.325% and overlapping ranges. A small populated helper
cost remains possible and is accepted explicitly against the demonstrated
empty-case saving; the added read/branch does execute on a positive probe.
Complete one-job four-sibling entries improve -2.046% then -1.382% CPU.
Compute's initial four-sibling empty -3.407% becomes -0.160%; one-sibling
retained +0.596% becomes -0.477%. No attributable compute gain or exact parity
is claimed. No minimum gain threshold was applied.

Selected cores were below 2.4% activity over the five-second precheck, with
powersave governors held constant. No builds or active child-agent work ran
during timing. Background processes exist; A/A CPU differences reach +4.134%
on the contended empty helper and -2.998% on the populated batch64 helper.
Raw host/per-CPU snapshots and every sample are retained; perfect quietness or
sub-percent populated/compute conclusions are not asserted.

Peak RSS changes span -1.368% to +0.968% on the initial matrix. The source adds
no persistent owner, allocation or cache; this is not evidence of a memory
saving. Linked section totals differ by +40 bytes (candidate text -408, data
-8, BSS +456 bytes); no resource layout changes. Timing variation may change
transient shared queue occupancy. Full ordinary-source promotion/replay and
owning-crate checks remain required before closing the finding.

The [index](sched-resource-finalizer-gate-2026-10-15.json) and
[raw packet](sched-resource-finalizer-gate-2026-10-15.json.zst) bind source,
features, build profiles, binaries, inputs, smoke/test logs, controllers and
all measurements. Positive changes mean more work/time.

| Work | Batch | Retained/worker | Owners | Run | AB instructions % | AB cycles % | AB CPU % | AA CPU % |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| helper | 0 | 0 | 1 | initial | -72.023 | -92.173 | -94.134 | -0.001 |
| helper | 0 | 1024 | 1 | initial | -71.950 | -92.128 | -93.985 | -0.055 |
| helper | 1 | 0 | 1 | initial | +0.542 | -0.089 | -0.362 | -0.010 |
| helper | 64 | 0 | 1 | initial | +0.009 | -0.123 | -0.061 | +0.051 |
| slot | 0 | 0 | 1 | initial | -0.532 | -2.205 | -2.474 | -0.859 |
| slot | 1 | 0 | 1 | initial | +0.064 | -0.427 | -0.344 | -0.227 |
| slot | 64 | 0 | 1 | initial | +0.014 | -0.249 | -0.289 | -0.045 |
| compute | 0 | 0 | 1 | initial | -0.000 | -0.283 | +0.082 | -0.880 |
| compute | 0 | 1024 | 1 | initial | +0.000 | +0.940 | +0.596 | -0.373 |
| compute | 0 | 1024 | 1 | repeat | -0.001 | -0.245 | -0.477 | +0.115 |
| helper | 0 | 0 | 4 | initial | -69.891 | -98.003 | -99.464 | +4.134 |
| helper | 0 | 1024 | 4 | initial | -68.824 | -97.300 | -98.996 | -0.595 |
| helper | 1 | 0 | 4 | initial | +0.026 | +1.371 | +0.170 | +1.581 |
| helper | 1 | 0 | 4 | repeat | +0.254 | -0.325 | +2.615 | +0.512 |
| helper | 64 | 0 | 4 | initial | -0.006 | -0.603 | -1.301 | -2.998 |
| helper | 64 | 0 | 4 | repeat | +0.158 | -1.989 | -3.742 | -2.875 |
| slot | 0 | 0 | 4 | initial | -0.587 | -2.522 | -2.021 | +0.511 |
| slot | 1 | 0 | 4 | initial | -1.152 | -1.847 | -2.046 | +0.801 |
| slot | 1 | 0 | 4 | repeat | -0.993 | -0.536 | -1.382 | +0.715 |
| slot | 64 | 0 | 4 | initial | +0.560 | -1.841 | +3.185 | +1.777 |
| slot | 64 | 0 | 4 | repeat | +0.467 | -1.374 | -4.559 | -1.891 |
| compute | 0 | 0 | 4 | initial | -0.001 | -3.273 | -3.407 | +0.062 |
| compute | 0 | 0 | 4 | repeat | -0.001 | +0.059 | -0.160 | -0.085 |
| compute | 0 | 1024 | 4 | initial | -0.001 | +0.123 | -0.023 | -0.632 |
