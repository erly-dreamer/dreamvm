# Scheduler Post-Dispatch Slot Join, 2026-07-08

## Question

After the continuation cache-gate pass, current profiles still showed generated
JIT bodies first and the scheduler continuation helper second:

- `fib:fib/1 39`: generated body 49.96%, scheduler helper 22.52%.
- `rec_mutual:mf/1 38`: generated body 50.55%, scheduler helper 20.79%.
- `jit_tailchain:run/1 300000000`: generated body 45.51%, scheduler helper
  20.08%.

The fresh CLIF dumps did not expose a generated-body target that explained
`fib` and `rec_mutual` together. The one concrete generated-code smell was
tailchain return materialization, but tailchain is already inside the perf bar.

Can the scheduler remove more same-pid slot-boundary work by carrying facts from
the dequeued task through the post-dispatch epilogue and yield arm?

## Change

- Snapshot post-dispatch task facts from the already-dequeued `Task`:
  `fcalls`, trace flags, current IP, and the optional MFA module needed by
  scheduler trace or long-schedule diagnostics.
- Charge reductions from that snapshot instead of re-probing the pool for the
  same PID.
- Use the snapshot for scheduler trace-out and long-schedule MFA construction
  when those diagnostics are enabled.
- In the reduction-yield arm, combine resume-IP update, scheduler-side priority
  sync, and same-process entry-cache proof into one pool touch. Re-enqueue then
  uses the already-synced `Task.priority`.

This keeps the dispatcher, GC rootset, table status, and public `run_one()`
semantics unchanged. It is a slot-boundary join, not a scheduling-policy change.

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

Baseline is the release binary after scheduler continuation cache gates.
Current is this post-dispatch slot-join pass.

| Row | Build | Cycles | Instructions | Branches | Branch misses | CSV time |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 0.9842B | 4.6845B | 942.47M | 2.589M | 198.04 ms |
| `fib:fib/1 37` | current | 0.9766B | 4.6684B | 940.59M | 2.643M | 194.35 ms |
| `rec_mutual:mf/1 36` | baseline | 0.6774B | 3.2071B | 606.24M | 1.861M | 136.97 ms |
| `rec_mutual:mf/1 36` | current | 0.6753B | 3.1989B | 605.77M | 1.895M | 152.49 ms |
| `jit_tailchain:run/1 100000000` | baseline | 0.5859B | 2.6052B | 537.90M | 0.751M | 118.96 ms |
| `jit_tailchain:run/1 100000000` | current | 0.5783B | 2.5983B | 537.53M | 0.728M | 130.04 ms |

Retired work moved in the intended direction across all three rows:

| Row | Cycles | Instructions | Branches |
| --- | ---: | ---: | ---: |
| `fib:fib/1 37` | -7.57M | -16.1M | -1.88M |
| `rec_mutual:mf/1 36` | -2.11M | -8.20M | -0.47M |
| `jit_tailchain:run/1 100000000` | -7.56M | -6.92M | -0.37M |

The CSV time and branch-miss rows remain noisy on this host. Cycles,
instructions, and branches are the useful A/B signal.

## Profile Check

Final post-change samples:

| Workload | First row | Scheduler row | Other visible rows |
| --- | ---: | ---: | --- |
| `fib:fib/1 39` | generated body 48.26% | 19.24% | `run_slot` 5.55%, native resume 4.68%, `execute_jit` 4.48% |
| `rec_mutual:mf/1 38` | generated body 48.34% | 21.83% | `run_slot` 5.39%, native resume 5.10%, `execute_jit` 5.07% |
| `jit_tailchain:run/1 300000000` | generated body 41.88% | 25.49% | `try_call` 7.91%, `try_jit_local_leaf` 3.19%, `execute_jit` 2.28% |

The profile percentages are sample-noisy after a small scheduler change. The
counter A/B is cleaner and shows this pass removed real slot-boundary work.

## Decision

Keep the post-dispatch slot join.

The change is smaller than the full `RunningSlot` object from the experiment
note, but it is the same direction: fewer same-pid pool/table round trips per
logical scheduler slot. The remaining scheduler row still justifies a larger
slot-context join, while generated bodies remain the first row and still need a
specific control-flow proof before another codegen pass.

## Validation

- `cargo fmt --check --all`
- `cargo check -p dreamvm-sched -p dreamvm-cli`
- `cargo build --release -p dreamvm-cli`
- `cargo test -p dreamvm-sched --test trace_o2_oracle --test trace_hooks`
- `cargo test -p dreamvm-sched --test process_info_cross_oracle --test
  cross_sched_process_info_resume`
- `cargo test -p dreamvm-sched priority_change_reflected_on_next_reenqueue`
- `just gate`
