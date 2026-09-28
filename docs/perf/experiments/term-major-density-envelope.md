# Major collection and density envelope

Status: Historical selection evidence. The shadow feature, module, example,
and focused tests were retired after B5 became the selected ProcessHeap owner.

## Outcome

The selected execution word had a safe, feature-gated evidence packet for
repeated major collection, Rust structural borrows, and checked process-density
envelopes. The packet compared two identical logical workloads:

- `moving_hybrid_freeze` copies all reachable old and young objects, rewrites
  roots and interior edges, and uses freeze, defer, call-fragment allocation,
  thaw, and integration around an actual borrowed heap slice.
- `nonmoving_hybrid_borrow` marks and sweeps fixed pages while an actual
  borrowed heap slice remains live. It validates stable addresses and releases
  empty pages only after the borrow ends.

Both arms use the real eight-byte proof `ObjectStorageWord`, direct process
words, owner-relative fragment references, concrete 64-word blocks, and the
same application object and word demand. They run three full cycles for empty,
immediate-only, one-cons, one-tuple, fragment-bearing, and transient-peak
scenarios. Every row preserves its semantic digest, sharing, fragment edges,
and root graph.

The packet does not reopen the selected moving kernel. It makes its major-pass
cost explicit and gives the production vertical a concrete tuning target:

- The transient-peak moving arm copies 61 words and rewrites nine roots plus
  19 interior references. The nonmoving control copies and rewrites none. Both
  visit 18 objects and 61 words and reclaim 24 young plus 35 old words.
- The moving arm's transient-peak simultaneous envelope is 2,968 B per
  process, versus 1,672 B for the stable control. At 100K identical packets,
  the checked envelope is 296,800,000 B versus 167,200,000 B.
- After the final collection and an actual `Vec::shrink_to_fit`, the moving arm
  retains 1,204 B in the two fragment-bearing rows. The stable control retains
  1,240 B. The moving arm is also 36 B smaller after shrink in the one-cons and
  one-tuple rows.
- Before collection, the fragment-bearing moving arm retains two generation
  blocks and totals 1,752 B. The page control co-locates generations in one
  block and totals 1,384 B. Block geometry and generation allocation policy
  are therefore first-order production measurements, not cleanup details.
- The moving locality trace crosses source and destination blocks. In the
  transient row it records 33 block transitions and 36 sequential runs,
  versus zero transitions and 16 runs for the source-only stable control.
  These are concrete block-index proxies, not cache or TLB measurements.

The simultaneous moving peak is bounded and explained by source blocks,
destination blocks, root capacity, fragment capacity, real side-table
capacity, and collector queue capacity. That is not yet enough to accept a
production memory budget. The absolute envelope uses the packet's deliberately
small 64-word blocks and excludes allocator headers and resident-memory
effects. The default-flip packet still needs the current control, the safe
production backend, the arena backend, pinned OTP where comparable, allocator
and PSS measurements, and timed pause distributions.

## Archived evidence provenance

The retired example emitted schema `dreamvm-term-major-density-v1`. Its source,
focused tests, and exact invocation remain in repository history at the
measurement revision. The current crate has no density-packet feature, module,
or example. The report remains evidence only and defines neither current
`ProcessHeap` behavior nor collector policy.

## Exact workload

Every scenario runs three full collections. Heap-bearing scenarios open a
real Rust slice into the first direct-root object on every cycle. The logical
application demand includes the initial graph, one call result per cycle, and
one new cycle link before the later two cycles where applicable.

- Empty: zero roots, application objects, application words, and live process
  bytes. This isolates the full-collection floor.
- Immediate only: three roots and no heap objects. This isolates root scanning.
- One cons: two roots, four application objects, 11 application words, 16 B
  initially live, and 40 B live after the final cycle.
- One tuple: two roots, four application objects, 12 application words, 24 B
  initially live, and 48 B live after the final cycle.
- Fragment bearing: four roots, 11 application objects, 31 application words,
  96 B initially live, and 120 B live after the final cycle. It exercises old
  and young sharing, dead objects, external edges, and cycle links.
- Transient peak: four roots, 29 application objects, 75 application words,
  208 B initially live, and 128 B live after the final cycle. It exercises
  dense dead old and young storage, shared subgraphs, external edges, and
  changing reachability.

The fragment owner retains 64 words. Four words, or 32 B, are live; 480 B is
retained slack. Process objects reach it through an owner-slot plus word-offset
reference. The fragment remains external and unchanged through collection.

The fragment and transient scenarios contain reachable old and young objects,
shared process subgraphs, fragment-bearing edges, dead old objects, and dead
young objects. The transient graph changes between cycles before each paired
snapshot, then each collector must preserve that cycle's exact graph. This
exercises reclamation and rewrite behavior without requiring every cycle to
have the same live size.

## Collection and borrow evidence

