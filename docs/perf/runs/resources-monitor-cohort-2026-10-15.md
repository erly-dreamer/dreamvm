# Ordered native-resource monitor cohort cleanup

Select cohort filtering above sixteen monitors in target-exit and allocation-
final-release cleanup. The original implementation repeatedly retained the
same opposite index for each withdrawn token: 4096 monitors on one allocation
and target required 8,390,656 comparisons under the shared finalizers mutex.
The selected code filters each affected opposite bucket once, using the
already sorted withdrawn cohort, while retaining original per-token primary
removal, reservation retirement and callback enqueue order.

Serial assignment and both index appends occur under the original domain mutex;
the checked global serial never wraps. Demonitor, rollback, retain and removal
preserve order, including gaps. A binary search for the current member skips
buckets already filtered to unrelated survivors. Opposite singleton buckets
retain the original one-token predicate, avoiding a cohort search for every
member of a fan-in/out. Small owning cohorts use the original helpers.
The cutoff is a measured bounded choice, not a universal crossover.

No monitor layout, index storage or admission/refusal contract changes. Entries
remain 64 bytes. The existing owning vector stays intact for searches; there is
no added scratch allocation, slot metadata or sorting. This removes repeated
compaction under the mutex; no exact mutex-hold, tail-latency or RSS improvement
is claimed. Private algorithm changes need no public behavior/API documentation.

## Workload and qualification

The maintained owning `native_registration::cohort_perf::fixed_work` driver uses
actual NativeResourceArc values, leases, monitor admission, demonitoring,
allocation final release, domain target exit, callback jobs and finalizer drains.
A unit liveness provider removes canonical VM PID records before forwarding the
actual domain exit hook. Dense cohorts share one allocation and target. Mixed
cases interleave 64 unrelated survivor monitors; crossed cases distribute over
four allocations and targets; fan cases give every opposite bucket one token.
An unchanged direct-demonitor row controls registration/ordinary removal work.
One/four owners share the same resource domain, with actual strong Notify
custody retained through draining. Explicit drains coalesce notification permits;
there is no scheduler waiter or wake-latency measurement.

The measured command includes resource creation, registration, cleanup, expected-
event bookkeeping, callback publication/draining, validation and final sorting.
It is a complete typed-resource fixture lifecycle, not isolated cleanup, an
interpreter/NIF benchmark or an application speedup. Callback functions need no
environment API and reuse the empty unit callback environment. Exact callback
Event equality checks token, allocation and target identities; one owner also
checks original FIFO. Concurrent drainers can finish out of enqueue order, so
four-owner rows check sorted exact membership. Normalized digests exclude the
process-global opaque monitor serial and agree across every comparison leg.

Separate semantic tests check both indexes, nonempty buckets, sorted serials,
exact reservations, real demonitor/dead-target rollback gaps, mixed survivors,
capacity refusal and the 16/17 boundary. A real final-release/exit race checks
complete retirement, exact ordered callback tokens and no retained witnesses.
With no drainer during that race, the first successful weak upgrade pins all
remaining jobs; otherwise all callbacks are absent. A strengthened existing
scheduler control creates eighteen actual monitors, demonitors one, terminates
the genuine sibling resident and drains seventeen callbacks on the primary.
It exercises the selected batch branch through the runtime live-set producer.

Every row has seven pinned alternating A/A pairs followed by seven alternating
A/B pairs on CPU 2 or CPUs 2–5 of the same cpu_core PMU. Peers use ordinary
owning-crate default-release builds, matching dependencies, System allocation
and the same toolchain. No builds or other timing campaigns run concurrently.
CPU is wait4 child user+system time; instructions/cycles are userspace counters
including the common launcher. Raw perf task-clock, host snapshots, output,
medians and ranges remain in the packet. Erly state and Cargo.lock agree before
and after the campaigns. The powersave governor is held constant.

Source and the [input plan](../experiments/resources-monitor-cohort-2026-10-15.json)
were committed before measurement. Baseline methods remain original; private
peers select their batch implementation only through a test compile-time flag.
Final production deletes that flag and both duplicate methods. Exact bodies
match the selected private peer, but final code generation has its own replay.
The [index](resources-monitor-cohort-2026-10-15.json) binds four source trees,
compiler environments, executable hashes, commands and compressed raw evidence.
Replay the recorded ordinary release build and runtime environment, then the
recorded ignored-test arguments. No experiment branch or tag is required.

