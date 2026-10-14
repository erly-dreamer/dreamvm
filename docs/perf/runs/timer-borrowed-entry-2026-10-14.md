# Borrowed-entry timer expiry

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Accepted

The sole wheel map now uses hashbrown 0.17.1 with explicit standard RandomState.
Expiry probes by borrowed heap-slot ref, qualifies the occupied entry's sequence
and removes through that same entry. Vacant and stale entries remain untouched.
The fired timer still moves the original heap-slot ref, destination, optional
payload and delivery kind. There is no owned-key conversion or capacity admission
after popping an expiry slot; public insertion refusal remains opaque and its
private map-reserve error adapts to the owning map.

The change eliminates independent get/remove lookups and the accompanying
implementation-invariant expect. A separate instrumented BuildHasher test uses
canonical Ref keys and wraps RandomState to count API hash work: get/remove
computes twice, borrowed occupied removal once, and stale/vacant qualification
once without removing membership. These are API mechanism counts, not direct
hardware counts or a timing measurement of the instrumented hasher. Timed runs
use the actual uninstrumented RandomState.

The owning expiry driver measures complete arm, optional cancellation/replacement,
expiry and output retirement. Counts 1/32/4096 rows check original surviving refs,
same-deadline FIFO, updated replacement kinds and payload-free delivery. Cancelled
and replaced cohorts are count/4; at count 1 they are zero, so those labels remain
single-live controls rather than one cancelled/replaced timer. Cancelled slots
remain in the heap until expiry because these cohorts do not trigger compaction.
The driver includes a not-due poll, drains every due/stale slot and checks an empty
live map after each cycle. Churn controls run complete arm/read/cancel work,
historical sparse compaction and dense live sets, using the same owning wheel.
Whole-process counters include initialization and final correctness assertions.
These are actual timer-store lifetimes, not application throughput or isolated
lookup latency.

The standard-map baseline, hashbrown map-only peer and borrowed-entry candidate
are independently frozen before matched default-feature release builds. All
comparisons use CPU 2, seven alternating A/A followed by seven alternating A/B
pairs, user instructions/cycles and task CPU. The frozen runner validates units,
>=99.5% counter scheduling and work-count digests and retains hashes, commands,
per-leg CPU/process snapshots and every raw sample. Compilers, profilers and
runtime tests ran outside these CPU measurement windows. No new unsafe, identity
type or runtime selector was introduced.

The three-way private matrix contains 51 rows: current versus map-only, current
versus borrowed-entry, and map-only versus borrowed-entry, each 17 rows. The
map-only peer improves expiry CPU roughly 0.2–4.5%; borrowed-entry adds 2.314–10.011%
CPU savings against that peer. Current-versus-private expiry improves 3.791–11.440%.
This attribution does not mistake a map implementation change for the entire
benefit. Both old lookup bodies remain only in frozen source history.

Final production is separately rebuilt and compared with current standard-map
code. Its 17-row comparison follows; earlier private samples are not pooled.

| Workload | Count/peak | Live/survivors | Iterations | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| expiry/live | 1 | 1 | 200000 | -0.210 | -19.693 | -10.833 | -10.751 |
| expiry/cancelled | 1 | 1 | 200000 | -0.035 | -19.602 | -10.949 | -10.699 |
| expiry/replaced | 1 | 1 | 200000 | +0.634 | -19.550 | -10.796 | -11.006 |
| expiry/live | 32 | 32 | 6250 | -0.431 | -19.398 | -11.336 | -11.257 |
| expiry/cancelled | 32 | 24 | 6250 | -0.253 | -13.951 | -7.183 | -7.265 |
| expiry/replaced | 32 | 32 | 6250 | -0.343 | -16.739 | -11.091 | -10.922 |
| expiry/live | 4096 | 4096 | 100 | -0.224 | -17.599 | -5.842 | -5.914 |
| expiry/cancelled | 4096 | 3072 | 100 | +0.269 | -12.620 | -4.010 | -3.683 |
| expiry/replaced | 4096 | 4096 | 100 | +0.179 | -15.104 | -4.837 | -4.751 |
| churn/control | 64 | 1 | 200000 | +0.207 | -0.963 | +0.398 | +0.332 |
| churn/control | 64 | 32 | 200000 | -0.252 | -0.863 | +0.639 | +0.543 |
| churn/control | 4096 | 1 | 200000 | +0.201 | -1.336 | +0.477 | +0.604 |
| churn/control | 4096 | 32 | 200000 | +0.000 | -0.963 | +0.727 | +1.762 |
| churn/control | 65536 | 1 | 200000 | -0.214 | -5.325 | -3.884 | -3.499 |
| churn/control | 65536 | 32 | 200000 | +1.655 | -4.988 | -2.982 | -3.283 |
| churn/control | 64 | 64 | 200000 | +0.332 | -0.832 | +0.602 | +0.663 |
| churn/control | 4096 | 4096 | 200000 | -0.032 | -1.145 | +0.979 | +0.911 |

