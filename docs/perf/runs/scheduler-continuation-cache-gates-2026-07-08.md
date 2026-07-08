# Scheduler Continuation Cache Gates, 2026-07-08

## Question

After the scheduler continuation timing gates, fresh release profiles still put
generated JIT bodies first and
`run_one_with_same_process_continuation` second:

- `fib:fib/1 39`: generated body 47.79%, scheduler helper 19.54%.
- `rec_mutual:mf/1 38`: generated body 44.39%, scheduler helper 29.36%.
- `jit_tailchain:run/1 300000000`: generated body 49.44%, scheduler helper
  22.62%.

The generated bodies did not show a specific single hot-offset proof for the
next codegen change. The scheduler seam still paid ordinary slot-entry and
default-disabled observability work on same-pid continuation bursts.

Can same-process continuation retain the process as `Running` and reuse the
entry caches without changing the logical slot boundary?

## Change

- Keep a continued same-pid process in `Running` state instead of flipping it to
  `Runnable` and back when no other runnable work or boundary event is pending.
- Reuse the slot-entry trace/save-calls cache on continuation slots, but only
  after proving the process table still matches the task cache and no parked
  introspection or purge-scan entry work is present.
- Guard scheduler trace hooks with the slot-local trace flag cache so the
  common no-trace path does not probe `ProcessTable` for in/out events.
- Skip msacc, scheduler-wall-time, runnable-proc profile, scheduler profile,
  and long-schedule monitor probes inside a same-process continuation burst.
  The continuation predicate already proved these diagnostics disabled at the
  prior yield boundary.

Public `run_one()` still observes one logical slot. Continued slots still run
the same reduction accounting, GC boundary, IO/timer/pending-work checks, and
yield predicate before another continuation is admitted.

## Commands

Release build:

```bash
cargo build --release -p dreamvm-cli
```

Focused counters:

```bash
perf stat -x, -r 7 -e cycles,instructions,branches,branch-misses -- \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37
```

The same command shape was used for `rec_mutual:mf/1 36` and
`jit_tailchain:run/1 100000000`.

## Focused Counters

Baseline is the release binary after scheduler continuation timing gates and
burst-cap tuning. Current is this cache-gate pass.

| Row | Build | Cycles | Instructions | Branches | Branch misses | CSV time |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.0159B | 4.7685B | 955.33M | 2.620M | 219.29 ms |
| `fib:fib/1 37` | current | 0.9881B | 4.6835B | 942.09M | 2.637M | 199.31 ms |
| `rec_mutual:mf/1 36` | baseline | 0.6951B | 3.2621B | 615.12M | 1.868M | 155.92 ms |
| `rec_mutual:mf/1 36` | current | 0.6791B | 3.2071B | 606.24M | 1.869M | 180.23 ms |
| `jit_tailchain:run/1 100000000` | baseline | 0.6010B | 2.6524B | 545.54M | 0.712M | 144.55 ms |
| `jit_tailchain:run/1 100000000` | current | 0.5872B | 2.6052B | 537.90M | 0.730M | 121.07 ms |

Retired work moved together across all three rows:

| Row | Cycles | Instructions | Branches |
| --- | ---: | ---: | ---: |
| `fib:fib/1 37` | -27.8M | -85.0M | -13.2M |
| `rec_mutual:mf/1 36` | -16.0M | -55.0M | -8.88M |
| `jit_tailchain:run/1 100000000` | -13.8M | -47.2M | -7.64M |

The branch-miss row is noise-sized. Cycles, instructions, and branches are the
useful signal on this busy box.

## Profile Check

Final post-change samples:

| Workload | First row | Scheduler row | Other visible rows |
| --- | ---: | ---: | --- |
| `fib:fib/1 39` | generated body 47.69% | 22.18% | `execute_jit` 6.53%, `run_slot` 4.35%, native resume 3.80% |
| `rec_mutual:mf/1 38` | generated body 48.12% | 20.89% | `execute_jit` 6.85%, native resume 5.10%, `run_slot` 3.80% |
| `jit_tailchain:run/1 300000000` | generated body 46.89% | 20.15% | `try_call` 5.89%, `run_slot` 2.83%, `try_jit_local_leaf` 2.63% |

Generated bodies remain first. The scheduler helper remains the shared second
row, but the counter A/B confirms this pass removed real slot-boundary work.

## Decision

Keep the cache-gated continuation pass.

This is not a replacement for generated-code work. It removes scheduler work
that was provably redundant during same-process native-recursion bursts and it
does so with explicit trace/save-calls and rare-entry guards. The next pickup
should reprofile the current binary and choose between a proved generated-body
control-flow change and a larger scheduler slot join. Another isolated
default-disabled diagnostic gate is unlikely to be as strong unless a fresh
profile names it.

## Validation

- `cargo fmt --check --all`
- `cargo check -p dreamvm-sched -p dreamvm-cli`
- `cargo test -p dreamvm-sched --test trace_o2_oracle`
- `cargo test -p dreamvm-sched --test trace_hooks`
- `cargo test -p dreamvm-sched --test process_info_cross_oracle --test cross_sched_process_info_resume`
- `cargo build --release -p dreamvm-cli`
- `just gate`
