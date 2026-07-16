# Module-trace pending gate, 2026-07-16

## Question

Is the thread-local module-trace queue probe still worth removing from the
ordinary scheduler path after the other resident-slot improvements?

The trace layer already records whether a module tracer has ever been active.
The experiment moved that check into `has_pending_module_traces`, allowing all
callers to reject through one relaxed atomic load before touching the
thread-local queue. It also removed the now-duplicate caller-side check in the
post-slot drain. No trace behavior or queue ownership changed.

## Profile

Fresh release profiles used `fib:fib(37)`, `ring:run(1000, 750000)`, and
`ping_pong_bench:run(300000)`. The baseline ring profile attributed 0.23% of
samples directly to `has_pending_module_traces`; the broader thread-local row
was 3.35% but included unrelated users. The direct row was absent from the
compute profile and below the reporting floor on ping-pong.

## Release counters

The table reports five interleaved A/B means from `perf stat instructions:u`,
with each binary's own five-run boot mean subtracted. The candidate returned
the expected `24157817`, `750`, and `300000` results.

| Workload | Parent instructions | Candidate instructions | Change |
| --- | ---: | ---: | ---: |
| `fib:fib(37)` | 3,529,469,772 | 3,528,391,889 | -0.031% |
| `ring:run(1000, 750000)` | 9,161,544,538 | 9,157,020,691 | -0.049% |
| `ping_pong_bench:run(300000)` | 36,447,644,532 | 36,446,507,784 | -0.003% |

The raw ring delta was consistently between -0.041% and -0.056% across the
five pairs. Ping-pong remained effectively unchanged.

## Verdict

Reject the candidate. The prerequisite is sound and the instruction movement
is repeatable, but a 0.049% improvement on one message row is not a meaningful
runtime win. The code was reverted. This seam is small enough to leave alone
unless a future design change removes the thread-local queue entirely.
