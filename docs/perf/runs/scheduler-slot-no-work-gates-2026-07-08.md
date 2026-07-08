# Scheduler slot no-work gates, 2026-07-08

## Question

After the scheduler ambient-slot-state batch, `run_one` was still the shared
second row on the JIT compute workloads. The visible no-work costs included
timer clock reads on slots with no timers, empty thread-local trace drains, and
IP-tracer flushing on nodes with no registered IP tracer.

Can those paths become direct no-work gates while preserving timer tombstone
cleanup and trace delivery semantics?

## Change

- Add `TimerWheel::has_scheduled_slots()` so the scheduler can skip `now_ms()`
  when the wheel heap is truly empty. The predicate uses heap slots rather than
  live entries, so cancelled timer tombstones still get swept at their due
  deadline.
- Add thread-local pending predicates for module trace and IP-tracer queues, so
  compute slots skip the empty `mem::take` drains.
- Add `PortTable::has_ip_tracers()` and flush IP tracers only while one is
  registered.

## Wall Time

Interleaved `hyperfine`, 10 measured runs with 2 warmups. Baseline is the
pre-change release binary saved at `/tmp/dreamvm-slot-gates-baseline`; current
is `target/release/dreamvm`.

| Row | Build | Mean | Median | Min |
| --- | --- | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 355.6 ms | 355.1 ms | 348.0 ms |
| `fib:fib/1 37` | current | 348.7 ms | 351.0 ms | 340.2 ms |
| `rec_mutual:mf/1 36` | baseline | 225.3 ms | 227.5 ms | 220.9 ms |
| `rec_mutual:mf/1 36` | current | 229.1 ms | 230.8 ms | 214.2 ms |
| `jit_tailchain:run/1 100000000` | baseline | 277.6 ms | 275.0 ms | 266.5 ms |
| `jit_tailchain:run/1 100000000` | current | 273.9 ms | 272.9 ms | 267.0 ms |

Wall time is mixed on the busy host: fib and tailchain move down, while mutual
is noise-shaped in `hyperfine`. The hardware counters below are the cleaner A/B
signal.

## Hardware Counters

`perf stat -r 5 -e cycles,instructions,branches,branch-misses,task-clock`.

| Row | Build | Cycles | Instructions | Branches | Branch misses | Task clock |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.7483B | 6.4384B | 1.0915B | 3.0085M | 364.8 ms |
| `fib:fib/1 37` | current | 1.7075B | 6.3716B | 1.0830B | 2.8491M | 346.0 ms |
| `rec_mutual:mf/1 36` | baseline | 1.0816B | 4.2060B | 0.7379B | 1.8860M | 230.4 ms |
| `rec_mutual:mf/1 36` | current | 1.0559B | 4.1644B | 0.7327B | 1.8668M | 221.0 ms |
| `jit_tailchain:run/1 100000000` | baseline | 1.3270B | 5.1766B | 0.8325B | 0.9210M | 270.3 ms |
| `jit_tailchain:run/1 100000000` | current | 1.2931B | 5.1294B | 0.8269B | 0.9830M | 268.8 ms |

Cycle and retired-work deltas:

| Row | Cycles | Instructions | Branches |
| --- | ---: | ---: | ---: |
| `fib:fib/1 37` | -2.33% | -1.04% | -0.78% |
| `rec_mutual:mf/1 36` | -2.37% | -0.99% | -0.72% |
| `jit_tailchain:run/1 100000000` | -2.55% | -0.91% | -0.68% |

Tailchain branch misses moved up in a high-variance branch-miss sample, but the
cycle, instruction, branch, and task-clock rows all move in the intended
direction.

## Profile Check

Current `jit_tailchain:run/1 300000000` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_ping_2_fused_0` | 24.89% |
| `jit_pong_2_fused_1` | 24.12% |
| scheduler `run_one` | 18.40% |
| `CraneliftLeafJit::try_call` | 3.85% |
| `Dispatcher::run_slot` | 3.08% |
| `execute_jit` | 3.06% |
| `Dispatcher::serve_pending_introspect` | 1.75% |
| `__vdso_clock_gettime` | 1.62% |
| `try_jit_local_leaf` | 1.50% |

`trace::drain_pending_ip_traces`, `trace::drain_pending_module_traces`, and
`PortTable::flush_ip_tracers` are no longer in the visible top rows. The
remaining clock samples come from scheduler accounting, not the timer expiry
poll on an empty timer wheel.

## Decision

Keep.

The batch removes real no-work slot costs and the counters move down on all
three hot compute rows. The remaining scheduler seam is now dominated by the
generated-code handoff, same-slot pending-introspection serving, process table
lookups, thread-local registry cleanup, and scheduler accounting.

## Validation

- `cargo fmt --all --check`
- `cargo check -p dreamvm-timer -p dreamvm-bif-erlang -p dreamvm-port -p dreamvm-sched`
- `cargo test -p dreamvm-timer --lib`
- `cargo test -p dreamvm-bif-erlang trace --lib`
- `cargo test -p dreamvm-port ip_tracer --lib`
- `cargo test -p dreamvm-sched trace --tests`
- `cargo build --release -p dreamvm-cli --features unsafe-jit`
