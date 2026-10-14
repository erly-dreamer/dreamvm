# Shared pending cons-child storage

Status: Accepted

Generic owned-to-ETF conversion stages pending cons children in one fallibly
and geometrically grown Vec. Each cons frame records the stack length at
Begin, validates exactly two children above that marker at End, and removes
only those two before appending its result to its parent. Tuple, map, fun and
record child storage remains unchanged. This removes the two-child Vec
allocation per cons without enlarging the frame or introducing filler values.
List flattening, head/tail order, iterative traversal and consuming source
retirement retain their existing contracts.

The matched baseline is current conversion with a Vec per cons. Both source
sets include the accepted bignum helper, binary buffering and contiguous output,
and identical expanded private workloads. The earlier counted-slot and
Option-seat candidates remain rejected; their source/evidence is retained in
the [owning ledger](../rejected/dreamvm-etf.md).

Default-feature release owning-ETF test executables, CPU 2, seven alternating
A/A pairs followed by seven alternating A/B pairs. The private workload builds
real immutable owners through the canonical process heap, checks complete
converted values against independent expected ETF trees before fixed loops,
consumes cloned owners and black-boxes and retires complete results. Whole-
process counters include equal setup and validation; they qualify this
conversion boundary, not application throughput. No shared state is changed.

The host was mostly idle apart from background VM/services; compilation
finished before measurement. The runner checks equal digests, counter units
and >=99.5% scheduling, and records host CPU snapshots around every leg.
Controls include proper/improper lists, nested list heads, compound tuple
tails, broad/deep tuples, alternating tuple/list fields, populated map/list
pairs, small integers and a real bignum.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| bigint-16 | -0.769 | +1.870 | +4.522 | +4.640 |
| deep-256 | +0.552 | +0.108 | -2.462 | -2.683 |
| list-1-negative | +0.039 | +2.672 | -5.609 | -5.551 |
| list-1 | -0.039 | +2.688 | -4.262 | -4.725 |
| list-16 | -0.042 | +2.851 | -3.463 | -3.107 |
| list-256-negative | -0.171 | -19.045 | -20.811 | -20.926 |
| list-256 | +0.111 | -18.666 | -20.237 | -19.946 |
| list-4096-rss | -0.348 | -18.557 | -10.207 | -4.633 |
| list-4096 | -0.297 | -20.559 | -11.379 | -5.417 |
| listcompound-16 | -0.113 | +1.474 | -5.307 | -5.309 |
| listheads-16 | -0.201 | -2.392 | -5.769 | -5.485 |
| maplists-64 | +0.307 | -2.085 | -6.336 | -6.083 |
| small-1 | +0.134 | +5.032 | -3.634 | -4.029 |
| tuple-64 | +0.265 | +6.102 | -8.602 | -8.532 |
| tuplemixed-64 | -0.125 | -3.949 | -8.341 | -8.199 |

Proper/improper list256 improves CPU by 19.946%/20.926%; short lists improve
about 3–6%, nested/compound lists about 5%, and populated tuple/map controls
about 6–9%. Deep tuples improve 2.683%. Some instruction counts increase while
cycles and CPU improve; instructions alone did not decide acceptance.

The bignum16 control is a measured +4.640% CPU trade: 12.93/13.53 ms over
100000 conversions, about 6 ns per conversion; ranges 12.86–13.26 and
13.37–13.79 ms are disjoint. It is accepted alongside the list/control gains
and replacement of per-cons allocations by one reusable scratch stack.
No fixed percentage threshold applies and no unsupported causal attribution
is made for otherwise unchanged paths.

Frame/value sizes remain 128/56 bytes. The visitor adds one Vec header (24 bytes
on this host). The list4096 RSS comparison reports equal 11424 KiB medians,
with overlapping ranges; it measures process maximum residency including
setup, not an exact allocator census. Its Python-wrapped CPU row is separate
from the plain comparison. Geometric growth allocates as pending depth grows;
there is no claim of exactly one allocation per complete conversion.

Validation: 44 owning unit tests, all-target owning clippy with warnings denied
and formatter checks pass. The new malformed nested-stream test proves an
incomplete child cannot consume its parent's staged head. The same regression
and workload are present in both sources. Complete real-owner controls verify
child ordering and values across cons/tuple/map boundaries. Existing missing/
excess-child checks and full ETF encoder/decoder tests remain green. Fresh-eyes
source and workload reviews found no blocking correctness, refusal, ownership
or readability concerns.

The [raw packet](etf-cons-shared-2026-10-14.json) retains source tags, compiler
identity, binary hashes, every sample, iteration counts, digests, exact frame/
value sizes, per-leg CPU snapshots and host evidence. Reproduce with
`scripts/perf-fixed-compare.py --baseline <binary> --candidate <binary> --cpu 2
--output <packet> --env DREAM_ETF_CONV_CASE=<case> --env DREAM_ETF_PERF_ITERS=<n>
-- conv::perf::owned_conversion --exact --ignored --nocapture`; RSS adds
`--peak-rss`.

Documentation effect: private conversion storage and maintainer evidence;
no public behavior/API change. F6 is resolved; the final ETF finding report is
removed, and no backlog entry was made.
