# Current idle-process density evidence (2026-10-07)

Machine-readable measurement artifacts stay outside Git. The observations
and replay instructions are recorded here.

## Method

The existing process-density harness runs the committed `spawn_idle.beam`
on the frozen ordinary default debug CLI, without test observability, and
pinned OTP 29.0.5. Each child supplies its own zero-worker baseline and
stopped-population sample. Adjacent runtime order alternates across three
repetitions at 10,000 and 100,000 workers. The existing 8 GiB cap, single
scheduler topology, process conservation, pressure, swap, readiness,
global deadline and cleanup guards remain unchanged.

Binary SHA256:
`f62add28588bb76d14a339c2126d6a53ea06449675900dd23854e4ad791ddcc1`.
This executable includes qualified immediate comparisons, Small arithmetic
ordering and exact published binary finalization. It precedes forwarding
an existing immutable eval argument without temporary heap materialization.

The successful retry runs after scoped advisory eviction of idle compiled
dependency file pages with `POSIX_FADV_DONTNEED`. Compiled artifacts remain
on disk; no global cache drop, sysctl change or relaxed guard is used.
Cargo, nextest and other runtimes remain serialized outside the campaign.

Raw evidence: complete campaign (local artifact).
Campaign status is `complete`; every matched block and runtime attempt is
valid, with no partial observation. The executable and source revision stay
unchanged throughout the campaign.

## Paired observations

PSS and RSS marginals are identical in each recorded observation.

| Workers | Repetition | Runtime order | DREAM PSS KiB/worker | OTP PSS KiB/worker |
| ---: | ---: | --- | ---: | ---: |
| 10,000 | 1 | dream, otp | 65.85920 | 2.81160 |
| 100,000 | 1 | otp, dream | 65.12884 | 2.59536 |
| 10,000 | 2 | otp, dream | 65.81120 | 2.81160 |
| 100,000 | 2 | dream, otp | 65.16492 | 2.59536 |
| 10,000 | 3 | dream, otp | 65.67840 | 2.81040 |
| 100,000 | 3 | otp, dream | 65.13672 | 2.59536 |

## Descriptive comparison

| Workers | DREAM median KiB/worker | OTP median KiB/worker | Previous DREAM median | DREAM increase |
| ---: | ---: | ---: | ---: | ---: |
| 10,000 | 65.81120 | 2.81160 | 64.33400 | 2.30% |
| 100,000 | 65.13672 | 2.59536 | 62.10620 | 4.88% |

The previous medians come from the [earlier valid campaign](c1-idle-process-density-2026-10-06.md).
This comparison is descriptive. The increase needs attribution before the
resource closeout can be accepted; the harness declares no numeric
noninferiority margin.

## Invalid attempt

The preceding attempt (local artifact)
fails on host memory-pressure full fraction 0.017854, above the unchanged
0.010000 guard, during its first 100,000-worker DREAM leg. Its partial
populations supply no density estimate for that target. It remains invalid
and contributes nothing to the medians above.

## Limits

This campaign measures same-PID marginal PSS and RSS for idle processes.
It does not accept file 02, set portable capacity or prove the remaining
resource obligations. Full-GC source/destination overlap, shrink, retained
maps and Fragments, deep backlogs and post-owner-death manifests retain their
distinct physical collection and lifecycle evidence. No estimate is inferred
from an unfinished or invalid population.
