# Allocation-origin installation CPU qualification

The first CLI installation candidate fails ADR 0052's five percent CPU
overhead gate. Keep ordinary global installation closed. Memory queries remain
explicitly unsupported until the complete accounting and CPU gates close.

## Matched execution

Both executables use the committed runtime context joins, default CLI features,
jemalloc, and the workspace test profile (optimization level 1, debug assertions
and overflow checks enabled, debug information level 1). The candidate adds only
the direct default-off allocation-origin installation feature. This rejects
installation in the test profile; it does not establish release performance.

The existing pinned-OTP `ring.beam` fixture runs `ring:run(64, 100000)` through
the ordinary CLI scheduled entry. Both return `1562`. No oracle, deadline,
workload or runtime authority changes. Raw counter output and binaries stay
outside Git.

The AMD Ryzen AI MAX+ 395 host is idle during measurement, with no concurrent
builds. Both executables use CPU 2, one DREAM scheduler, on-disk scratch and
warm page cache. Interleaved baseline/candidate runs follow an initial smoke
pair. An initial frequency ramp affects the first baseline CPU sample; all
paired CPU ratios still exceed the gate. The table reports medians.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User CPU time | 3711.32 ms | 4282.59 ms | 15.39% |
| User cycles | 18,747,783,224 | 21,645,243,049 | 15.45% |
| User instructions | 43,161,236,735 | 52,441,144,736 | 21.50% |

The CPU samples span 3709.69 to 4014.95 ms for the baseline and 4275.82 to
4296.83 ms for the observer. Instructions remain consistent across runs, so
the added work is reproducible. These measurements include ordinary startup
and result formatting; there is no boot subtraction.

Stop this qualification attempt at the clear regression. Attribute the
allocator callback work before correcting the selected implementation. A
later corrected installation needs new matched CPU evidence and unchanged
correctness limits; this result cannot support activation.

One focused user-cycle profile attributes approximately 15.6% of sampled
self time to the index's shard, admission and removal methods, and another
4.2% to origin capture. This identifies allocator metadata callbacks as the
next actor. It is a coarse attribution, not a precise split between hashing,
locking and accounting. No heap-layout or small memory-footprint optimization
is justified by this result.
