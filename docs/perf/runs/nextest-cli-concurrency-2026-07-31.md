# CLI nextest concurrency: 2026-07-31

This run checks whether the `dreamvm-cli` package-wide nextest group still
needs its eight-binary cap. The comparison used the same compiled artifacts,
default nextest profile, and otherwise idle 32-logical-CPU host. Generated
Cargo probes and trybuild suites retained their narrower serialized groups in
both runs because they share output directories.

Before the comparison, the capped run exposed a deterministic release-boot
regression. `file:consult/1` treated the newly asynchronous
`prim_file:read_file/1` outcome as an absent BIF and synthesized
`{error, enoent}`. That root cause was fixed and its focused release and
interpreter tests passed before measuring concurrency.

## Capped result

With `cli-subprocesses.max-threads = 8`, all 1,057 package tests passed in
534.211 seconds. Six tests crossed the 60-second slow-report boundary; none
reached the 180-second termination boundary. No retry policy was active.

One in-flight observation recorded 417 of 4,096 cgroup PID slots in use and a
one-minute load of 13.10. The run completed without an internal child-process
deadline failure.

## Unbounded result

Removing only the generic package group raised observed PID usage to 1,357 and
one-minute load to 47.85 within the first 30 seconds. The host was overloaded
well before its cgroup PID limit.

At 43.294 seconds, `elixir_stdlib_battery_matches_otp` failed because its DREAM
child missed the test's own deadline. Several unrelated broad differential
batteries were competing at the same time. The run was stopped after the
failure had established the comparison; it had reached 692 package tests in
77.281 seconds, so it does not provide a complete unbounded wall-time row.

## Decision

Keep the eight-binary `cli-subprocesses` group. It bounds real subprocess and
thread amplification and completed the full package suite. The unbounded run
does not reveal slow product code in the failed battery; it creates enough
host contention to manufacture a child deadline failure.

Keep the global nextest policy at a 60-second report period and a 180-second
termination boundary. A slow report is diagnostic, and the completed capped
run shows that the marked differential batteries finish between report and
termination. Generated Cargo and trybuild serialization also remains in place
for their independent shared-output races.