Final expiry CPU improves 3.683–11.257%. Churn controls have small positive CPU
medians in some cases: +0.332%/+0.543% at peak 64/live 1/32, +0.604%/+1.762% at
peak 4096/live 1/32, and dense 64/4096 +0.663%/+0.911%; all ranges remain in the
packet. Peak 65536 live 1/32 improves 3.499%/3.283%. This does not claim that every
arm/cancel operation improves or that instructions alone decide performance.

The private dense 64 short control initially had CPU+4.689%, with overlapping
27.21–28.69 and 27.39–29.06 ms ranges. A longer million-cycle replay of the same
frozen peers gave CPU+0.205% against A/A+1.327%, with overlapping 135.94–142.29
and 136.99–143.29 ms ranges; it did not reproduce a material 4.7% regression.
The final peak 4096/live 32 million-cycle control retains CPU+0.869%, cycles+0.994%,
instructions-1.002%, against A/A CPU+0.167%, and overlapping 137.63–145.63 versus
138.67–142.11 ms ranges. That small observed churn cost is a documented trade;
no parity/throughput improvement is inferred from overlap. Acceptance keeps
explicit sequence-qualified removal, the simpler single-probe invariant and
measured expiry gains while reporting those controls without a fixed threshold.

Eight final matched heaptrack pairs show identical whole-process allocation-call
counts; eight earlier three-peer groups have at most one-call variation in some
32-timer rows. Counts are whole-fixture evidence, not an exact per-lookup census.

| Workload | Count/peak | Live/survivors | Iterations | Allocation calls baseline / production |
| --- | ---: | ---: | ---: | ---: |
| expiry/live | 1 | 1 | 100 | 628 / 628 |
| expiry/live | 32 | 32 | 100 | 635 / 635 |
| expiry/cancelled | 32 | 24 | 100 | 636 / 636 |
| expiry/replaced | 32 | 32 | 100 | 636 / 636 |
| expiry/cancelled | 4096 | 3072 | 10 | 649 / 649 |
| expiry/replaced | 4096 | 4096 | 10 | 650 / 650 |
| churn/control | 64 | 64 | 10000 | 950 / 950 |
| churn/control | 4096 | 32 | 10000 | 1274 / 1274 |

No allocation stack attributed to take_next_expired or entry_ref appears in
these profiles, including the cancelled cohorts with vacant probes. Inspection
of the pinned library's entry_ref implementation confirms hash/find and borrowed
vacant construction, without reserve or owned-key materialization. The two
4096-timer cancelled/replaced profiles report the same requested peak heap
about 2.07 MB; profiler RSS/timing includes overhead and is not an application
memory/performance claim. Logical retained map capacity varies with fresh
RandomState seeds and deletion tombstones; all actual stdout values remain in
raw packets. No universal allocated-byte reduction is claimed.

Production 25 unit tests,1 doctest, formatter and all-target clippy pass. Existing
replacement, zero-live, independent map/heap capacity-refusal and original
payload-custody tests run against the new map. A canonical detached resource
payload remains alive through refusal and compaction, transfers through actual
borrowed-entry expiry, survives wheel retirement in the fired carrier and retires
exactly once with that final owner. Six focused cross-scheduler real-fixture
read/cancel/stamp/delivery tests and the pinned-OTP receive-timeout differential
pass with 0 skipped tests. Fresh-eyes source/production-cut reviews found no
blocker. Final packet review verified the timing and allocation figures and
accepted the evidence after distinguishing initially armed timers from
surviving expiry outputs in both timing and allocation row metadata.

Source tags `perf/timer-entry-ref/baseline`, `map-only`, `qualified-candidate`
and `final-production` retain the four builds. The private experiment is archived under
historical label `experiment/timer-borrowed-expiry`; accepted source has one map and expiry
path, with no conditional std peer or test-only selector. The
[raw packet](timer-borrowed-entry-2026-10-14.json) contains 51 private rows,17 final
rows, two extended controls,24 private and 16 final native allocation profiles'
summaries/paths, source tags, build/test/lint output, all commands and digests.
Documentation effect is implementation performance and maintainer map/refusal
contract; public API and BEAM behavior are unchanged.