## Results and accepted costs

The first 38-row comparison batches every nonsingleton cohort. Dense N4096 exit
CPU improves 48.436%/12.237% and final release 60.547%/23.749% for one/four owners.
However mixed N16 final release costs 2.807%/10.467% CPU and 1.752%/14.203% cycles,
with A/A CPU -0.014%/-1.227%. Mixed N16 exit costs 3.157%/0.406% CPU.
Reject that small-cohort cutoff; the owning rejected ledger preserves the
self-contained variant and its fan/demonitor costs.

The second 46-row comparison retains original cleanup through sixteen tokens.
Mixed N4096 exit improves CPU 48.621%/14.223%, final release 60.927%/25.803%.
Boundary mixed N17 exit is +0.955%/-0.458% CPU, N32 +0.073%/-0.885%;
final release N17 -0.054%/+0.905% (four-owner A/A +4.956%), N32
-0.884%/-2.662%. Thus the tested boundary does not reproduce the first peer's
10% small-mixed cost. This does not establish every population crossover.
Threaded costs remain: dense N16 exit +2.260% CPU/+4.108% cycles;
dense N256 final release +4.445% CPU/+2.061% cycles (A/A CPU -3.506%);
unchanged demonitor +4.624% CPU/+9.722% cycles (A/A +1.626%).

Eighteen longer final-production controls use 262144 primary monitors total,
rounded down to a divisible count for N17. Mixed N4096 exit improves CPU
50.080%/14.440% and cycles 48.880%/21.117%; final release improves CPU
63.362%/28.182% and cycles 60.172%/37.675%. Singleton exit is
-0.275%/+3.359% CPU with -0.306%/+4.671% cycles (A/A -0.355%/+0.804%);
singleton final release is +0.028%/-0.973% CPU. Four-owner mixed N16 exit/final
release are -2.941%/-0.478% CPU, with A/A +3.883%/-2.709%.

Retain the final costs too: four-owner fan exit +0.582% CPU/+1.218% cycles
(A/A -3.121%); fan final release +4.622% CPU/+3.832% cycles (A/A -1.160%);
mixed N17 final release +4.553% CPU/+6.773% cycles (A/A -1.004%);
unchanged demonitor +2.972% CPU/+2.501% cycles (A/A -1.843%). Crossed N256
final release is +10.866% CPU/+11.504% cycles, but A/A CPU shifts +17.746%:
this coupled threaded row is uncertain, not evidence of equivalent timing.
Its private peer was +3.166% CPU/+0.410% cycles. Do not subtract campaign
ratios to claim an isolated cutoff or code-generation effect.

Select the bounded, allocation-free filter for its measured large-cohort gains
and removal of quadratic shared-mutex compaction, accepting these disclosed
control costs and uncertainty. The result predicts neither an application mix
nor a net application gain or universal concurrency improvement.

## Validation

All 306 owning-crate tests and doctests pass; formatter and resources all-target
Clippy pass. Both actual scheduler controls and both Rustler DOWN/final-owner
callback consumers pass. Scheduler all-target Clippy passes with its
`test-observability` feature. The default-only all-target attempt exposed
integration tests using observability-only helpers; its failure is preserved,
as is an initial overly qualified nextest filter that selected zero tests.
Neither is counted as a passing test. Fresh-eyes review covers the invariant,
harness, race, production promotion and runtime consumer change. Evidence
packet review independently verified all 102 rows, four source/executable
identities, raw hashes and 43 artifacts, with no closure blocker.

## Counter results

All deltas are percentages against the matching original baseline. Raw medians,
ranges and all seven pairs for each row remain in the index/sidecar.