The transient row is the highest-pressure common workload:

- Application objects and words: moving 29 / 75, stable 29 / 75.
- Roots scanned, rewritten, and preserved: moving 12 / 9 / 3, stable
  12 / 0 / 12.
- Objects and words visited: moving 18 / 61, stable 18 / 61.
- Fields and reference fields scanned: moving 43 / 25, stable 43 / 25.
- External references preserved: moving 6, stable 6.
- Forwarding or mark probes, inserts, and hits: moving 28 / 18 / 10, stable
  28 / 18 / 10.
- Objects and words copied: moving 18 / 61, stable 0 / 0.
- Interior references rewritten: moving 19, stable 0.
- Objects visited by sweep: moving 0, stable 42.
- Young and old words reclaimed: moving 24 / 35, stable 24 / 35.
- Blocks released: moving 6, stable 0.
- Application and collector block allocations: moving 4 / 3, stable 1 / 0.
- Source and destination blocks touched: moving 6 / 3, stable 3 / 0.
- Block transitions and sequential runs: moving 33 / 36, stable 0 / 16.
- Structural borrows opened: moving 3, stable 3.
- Borrow validations: moving 9, stable 6.
- Freeze, defer, thaw, and integrate: moving 3 / 3 / 3 / 3, stable
  0 / 0 / 0 / 0.
- Stable borrows, stability checks, and failures: moving 0 / 0 / 0, stable
  3 / 3 / 0.
- Final alias and fragment edges: moving 2 / 2, stable 2 / 2.

The matching forwarding and mark probe triplets show that both candidates
resolve the same graph edges. The divergence comes from collector policy:
copy and rewrite work in the moving arm, versus sweep work and stable-page
metadata in the control.

The moving protocol validates the borrowed address and words, defers the
collection request, builds the three-word result in a separate call fragment,
validates the borrow again, ends the borrow, thaws, integrates the result, and
then collects. The post-collection direct root must have a different address.
The stable protocol allocates its result before borrowing, retains the slice
through mark and sweep metadata mutation, and proves the address and contents
did not change. Empty pages are released after the borrow ends.

## Exact memory points

Each slash-separated group below is `initial / simultaneous peak / post
shrink`. Population values are checked multiplication of the concrete
per-process storage, not allocation or RSS measurements.

- Empty:
  - Moving: 136 / 256 / 136 B per process;
    1,360,000 / 2,560,000 / 1,360,000 B at 10K;
    13,600,000 / 25,600,000 / 13,600,000 B at 100K.
  - Stable: 136 / 192 / 136 B per process;
    1,360,000 / 1,920,000 / 1,360,000 B at 10K;
    13,600,000 / 19,200,000 / 13,600,000 B at 100K.
- Immediate only:
  - Moving: 160 / 304 / 160 B per process;
    1,600,000 / 3,040,000 / 1,600,000 B at 10K;
    16,000,000 / 30,400,000 / 16,000,000 B at 100K.
  - Stable: 160 / 248 / 160 B per process;
    1,600,000 / 2,480,000 / 1,600,000 B at 10K;
    16,000,000 / 24,800,000 / 16,000,000 B at 100K.
- One cons:
  - Moving: 712 / 1,984 / 676 B per process;
    7,120,000 / 19,840,000 / 6,760,000 B at 10K;
    71,200,000 / 198,400,000 / 67,600,000 B at 100K.
  - Stable: 856 / 968 / 712 B per process;
    8,560,000 / 9,680,000 / 7,120,000 B at 10K;
    85,600,000 / 96,800,000 / 71,200,000 B at 100K.
- One tuple:
  - Moving: 712 / 1,992 / 676 B per process;
    7,120,000 / 19,920,000 / 6,760,000 B at 10K;
    71,200,000 / 199,200,000 / 67,600,000 B at 100K.
  - Stable: 856 / 968 / 712 B per process;
    8,560,000 / 9,680,000 / 7,120,000 B at 10K;
    85,600,000 / 96,800,000 / 71,200,000 B at 100K.
- Fragment bearing:
  - Moving: 1,752 / 2,632 / 1,204 B per process;
    17,520,000 / 26,320,000 / 12,040,000 B at 10K;
    175,200,000 / 263,200,000 / 120,400,000 B at 100K.
  - Stable: 1,384 / 1,528 / 1,240 B per process;
    13,840,000 / 15,280,000 / 12,400,000 B at 10K;
    138,400,000 / 152,800,000 / 124,000,000 B at 100K.
- Transient peak:
  - Moving: 1,752 / 2,968 / 1,204 B per process;
    17,520,000 / 29,680,000 / 12,040,000 B at 10K;
    175,200,000 / 296,800,000 / 120,400,000 B at 100K.
  - Stable: 1,384 / 1,672 / 1,240 B per process;
    13,840,000 / 16,720,000 / 12,400,000 B at 10K;
    138,400,000 / 167,200,000 / 124,000,000 B at 100K.

