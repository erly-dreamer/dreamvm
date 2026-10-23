# Historical counter native-boundary result, 2026-08-02

For affinity examples, set and export `WORK_CPU` to one allowed logical CPU
and `WORK_CPUS` to the required set of distinct cores, chosen from verified
local CPU topology. Keep work and orchestration cores separate.

This record preserves the counter result included in the coherent pre-C1/C3
[recovery reference](pre-c1-c3-baseline-summary.md). It describes the retired
historical JIT/AOT composition, not current generated execution or permission
to restore its representation. The selected lowering removes 78.9% to 79.4%
of full-row instructions and 71.4% to 76.2% of cycles in the matched campaign.

## Workload and method

The real `subsys_counters:run(4, 3000000)` fixture creates four workers updating
the same counter index. Every completed workload must return
`{4,3000000,12000000}`. Rust 1.94.0, pinned OTP 29.0.1 and ordinary optimized
release JIT/AOT products were compared serially on an x86-64 system.
One- and four-scheduler controls used matched CPU affinity and the unchanged
powersave governor. Diagnostic builds did not supply the timings below.

The maintained subsystem command was:

```console
DREAM_CLI_BIN=target/release/dreamvm REPEAT=7 \
  SUBSYSTEM_ROWS=counters_add CPU_SET_S1="$WORK_CPU" CPU_SET_S4="$WORK_CPUS" \
  scripts/perf-subsystems.sh
```

Use the historical source and toolchain identified by the recovery reference
when reconstructing this product. These commands name its fixture and runner;
current source is a separate product and must not silently replace it.

## Retained direct lowering

The historical generated loop calls one shared checked counter operation,
keeps the resource representation opaque, preserves call/BIF reductions and
deoptimizes before effects on validation failure. JIT and AOT used the same
lowering. Fallback-disabled execution and exact result/reduction checks
established useful native work; an entry count alone would not have done so.

## Interleaved full-row verdict

The quiet campaign runs seven rounds for each tier and scheduler count. Odd
rounds run before then after; even rounds reverse the order. Every workload has
its own same-binary boot sample. Reported values are medians of the seven
boot-subtracted pairs. Each of the 56 workload processes returns
`{4,3000000,12000000}`.

| Tier | Schedulers | Before instructions | After instructions | Reduction | Before cycles | After cycles | Reduction |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| JIT | 1 | 60.982 B | 12.574 B | 79.38% | 13.725 B | 3.271 B | 76.17% |
| JIT | 4 | 60.978 B | 12.572 B | 79.38% | 14.177 B | 4.057 B | 71.38% |
| AOT | 1 | 60.643 B | 12.775 B | 78.93% | 13.746 B | 3.324 B | 75.82% |
| AOT | 4 | 60.639 B | 12.769 B | 78.94% | 14.509 B | 3.966 B | 72.66% |

The weakest individual paired round improves instructions by 78.93% and
cycles by 70.79%. The result is therefore not carried by a median outlier. Boot-subtracted task clock improves by 71.14% to 76.13% across the same four
rows.

The pinned OTP control uses the same seven-round, same-CPU method with
`+sbwt none`. The selected historical baseline for this campaign is:

| Tier | Schedulers | DREAM instructions | OTP instructions | Instruction ratio | DREAM cycles | OTP cycles | Cycle ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| JIT | 1 | 12.574 B | 2.958 B | 4.25 | 3.271 B | 0.934 B | 3.50 |
| JIT | 4 | 12.572 B | 2.960 B | 4.25 | 4.057 B | 0.828 B | 4.90 |
| AOT | 1 | 12.775 B | 2.958 B | 4.32 | 3.324 B | 0.934 B | 3.56 |
| AOT | 4 | 12.769 B | 2.960 B | 4.31 | 3.966 B | 0.828 B | 4.79 |

The candidate clears the 10% instruction and 5% cycle gates in both tiers,
improves the one-scheduler row, and does not regress the four-scheduler
control. It is retained.

## What this result teaches

Before lowering, the generated call repeatedly deoptimized through the
interpreter and static-BIF route. Term clone/drop and dispatch dominated the
observed command. After lowering, the remaining checked helper and owning-term
operations dominated. These are historical mechanisms, not current cost shares:
the owning Term representation and generated runtime were later replaced.

Measure the complete useful operation and its controls, distinguish native
entry from native completion, and preserve validation and scheduler semantics.
Neither opaque resource access nor semantic reduction changes follow from a
hardware-counter opportunity.

## Gate 2 decision

The separate historical OTP Ready experiment found that binder-supported roles
covered only 1.10% of observed dynamic native completions; no OTP artifact was
linked. That did not qualify useful native boot execution and did not reopen
the loader experiment. Artifact emission/admission and executed work are
separate observations. Its retired gate sequence is not a prerequisite for
current native implementation.
