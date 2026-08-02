# Process GC immediate-root filter, 2026-08-02

## Decision

Retain the raw-tag immediate-root filter. It removes 98.61% of the running
process root slots from the direct `gen_server:call/3` workload, improves its
feature-off instruction count by 2.018%, and leaves raw ping-pong neutral. The
scheduler still examines the complete conservative X and Y storage and retains
every cons and boxed slot, so this does not reintroduce the rejected
resume-instruction liveness approximation.

## Candidate

The arena collector previously received every allocated X-register and Y-stack
slot, including small integers, atoms, nil, and the internal non-value
sentinel. Those immediate words cannot contain process-heap pointers and can
never require relocation or root rewriting.

The retained path classifies each examined register from its primary tagged
word. It appends only cons and boxed slots to the mutable root vector. The
observer reports the number of heap-bearing slots actually presented while
retaining the maximum X and Y storage extents examined by each collection.

An initial version classified terms through `ReprView`. That projection
resolves an immediate atom's registry entry even though root selection needs
only its primary tag. A matched instruction census found that version about
0.3% slower, so it was rejected. `Term::is_immediate` now performs the required
bit test without dereferencing a pointer or resolving an atom.

## Root-counter method

An observer-enabled release executable ran the committed fixed-work rigs at
`+S 1` in a fresh process for `N = 0` and `N = 100000`. Each scaled record
reported `requested = completed`, and each row subtracts its matching zero-work
control. The before values are the retained composition packet from the same
day; the after values use the same packet schema and workload definitions.

| Mode | Roots before | Roots after | Reduction |
| --- | ---: | ---: | ---: |
| Raw ping-pong | 28,891 | 5,196 | 82.015% |
| Call infinity | 9,634,543 | 133,902 | 98.610% |
| Send request | 10,630,173 | 152,838 | 98.562% |
| Call default | 10,630,173 | 152,837 | 98.562% |

The after-side composition is:

| Mode | Collections | X roots | Y roots | Other roots | Total roots |
| --- | ---: | ---: | ---: | ---: | ---: |
| Raw ping-pong | 1,352 | 427 | 2,134 | 2,635 | 5,196 |
| Call infinity | 9,911 | 49,548 | 37,782 | 46,572 | 133,902 |
| Send request | 11,007 | 56,839 | 44,570 | 51,429 | 152,838 |
| Call default | 11,007 | 57,740 | 43,668 | 51,429 | 152,837 |

The maximum examined X extent remains 1,024 in every mode. The direct-call X
count falls by 99.47%, from 9,379,792 to 49,548. The unchanged extent and much
smaller presented count prove that this result comes from representation-safe
slot classification rather than inferred register liveness. Other-root
accounting retains its prior conservative contract.

## Feature-off instruction method

The pre-change and candidate commits were built as separate ordinary release
executables without `test-observability`. Each process was pinned to CPU 0 and
ran under `perf stat -e instructions:u`. Four interleaved AB/BA rounds ran both
`N = 0` and `N = 100000`; each scaled count subtracts the same executable and
round's zero-work count. Every perf record reported 100% running time.

For direct infinite calls, the control-subtracted results were:

| Round | Before instructions/call | After instructions/call |
| ---: | ---: | ---: |
| 1 | 117,658.421 | 115,125.778 |
| 2 | 117,544.737 | 115,227.888 |
| 3 | 117,507.224 | 115,249.456 |
| 4 | 117,562.631 | 115,177.783 |
| Mean | 117,568.253 | 115,195.226 |

The candidate removes 2,373.027 instructions per call, or 2.018% of the DREAM
row. The before range is 0.129% of its mean and the after range is 0.107%, so
the retained difference is much larger than within-side instruction spread.

Raw ping-pong is the negative control:

| Round | Before instructions/round trip | After instructions/round trip |
| ---: | ---: | ---: |
| 1 | 32,591.440 | 32,642.681 |
| 2 | 32,686.270 | 32,695.366 |
| 3 | 32,615.944 | 32,589.366 |
| 4 | 32,701.884 | 32,583.810 |
| Mean | 32,648.885 | 32,627.806 |

The 0.065% mean reduction is well inside the raw row's round spread and is
classified as neutral. Timing emitted by the rigs remains a correctness sanity
check, not quiet-host evidence.

## Correctness

The retained implementation passed:

- the complete `dreamvm-gc` unsafe-arena suite under
  `DREAMVM_GC_LEAK_POISON=1`;
- all scheduler tests selected by GC, garbage-collection, and hibernate names
  under the same leak poison;
- explicit heap-bearing X and Y root relocation across a forced collection;
- parked distribution and inbox signal root tests;
- collection accounting, trace ordering, hibernate behavior, and the OTP
  allocation-pressure cadence oracle; and
- the workspace commit gate.

The focused root fixture keeps a live cons in X1 beyond the snapshot
collector's one-slot hint. The arena path examines its full allocated bank,
retains that cons, rewrites it during collection, and returns it successfully.
Immediate neighbors are omitted from the collector vector.

## Consequences and next work

Native scratch separation remains useful, but its opportunity is narrower now.
Generated code still widens a process bank to 1,024 slots, consumes about 8 KiB
of persistent per-process register storage, and makes every collection examine
1,024 primary tags. It no longer forces 1,024 pointer entries into the root
vector or through the collector trace.

Before changing the shared AOT/JIT frame ABI, measure the remaining tag-scan and
per-process memory ceiling. If material, move X1008 through X1023 scratch into a
separate native slab and carry the highest admitted user X register through the
shared generated-code contract. Exact live-register dataflow remains a later
option and still requires an independently verified source.
