# Current idle-process density evidence (2026-10-06)

## Method

The existing process-density harness runs the committed spawn_idle.beam on the
frozen default debug CLI and pinned OTP 29.0.5. Each child supplies its own
zero-worker baseline and stopped-population sample. Runtime order alternates
in adjacent matched blocks. Requested populations are 10,000 and 100,000, with
three repetitions. The 8 GiB cap, topology, process conservation, pressure,
swap, readiness, global deadline and cleanup guards remain unchanged.

Binary SHA256:
`57b1669a589a9192b98311aa4b2d145bc9849989b53ffe8a74d46922870cd43e`. The binary
includes the invoking-slot cleanup and source-incident accounting. Later
receiver-test and private stop-producer commits are absent from this frozen
executable.

Raw evidence: [complete
campaign](../evidence/c1-idle-process-density-2026-10-06/current.json.gz).
Campaign status: `complete`.

## Paired observations

| Workers | Repetition | Runtime order | Guard result | DREAM PSS KiB/worker | OTP PSS KiB/worker | DREAM RSS KiB/worker | OTP RSS KiB/worker |
| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |
| 10,000 | 1 | dream, otp | all recorded guards pass | 64.5208 | 2.8100 | 64.5208 | 2.8100 |
| 10,000 | 2 | otp, dream | all recorded guards pass | 64.0212 | 2.8100 | 64.0212 | 2.8100 |
| 10,000 | 3 | dream, otp | all recorded guards pass | 64.3340 | 2.8112 | 64.3340 | 2.8112 |
| 100,000 | 1 | otp, dream | all recorded guards pass | 61.1959 | 2.5952 | 61.1959 | 2.5952 |
| 100,000 | 2 | dream, otp | all recorded guards pass | 62.1062 | 2.5954 | 62.1062 | 2.5954 |
| 100,000 | 3 | otp, dream | all recorded guards pass | 62.1356 | 2.5952 | 62.1356 | 2.5952 |

## Descriptive summary

| Workers | Completed valid pairs | DREAM PSS median KiB/worker | OTP PSS median KiB/worker | DREAM RSS median KiB/worker | OTP RSS median KiB/worker |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 10,000 | 3 | 64.3340 | 2.8100 | 64.3340 | 2.8100 |
| 100,000 | 3 | 62.1062 | 2.5952 | 62.1062 | 2.5952 |

## Incomplete and invalid evidence

No failed attempt or invalid matched block is recorded.

## Limits

These same-PID marginal PSS/RSS values are descriptive idle-population
evidence. They do not select a portable capacity, establish a numeric
noninferiority bound, or accept the C1 resource gate. No estimate is inferred
from an unfinished population. The earlier cold-holder diagnostic is separate
one-repetition debug attribution; its attempted 100,000-worker row is invalid.

The new cleanup incident belongs to the scheduler completed-slot FIFO and adds
no Task or ProcessImpl field. This campaign does not cover full-GC
source/destination overlap, shrink, retained maps/Fragments, deep backlogs or
post-owner-death external manifests. Existing physical collection/lifecycle
evidence and the committed GC scope describe those distinct obligations.

The subsequent stop publication remains inside Vec-backed cold stateless
cohorts, so its larger payload changes no inline Task or ProcessImpl field.
Its pending action cell grows once per VM. This embedding preserves the idle
resident geometry covered here; the campaign does not measure the larger
active stateless cohort allocations or stop/shutdown retention.

ADR 0049 requires fresh current 10K/100K density evidence; the current
architecture stop condition prohibits material lightweight-process density
regression. The harness itself supplies no numeric acceptance threshold.
