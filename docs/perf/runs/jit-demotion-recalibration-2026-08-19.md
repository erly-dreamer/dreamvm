# Recalibrating the JIT slot-demotion heuristic, 2026-08-19

[The binary-parse bisect](binparse-regression-bisect-2026-08-19.md) attributed
that row's 2.95x to two deliberate correctness commits and found that one of
them, `416ab6b58` (charge reductions per call, as OTP does), **made nothing
slower**. Built without the JIT its two sides are 1.3% apart. What the row lost
was a 1.9x JIT win, because `Process::jit_pick_slot` demoted the process out of
the JIT-carrying dispatch monomorphization on a heuristic whose two constants
were chosen when a reduction was roughly an instruction.

This record sweeps those two constants against the reduction model that ships
and picks a new pair. **The reduction model is not touched.** It is
differential-locked by `dream_reduction_model_diff.rs` and lands the counter
0.25% from OTP's; this question has no parity content at all, which is what
makes it safe to settle on measurement.

Result: `JIT_IDLE_SLOTS_TO_DISABLE` 3 -> 6 and `JIT_REARM_SLOTS` 64 -> 128. The binary-parse row falls **50.9%**, from 139.011 B instructions to 68.287 B
and from 50.73x OTP to 24.92x. Seven CPU rows do not move at all. Four
subsystem rows and VM boot pay between 0.3% and 3.5%.

## How this was measured

Every number is a release build on the shipped **arena** collector arm
(`unsafe-arena`), embedded OTP profile, jemalloc, `unsafe-jit` default-on, AMD
Ryzen AI MAX+ 395, 32 logical CPUs, `perf stat -e instructions:u`. Wall and
task-clock appear once, marked, and carry no verdict.

Sweeping two constants over seventeen rows needs one binary, not fifty. The
constants became `OnceLock`-read effective values overridable by
`DREAM_JIT_IDLE_SLOTS` and `DREAM_JIT_REARM_SLOTS`, exactly as
`DREAM_JIT_HOTNESS` and `DREAM_JIT_RECURSION_BURST` already are for the
neighbouring admission constants. **The override is free and the binary that
carries it reproduces the one that does not**, which is what makes a
same-binary sweep legitimate here:

| arm | VM boot ins | binary parse ins |
| --- | ---: | ---: |
| `e720bfdea`, no override compiled in | 1 120 018 146 | 140 134 981 832 |
| override binary pinned to 3 / 64 | 1 119 647 739 | 140 128 490 571 |

0.033% and 0.005% apart. The binary-parse row reproduced to 0.01% across four
independently launched runs spanning host load averages from 3 to 52, which is
the invariance the counter is chosen for.

Verdict numbers come from the maintained rigs verbatim (`scripts/perf-counters.sh`
and `scripts/perf-subsystems.sh`, their own row expressions, sizes, staged
`ebin` and per-arm boot subtraction), so every row is comparable to a row on
the performance status page.

## The surface

### The two endpoints bound everything

Before sweeping a grid, the endpoints say which rows can move at all. Raw
instructions, no boot subtraction, one binary:

| row | 3 / 64 (shipped) | never demote | always demote |
| --- | ---: | ---: | ---: |
| binary parse | 140.137 B | 68.789 B (**-50.9%**) | 143.059 B (+2.1%) |
| TLS record | 2.755 B | +6.5% | -1.0% |
| zlib codec | 3.478 B | +3.8% | -0.8% |
| socket receive, binary | 3.461 B | +3.4% | -0.7% |
| sieve | 4.456 B | +1.6% | +20.3% |
| ETF round trip | 13.667 B | +1.5% | -0.1% |
| counters add, +S1 | 13.019 B | +0.9% | +318% |
| socket receive, list | 39.512 B | +0.3% | -0.0% |
| gen_server | 42.217 B | +0.1% | -1.2% |
| fib / mutual / tailchain / call_ext / call_ext BIF | | +0.00% | +1936% to +8859% |

Two things follow. The compute rows are already promoted permanently and
cannot gain; they only prove the JIT is worth 20x to 89x where it engages. And
the shipped setting sits within 2.1% of the *always demote* end on binary
parse: it was getting essentially none of the JIT on that row.

### The idle threshold is a cliff, and boot and binary parse sit either side of it

Sweeping only the idle threshold at the shipped re-arm interval finds the
interlude length of each workload, meaning the number of consecutive slots it
spends running no native code:

