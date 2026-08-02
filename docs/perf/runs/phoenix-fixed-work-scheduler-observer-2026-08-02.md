# Phoenix fixed-work scheduler observer, 2026-08-02

## Question

The duration-bounded Phoenix saturation baseline collapses as DREAM adds
schedulers. Two scheduler hypotheses could explain that reversal:

- an idle registered socket vetoes native fast resume; or
- serving-time work stealing and process migration overwhelm normal slots.

This diagnostic runs identical application work on DREAM and pinned OTP, reads
the feature-gated stopped-scheduler fast-resume report, and repeats the
multi-scheduler rows with serving-time stealing disabled.

## Method

Each VM completes exactly 100 Phoenix Channel ping/pong round trips for each of
32 clients at pipeline depth 8. The aggregate is therefore exactly 3,200 round
trips per VM and row. Every retained row reports zero request errors.

The observer command shape is:

```bash
for schedulers in 1 2 4; do
  DREAMVM_PERF_FAST_RESUME_JSON="$PWD/fast-resume-S${schedulers}.json" \
    MODE=saturation SCHEDULERS="$schedulers" CLIENTS=32 PIPELINE=8 \
    ROUNDTRIPS_PER_CLIENT=100 \
    scripts/perf-phoenix-liveview-load.sh
done
```

The +S2 and +S4 counterfactuals add `DREAM_SERVING_STEAL=off`. That diagnostic
gate disables serving-time idle stealing and push rebalancing for DREAM. It
does not change the pinned OTP leg.

The harness rejects a run unless both VMs complete the exact work with zero
errors and the DREAM daemon stops cleanly with one accounted observer snapshot
per scheduler.

Counter recording perturbs the fast-resume path. These throughput values are
diagnostic and do not replace the feature-off, duration-bounded headline
baseline in `docs/perf/status.md`.

## Default serving policy

| Schedulers | DREAM rt/s | OTP rt/s | OTP/DREAM | Fast-resume attempts | Accepts | Declines |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1,979.6 | 12,971.4 | 6.55 | 0 | 0 | 0 |
| 2 | 513.9 | 13,058.1 | 25.41 | 0 | 0 | 0 |
| 4 | 124.3 | 14,891.5 | 119.80 | 0 | 0 | 0 |

The reversal begins immediately. DREAM +S2 delivers only 0.260 times its +S1
throughput, and +S4 delivers only 0.063 times +S1. At +S2, DREAM latency is
194,811 us p50 and 284,293 us p99; OTP latency is 5,604 us p50 and 48,004 us
p99.

The exact zero attempts are decisive for the first hypothesis. This workload
never reaches the fast-resume decision, so neither registered-socket decline
policy nor any other fast-resume gate can own its scaling collapse.

## Serving steal disabled

| Schedulers | DREAM rt/s | OTP rt/s | OTP/DREAM | DREAM p50 | OTP p50 | DREAM p99 | OTP p99 | Fast-resume attempts |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2 | 1,951.5 | 12,894.9 | 6.61 | 109,626 us | 5,227 us | 223,094 us | 50,342 us | 0 |
| 4 | 2,026.6 | 14,653.8 | 7.23 | 109,485 us | 2,839 us | 176,993 us | 48,191 us | 0 |

Disabling serving-time steal improves DREAM throughput by 3.80 times at +S2
and 16.30 times at +S4. Both rows return to +S1-level throughput while
preserving exact work and the zero-error oracle.

## Load-tolerant migration signal

A repeated default-policy +S2 row logged 1,492 cross-scheduler migrations
since boot while completing the same 3,200 requests, approximately 0.466
migrations per request. A matched +S2 one-client, one-request control logged
zero migrations. The control detects no fixed boot contribution to the counter.

The repeated logged run's throughput is non-authoritative and is not included
in the tables above. The exact migration count is supporting evidence of
request-path churn; it does not yet distinguish idle pull, push rebalancing,
grant, decline, handoff, or requeue work.

Raw migration volume is not causal by itself. The July correctness gate
recorded roughly 15,000 to 17,000 migrations in healthy +S4 runs. The current
count confirms that the path is exercised, while the steal-off A/B identifies
the policy path that owns the reversal. Candidate, decline, requeue, and
process-residence counters must explain why the current moves are harmful.

## Historical contrast

The July steal-on scale gate recorded +S1 at 1,584 rt/s and +S4 at 7,562 rt/s,
a 4.77x scale-out. The current fixed-work tree instead moves from +S1 at
1,979.6 rt/s to +S4 at 124.3 rt/s with stealing on, while +S4 returns to
2,026.6 rt/s with stealing off.

This is a post-July regression or owner shift that requires counter
attribution. It is not evidence that stealing is inherently wrong, and these
measurements do not identify a causal commit.

## Decision

Reject registered-socket fast-resume quietness as the owner of this Phoenix
path. No scheduler quietness policy change is justified by this result.

Serving-time steal and migration policy owns essentially the full current
scheduler scaling reversal. The next experiment should count steal probes,
candidates, requests, grants, declines, handoffs, requeues, queue residence,
and process movement on the fixed-work row, then separate idle pull from push
rebalancing.

A different approximately 6.5x to 7.2x gap remains after the scaling reversal
is removed. That residual needs the normal-slot process and message ladder. It
must not be attributed to migration merely because the steal-off A/B removes
the additional multi-scheduler collapse.