| Campaign | Action | Shape | Cohort | Owners | Work | Instructions | Cycles | CPU | A/A CPU |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| cutoff1 | exit | dense | 1 | 1 | 65536 | +0.136 | +0.044 | -0.269 | +0.131 |
| cutoff1 | exit | dense | 1 | 4 | 65536 | +0.103 | -1.601 | -1.985 | +0.655 |
| cutoff1 | exit | dense | 16 | 1 | 65536 | -3.620 | -2.436 | -3.160 | -1.268 |
| cutoff1 | exit | dense | 16 | 4 | 65536 | -1.583 | -1.630 | -0.868 | -2.327 |
| cutoff1 | exit | dense | 256 | 1 | 65536 | -17.782 | -7.810 | -10.245 | +0.526 |
| cutoff1 | exit | dense | 256 | 4 | 65536 | -14.126 | +1.187 | -0.517 | -0.311 |
| cutoff1 | exit | dense | 4096 | 1 | 65536 | -75.644 | -41.120 | -48.436 | +0.108 |
| cutoff1 | exit | dense | 4096 | 4 | 65536 | -73.082 | -17.018 | -12.237 | -1.721 |
| cutoff1 | exit | mixed | 16 | 1 | 65536 | -0.817 | +2.677 | +3.157 | -0.194 |
| cutoff1 | exit | mixed | 16 | 4 | 65536 | -0.822 | +0.841 | +0.406 | +1.040 |
| cutoff1 | exit | mixed | 4096 | 1 | 65536 | -74.579 | -41.509 | -48.472 | +0.012 |
| cutoff1 | exit | mixed | 4096 | 4 | 65536 | -72.706 | -19.580 | -15.188 | +1.107 |
| cutoff1 | exit | crossed | 256 | 1 | 65536 | -0.923 | -0.450 | -0.415 | -0.407 |
| cutoff1 | exit | crossed | 256 | 4 | 65536 | -0.485 | -0.380 | -0.759 | +0.772 |
| cutoff1 | exit | fan | 256 | 1 | 65536 | -0.038 | +0.465 | +0.902 | -0.449 |
| cutoff1 | exit | fan | 256 | 4 | 65536 | +0.074 | +1.948 | +5.672 | -2.859 |
| cutoff1 | exit | fan | 4096 | 1 | 65536 | -0.031 | +0.334 | +0.200 | -0.185 |
| cutoff1 | exit | fan | 4096 | 4 | 65536 | -0.576 | -9.767 | -3.813 | +1.815 |
| cutoff1 | drop | dense | 1 | 1 | 65536 | -0.229 | +0.381 | +0.292 | +0.233 |
| cutoff1 | drop | dense | 1 | 4 | 65536 | -0.187 | +0.068 | +0.175 | -2.873 |
| cutoff1 | drop | dense | 16 | 1 | 65536 | -5.727 | -3.421 | -4.745 | -0.164 |
| cutoff1 | drop | dense | 16 | 4 | 65536 | -2.332 | -0.424 | +1.086 | -1.568 |
| cutoff1 | drop | dense | 256 | 1 | 65536 | -21.102 | -11.089 | -17.615 | -0.080 |
| cutoff1 | drop | dense | 256 | 4 | 65536 | -16.486 | -6.465 | -6.513 | +2.020 |
| cutoff1 | drop | dense | 4096 | 1 | 65536 | -78.011 | -48.046 | -60.547 | -1.174 |
| cutoff1 | drop | dense | 4096 | 4 | 65536 | -76.164 | -30.296 | -23.749 | -0.746 |
| cutoff1 | drop | mixed | 16 | 1 | 65536 | -1.120 | +1.752 | +2.807 | -0.014 |
| cutoff1 | drop | mixed | 16 | 4 | 65536 | -0.154 | +14.203 | +10.467 | -1.227 |
| cutoff1 | drop | mixed | 4096 | 1 | 65536 | -76.598 | -50.005 | -61.358 | +0.146 |
| cutoff1 | drop | mixed | 4096 | 4 | 65536 | -75.791 | -30.778 | -23.416 | +0.186 |
| cutoff1 | drop | crossed | 256 | 1 | 65536 | -2.127 | -0.433 | -0.623 | -0.208 |
| cutoff1 | drop | crossed | 256 | 4 | 65536 | -1.170 | -2.634 | -3.135 | +1.705 |
| cutoff1 | drop | fan | 256 | 1 | 65536 | -0.437 | +0.132 | +0.672 | -0.212 |
| cutoff1 | drop | fan | 256 | 4 | 65536 | -0.553 | -2.448 | -1.202 | -0.970 |
| cutoff1 | drop | fan | 4096 | 1 | 65536 | -0.472 | +1.131 | +0.853 | -0.484 |
| cutoff1 | drop | fan | 4096 | 4 | 65536 | -0.545 | +1.011 | -0.023 | -1.617 |
| cutoff1 | demonitor | crossed | 16 | 1 | 65536 | -0.039 | +0.292 | -0.045 | +0.699 |
| cutoff1 | demonitor | crossed | 16 | 4 | 65536 | +0.096 | +3.983 | +1.839 | +4.162 |
| cutoff16 | exit | dense | 1 | 1 | 65536 | +0.129 | -0.015 | +0.036 | -0.016 |
| cutoff16 | exit | dense | 1 | 4 | 65536 | +0.082 | -0.665 | -1.419 | -1.267 |
| cutoff16 | exit | dense | 16 | 1 | 65536 | +0.415 | +0.575 | +0.067 | +0.186 |
| cutoff16 | exit | dense | 16 | 4 | 65536 | +0.783 | +4.108 | +2.260 | +0.698 |
| cutoff16 | exit | dense | 256 | 1 | 65536 | -17.828 | -7.836 | -10.975 | +0.134 |
| cutoff16 | exit | dense | 256 | 4 | 65536 | -14.522 | -4.601 | -3.953 | +1.603 |
| cutoff16 | exit | dense | 4096 | 1 | 65536 | -75.640 | -41.464 | -49.304 | +0.222 |
| cutoff16 | exit | dense | 4096 | 4 | 65536 | -73.086 | -17.421 | -13.068 | -3.070 |
| cutoff16 | exit | mixed | 16 | 1 | 65536 | +0.144 | +0.149 | +0.178 | +1.106 |
| cutoff16 | exit | mixed | 16 | 4 | 65536 | +0.281 | +2.836 | +1.414 | -0.210 |
| cutoff16 | exit | mixed | 4096 | 1 | 65536 | -74.576 | -41.573 | -48.621 | +0.022 |
| cutoff16 | exit | mixed | 4096 | 4 | 65536 | -72.706 | -19.432 | -14.223 | +0.311 |
| cutoff16 | exit | crossed | 256 | 1 | 65536 | -0.957 | -0.518 | -0.410 | -1.273 |
| cutoff16 | exit | crossed | 256 | 4 | 65536 | -0.634 | -0.586 | -2.142 | -2.719 |
| cutoff16 | exit | fan | 256 | 1 | 65536 | +0.021 | +0.616 | +0.938 | +0.657 |
| cutoff16 | exit | fan | 256 | 4 | 65536 | -0.025 | +0.900 | +0.337 | +1.113 |
| cutoff16 | exit | fan | 4096 | 1 | 65536 | -0.037 | +0.500 | +0.554 | -0.146 |
| cutoff16 | exit | fan | 4096 | 4 | 65536 | -0.506 | +1.153 | +1.949 | -0.755 |
| cutoff16 | drop | dense | 1 | 1 | 65536 | +0.025 | +0.314 | +0.857 | -0.147 |
| cutoff16 | drop | dense | 1 | 4 | 65536 | -0.005 | +1.972 | +1.787 | -3.167 |
| cutoff16 | drop | dense | 16 | 1 | 65536 | -0.020 | +0.112 | -0.090 | -0.240 |
| cutoff16 | drop | dense | 16 | 4 | 65536 | -0.102 | -0.456 | -0.654 | -0.001 |
| cutoff16 | drop | dense | 256 | 1 | 65536 | -21.038 | -11.668 | -17.815 | -0.015 |
| cutoff16 | drop | dense | 256 | 4 | 65536 | -16.141 | +2.061 | +4.445 | -3.506 |
| cutoff16 | drop | dense | 4096 | 1 | 65536 | -78.009 | -48.114 | -60.530 | -0.150 |
| cutoff16 | drop | dense | 4096 | 4 | 65536 | -76.084 | -29.490 | -21.603 | -0.518 |
| cutoff16 | drop | mixed | 16 | 1 | 65536 | +0.054 | -0.816 | -0.608 | -0.981 |
| cutoff16 | drop | mixed | 16 | 4 | 65536 | -0.788 | -10.433 | -10.123 | -2.612 |
| cutoff16 | drop | mixed | 4096 | 1 | 65536 | -76.599 | -49.619 | -60.927 | -0.329 |
| cutoff16 | drop | mixed | 4096 | 4 | 65536 | -75.804 | -32.245 | -25.803 | +0.473 |
| cutoff16 | drop | crossed | 256 | 1 | 65536 | -2.071 | -0.626 | -0.771 | -0.070 |
| cutoff16 | drop | crossed | 256 | 4 | 65536 | -0.890 | +0.410 | +3.166 | +0.236 |
| cutoff16 | drop | fan | 256 | 1 | 65536 | -0.489 | +0.946 | +1.189 | +0.516 |
| cutoff16 | drop | fan | 256 | 4 | 65536 | -0.426 | -2.039 | -1.070 | -0.034 |
| cutoff16 | drop | fan | 4096 | 1 | 65536 | -0.466 | +0.018 | +0.302 | +0.169 |
| cutoff16 | drop | fan | 4096 | 4 | 65536 | -0.446 | -1.918 | -0.412 | -7.873 |
| cutoff16 | demonitor | crossed | 16 | 1 | 65536 | -0.041 | +0.168 | +0.905 | +0.106 |
| cutoff16 | demonitor | crossed | 16 | 4 | 65536 | +0.718 | +9.722 | +4.624 | +1.626 |
| cutoff16 | exit | mixed | 17 | 1 | 65535 | -0.824 | +0.569 | +0.955 | +0.510 |
| cutoff16 | exit | mixed | 17 | 4 | 65484 | -0.753 | -0.165 | -0.458 | -0.399 |
| cutoff16 | exit | mixed | 32 | 1 | 65536 | -2.291 | +0.242 | +0.073 | +0.079 |
| cutoff16 | exit | mixed | 32 | 4 | 65536 | -2.256 | -0.812 | -0.885 | +0.276 |
| cutoff16 | drop | mixed | 17 | 1 | 65535 | -0.983 | -0.334 | -0.054 | -0.070 |
| cutoff16 | drop | mixed | 17 | 4 | 65484 | -0.594 | +1.307 | +0.905 | +4.956 |
| cutoff16 | drop | mixed | 32 | 1 | 65536 | -2.644 | -0.895 | -0.884 | -0.407 |
| cutoff16 | drop | mixed | 32 | 4 | 65536 | -2.770 | -3.865 | -2.662 | +2.920 |
| production | exit | dense | 1 | 1 | 262144 | +0.146 | -0.306 | -0.275 | -0.355 |
| production | exit | dense | 1 | 4 | 262144 | +0.396 | +4.671 | +3.359 | +0.804 |
| production | exit | mixed | 16 | 4 | 262144 | -0.632 | -8.908 | -2.941 | +3.883 |
| production | exit | dense | 256 | 4 | 262144 | -16.940 | -2.383 | -0.712 | -0.049 |
| production | exit | fan | 4096 | 4 | 262144 | +0.046 | +1.218 | +0.582 | -3.121 |
| production | exit | mixed | 4096 | 1 | 262144 | -78.543 | -48.880 | -50.080 | -0.109 |
| production | exit | mixed | 4096 | 4 | 262144 | -76.481 | -21.117 | -14.440 | -0.695 |
| production | exit | mixed | 17 | 4 | 262140 | -0.764 | +0.639 | +0.340 | -1.724 |
| production | drop | dense | 1 | 1 | 262144 | +0.011 | -0.002 | +0.028 | +0.208 |
| production | drop | dense | 1 | 4 | 262144 | -0.064 | +0.170 | -0.973 | -2.350 |
| production | drop | mixed | 16 | 4 | 262144 | -0.399 | -2.158 | -0.478 | -2.709 |
| production | drop | dense | 256 | 4 | 262144 | -20.021 | -5.758 | -3.133 | +3.407 |
| production | drop | fan | 4096 | 4 | 262144 | -0.528 | +3.832 | +4.622 | -1.160 |
| production | drop | mixed | 4096 | 1 | 262144 | -80.772 | -60.172 | -63.362 | +0.758 |
| production | drop | mixed | 4096 | 4 | 262144 | -80.156 | -37.675 | -28.182 | +1.454 |
| production | drop | mixed | 17 | 4 | 262140 | -0.376 | +6.773 | +4.553 | -1.004 |
| production | demonitor | crossed | 16 | 4 | 262144 | +0.115 | +2.501 | +2.972 | -1.843 |
| production | drop | crossed | 256 | 4 | 262144 | -0.407 | +11.504 | +10.866 | +17.746 |
