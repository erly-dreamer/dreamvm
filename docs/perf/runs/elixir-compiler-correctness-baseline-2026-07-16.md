# Elixir compiler correctness baseline, 2026-07-16

The earlier compiler baseline was taken before DREAM executed system tasks and
accounted arena heaps in physical BEAM words. Both corrections add real work.
This run establishes a baseline that includes them, then removes avoidable
hashing cost from the collector without weakening either contract.

## What changed in the baseline

The retained EEx-200 setup still reproduces its old result: a release build at
the closure-borrow point retires 70.516 billion instructions, compared with
70.530 billion in the original run. The build flags and probe were therefore
not the source of the later increase.

Two correctness changes explain most of the difference:

- executing system-task GC and code checks instead of replying without doing
  the requested work raised EEx-200 from 70.504 to 73.186 billion instructions;
- counting cons cells and boxes in physical BEAM words, then collecting at the
  correct word limit, raised it from 73.367 to 80.965 billion instructions.

These are not regressions to revert. The 70.5-billion result remains useful
history for closure ownership, but it is not a valid current runtime baseline.

## Measurement

Measurements used the repository-pinned OTP 29.0.1 and Elixir
1.20.0-rc.6-otp-29. Both binaries were built with:

```console
cargo build --release -p dreamvm-cli
```

EEx uses the checked-in bounded probe:

```console
perf stat -x, -r 3 -e instructions:u,branches:u -- \
  target/release/dreamvm elixir scripts/perf-elixir-compiler.exs 200
```

Plug.Debugger compiles `lib/plug/debugger.ex` from the locked Plug tree used by
the self-hosting fixture, with that fixture's `build/prod/lib` on `ERL_LIBS`.
Only retired instructions are compared here. Other worktrees were active, so
the observed wall times are not a quiet-host baseline.

## Collector change

The live collector deduplicates VM-produced allocation addresses while tracing
boxes and old-generation cons cells. Those keys are not user-controlled input,
so randomized hashing provides no useful protection and charges every traced
pointer. The collector now uses the workspace's fast deterministic hasher for
these private sets. Traversal, reachability, physical-word accounting, heap
limits, and system-task behavior are unchanged.

Sampling system-code-check state alongside the other rare slot-entry facts also
removes a redundant process-table probe. That smaller change reduced EEx by
about 0.05% before the collector comparison.

| Workload | Correct baseline | Pointer hashing | Delta |
| --- | ---: | ---: | ---: |
| EEx, 200 expressions | 82.273 B | 81.174 B | -1.34% |
| Plug.Debugger | 296.178 B | 287.154 B | -3.05% |

Counter variation was 0.01% for both candidate measurements. The larger Plug
improvement is consistent with its larger compiler-form graph and heavier GC
trace traffic.

## Verification

The default and `unsafe-arena` `dreamvm-gc` suites pass, including allocation
pressure, source-generation provenance, shared and cyclic graphs, resource
drop hooks, and reduction-count oracles. The `unsafe-arena` clippy check and
the full repository gate pass.

The next compiler pass should profile allocation and evacuation on this honest
baseline. Map and term churn remain important, but future work must retain
physical-word limits and real system-task execution.