| idle threshold | VM boot (raw) | binary parse |
| ---: | ---: | ---: |
| 3 (shipped) | 1.435 B | 140.13 B |
| 4 | 1.439 B | 142.14 B |
| 5 | 1.505 B | 95.19 B |
| **6** | 1.507 B | **69.11 B** |
| 8 | 1.537 B | 68.77 B |
| 12 | 1.538 B | 68.79 B |
| 16 | 1.542 B | 68.80 B |
| 48 | 1.549 B | 68.80 B |
| 192 | 1.550 B | 68.80 B |

`subsys_binparse`'s loop walks 1 MiB of bit syntax natively, about 65 slots at
one reduction per call, and then spends **five** consecutive slots in
`binary:matches`, `binary:split` and a `lists:foldl` over 4 097 sub-binaries. Any threshold of five or less demotes it once per iteration, and because the
re-arm interval of 64 is almost exactly the length of the walk, the demotion
covers the whole of the next one. Six removes the demotion entirely, and
nothing above six buys the row anything.

VM boot's own interlude is **four**. That is the awkward part of this result:
the two workloads are one slot apart, so no idle threshold separates them. Six is chosen knowing it takes boot's full penalty.

### Re-arm trades recovery against cold admission

At the shipped idle threshold the row's recovery follows the fraction of the
65-slot walk that survives the demotion, `(65 - R) / 65`:

| re-arm | binary parse (raw) | recovery | VM boot (raw) |
| ---: | ---: | ---: | ---: |
| 0 | 68.78 B | 100% | 1.520 B |
| 4 | 72.26 B | 95% | 1.486 B |
| 16 | 85.74 B | 76% | 1.462 B |
| 64 (shipped) | 140.13 B | 0% | 1.435 B |
| 256 | 137.19 B | 0% | 1.427 B |

Predicted 94% and 75% for 4 and 16; measured 95% and 76%.

## What a promoted slot actually costs, which is not what the design assumed

The original net-win study left the demotion heuristic to shed *per-call hook
cost* from message-passing processes, and worried in writing about "hook
re-exposure" of one slot in 67. A permanently JIT-useless process runs
`idle / (idle + rearm + 1)` of its slots promoted, so that exposure was easy to
price directly. On the two message-passing CPU rows, one binary, maintained
rig:

| setting | promoted fraction | ring | gen_server |
| --- | ---: | ---: | ---: |
| 3 / 64 (shipped) | 4.4% | 12.588 B | 42.143 B |
| 3 / 16 | 15% | 12.590 B | 42.150 B |
| 3 / 4 | 37.5% | 12.592 B | 42.164 B |
| 6 / 128 | 4.4% | 12.588 B | 42.146 B |

**An eightfold change in hook exposure moves them by 0.03% and 0.05%.** The
per-call hook is not what a JIT-useless process pays, because a call site the
JIT has already declined costs one relaxed atomic load through the module's
skip bitmap.

What does cost is **cold admission**: a process still meeting call sites for
the first time pays a compile attempt at each one. That is why VM boot moves
2% to 4% while `gen_server` does not move at all, and why the rows that pay
here are the code-diverse ones. It also predicts, correctly, that the penalty
falls as the re-arm interval grows and flattens: 128 is where it stops
improving.

A compile workload (five fixture modules, 2 546 lines, through
`compile:file/2` in a fresh VM, 118.5 B instructions) was measured as a
second code-diverse subject and moves **+0.22%** at the chosen setting. Boot is
the worst case for this shape, not the general case.

## The two candidates, on the maintained subsystem rig

One binary, four settings, the rig's own per-configuration boot subtraction,
quiet host (load average 2.6 to 8.7):

| row | 3 / 64 | 3 / 16 | 4 / 16 | **6 / 128** |
| --- | ---: | ---: | ---: | ---: |
| VM boot, +S1 | 1.1195 B | +2.38% | +2.22% | **+3.53%** |
| binary parse | 139.008 B | -39.13% | -38.30% | **-50.87%** |
| TLS record | 1.632 B | +1.53% | +2.02% | **+2.39%** |
| zlib codec | 2.355 B | -0.04% | +0.04% | **+2.00%** |
| socket receive, binary | 2.337 B | -0.09% | -0.09% | **+1.63%** |
| ETF round trip | 12.552 B | -0.01% | -0.02% | **+1.00%** |
| counters add, +S1 | 11.898 B | -0.01% | -0.03% | **+0.29%** |
| counters add, +S4 | 11.900 B | -0.03% | +0.01% | **+0.31%** |
| socket receive, list | 38.395 B | -0.01% | -0.00% | **+0.10%** |

