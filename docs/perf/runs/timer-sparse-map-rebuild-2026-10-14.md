# Fallible sparse timer-map rebuilding

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Accepted; Timer F3 resolved

Compaction now repacks a historically large live-entry map when its capacity
exceeds current heap length. It clones the current RandomState, admits fresh
map capacity for every live entry and complete heap scratch before moving any
owner, then drains original ref keys and LiveTimer values into the fresh map.
The old map retires empty; payloads are neither cloned nor dropped. Compaction
builds the same deadline/sequence heap from the live map. Future passes scan the
small map rather than repeatedly visiting its historical buckets.

The original trigger remains total heap slots >=64 and >=2*live entries.
Ordinary cancellation checks this small trigger before calling the larger
helper. Optional map or heap capacity refusal leaves original entries, heap,
sequence, exact payload custody and already committed cancellation intact.
The canonical Ref hash uses immutable normalized IDs despite VM lifecycle
publication; the narrow mutable-key lint allowance records that existing
invariant rather than changing the hashing policy.

The common owning fixed-work driver grows a real wheel, expires early timers,
keeps equal-deadline survivors, then executes complete arm/read/cancel cycles.
It checks exact remaining time on every read and cancellation. Final checks
preserve original surviving refs, destination and payload-free delivery kind,
equal-deadline FIFO and removal of every cancelled timer. Dense rows retain all
initial timers. First-trigger rows perform only enough cancellations to reach
the first compaction; they still include whole-process construction and initial
expiry, so their counters do not isolate the individual rebuild.

Both peers are default-feature release test binaries. Source and harness are
committed before measurement. Every row has seven alternating A/A then seven
alternating A/B pairs on CPU2. The frozen runner validates counter units,
>=99.5% scheduling and work-count digests and records all samples, hashes,
commands and per-leg process/CPU snapshots. Compilation and runtime tests run
outside measurement windows. Counter metrics are user instructions/cycles and
task CPU. Fresh RandomState seeds and deletion tombstones vary logical reported
map capacity per process; the source preserves each map's existing hasher.

The final production comparison follows. Earlier private pre-guard and guarded
comparisons remain separately in the packet and are not pooled with it.

| Phase | Historical peak | Live | Loops | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| churn | 64 | 0 | 200000 | -0.165 | -0.241 | -1.237 | -0.789 |
| churn | 64 | 1 | 200000 | +0.748 | +0.078 | -1.065 | -0.664 |
| churn | 64 | 32 | 200000 | -0.327 | -0.100 | +0.024 | +0.586 |
| churn | 4096 | 0 | 200000 | -0.157 | +0.380 | -3.504 | -3.290 |
| churn | 4096 | 1 | 200000 | -0.077 | -0.628 | -3.864 | -4.023 |
| churn | 4096 | 32 | 200000 | -0.069 | -4.004 | -2.769 | -2.677 |
| churn | 65536 | 0 | 200000 | -0.516 | -0.026 | -9.606 | -9.118 |
| churn | 65536 | 1 | 200000 | -2.914 | -16.307 | -17.746 | -16.730 |
| churn | 65536 | 32 | 200000 | -1.761 | -35.619 | -26.816 | -25.940 |
| dense | 64 | 64 | 100000 | +0.291 | -0.055 | -0.149 | +0.072 |
| dense | 4096 | 4096 | 200000 | +0.163 | +0.057 | +0.369 | +0.261 |
| dense | 65536 | 65536 | 200000 | -1.554 | +0.011 | +0.016 | -0.327 |
| first-trigger | 64 | 0 | 64 | +0.000 | +0.751 | +5.703 | +4.167 |
| first-trigger | 64 | 1 | 63 | -2.128 | +0.900 | +5.139 | +4.167 |
| first-trigger | 64 | 32 | 32 | -2.128 | +2.051 | +6.548 | +6.383 |
| first-trigger | 4096 | 0 | 64 | +1.923 | -0.938 | -0.163 | +3.333 |
| first-trigger | 4096 | 1 | 63 | -1.342 | -0.885 | -0.265 | +0.000 |
| first-trigger | 4096 | 32 | 32 | +1.361 | -0.784 | +0.745 | +2.027 |
| first-trigger | 65536 | 0 | 64 | -1.890 | -1.063 | -0.916 | -2.025 |
| first-trigger | 65536 | 1 | 63 | -0.255 | -1.064 | -2.891 | -4.435 |
| first-trigger | 65536 | 32 | 32 | -0.485 | -1.051 | -1.924 | -2.611 |

