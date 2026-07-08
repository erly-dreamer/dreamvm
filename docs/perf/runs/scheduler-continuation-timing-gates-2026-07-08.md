# Scheduler Continuation Timing Gates, 2026-07-08

## Question

After lower-bound subtract cleanup, the fresh compute profiles still put
generated JIT bodies first and the same-process scheduler continuation helper
second. The helper also carried visible clock reads even on default compute
rows.

Can the scheduler make the disabled instrumentation path cheaper, while also
letting a single runnable process continue for a longer burst when every
continuation slot still checks runnable work and visible boundary sources?

## OTP Precedent

Local OTP inspection supports this shape:

- BeamAsm keeps the process-main loop hot and jumps to cold yield or runtime
  paths only when needed.
- The yield test updates the reduction budget in the hot loop, then branches to
  the shared yield path when the budget is spent.
- Runtime accounting and msacc-style instrumentation update only the state that
  is currently enabled.

The scheduler change follows the same principle for DREAM's continuation seam:
disabled diagnostics should be cheap, and timing should be stamped only when
there is a consumer.

## Change

- Raise the same-process continuation burst cap from 32 to 512.
- Collapse the continuation predicate's five system-monitor feature checks into
  one relaxed feature-mask test.
- Stamp GC timing only when the slot is predicted to collect and either msacc
  or the GC system monitor is enabled.

Public `run_one()` keeps one-slot semantics. Each continued slot still checks
the run queue, boundary work, diagnostics, timers, sockets, ports, dist inboxes,
OS signals, and host routes before it continues the same process.

## Commands

Release build:

```bash
cargo build --release -p dreamvm-cli
```

Focused counters:

```bash
perf stat -r 5 -e cycles,instructions,branches,branch-misses -- \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37
```

The same command shape was used for `rec_mutual:mf/1 36` and
`jit_tailchain:run/1 100000000`, before and after the change.

Integrated status run:

```bash
DREAM_BIN=/home/devuser/projects/dreamvm/target/release/dreamvm \
  REPS=11 WARMUP=1 scripts/perf-throughput.sh
```

## Focused Counters

| Row | Build | Cycles | Instructions | Branches | Branch misses | Task clock |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.0307B | 4.8285B | 965.85M | 2.620M | 219.68 ms |
| `fib:fib/1 37` | current | 1.0124B | 4.7705B | 955.99M | 2.624M | 210.21 ms |
| `rec_mutual:mf/1 36` | baseline | 0.7089B | 3.2987B | 621.33M | 1.867M | 164.92 ms |
| `rec_mutual:mf/1 36` | current | 0.7004B | 3.2621B | 615.12M | 1.866M | 151.87 ms |
| `jit_tailchain:run/1 100000000` | baseline | 0.6127B | 2.6826B | 550.48M | 0.713M | 135.11 ms |
| `jit_tailchain:run/1 100000000` | current | 0.6048B | 2.6509B | 545.00M | 0.750M | 138.72 ms |

The retired-work signal is positive across all three rows:

| Row | Cycles | Instructions | Branches |
| --- | ---: | ---: | ---: |
| `fib:fib/1 37` | -18.3M | -58.0M | -9.86M |
| `rec_mutual:mf/1 36` | -8.43M | -36.6M | -6.22M |
| `jit_tailchain:run/1 100000000` | -7.93M | -31.7M | -5.49M |

The branch-miss and task-clock rows are noisier, especially on `tailchain`.
Cycles, instructions, and branches moved in the intended direction.

## Burst Cap Check

A 128-slot cap was also positive, but 512 retired slightly less work on the
focused rows. Exact-status input `rec_mutual:mf/1 32` was effectively neutral:
the 512 cap retired 565.2M instructions and the original 32 cap retired 566.3M
instructions, with cycles inside run noise. Keep 512.

## Status Run

The integrated status run was correctness-clean on every covered workload.

| Workload | D-cmp ms | C-cmp ms | Ratio | Result |
| --- | ---: | ---: | ---: | --- |
| ring | 3.91 | 1.46 | 2.68x | FAIL |
| sieve | 3.51 | 0.49 | 7.13x | FAIL |
| factorial | 235.73 | 625.75 | 0.38x | PASS |
| fib | 75.68 | 50.10 | 1.51x | FAIL |
| gen_server | 12.58 | 1.77 | 7.10x | FAIL |
| mutual | 22.23 | 11.06 | 2.01x | FAIL |
| tailchain | 4.12 | 5.32 | 0.77x | PASS |
| callext | 35.65 | 28.68 | 1.24x | PASS |
| callext_bif | 36.19 | 32.72 | 1.11x | PASS |

The full-suite status row is noisier than focused counters. `fib` is now just
above the 1.5x bar, `tailchain` remains inside the bar, and `mutual` regressed
in the suite-level ratio despite positive focused counters.

## Profile Check

Post-change `fib:fib/1 37` no longer shows a `clock_gettime` row in the flat
profile. The remaining top rows are:

| Symbol | Self |
| --- | ---: |
| `jit_fib_1_fusedcall_0` | 44.89% |
| scheduler `run_one_with_same_process_continuation` | 24.18% |
| `execute_jit` | 8.41% |
| `Dispatcher::run_slot` | 5.52% |
| `CraneliftLeafJit::resume_native_recursion` | 3.49% |
| `Rootset::push` | 1.00% |

Generated bodies remain first. The scheduler helper remains the shared second
row, but the visible clock read has been removed from the sampled hot set.

## Rejected Root Filtering

An adjacent attempt filtered immediate terms out of scheduler GC root snapshots.
That looked plausible because `Rootset::push` was visible, but the candidate
regressed badly:

| Row | Build | Cycles | Instructions | Branches | Task clock |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.0307B | 4.8285B | 965.85M | 219.68 ms |
| `fib:fib/1 37` | root-filter candidate | 1.2589B | 6.0396B | 1.3215B | 254.21 ms |

It was reverted. Do not re-pick immediate-root filtering without a different
generated shape and a counter proof that it avoids extra branch work.

## Decision

Keep the scheduler timing gates and 512 burst cap.

This removes default-disabled work from all three compute rows and preserves
the scheduler visibility boundaries. The next pickup should not be another
rootset filter. Fresh profiles point back to generated fused-body control flow
first, with the scheduler continuation seam still worth attacking if it stays
above roughly 15% after the next generated-code pass.

## Validation

- `cargo build --release -p dreamvm-cli`
- `cargo check -p dreamvm-bif-erlang -p dreamvm-sched`
- `cargo nextest run -p dreamvm-bif-erlang -p dreamvm-sched`
- `DREAM_BIN=/home/devuser/projects/dreamvm/target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh`
- `just gate`
