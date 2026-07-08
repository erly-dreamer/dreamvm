# Scheduler slot ambient state, 2026-07-08

## Question

After the slot context cache, `run_one` was still a shared hot row on the JIT
compute workloads. The visible subcosts included current-pid publication,
empty cross-scheduler inbox drains, and ambient slot cleanup.

Can the scheduler remove the current-pid lock traffic and skip the empty
cross-scheduler inbox lock without changing BIF attribution or scheduler
statistics semantics?

## Change

- Add `async_bif::set_current_slot` / `clear_current_slot`, the scheduler hot
  path for publishing the current pid and per-scheduler executing bit together.
- Keep the pid payload in a slot-local thread cell, so
  `owning_pid_attribution()` stays a same-thread read in BIF bodies.
- Keep `AsyncBifVmState` as the per-scheduler identity and direct off-slot API,
  and add `is_executing()` for run-queue observers.
- Add a pending count to `cross_sched::Channel<T>` so empty drains return
  without locking the inbox.

## Wall Time

Interleaved `hyperfine`, 10 measured runs with 2 warmups. Baseline is the
pre-change release binary saved at `/tmp/dreamvm-slot-baseline-bin`; current is
`/tmp/dreamvm-slot-current-bin`.

| Row | Baseline | Current | Result |
| --- | ---: | ---: | --- |
| `fib:fib/1 37` | 366.8 ms +/- 9.4 | 365.2 ms +/- 11.1 | neutral |
| `rec_mutual:mf/1 36` | 231.8 ms +/- 9.6 | 231.2 ms +/- 11.3 | neutral |
| `jit_tailchain:run/1 100000000` | 286.1 ms +/- 9.4 | 277.6 ms +/- 4.6 | current 1.03x faster |

Wall time on this host remains noisy. The hardware counters below are the A/B
signal.

## Hardware Counters

`perf stat -r 5 -e cycles,instructions,branches,branch-misses,task-clock`.

| Row | Build | Cycles | Instructions | Branches | Branch misses |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.7857B | 6.4620B | 1.0965B | 3.2538M |
| `fib:fib/1 37` | current | 1.7541B | 6.4384B | 1.0915B | 3.0674M |
| `rec_mutual:mf/1 36` | baseline | 1.0977B | 4.2223B | 0.7414B | 1.8842M |
| `rec_mutual:mf/1 36` | current | 1.0773B | 4.2060B | 0.7379B | 1.8385M |
| `jit_tailchain:run/1 100000000` | baseline | 1.3580B | 5.1991B | 0.8371B | 0.9766M |
| `jit_tailchain:run/1 100000000` | current | 1.3381B | 5.1821B | 0.8335B | 1.0090M |

Cycles moved down on all three rows:

| Row | Cycle delta | Instruction delta | Branch delta |
| --- | ---: | ---: | ---: |
| `fib:fib/1 37` | -1.77% | -0.36% | -0.46% |
| `rec_mutual:mf/1 36` | -1.86% | -0.38% | -0.46% |
| `jit_tailchain:run/1 100000000` | -1.47% | -0.33% | -0.44% |

Tailchain branch misses moved up inside a high-variance branch-miss sample; the
cycle, instruction, and branch movement is still consistent.

## Profile Check

Current `jit_tailchain:run/1 300000000` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_pong_2_fused_1` | 23.82% |
| `jit_ping_2_fused_0` | 23.32% |
| scheduler `run_one` | 20.11% |
| `CraneliftLeafJit::try_call` | 2.92% |
| `execute_jit` | 2.47% |
| `__vdso_clock_gettime` | 2.38% |
| `Dispatcher::serve_pending_introspect` | 1.76% |
| `Dispatcher::run_slot` | 1.47% |
| `resource_registry::clear_current_registry` | 1.33% |
| `async_bif::clear_current_slot` | 0.71% |

The old `async_bif::set_current_pid`, `async_bif::clear_current_pid`,
`AsyncBifVmState::{set,clear}_current_pid`, and
`cross_sched::Receiver::drain` rows are no longer visible in this sample.

## Decision

Keep.

The wall-time signal is neutral to positive, while counters move down
consistently across all three compute rows. This is the kind of scheduler seam
work that recent measurements support: remove always-on slot overhead with a
shared payoff, then reprofile before choosing another generated-body change.

## Validation

- `cargo fmt --all --check`
- `cargo check -p dreamvm-resources -p dreamvm-sched`
- `cargo test -p dreamvm-resources async_bif --lib`
- `cargo test -p dreamvm-resources cross_sched::tests::channel --lib`
- `cargo test -p dreamvm-sched --test cross_sched_owner_attribution`
- `cargo test -p dreamvm-sched --test statistics_run_queue_observer`
- `cargo test -p dreamvm-sched --test run_queue_oracle`
- `RUSTFLAGS='--cfg loom' cargo test -p dreamvm-resources --test loom_cross_sched_inbox`
- `cargo build --release -p dreamvm-cli --features unsafe-jit`
