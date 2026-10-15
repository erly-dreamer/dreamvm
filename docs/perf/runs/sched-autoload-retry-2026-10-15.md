# Skip empty autoload retry work

Select an empty-flight guard inside the scheduler retry helper. The helper now
acquires its original first coordinator lock before creating the wake owner.
With no active flight it returns; otherwise it creates the original wake,
polls activation, explicitly releases the guard, installs ready candidates,
and polls publication through the original fresh second guard. The outer
admission and completed-intent drains remain unconditional and in order.

The source removes one wake allocation/retirement, one Notify retain/release
pair and the second lock/poll per empty helper call. These are source operation
counts, not allocator instrumentation or retained-memory measurements. Active
calls add an emptiness branch and construct their wake under the first lock.
No readiness cache, new owner or concurrency authority is introduced. This is
a private implementation change; public behavior and API documentation do not
change.

## Workload and qualification

The maintained owning `run_loop::module_load::retry_perf::fixed_work` driver
runs actual helper polls, complete one-shot `run_one` drains and committed
`jit_tailchain.beam` compute through `run_entry`. Every compute owner crosses
at least 65 logical slots, exercising the 64-slot busy-loop drain throttle.
One/four actual SchedulerSet siblings share one VM and coordinator, keep strong
Notify owners and run each claimed resident store on its final worker through
shutdown. Empty, one/64 loading-flight, activation and publication cases are
all covered. Loading flights are supported taskless coordinator entries, not
real filesystem I/O throughput. Activation and publication retain actual code-
permission retry futures and prepared fixture modules; publication runs the
real committed on-load hook before its permission is released.

Fixed work includes setup, module lowering, publication, output validation and
teardown. It is not an isolated mutex measurement or application workload.
One-shot drains do not measure parked idle CPU or wake latency. Separate guards
check exact flight completions and publication, wake delivery after the local
wake Arc drops, and real pending-intent progress after its last flight is
removed. A helper-only early return must never become an outer-drain return.
Parent/worker commands have 10-second phase deadlines and disconnect on panic.

Each row has seven pinned alternating A/A pairs followed by seven alternating
A/B pairs, on CPU 2 or CPUs 2–5. Both peers use the ordinary default release
profile and System allocator; test-observability is used for owning integration
checks only. CPU means wait4 child user+system time. Instructions and cycles
are userspace counters including the common launcher; raw perf task-clock,
host snapshots, complete outputs, medians and ranges remain in the packet.
No builds or other measurement campaigns run during timing. Exact source
trees, executable hashes, compiler environments, dependency/lock identities,
commands and logs are bound by the [index](sched-autoload-retry-2026-10-15.json)
and compressed raw evidence. The [input plan](../experiments/sched-autoload-retry-2026-10-15.json)
was committed before timing. The selected production body is replayed after
deleting the private compile-time selector and duplicate helper.

The initial compute input262144 failed the explicit logical-slot coverage gate
with four owners. It is excluded from timing; total1048576 passes (266 slots
with one owner, 69 each with four). The initial OTP command put the fixture
directory on the boot path and failed because its `global.beam` shadowed OTP's
kernel module. This harness invocation is excluded. The corrected independent
OTP probe loads only exact fixture files after boot, confirms tailchain's
result, runs the on-load hook and observes its persistent term and answer.
Both excluded smoke/probe logs are preserved.

## Results and accepted costs

The private candidate reduces empty helper CPU by 71.561%/76.027% and cycles
64.048%/68.011% for one/four owners. Complete empty one-shot scheduler work
improves CPU 3.087%/1.427% and cycles 2.777%/1.418%, with A/A CPU
+1.277%/+0.049%. Busy BEAM compute has essentially unchanged instruction
counts and no attributable speedup; its small time differences overlap the
scale of controls and should not be promoted to an application result.

Single-owner populated helper CPU costs range from +0.364% to +0.966%, with
cycles +0.399% to +0.845% except loading64 (-1.439%). Four-owner shared helper
results are noisy: publication CPU -21.371% accompanies cycles +15.891%
(A/A cycles -2.320%, broad ranges); activation cycles +2.379% accompanies
CPU -10.509%. Full publication slot4 costs +2.059% CPU/+1.139% cycles,
with A/A CPU -0.128%/cycles -0.388%. These costs remain part of the decision.
The empty-drain saving justifies the simple guard while preserving the same
active protocol; no universal active/concurrent improvement is established.

