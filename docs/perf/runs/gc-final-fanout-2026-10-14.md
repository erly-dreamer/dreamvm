# Final exit fanout source ownership

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Accepted

`ProcessTermScope::detach_owned_term_fanout` clones each earlier destination
prefix and moves the original roles into the final destination’s already
reserved storage. The original unused suffix stays in iterator custody until
the operation retires. All destination allocation, arity admission and exact
storage reservation remain before detach. The same indexed cohort validation
preserves destination order and shared backing.

The owning `process_owned_term_cohort_detach` integration binary carries the
private ignored fixed-work workload. It checks output role order and values
before timing, then detaches, fans out, consumes and drops complete results in
every iteration. Source heaps contain either a one-field or 128-field tuple
and a trace-label atom. One and sixteen destinations use mixed prefix arities;
the final prefix has either one or two roles. This measures the complete owning
fanout boundary, not application exit throughput or scheduler publication.

Both peers use default-feature release builds. Each workload performs 20,000
operations, with seven alternating A/A pairs followed by seven alternating A/B
pairs on CPU 2. Counter units, >=99.5% scheduling and equal work digests are
checked by the frozen `perf-fixed-compare.py` runner. No Rust compilation ran
during measurement; host snapshots and per-leg CPU counters retain the mostly
idle background services and actual sample variation.

`w` is tuple width, `d` is destination count, and `f` is final prefix arity.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| w1-d1-f1 | -0.508 | +0.140 | -2.640 | -2.162 |
| w1-d1-f2 | +0.465 | -0.013 | -3.323 | -2.652 |
| w1-d16-f1 | +0.092 | -0.820 | -2.283 | -2.303 |
| w1-d16-f2 | +0.246 | -0.928 | -2.800 | -2.937 |
| w128-d1-f1 | +0.404 | +0.045 | -1.914 | -1.982 |
| w128-d1-f2 | +0.177 | -0.004 | -1.707 | -1.903 |
| w128-d16-f1 | -0.157 | -0.326 | -1.960 | -2.070 |
| w128-d16-f2 | +0.099 | -0.369 | -2.624 | -2.420 |

All eight owning rows improve cycles and CPU. Instructions increase by 0.140%
and 0.045% in the one-role, one-destination cases, while their CPU improves
2.162% and 1.982%. No fixed percentage threshold determines acceptance.

## Reference-count work

Separate seven-pair A/A and A/B runs count `mem_inst_retired.lock_loads:u` on
CPU 2. Their A/A medians are identical. With 10,000 loop operations and one
pre-loop correctness fanout, the candidate saves exactly 40,004 locked
instructions for a one-role final prefix and 60,006 for a two-role prefix,
for both one and sixteen destinations.

Source accounting identifies the removed operations: a compound `OwnedTerm`
clones a `SharedImmutableFragment` backing Arc and its `RootId` Weak receipt;
the trace atom clones one Arc. Moving rather than cloning the final prefix
therefore removes two retains and two releases for one role, or three retains
and three releases for two roles. The measured four/six locked instructions
per fanout agree with that accounting. The hardware event itself counts
locked instructions, rather than named retain/release callbacks. No allocation
reduction is inferred from it; the existing reservation boundaries remain.

## Concurrent control and limits

Two worker-local heaps also execute under leases from one term domain, sharing
its protocol and publication state. This tests concurrent export under a shared
domain; it does not create contention on one shared Fragment backing. The first
10,000-operation CPU-set-only experiment allowed worker migration and produced
wide timing ranges, including a +11.987% median in one row. Its complete packet
is retained as an inconclusive diagnostic, rather than supporting acceptance.

The refined peers pin each worker separately to CPUs 2 and 3 before fixture
setup, synchronize their loops, and perform 100,000 operations per worker.
They again run seven A/A and seven A/B pairs:

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| pinned-threaded-d1-f1 | +0.360 | +0.165 | -9.433 | -8.736 |
| pinned-threaded-d1-f2 | -0.510 | +0.130 | -7.333 | -7.174 |
| pinned-threaded-d16-f1 | -4.199 | -0.202 | -6.765 | -5.343 |
| pinned-threaded-d16-f2 | -2.420 | -0.222 | +4.056 | +3.914 |

These timings remain inconclusive. In the last row, A/A CPU ranges span
606.17–921.34 ms and A/B ranges span 588.72–934.07 ms; paired ratios vary much
more than the +3.914% median. This neither establishes a regression nor supports
a threaded improvement or parity claim. Acceptance rests on the eight stable
owning rows and the independently confirmed removal of atomic work. A claim
about concurrent performance needs better timing control.

## Validation and replay

Complete GC tests, formatter and all-target clippy pass. Resource tests cover
one/two-role destinations, mixed prefixes, shared reasons, final drop exactly
once, and separate reason/label payloads when the final prefix omits the label.
The canonical detached Fragment retains the shared manifest, so omitted label
payloads can live until the final reason owner retires. Shape rejection remains
before detach. Fresh-eyes source and measurement review found no blocker and
confirmed that threaded timing must remain inconclusive.

Tags `perf/gc-final-fanout/baseline` and `final-candidate` freeze the single-worker
and locked-instruction peers. `threaded-baseline`/`threaded-candidate` and
`pinned-threaded-baseline`/`pinned-threaded-candidate` under that same tag prefix
freeze the two concurrent experiments. The [packet](gc-final-fanout-2026-10-14.json)
retains executable hashes, compiler, source tags, all samples, counters,
commands, work counts and host evidence.

Replay the owning comparison with `scripts/perf-fixed-compare.py --baseline
<baseline> --candidate <candidate> --cpu 2 --output <packet>` and environment
`DREAM_GC_FANOUT_WIDTH`, `DREAM_GC_FANOUT_DESTINATIONS`,
`DREAM_GC_FANOUT_FINAL_ARITY`, `DREAM_GC_FANOUT_ITERS`, followed by
`-- --ignored --exact fanout_fixed_work --nocapture`. Concurrent replay uses
`--cpu 2,3` and `fanout_threaded_fixed_work`; the fixed worker affinities are
Linux-only. The locked-instruction packet retains each exact perf command.

Documentation effect: public Rust method documentation now describes consuming
final-role custody; BEAM behavior and destination contracts are unchanged.
GC F4 is resolved.
