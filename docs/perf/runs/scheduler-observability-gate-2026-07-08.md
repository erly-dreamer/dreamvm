# Scheduler observability gate, 2026-07-08

## Question

After native recursion yield, the hot compute rows were generated-body first
and scheduler `run_one` second. The current-tip profile still showed
default-disabled observability work in the slot boundary, including system
monitor snapshot reads and dispatch timing.

Can the scheduler avoid those reads and clock calls when the corresponding
observability feature is disabled?

## Change

`VmRegistries` now stores parsed system-monitor feature bits next to the
authoritative `system_monitor` option term. Scheduler hook sites check the
relaxed feature bits before reading the monitor snapshot.

The dispatch slot is timed only when a consumer is enabled:

- microstate accounting
- scheduler wall time
- `system_monitor({long_schedule, N})`

The same feature bits gate the post-slot long-message-queue hook, busy-port
hook, GC monitor hook, and busy-dist-port drain.

This also fixes the long-schedule option test: a monitor configured only for
another option no longer behaves like `long_schedule` with threshold `0`.

## Wall Time

Interleaved release A/B against the pre-change current-tip binary, 9 rounds:

| Row | Baseline min | Baseline median | Current min | Current median |
| --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | 408 ms | 410 ms | 394 ms | 399 ms |
| `rec_mutual:mf/1 36` | 250 ms | 257 ms | 241 ms | 244 ms |
| `jit_tailchain:run/1 100000000` | 389 ms | 397 ms | 382 ms | 390 ms |

Outputs matched on every row.

## Counters

`perf stat -r 3 -e cycles,instructions,branches,branch-misses`:

| Row | Build | Cycles | Instructions | Branches | Branch misses |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 2.0185B | 6.8755B | 1.2087B | 3.6492M |
| `fib:fib/1 37` | current | 1.9571B | 6.8121B | 1.1997B | 3.6240M |
| `rec_mutual:mf/1 36` | baseline | 1.2095B | 4.5216B | 0.7842B | 1.8550M |
| `rec_mutual:mf/1 36` | current | 1.1769B | 4.4816B | 0.7785B | 1.8817M |
| `jit_tailchain:run/1 100000000` | baseline | 1.9312B | 10.0662B | 1.6889B | 1.1837M |
| `jit_tailchain:run/1 100000000` | current | 1.8833B | 10.0154B | 1.6817B | 1.0732M |

## Profile Check

Current `fib:fib/1 37` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_fib_1_fusedcall_0` | 52.88% |
| scheduler `run_one` | 14.51% |
| `resume_native_recursion` | 3.43% |
| `Dispatcher::run_slot` | 2.01% |
| `execute_jit` | 2.01% |

`get_system_monitor_snapshot_on` is no longer in the visible top profile. The
remaining `__vdso_clock_gettime` row is still visible at 1.29%, so other slot
clocks remain a possible follow-up.

## Decision

Keep.

This is a shared scheduler-boundary win, not a benchmark-specific JIT tweak.
The wall-time rows and counters move together on all three compute rows.
Generated bodies remain the largest cost, but scheduler slot plumbing is now
lower and cleaner for the next profile pass.