The transient moving peak classifies 232 B as current live process data, 272 B
as dead source data, and 232 B as the duplicate live destination. Three
retained process blocks consume 1,536 B. The source and rewritten root vectors
coexist and consume 64 B of backing capacity. The fragment consumes 512 B,
real candidate side metadata including both root-vector controls consumes
320 B, and the collector queue consumes 536 B. These simultaneous components
total 2,968 B.

The transient stable peak has 232 B allocated live data in one retained 512 B
page, 32 B of roots, the same 512 B fragment, 328 B of candidate side
metadata, and 288 B for the queue plus empty-page vector and borrow authority.
These components total 1,672 B.

The accounting includes:

- retained block payload and its exact allocated, live, dead, duplicate, and
  reserved classification;
- actual root vector capacity, counted once as root payload;
- fragment live payload, retained payload, and slack;
- `size_of` the candidate heap and transient authority structures;
- actual vector capacities for block handles, block or page metadata, roots,
  collection queues, and the empty-page release list; and
- both root vectors while source roots and rewritten roots coexist;
- the call-fragment payload before integration, then the fragment payload and
  installed process copy together during their real overlap. The reported
  simultaneous peak is the largest real protocol phase, not a sum of maxima
  that cannot coexist.

It excludes allocator headers, allocation size-class rounding, thread stacks,
runtime process metadata outside the candidate heap, RSS, PSS, cache misses,
and TLB misses. The retired example marked allocator-header and RSS
availability false.

## Deterministic pause-work envelopes

The packet has 18 collection samples per candidate. The values below are
independent per-counter order statistics. A percentile row is not a synthetic
duration or necessarily one coherent collection sample.

- Moving p50: 2 roots, 2 objects, 5 words, 5 copied words, 2 rewrites,
  3 owner probes, 3 blocks, 3 transitions, and 4 sequential runs.
- Moving p95: 4 roots, 8 objects, 29 words, 29 copied words, 14 rewrites,
  19 owner probes, 3 blocks, 15 transitions, and 16 sequential runs.
- Moving p99: the same values as moving p95.
- Moving maximum: the same values as moving p95.
- Stable p50: 2 roots, 2 objects, 5 words, zero copied words, zero rewrites,
  2 owner probes, 1 block, zero transitions, and 1 sequential run.
- Stable p95: 4 roots, 8 objects, 29 words, zero copied words, zero rewrites,
  14 owner probes, 1 block, zero transitions, and 6 sequential runs.
- Stable p99: the same values as stable p95.
- Stable maximum: the same values as stable p95.

The high quantiles coincide because this is a small deterministic work packet.
They are load-tolerant bounds on algorithmic work, not latency tails. Timed
pause p50, p95, p99, and maximum values remain a production follow-on.

## Arithmetic and rejection contract

All reported counters, byte components, aggregate totals, capacities,
address-to-word conversions, and 10K or 100K density products use checked
arithmetic or mechanically bounded constants. An overflow produces a typed
`CounterOverflow`, `MemoryOverflow`, or work rejection and returns no packet.
Tests inject counter and density overflow and require those typed failures.

Each memory point independently rechecks:

- live plus dead plus duplicate bytes equals allocated process bytes;
- retained minus allocated equals reserved process bytes;
- retained fragment bytes minus live bytes equals fragment slack;
- concrete block count times block bytes equals retained process bytes; and
- every simultaneously retained component sums exactly to the reported total.

The packet also rejects a missing candidate or scenario row, a missing density
population, changed application demand, changed semantic graph, changed
sharing, invalid forwarding, invalid fragment ownership, or an unstable
nonmoving borrow. The semantic and locality digest uses intentional modular
hash arithmetic only for equality. It is never interpreted as a count, memory
size, time, or performance score.

## Production implications

This packet supports continuing the moving vertical, but it sharpens the next
acceptance work:

1. Carry these counters into the safe production-word backend and the arena
   backend so both execute real interpreter roots and real fragment owners.
2. Measure and tune block size, initial generation layout, destination growth,
   reusable collection scratch, major cadence, and shrink policy. The packet
   shows exactly where block and queue capacity dominate the moving peak.
3. Add current DREAM and pinned OTP comparison rows where their storage can be
   classified honestly. Do not force identical allocator internals.
4. After the counter shape stabilizes, measure allocator-resident PSS slopes at
   10K and 100K processes and timed full-collection distributions on a quiet
   host.
5. Reopen moving versus nonmoving only if production copy, rewrite, or pause
   costs still dominate after reasonable policy tuning, or if bounded call
   fragments cannot support the public Rust borrow contract.

The checked density rows here are an engineering envelope and regression
fixture. They do not satisfy the default-flip density gate by themselves.
