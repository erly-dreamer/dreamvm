# Scheduler same-process continuation, 2026-07-08

## Question

After the default-empty gates and slot-context cache work, the scheduler
boundary was still a shared hot row on recursive JIT compute workloads. The
profile showed a single runnable process repeatedly yielding on reduction
budget, re-entering the run queue, and paying the full slot prologue again even
when no other boundary work was pending.

Can `run()` and `run_entry()` continue that same process directly after a yield,
while preserving `run_one()` as the one-slot inspection API and preserving
fairness whenever another runnable process or scheduler-boundary event exists?

## Change

- Add an internal same-process continuation mode used by `run()` and
  `run_entry()`. Public `run_one()` keeps one-slot semantics.
- On `InterpError::Yielded`, continue the same pid without re-enqueueing only
  when the run queue is empty and the VM is a single online scheduler.
- Bound the burst at 32 continuation slots.
- Disable continuation when any visible boundary work is pending: halt drain,
  timers, pending wakeups, trap candidates, sockets, ports, dist inbox,
  cross-scheduler inbox, OS signals, IP/module trace queues, tracing or
  scheduler diagnostics, Rust hosts, or apply-result routes.
- Add cheap gates needed by the scheduler predicate:
  `ProcessTable::has_pending_trap_candidates()` and
  `SocketDeliveryRegistry::has_registrations()`.

The shape deliberately keeps the optimization in the drive-until-done paths.
Tests, diagnostics, and callers that need to observe each scheduler slot still
call `run_one()` and receive a single logical slot.

## Runtime

Interleaved A/B, 9 timed rounds. Baseline is the saved release binary at
`/tmp/dreamvm-before-same-process-continuation`; current is the rebuilt release
binary at `/tmp/dreamvm-after-same-process-continuation`.

| Row | Build | Min | Median |
| --- | --- | ---: | ---: |
| `fib:fib/1 37` | baseline | 272 ms | 284 ms |
| `fib:fib/1 37` | current | 258 ms | 268 ms |
| `rec_mutual:mf/1 36` | baseline | 182 ms | 191 ms |
| `rec_mutual:mf/1 36` | current | 173 ms | 183 ms |
| `jit_tailchain:run/1 100000000` | baseline | 173 ms | 177 ms |
| `jit_tailchain:run/1 100000000` | current | 165 ms | 173 ms |

Output checks matched:

| Row | Output |
| --- | ---: |
| `fib:fib/1 37` | 24157817 |
| `rec_mutual:mf/1 36` | 14930352 |
| `jit_tailchain:run/1 100000000` | 100000000 |

## Hardware Counters

`perf stat -r 3 -e cycles,instructions,branches,branch-misses` on the same
before and after binaries.

| Row | Build | Cycles | Instructions | Branches | Branch misses |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.3432B | 5.6013B | 1.0720B | 2.3837M |
| `fib:fib/1 37` | current | 1.2771B | 5.3737B | 1.0428B | 2.4499M |
| `rec_mutual:mf/1 36` | baseline | 0.8860B | 3.7705B | 0.7274B | 1.8532M |
| `rec_mutual:mf/1 36` | current | 0.8424B | 3.6272B | 0.7091B | 1.8809M |
| `jit_tailchain:run/1 100000000` | baseline | 0.8372B | 3.8558B | 0.7363B | 0.6956M |
| `jit_tailchain:run/1 100000000` | current | 0.7970B | 3.7331B | 0.7206B | 0.7338M |

Cycle and retired-work deltas:

| Row | Cycles | Instructions | Branches |
| --- | ---: | ---: | ---: |
| `fib:fib/1 37` | -4.92% | -4.06% | -2.72% |
| `rec_mutual:mf/1 36` | -4.93% | -3.80% | -2.52% |
| `jit_tailchain:run/1 100000000` | -4.79% | -3.18% | -2.14% |

Branch misses moved up in these short samples, but the cycle, instruction, and
branch rows all move in the intended direction. On this busy dev box, counters
remain the cleaner A/B signal than wall time alone.

## Throughput Oracle

`DREAM_BIN=/tmp/dreamvm-after-same-process-continuation REPS=5 WARMUP=1
scripts/perf-throughput.sh` passed correctness for every covered workload.

| Workload | D-cmp ms | C-cmp ms | Ratio | Result |
| --- | ---: | ---: | ---: | --- |
| ring | 4.20 | 1.72 | 2.44 | FAIL |
| sieve | 4.87 | 0.53 | 9.24 | FAIL |
| factorial | 226.97 | 526.35 | 0.43 | PASS |
| fib | 94.90 | 51.28 | 1.85 | FAIL |
| gen_server | 11.03 | 1.81 | 6.10 | FAIL |
| mutual | 25.56 | 10.97 | 2.33 | FAIL |
| tailchain | 9.24 | 5.48 | 1.69 | FAIL |
| callext | 36.66 | 28.47 | 1.29 | PASS |
| callext_bif | 37.13 | 32.90 | 1.13 | PASS |

This integrated table is noisier than the focused A/B because the benchmark
subtracts a startup floor, but it confirms the changed binary still produces
matching results.

## Profile Check

Post-change `fib:fib/1 37`, flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_fib_1_fusedcall_0` | 51.10% |
| scheduler `run_one_with_same_process_continuation` | 18.24% |
| `Dispatcher::run_slot` | 3.67% |
| `CraneliftLeafJit::resume_native_recursion` | 3.37% |
| `ProcessTable::get` | 3.18% |
| `execute_jit` | 2.78% |
| `__vdso_clock_gettime` | 1.66% |

The scheduler row is still visible, but it has moved materially after avoiding
most empty slot prologues in single-runnable compute loops. The next scheduler
work should target the remaining boundary costs that are still present inside
the continuation helper, especially diagnostics gates, thread-local cleanup,
process lookups, and generated-code handoff.

## Decision

Keep.

This is a material shared win across fib, mutual recursion, and tailchain. It
also preserves the debugging/test contract by leaving `run_one()` as a single
logical slot.

## Validation

- `cargo fmt --all`
- `cargo check -p dreamvm-sched`
- `cargo test -p dreamvm-sched signal_drain -- --nocapture`
- `cargo test -p dreamvm-sched schedulers_online_park -- --nocapture`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit shape1_recursion_yields_and_resumes_to_the_correct_result -- --nocapture`
- `cargo build --release -p dreamvm-cli`
- `DREAM_BIN=/tmp/dreamvm-after-same-process-continuation REPS=5 WARMUP=1 scripts/perf-throughput.sh`
- `just gate`
