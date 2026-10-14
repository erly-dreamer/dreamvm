# Counted message-route reservation

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Candidate rejected; Trace F6 remains open

The private test-configured candidate borrows the first flag/event-eligible
row, counts a cloned remaining iterator, admits exact K output slots and only
then retains destinations. Zero eligible rows return without allocation, and
one eligible row does not rescan the remaining membership maps. The ordinary
production method remains unchanged throughout the experiment.

The owning `registry::perf::message_routes_fixed_work` driver exercises real
SessionMap rows, frozen flags, live session handles, genuinely expired weak
destinations, self suppression and module state. Pre-loop checks preserve
default-first/newest-custom-first order, flags and destinations; every measured
iteration consumes and retires the complete output. The shared-reader variant
uses one RwLock and two individually pinned workers. Capacity admission still
precedes destination retention. Weak expiry after eligibility can safely reduce
the actual route count.

Both source peers use the same default-feature release build and driver. Every
row runs seven alternating A/A pairs followed by seven alternating A/B pairs,
on CPU 2 or CPUs 2 and 3 under two readers. Counter units, >=99.5% scheduling,
digests, source tags, executable hashes and host snapshots are retained by the
fixed runner. No Rust compilation ran during measurement.

S is registry count and K is flag/event-eligible membership count. The expired
and self cases can reserve K slots but emit zero routes; off events reserve none.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| normal-s0-k0 | -3.226 | +6.594 | -5.951 | -6.154 |
| normal-s1-k0 | -1.333 | -26.849 | -21.891 | -17.778 |
| normal-s1-k1 | -0.269 | +14.725 | +10.469 | +9.920 |
| normal-s8-k0 | +0.588 | -4.291 | -3.869 | -1.796 |
| normal-s8-k1 | +0.000 | +3.882 | +4.260 | +4.839 |
| normal-s8-k8 | +0.000 | +56.254 | +36.782 | +32.464 |
| normal-s64-k0 | +1.786 | -0.579 | -3.132 | +1.734 |
| normal-s64-k1 | -1.714 | +0.148 | -2.121 | -1.724 |
| normal-s64-k64 | +0.248 | +45.690 | +31.778 | +30.941 |
| normal-s256-k0 | +0.244 | +0.900 | -2.242 | -2.670 |
| normal-s256-k1 | +0.980 | +0.568 | -2.436 | -3.855 |
| normal-s256-k256 | -0.743 | +39.872 | +32.895 | +33.645 |
| off-s256-k256 | +0.246 | +1.874 | +0.084 | -0.489 |
| absent-s256-k0 | +0.000 | -5.090 | -1.862 | -2.062 |
| expired-s256-k1 | -0.244 | +0.740 | -2.388 | -1.946 |
| self-s256-k1 | -1.449 | +0.670 | -3.043 | -3.398 |
| module-s64-k1 | +0.575 | +0.223 | -1.990 | -0.575 |
| normal-s64-k0-threaded | -1.583 | -0.645 | -4.879 | -5.291 |
| normal-s64-k1-threaded | -1.147 | +0.167 | -3.054 | -1.395 |
| normal-s64-k64-threaded | -3.018 | +44.319 | +12.616 | +13.672 |
| normal-s256-k0-threaded | -0.361 | +0.849 | -2.599 | -2.635 |
| normal-s256-k1-threaded | +0.924 | +0.822 | -3.776 | -2.384 |
| normal-s256-k256-threaded | -1.521 | +40.354 | +27.520 | +28.078 |

The full-tracing cases regress: CPU +32.464%, +30.941%, +33.645% at 8, 64 and
256 registries, with corresponding instruction increases +56.254%, +45.690%,
+39.872%. Two-reader full-tracing CPU increases +13.672%/+28.078% at 64/256;
its instructions increase +44.319%/+40.354%. Even S=K=1 costs +14.725%
instructions and +9.920% CPU despite avoiding a second membership lookup.

Memory benefits do not settle that trade. Matched heaptrack legs over 100 loop
operations plus one correctness snapshot remove exactly 101 allocation calls
when S>0 and K=0, including off events. Other cases have the same allocation
count. Retained output capacity at S=256 falls from 24,576 bytes to zero for
K=0, or 96 bytes for K=1, and remains 24,576 bytes for K=S. Expired destinations
with K=1 retain the same conservative 96-byte bound even when no route emits.
These capacity bytes are returned Vec backing, not a transitive owner census;
profiler peak/RSS and timings include its own overhead.

The single-row case retains the same destination and adds iterator/count
control; multiple eligible rows also repeat membership lookups. Its common
fully traced regressions reject this implementation. The source is absent from
the accepted worktree and retained at
`perf-rejected/dreamvm-trace/count-before-message-retention`. Baseline source is
`perf/trace-message-routes/baseline`, and the candidate is
`perf/trace-message-routes/counted`. The
[packet](trace-message-counted-2026-10-14.json) retains all timing samples,
compiler, commands, digests, capacities, allocation counts and native profile
paths. Fresh-eyes review found no correctness blocker; measurement rejects the
cost trade rather than resolving the genuine overreservation finding.

Owning trace tests, formatter and all-target clippy qualify the experiment.
No runtime consumer or production selector was added. Next qualification should
cache borrowed eligible rows to avoid repeated lookups while preserving complete
capacity admission before destination retention. Trace F6 remains open, with no
backlog deferral. Documentation effect is private experiment evidence only.