**3 / 16 is the conservative candidate and it is genuinely cheap**: six of the
eight subsystem rows are within a tenth of a percent, and it still recovers
39% of the binary-parse row. It is recorded here with its numbers so that
reverting to it is a one-line change backed by measurement rather than a new
campaign.

**6 / 128 is selected anyway, because the two options are not the same kind of
thing.** 3 / 16 leaves the process demoting once per loop iteration and merely
shortens the outage from 64 slots to 16; the cliff is still there, and a
workload whose native phase is 16 slots long instead of 65 would still lose all
of it. 6 removes the demotion for any interlude of five slots or fewer, so the
cliff stops existing for that class. A 2x cliff that fires on the shape of user
code is a worse property than a uniform 1% to 2% on four rows, and it fires
exactly where the JIT is worth the most.

The four rows that pay are also rows where 1% to 2% changes no conclusion: TLS
record, zlib codec and socket receive, binary are all already at or below OTP
(0.54x, 0.92x, 0.61x) and are flagged boot-dominated by the rig itself. Binary
parse is the second-worst maintained ratio in the table.

## Before and after, the whole maintained set

Two release binaries differing only in these two constants, maintained rigs
verbatim, quiet host, boot subtracted per arm:

| row | before B ins | after B ins | change | before / OTP | after / OTP |
| --- | ---: | ---: | ---: | ---: | ---: |
| fib | 3.305 | 3.305 | +0.00% | 1.16 | 1.16 |
| mutual recursion | 14.610 | 14.610 | +0.00% | 1.22 | 1.22 |
| tail-call chain | 1.557 | 1.557 | +0.00% | 0.53 | 0.53 |
| ring | 12.585 | 12.585 | +0.00% | 6.03 | 6.03 |
| gen_server | 42.129 | 42.130 | +0.00% | 13.05 | 13.05 |
| call_ext | 15.770 | 15.770 | +0.00% | 2.42 | 2.42 |
| call_ext BIF | 18.107 | 18.108 | +0.01% | 0.65 | 0.65 |
| **binary parse** | **139.011** | **68.287** | **-50.88%** | **50.73** | **24.92** |
| socket receive, list | 38.392 | 38.429 | +0.10% | 5.11 | 5.11 |
| counters add, +S1 | 11.897 | 11.933 | +0.30% | 4.12 | 4.14 |
| counters add, +S4 | 11.899 | 11.936 | +0.31% | 4.12 | 4.14 |
| timer churn | 4.888 | 4.924 | +0.74% | 3.59 | 3.60 |
| ETF round trip | 12.547 | 12.667 | +0.96% | 4.59 | 4.64 |
| socket receive, binary | 2.336 | 2.376 | +1.71% | 0.61 | 0.62 |
| zlib codec | 2.357 | 2.402 | +1.91% | 0.92 | 0.94 |
| TLS record | 1.630 | 1.672 | +2.58% | 0.54 | 0.55 |
| VM boot, +S1 | 1.1199 | 1.1582 | +3.42% | | |

The timer-churn row arms 200 000 timers against a fixed 300 ms deadline, so its
work is not fixed and its instruction count is not load-invariant. Its +0.74%
is reported as colour, not as a verdict, and one configuration during the sweep
returned a different answer for it under load. Every other row's answer was
identical on both arms before its counter was read.

VM boot's task-clock over seven repetitions was 144.9 ms before and 153.9 ms
after, with an intermediate configuration landing at 145.9 ms. That is
consistent with the +3.4% instruction figure and cannot resolve it; take the
counter, not the clock. Against a cold start measured in hundreds of
milliseconds this is a few milliseconds.

## What this does not do

It does not touch the reduction model, and it does not touch the
`bs_start_match` `Resume` lowering, which is the other half of the bisect's
finding and worth another 1.55x of the same row independently. That stays
queued.

It does not rebaseline the status page. The binary-parse and
socket-receive-list cells were already marked superseded there and the socket
improvement is still unattributed; this changes the binary-parse number again
and says so, and leaves the full rebaseline to a campaign that retakes the
whole table.