Final full-churn CPU improves 4.023% at peak4096/live1 and 16.730%/25.940% at
peak65536/live1/32. The corresponding final A/A CPU medians are -0.077%,
-2.914%/-1.761%; raw ranges retain that variance. Dense64/4096/65536 CPU
+0.072%/+0.261%/-0.327% with nearly unchanged instructions and overlapping
ranges: no dense throughput win is claimed. Peak64/live32 CPU+0.586% is small
relative to overlapping ranges and is not rounded into a universal gain.

First-trigger peak64 cases cost +4.167%/+4.167%/+6.383% whole-process task CPU
on ~0.5ms legs. Nonempty rebuilding adds allocation and rehash/move work;
empty-map rebuilding allocates no replacement table. These short whole-process
fixtures cannot attribute every increase to those operations or establish
isolated rebuild latency. Larger
first-trigger rows mix construction, expiry and rebuilding and remain limited
in the same way. The first rebuild pays for the optional new map; steady
compactions avoid it. This is an amortized CPU/retained-storage improvement,
not a claim that every operation improves or that the VM has this speedup.

Ten matched heaptrack pairs count complete lifetime allocations separately from
CPU comparison. They observe one additional lifetime allocation in sparse rows
and no allocation-call change in dense rows. For zero survivors, rebuilding
allocates no replacement table; the extra allocation occurs on a later arm
into the now-empty map. Loops and exact final capacities follow.

| Peak | Live | Loops | Allocation calls baseline / candidate | Final map capacity baseline / candidate |
| ---: | ---: | ---: | ---: | ---: |
| 64 | 0 | 1000 | 711 / 712 | 112 / 3 |
| 64 | 1 | 1000 | 712 / 713 | 84 / 3 |
| 64 | 32 | 1000 | 699 / 700 | 112 / 56 |
| 4096 | 1 | 1000 | 724 / 725 | 6975 / 3 |
| 4096 | 32 | 1000 | 711 / 712 | 6998 / 56 |
| 65536 | 1 | 1000 | 732 / 733 | 112454 / 3 |
| 65536 | 32 | 1000 | 719 / 720 | 112370 / 56 |
| 64 | 64 | 1000 | 668 / 668 | 112 / 93 |
| 4096 | 4096 | 5000 | 652 / 652 | 7137 / 7108 |
| 65536 | 65536 | 65536 | 659 / 659 | 113950 / 113918 |

Map capacities are logical available seats, not exact physical bucket/byte
counts. The driver reports size_of<(Ref,LiveTimer)>=128 and heap slot size56 on
this target; multiplying capacity by128 is not an allocator or transitive
owner census. At peak65536, sparse live1/32 maps retain capacity3/56 rather than
about112000. Rebuild temporarily overlaps the old table, the admitted new table
and heap scratch. Whole-profile peak requested heap remains dominated by initial
peak construction (about29.13MB in the peak65536/live32 pair), so no peak RSS
reduction is claimed. Profiler RSS/timing includes its own overhead.

Owning checks: 24 unit tests and1 doctest, formatter and all-target clippy pass.
Replacement tests qualify same-ref old/current sequence separation; zero-live
compaction is covered. Independent map/heap capacity-overflow refusals preserve
original heap slots, map capacity, insertion sequence and the exact retained
payload address. Success preserves small43 contents and FIFO. A canonical
RegionSetOwner-built resource payload proves no destruction on either refusal
or successful movement; expiry transfers it to a fired carrier, wheel retirement
keeps the drop counter0, and final carrier retirement increments exactly once.
Six focused cross-scheduler real-fixture timer tests pass, covering sibling
read/cancel/info acknowledgments, arming-home stamping and delivery. Fresh-eyes
source and production-cut reviews found no blocker. The focused pinned-OTP
receive-timeout differential also passes, covering zero/finite/infinite waits,
message selection and preservation of unmatched mailbox messages. Final packet
review verifies the recorded qualification rather than claiming a whole-suite
acceptance.

Source tags `perf/timer-rebuild/baseline` and
`perf/timer-rebuild/production-candidate` freeze final peers. The private
experiment is archived under historical label `experiment/timer-sparse-map-rebuild`; production contains
one compactor and no selector or old alternative. The
[raw packet](timer-sparse-map-rebuild-2026-10-14.json) includes all three separately
frozen21-row matrices, ten final allocation pairs, ten earlier private pairs,
compiler outputs, tests, commands, binary hashes and per-leg environments.
Documentation effect is internal performance and maintainer storage contract;
public API and BEAM behavior are unchanged.