All thirty final-source rows reproduce output and logical-slot coverage.
Empty helper CPU improves 71.999%/76.488%, cycles 64.055%/68.928%.
Complete empty one-shot CPU improves 5.921%/1.222%; cycles are -2.701%/
+0.591%, with A/A cycles +0.064%/-0.662%. Four-owner full-slot cycle
improvement is therefore not established; its sample ranges overlap.
All populated single-owner helper rows cost about 0.230–1.057% instructions,
with cycles +0.573–0.640% except loading64 (-1.499%). Their CPU deltas
are negative in this replay, demonstrating why instruction counts alone do
not decide the change. Four-owner loading1 costs +2.163% CPU (A/A +6.228%);
loading64 costs +6.480% CPU/+0.154% cycles (A/A CPU -0.704%).
Publication helper4 again costs cycles: +19.073%, alongside -22.767% CPU
(A/A cycles -2.366%, CPU +0.891%). Accept this observed cycle cost for
saturated shared retry polling; do not describe it as parity or a concurrency
gain. Full publication slot4 is -2.077% CPU/-0.671% cycles in replay,
so the private peer's +2.059% CPU cost does not persist consistently.
Activation slot1 costs +2.257% cycles with -0.245% CPU (A/A cycles +0.662%).
Busy compute still has essentially identical instruction counts and no
attributable algorithmic gain. Selection rests on removing unconditional
empty-drain work while keeping the active protocol simple, with these
explicit active costs and uncertainty. No aggregate application percentage,
parked-idle benefit or wake-latency result is inferred.

## Validation

Formatter, final-source all-target clippy with test-observability, and the one
owning doctest pass. Owning nextest runs 1387 tests: **1381 pass, six fail,
one skipped**. The six exact failures reproduce with identical assertion
payloads after restoring only the original baseline retry-helper file; its
hash and the exact production restoration are recorded. They concern map
entry order in counters error-info and process/system-flag assertions. This
establishes independence from this helper change, not a green whole-crate
result or proof that they predate all earlier audit work. The oracles are
unchanged. Actual retry lifetime/intent guards pass on baseline and candidate.
Fresh-eyes review independently checks source ordering/lifetime, all private
rows and slot coverage, the failure control, and the final packet.

## All measurements

Negative values mean less work/time. CPU is wait4 child CPU. The index retains
absolute medians and ranges; this table gives every comparison delta.

