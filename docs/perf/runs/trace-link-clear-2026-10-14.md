# Validation-only link trace preparation

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Accepted

`prepare_selected_link_trace_source_clear` now validates the retained source
memberships and publication-revision space, returning unit. The local scheduler
link consumer publishes the actual aggregate returned by
`commit_selected_link_trace_source` after one-shot clearing under the same
registry guard. It no longer calculates and retains a hypothetical aggregate
before enqueue while discarding the committed result.

The removed fold probed every session’s source membership and linearly searched
the retained change cohort for each participating row. Revision and membership
refusal still occur before delivery consumption or enqueue. Destroyed sessions
are skipped. The accepted sender closure preserves link enqueue, one-shot
clearing, PCB flags, parent completion and guard release order. Retry, rejection
and revocation still retain their original delivery through the existing
publication boundary; this change adds no effect to those outcomes.

## Matched release comparison

Private owning `registry::perf::link_source_fixed_work` freezes a real canonical
inheritance source over 1/8/64/256 sessions. Dense one-shot, persistent set-on-link
and sparse one-session inheritance exercise the same preparation/commit API.
Each iteration black-boxes the full preparation Result, commits actual clearing,
asserts all aggregate flags, and resets the same one-shot flags for the next
iteration. This ensures the baseline’s scalar calculation is retained. The reset
is common measured fixture work; it does not simulate scheduler publication.

The contended driver runs two individually pinned workers under one shared
SessionMap Mutex, retaining that write guard through preparation, commit and
reset. Source changes and custom-session handles remain alive outside the
loops. These qualify the owning metadata and lock boundary, not application
throughput or link signal dispatch.

Both peers use default-feature release builds and the same driver. Every case
runs seven alternating A/A pairs then seven alternating A/B pairs on CPU 2,
or CPUs 2 and 3 for the two-worker comparison. The frozen runner checks counter
units, >=99.5% scheduling and equal work digests. Exact iterations, hashes,
source tags, environments and CPU snapshots bracket all samples. No Rust
compilation ran during measurement; ordinary background services remain visible.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| oneshot-s1 | +3.733 | -16.028 | -14.551 | -14.214 |
| oneshot-s8 | +0.104 | -16.312 | -12.868 | -11.905 |
| oneshot-s64 | +0.100 | -22.748 | -19.630 | -19.062 |
| oneshot-s256 | +0.197 | -39.017 | -35.484 | -34.893 |
| persistent-s1 | +4.459 | -20.177 | -23.270 | -22.087 |
| persistent-s8 | +0.137 | -21.133 | -16.688 | -16.164 |
| persistent-s64 | -0.766 | -28.878 | -23.596 | -21.066 |
| persistent-s256 | +0.714 | -46.873 | -44.309 | -43.574 |
| sparse-s1 | +1.887 | -16.028 | -14.398 | -14.025 |
| sparse-s8 | -0.562 | -38.617 | -34.644 | -31.268 |
| sparse-s64 | +0.351 | -48.330 | -46.769 | -41.077 |
| sparse-s256 | -0.946 | -49.953 | -48.153 | -44.609 |
| oneshot-s1-threaded | +1.777 | -15.951 | -13.547 | -15.480 |
| oneshot-s8-threaded | +1.248 | -16.195 | -11.414 | -13.901 |
| oneshot-s64-threaded | -0.443 | -22.717 | -16.514 | -14.257 |
| oneshot-s256-threaded | +0.947 | -39.051 | -34.695 | -33.718 |
| sparse-s1-threaded | -1.002 | -15.869 | -12.000 | -14.005 |
| sparse-s8-threaded | +2.042 | -38.493 | -31.074 | -29.431 |
| sparse-s64-threaded | +1.099 | -48.479 | -40.994 | -35.201 |
| sparse-s256-threaded | -0.349 | -50.136 | -44.705 | -37.594 |

All twenty cases improve CPU: 11.905–44.609% on one worker and 13.901–37.594%
under contention. Some one-session A/A CPU drift reaches 4.459%, smaller than
those cases’ 14–22% A/B gains. The complete ranges remain in the packet rather
than treating instruction reductions alone as a win. No fixed percentage
threshold determines adoption; the simpler validation/publication boundary also
removes an independently redundant calculation.

## Allocation and retained storage

Matched heaptrack runs over 100 operations observe identical allocation-call
totals on both peers. No preparation/commit/reset loop allocation stack appears.
The original retained inheritance vector also keeps identical capacity:

| Case | Sessions | Whole-process allocation calls, both peers | Retained change Vec capacity bytes, both peers |
| --- | ---: | ---: | ---: |
| oneshot | 1 | 639 | 88 |
| oneshot | 8 | 713 | 704 |
| oneshot | 64 | 1,279 | 5,632 |
| oneshot | 256 | 3,203 | 22,528 |
| sparse | 256 | 3,203 | 22,528 |

These whole-process counts include fixture setup and the profiler’s test
initialization. Retained bytes describe the change Vec backing, not a transitive
session-owner census. In the sparse 256-session case, the existing pre-reserved
vector still has capacity for all registries; this aggregate change does not
alter that reservation contract. Profiler timing and RSS are not product claims.

## Validation and replay

Complete trace tests pass: eight unit invariants, eight flag-oracle cases and
one doctest. The source tests preserve changed-membership refusal without flag
mutation, destroyed-session handling, revision exhaustion, unrelated-session
flags in the committed aggregate and no second one-shot clear. Formatter and
all-target clippy pass for trace and the scheduler with `test-observability`.
The initial scheduler all-target lint without that feature failed to compile
existing integration targets using test-only scheduler helpers; supplying their
owning feature resolves the configuration. Existing interpreter dependency
dead-code warnings remain nonfatal and unrelated.

Fifteen real-BEAM runtime cases pass under focused nextest over
`trace_sos_oracle`, `trace_spawn_link_oracle`, `monitor_link_signal_battery`,
`stop_reply_vs_linked_exit_order_oracle` and `trace_session_smoke_oracle` with
`test-observability`. They cover one-shot and persistent inheritance, ordered
spawn/link events, monitor/link signal behavior, linked-exit ordering and session
teardown. Source review of the existing delivery boundary confirms retry and
lifecycle revocation invoke no sender-clear closure before accepted enqueue.
Fresh-eyes review covers the cross-crate guard and publication order as well as
the owning measurement and refusal contracts.

`perf/trace-link-clear/baseline` and `final-candidate` freeze both sources.
The [packet](trace-link-clear-2026-10-14.json) retains every sample and command,
source tags, compiler, executable hashes, work counts, environments, allocation
summaries and runtime validation log. Native heaptrack recordings remain at the
packet’s on-disk scratch paths.

Replay using `scripts/perf-fixed-compare.py --baseline <baseline> --candidate
<candidate> --cpu 2 --output <packet>` and environment `DREAM_TRACE_CASE`
(`oneshot`, `persistent`, `sparse`), `DREAM_TRACE_SESSIONS` and `DREAM_TRACE_ITERS`,
followed by `-- --ignored --exact registry::perf::link_source_fixed_work
--nocapture`. Contended replay uses `--cpu 2,3` and
`registry::perf::link_source_threaded_fixed_work`; worker affinity is Linux-only.

Documentation effect: the selected preparation API returns unit, and its
rustdoc and both owning scopes explain using commit’s actual flags. Public
BEAM tracing behavior and the learning path remain unchanged. Trace F3 is
resolved.
