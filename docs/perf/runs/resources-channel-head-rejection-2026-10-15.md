# Retained channel prefix: measured rejection

`Receiver::take_front` genuinely repeats suffix reversal/restoration, with
quadratic work for an accumulated ordinary or prepared backlog. A retained
oldest-first prefix avoids that repetition. The tested design is rejected:
its real singleton scheduler-signal path remains materially slower than the
corrected original even after removing a measured helper boundary. The original
queue and drain API are restored; the independently verified restored-head
count race is fixed. No backlog deferral or alternate runtime authority remains.

## Decision evidence

All peers are committed, frozen, default-feature ordinary release test binaries
of the owning crate. Every one of 166 rows has seven pinned alternating A/A
pairs followed by seven pinned alternating A/B pairs. Hardware counters are
instructions:u/cycles:u. Actual child CPU is wait4 user+system; hardware and raw
perf task-clock include the common Python wrapper, while child CPU excludes it.
No Rust compilation overlaps timing. The inactive regression yield hook remains
disabled in all timed legs. An oversized initial prepared row was interrupted;
no partial samples are used, and its replacement has all seven pairs per phase.

Scalar rows use actual `Channel<u64>`; real-carrier rows use the actual 184-byte
`CrossSchedSignal::Unlink` with canonical PIDs and exact IDs. They measure owned
transport operations, not unlink execution, scheduler dispatch or application
throughput. One/four independent owners use CPU 2 or 2..5. Concurrent controls add
one producer per owner, pinned2/3 or0..7 within one cpu_core PMU. Ordinary,
single-entry prepared commits, refusal/restoration and complete drains retain
identical publication counts and exact FIFO digests.

The final helper-hinted peer has these matched results:

| Work | Depth | Owners | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| scalar notified | 256 | 1 | -48.655 | -5.169 | -10.389 | -2.193 |
| scalar notified | 256 | 4 | -47.845 | -2.886 | -10.166 | +1.694 |
| scalar notified-refusal | 256 | 1 | -71.991 | -57.307 | -55.151 | +4.771 |
| scalar notified-refusal | 256 | 4 | -74.156 | -57.287 | -52.454 | -1.108 |
| signal ordinary | 1 | 1 | +10.625 | +12.485 | +14.611 | +0.002 |
| signal ordinary | 16 | 1 | -53.681 | -41.607 | -45.506 | +0.004 |
| signal ordinary | 4096 | 1 | -98.350 | -98.110 | -99.383 | -0.001 |
| signal prepared | 4096 | 1 | -96.800 | -97.618 | -99.230 | +0.476 |
| signal refusal | 16 | 1 | -52.342 | -38.695 | -41.556 | +0.104 |
| signal drain | 1 | 1 | +21.991 | +15.509 | +17.587 | -0.129 |
| signal ordinary | 1 | 4 | +10.614 | +12.813 | +14.689 | +0.013 |
| signal ordinary | 16 | 4 | -53.678 | -41.631 | -45.135 | +0.032 |
| signal ordinary | 4096 | 4 | -98.349 | -98.086 | -99.146 | +0.003 |
| signal prepared | 4096 | 4 | -96.787 | -97.595 | -98.785 | +0.046 |
| signal refusal | 16 | 4 | -52.347 | -38.803 | -41.300 | -0.055 |
| signal drain | 1 | 4 | +21.990 | +15.198 | +17.460 | +0.065 |


The decisive common path is singleton actual signals: CPU +14.611%/+14.689%,
cycles +12.485%/+12.813%, instructions +10.625%/+10.614%; A/A CPU +0.002%/+0.013%.
Full singleton drains also regress. Large accumulated backlogs improve
substantially, including over 99% CPU for the tested depth 4096 signal bursts.
Those isolated gains do not establish a net application benefit and do not
justify the measured common-path cost, extra storage and hidden drain API.
This rejects the tested strategy, not the audit's source claim or every possible
queue design. No fixed percentage threshold decides the result.

## Scope of the prototypes and controls

The source history preserves five stages: an always-present prefix, an optional
prefix moved per head, an optional prefix updated in place, local singleton
refill with in-place retained work, and a targeted inline hint on the private
head helper. The earlier optional-move stage was diagnostic, not independently
qualified on actual signal carriers; no real-carrier performance claim is made
for it. Scalar depth-one behavior alone proved insufficient. The unhinted local
refill actual-singleton CPU regression is26.012%/25.549%; disassembly exposes a
separate helper return boundary and large-carrier copies. The compiler hint
removes that helper symbol but leaves the decisive regression above. It changes
no semantics. Refusal results in the final peer also include mutex-serialized
count increment instead of rescanning newer prepared segments.

`worker`/`worker-refusal` busy-spin on empty and are stress evidence only. They
do not isolate publication cost or represent a parked scheduler. Notification
controls publish before the scheduler-style external `Notify::notify_one`,
enable a waiter before inspecting the queue, and await on an empty result.
Their `notified_empty_probes` count await attempts, not necessarily OS parks:
a stored notification can complete immediately. Their coupled producer/consumer
A/A variation remains visible in the table and packet.

Shallow census shows scalar channel/drain storage 88/104 to 192/208 bytes, and
actual-signal channel/drain 256/272 to 528/544 bytes; standalone batch queue/drain
sizes remain 64/104 for u64. These exclude Arc headers and transitive storage.
Separate heaptrack diagnostics on actual-signal sequential bursts find equal
allocation-call counts:642 for 1000 ordinary singleton operations,652 for 16
ordinary depth 4096 bursts,642 for 1000 singleton refusals, and 2689 for four
prepared depth 256 bursts. Ordinary backing is reused. These are diagnostic
allocator observations on the in-place prototype, not timing, a concurrent
memory bound, or an application RSS improvement. The final decision does not
need an allocation-reduction claim; all candidate storage changes are deleted.

## Correctness and restoration

Owning tests cover mixed ordinary/prepared/new appends, repeated refusal at the
last old entry before newer work, exact drain length/fused traversal, ordinary
backing reuse, closure/refusal and FIFO payload retirement outside the mutex.
All 42 owning cross-scheduler candidate tests pass, with private drivers ignored
for ordinary tests. Fresh-eyes reviews found no custody/coherence blocker.

The source inspection also found a real existing race: `restore_front` unlocked
before storing its pending count, allowing a sender increment to be overwritten.
A test-only yield at that window reproduces count/FIFO failure. Moving the same
count store under the producer mutex makes it pass; this correction remains.
It is the matched baseline for all decision rows, so its benefit is not credited
to prefix retention. After deleting every private variant/harness, all 286
resources tests/doctests, formatter and owning all-target clippy pass. No
scheduler API or source changes are retained, and no experiment branches/tags
were created.

The [index](resources-channel-head-rejection-2026-10-15.json) holds all summaries,
source identities and compressed-data hashes. The [compressed raw packet](resources-channel-head-rejection-2026-10-15.json.zst)
contains all 166 rows, exact commands/environments, digests, source/binary hashes,
allocator diagnostics and check logs. Replay the preserved owning
`cross_sched::head_perf::fixed_work` or `signal_fixed_work` with its recorded
source/arguments and `scripts/perf-fixed-compare.py --task-cpu wait4-total`.
Documentation effect: maintainer evidence and the corrected internal counter
contract. Resources F1 is processed as a measured rejection plus a separate
accepted correctness fix.