| Campaign | Work | Occupancy | Owners | Instructions % | Cycles % | CPU % | A/A cycles % | A/A CPU % |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| candidate | poll | empty | 1 | -71.089 | -64.048 | -71.561 | +0.112 | -0.259 |
| candidate | poll | empty | 4 | -72.320 | -68.011 | -76.027 | +0.563 | +5.539 |
| candidate | poll | loading1 | 1 | +1.049 | +0.615 | +0.933 | -0.028 | -0.023 |
| candidate | poll | loading1 | 4 | +1.557 | -6.660 | -0.854 | +9.503 | +11.879 |
| candidate | poll | loading64 | 1 | +0.231 | -1.439 | -0.872 | -1.554 | -1.408 |
| candidate | poll | loading64 | 4 | +0.130 | -11.607 | -9.165 | -2.583 | +5.426 |
| candidate | poll | activation | 1 | +0.630 | +0.845 | +0.966 | -0.179 | -0.163 |
| candidate | poll | activation | 4 | +0.602 | +2.379 | -10.509 | -0.985 | +1.453 |
| candidate | poll | publication | 1 | +0.637 | +0.399 | +0.364 | +0.402 | +0.510 |
| candidate | poll | publication | 4 | +3.058 | +15.891 | -21.371 | -2.320 | -1.419 |
| candidate | slot | empty | 1 | -1.939 | -2.777 | -3.087 | +0.885 | +1.277 |
| candidate | slot | empty | 4 | -1.943 | -1.418 | -1.427 | +0.109 | +0.049 |
| candidate | slot | loading1 | 1 | +0.040 | -0.035 | -0.547 | +0.110 | +0.758 |
| candidate | slot | loading1 | 4 | +0.015 | -1.154 | -0.978 | +0.875 | +1.145 |
| candidate | slot | loading64 | 1 | +0.022 | +0.434 | +0.143 | -0.195 | +0.226 |
| candidate | slot | loading64 | 4 | +0.068 | +0.168 | +0.684 | +0.743 | +0.361 |
| candidate | slot | activation | 1 | +0.011 | +0.461 | +0.592 | +0.091 | +1.221 |
| candidate | slot | activation | 4 | +0.014 | -0.462 | -0.475 | -1.161 | -0.820 |
| candidate | slot | publication | 1 | +0.028 | -0.598 | -0.656 | -1.434 | -1.690 |
| candidate | slot | publication | 4 | +0.017 | +1.139 | +2.059 | -0.388 | -0.128 |
| candidate | compute | empty | 1 | -0.001 | -0.989 | -0.866 | +0.400 | +0.567 |
| candidate | compute | empty | 4 | +0.000 | -0.700 | -0.493 | -0.337 | -0.457 |
| candidate | compute | loading1 | 1 | +0.001 | -0.632 | -0.265 | -0.374 | -0.359 |
| candidate | compute | loading1 | 4 | -0.001 | -0.217 | -0.283 | +0.231 | +0.111 |
| candidate | compute | loading64 | 1 | +0.001 | -0.522 | -0.437 | +0.657 | +0.093 |
| candidate | compute | loading64 | 4 | +0.001 | -0.582 | -0.405 | -0.368 | -0.357 |
| candidate | compute | activation | 1 | -0.000 | -0.741 | -1.082 | -0.504 | -0.965 |
| candidate | compute | activation | 4 | -0.000 | -0.486 | -0.424 | -0.009 | +0.277 |
| candidate | compute | publication | 1 | +0.001 | -0.234 | -1.159 | +0.348 | +0.595 |
| candidate | compute | publication | 4 | -0.000 | -0.708 | -0.633 | -0.549 | -0.352 |
| production | poll | empty | 1 | -71.088 | -64.055 | -71.999 | -0.163 | -0.479 |
| production | poll | empty | 4 | -72.383 | -68.928 | -76.488 | -6.526 | -9.174 |
| production | poll | loading1 | 1 | +1.057 | +0.640 | -0.810 | -0.237 | -0.080 |
| production | poll | loading1 | 4 | +1.433 | -6.689 | +2.163 | +4.869 | +6.228 |
| production | poll | loading64 | 1 | +0.230 | -1.499 | -2.806 | -0.678 | -0.723 |
| production | poll | loading64 | 4 | +0.316 | +0.154 | +6.480 | -4.947 | -0.704 |
| production | poll | activation | 1 | +0.624 | +0.588 | -0.561 | +0.182 | +0.123 |
| production | poll | activation | 4 | +0.495 | -0.098 | -11.674 | -2.032 | +0.281 |
| production | poll | publication | 1 | +0.628 | +0.573 | -1.201 | +0.071 | +0.768 |
| production | poll | publication | 4 | +3.099 | +19.073 | -22.767 | -2.366 | +0.891 |
| production | slot | empty | 1 | -1.943 | -2.701 | -5.921 | +0.064 | +0.005 |
| production | slot | empty | 4 | -1.928 | +0.591 | -1.222 | -0.662 | -0.222 |
| production | slot | loading1 | 1 | +0.018 | +0.866 | -1.223 | +0.772 | +1.064 |
| production | slot | loading1 | 4 | +0.027 | +0.325 | -0.412 | +0.812 | -0.251 |
| production | slot | loading64 | 1 | +0.022 | +0.882 | -1.527 | -0.582 | -0.090 |
| production | slot | loading64 | 4 | +0.006 | -0.867 | -2.312 | +0.589 | +0.271 |
| production | slot | activation | 1 | +0.031 | +2.257 | -0.245 | +0.662 | +0.567 |
| production | slot | activation | 4 | +0.016 | -0.368 | -1.995 | +0.261 | +0.517 |
| production | slot | publication | 1 | +0.027 | +0.409 | -3.628 | -0.928 | -0.811 |
| production | slot | publication | 4 | +0.038 | -0.671 | -2.077 | -1.890 | -1.611 |
| production | compute | empty | 1 | -0.000 | -0.446 | -1.377 | -0.877 | -0.499 |
| production | compute | empty | 4 | -0.000 | -0.562 | -1.328 | -0.158 | -0.400 |
| production | compute | loading1 | 1 | +0.000 | -1.966 | -1.410 | -0.777 | -0.641 |
| production | compute | loading1 | 4 | +0.001 | -0.583 | -1.541 | -0.095 | -0.339 |
| production | compute | loading64 | 1 | -0.001 | -0.095 | -1.547 | +0.194 | +0.392 |
| production | compute | loading64 | 4 | +0.000 | -0.662 | -0.057 | -0.459 | -0.702 |
| production | compute | activation | 1 | -0.001 | -1.266 | -1.913 | +0.607 | +0.862 |
| production | compute | activation | 4 | +0.000 | -1.205 | -2.314 | -0.067 | -0.044 |
| production | compute | publication | 1 | +0.000 | -0.902 | -1.593 | +0.513 | +0.025 |
| production | compute | publication | 4 | +0.001 | +0.069 | -0.491 | +0.340 | +0.117 |
