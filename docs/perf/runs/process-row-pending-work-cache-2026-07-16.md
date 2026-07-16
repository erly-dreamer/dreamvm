# Pending-work defaults cache, 2026-07-16

## Question

Can the scheduler avoid loading the VM-wide pending-work defaults through
`ArcSwap` at both ends of every process slot while keeping runtime policy
changes immediately visible?

The process-row design rejects moving the full `Process` in and out of the
table. This experiment instead copies one small policy value that changes only
through explicit configuration writes. The acceptance bar was neutral `fib`,
better message rows, and no material ring regression.

## Profile

A release `perf record` of `ring:run(1000, 150000)` on the parent revision
attributed 1.14% of samples to
`ProcessTable::effective_pending_work_limit`. Its `ArcSwap` load closure was a
separate 2.24% row. The scheduler asks for the effective signal limit at slot
entry and the effective message limit after dispatch, even though VM defaults
normally remain unchanged for the lifetime of a run.

## Change

`PendingWorkDefaultsStore` now publishes a generation with each new coherent
two-limit snapshot. Every scheduler-owned `ProcessTable` keeps the last
generation and copied 16-byte `PendingWorkLimits` value. An effective-policy
read performs one acquire generation load on the common path. A changed
generation reloads the `ArcSwap` snapshot and updates that table's cache.

The cache does not contain process state and does not outlive its table. The
generation is checked at every effective-policy read, so a write that completes
between the entry signal check and post-dispatch message check is visible to
the latter. Per-process constraints still use the existing process-table
lookup and remain the tighter half of effective policy.

The candidate `perf record` no longer showed the `ArcSwap` closure above 0.05%
and attributed 0.10% to `effective_pending_work_limit`.

## Release counters

The table reports five-run means from `perf stat`, with the candidate's boot
counter subtracted from candidate rows and the parent's boot counter subtracted
from parent rows. Both binaries produced the expected OTP result.

| Workload | Parent instructions | Candidate instructions | Change |
| --- | ---: | ---: | ---: |
| `fib:run(45)` | 3,529,636,410 | 3,529,551,002 | -0.002% |
| `ring:run(1000, 150000)` | 9,360,282,033 | 9,272,213,834 | -0.941% |
| `ping_pong_bench:run(300000)` | 36,626,146,031 | 36,550,896,035 | -0.205% |

Several unrelated CPU-bound DREAM processes made the full-row cycle medians
unstable. A confirmation ring pair measured 3.244 billion parent cycles and
3.250 billion candidate cycles (+0.2%). Seven alternating shorter
`ping_pong_bench:run(100000)` runs gave stable instruction medians and moved
from 12,317,332,269 to 12,292,159,292 instructions (-0.204%); median cycles
moved from 4.329 to 4.235 billion (-2.17%). These cycle samples support the
instruction result but are not a throughput claim for the contended host.

## Correctness checks

The focused suites cover:

- cache refresh after both whole-snapshot and one-limit writes;
- shared defaults across table shards and isolation across VMs;
- pending signal and message caps;
- process migration and mailbox ordering;
- `AwaitMailbox` and `AliasTarget::Channel`; and
- the complete `dreamvm-process` and `dreamvm-sched` crate suites.

## Verdict

Keep the cache. It removes a measured common-path synchronization cost, leaves
`fib` neutral, and improves both message rows. It is the small-slot-snapshot
kind allowed by the process-row end-state design: a versioned immutable policy
value, not a second authoritative copy of lifecycle state.
