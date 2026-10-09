# Allocation-origin installation CPU qualification

The complete canonical Fragment custody cut passes ADR 0052's five percent
CPU overhead gate. The ordinary CLI installs the qualified provider and
certifies its original VM account. Integrated acceptance remains subject to
the retained behavioral tests and final preflight.

The sections below retain the rejected intermediate candidates and their
stop decisions as historical evidence. They do not describe current CLI
installation or memory-query support. The final section records the selected
activation boundary; raw measurements and executables remain outside Git.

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

## Corrected address hashing

The safe index correction replaces general-purpose address hashing with one
shared integer mixer for shard and map lookup. It preserves full-key equality,
original pointers, allocation refusal, counters and lifetime rules. The actual
provider's focused tests and strict-provenance Miri remain green.

Matched executables rebuilt from the corrected source use the same test
profile, backend, affinity, scheduler count, fixture and inputs described above.
Interleaved runs return `1562` for both executables. Raw evidence stays outside
Git. The corrected installation still fails the five percent CPU gate.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User CPU time | 3824.03 ms | 4136.81 ms | 8.18% |
| User cycles | 18,914,167,679 | 20,890,999,114 | 10.45% |
| User instructions | 43,166,159,516 | 48,773,054,477 | 12.99% |

Baseline CPU samples span 3748.87 to 3906.72 ms; observer samples span 4127.21
to 4188.63 ms. Every paired CPU result exceeds the gate. This is a test-profile
rejection, not a release performance claim. Stop the attempt and delete its
private installation feature. Preserve the qualified provider and safe
correction, but keep ordinary installation and memory support closed. Further
work must address evidenced callback cost before another qualification.

A focused corrected-provider profile attributes approximately 11.7% of sampled
self time to index admission and removal, and 4.8% to origin capture. Address
sharding no longer appears above the profile's one percent display threshold.
These samples locate remaining callback work; they do not prove a precise cost
split or justify removing required final-release accounting.

## Release execution after Host resize forwarding

The next frozen installation includes direct backend resize for untracked Host
backing. Its actual-provider regression and strict-provenance Miri pass. A new
matched release pair uses the default optimized release profile, the same
jemalloc backend, host, affinity, scheduler count, warm cache, fixture and
inputs. An initial pair warms execution before the interleaved measured pairs.
Every result is `1562`; raw counters and binaries remain outside Git.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User CPU time | 2991.68 ms | 3387.20 ms | 13.22% |
| User cycles | 15,059,543,135 | 17,072,070,294 | 13.36% |
| User instructions | 32,115,660,730 | 35,874,907,133 | 11.71% |

Baseline measured CPU spans 2968.19 to 3025.59 ms and observer CPU spans 3380.48
to 3416.34 ms. All pairs exceed the gate. Release execution therefore also
rejects global installation. Stop this attempt without building another
test-profile packet or activating the query. Remove its private installation
feature. The Host resize correction preserves the backend contract, but this
workload establishes no acceptable whole-provider overhead. Earlier results
use different executable classes and cannot establish a cross-profile gain.

The focused release profile attributes approximately 11.4% of sampled self time
to index admission and removal, 5.0% to origin capture and 2.1% to counter
release. Origin capture and release remain visible as separate leaf symbols
in this executable. This supports exposing the compact leaf bodies to the
consumer optimizer, not blanket index inlining or omission of accounting.

## Compact callback visibility

The compact origin-capture and checked-counter leaves expose their bodies to
the executable optimizer without forcing index inlining. A new frozen matched
release comparison uses the same settings and ring input, with an initial warm
pair followed by interleaved measured pairs. All results remain `1562`.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User CPU time | 2987.82 ms | 3340.99 ms | 11.82% |
| User cycles | 15,040,609,997 | 16,826,707,312 | 11.88% |
| User instructions | 32,114,685,770 | 35,698,857,447 | 11.16% |

Measured baseline CPU spans 2962.21 to 2989.59 ms; observer CPU spans 3325.19 to
3341.18 ms. Every pair exceeds the gate. Stop this attempt and remove its
private installation feature. The compact visibility change does not qualify
whole-provider CPU overhead. Keep ordinary observation and memory-query
activation closed; do not expand the packet or relax correctness deadlines.

## Prehashed lookup and atomic retirement

The next matched release installation combines single-hash raw-entry lookup
with exact atomic subtraction after entry withdrawal. The same host settings,
fixture, inputs and warm-pair protocol apply. Every result remains `1562`.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User CPU time | 2958.52 ms | 3334.42 ms | 12.71% |
| User cycles | 14,903,208,027 | 16,811,922,063 | 12.81% |
| User instructions | 32,115,360,203 | 35,726,575,918 | 11.24% |

Baseline measured CPU spans 2954.34 to 2981.02 ms; observer CPU spans 3314.14 to
3337.37 ms. All pairs exceed the gate. Stop the attempt and delete the private
installation feature. Remove the more complex raw-entry lookup and its feature:
this qualification provides no measured benefit that warrants retaining it.
Keep the simpler exact atomic subtraction, with its focused correctness and
strict-provenance Miri proof, but assert no speed gain. No ordinary installation
or query activation is authorized by these results.

## Grouped original-account retention

The matched release candidate borrows the current account across admitted
built-in backends and retains one account handle per active origin and shard.
Object entries carry an equality key and requested extent. The same inputs,
backend, CPU affinity and warm-pair protocol apply. Every result is `1562`.
Allocation tests, supported-backend Clippy and strict-provenance Miri pass.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User CPU time | 2930.61 ms | 3290.23 ms | 12.27% |
| User cycles | 14,748,358,506 | 16,563,453,603 | 12.31% |
| User instructions | 32,114,743,144 | 36,265,362,565 | 12.92% |

Baseline measured CPU spans 2912.93 to 2937.56 ms; observer CPU spans 3269.14 to
3373.54 ms. Every pair exceeds the gate. Reject grouping and delete its metadata,
borrowed capture, sealed backend restriction and private installation feature.
Restore the previously qualified header-free provider. This result does not
justify retaining more complex metadata or opening ordinary memory queries.

## Dense reusable accounting slots

The matched release candidate replaces the second origin hash map with direct
per-shard vector indexing through reusable accounting coordinates. Original
account lifetime prevents reuse while any recorded entry survives. The same
inputs, backend, CPU affinity and warm-pair protocol apply; results are `1562`.
Allocation tests, supported-backend Clippy, strict-provenance Miri and the
independent source review pass, including multi-provider retention and reuse.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User CPU time | 2946.10 ms | 3272.05 ms | 11.06% |
| User cycles | 14,830,493,953 | 16,473,839,084 | 11.08% |
| User instructions | 32,114,319,672 | 35,924,772,373 | 11.87% |

Baseline measured CPU spans 2929.75 to 2958.51 ms; observer CPU spans 3262.43 to
3281.03 ms. Every pair exceeds the unchanged gate. Delete dense groups, reusable
slot metadata, borrowed capture, backend restriction and the private executable
feature. Restore the previously qualified header-free provider. This design
provides no CPU qualification for global installation or query activation.
Stop metadata variants without a distinct evidenced cause; the safety proof
cannot substitute for the production execution-time requirement.

## Safe flat address table

The matched release candidate replaces only the generic address map with a
safe System-allocated flat table, preserving original per-entry account handles
and backend support. Both executables include the current detach-root transfer
and immediate-child work deletion. Inputs, affinity, backend and warm-pair
protocol remain unchanged; every result is `1562`. Provider tests, Clippy,
strict-provenance Miri and the independent source review pass.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User CPU time | 2972.88 ms | 3371.06 ms | 13.39% |
| User cycles | 14,942,083,444 | 17,004,466,127 | 13.80% |
| User instructions | 32,092,245,788 | 35,526,155,495 | 10.70% |

Baseline measured CPU spans 2969.18 to 3047.74 ms; observer CPU spans 3355.18 to
3372.47 ms. Every pair exceeds the gate. Delete the flat table and private
installation feature; restore the previously qualified map. Fewer instructions
than another rejected candidate cannot qualify execution-time cost, and safe
correctness alone does not warrant retaining a more complex index. Ordinary
observation and memory-query activation remain closed.

## Traced tuple caller simplification

Live debugger captures, gated after ordinary token sends begin, reach cold
holder admission, tuple settlement scratch and transient-pin root mapping.
These spaced captures identify repeated callers, not their relative dominance.
The committed correction avoids cold holder admission for fitting tuples and
retains contiguous transient-root bounds instead of an allocated ordinal array.
Existing pinned-OTP tuple alias oracles and affected production lints pass.

A matched release pair includes the current exact connection-source cleanup.
The same selected header-free provider, backend, affinity, scheduler count,
fixture, input and warm-pair protocol apply. Every result remains `1562`.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User task-clock | 2875.57 ms | 3214.70 ms | 11.79% |
| User cycles | 14,491,107,886 | 16,212,391,008 | 11.88% |
| User instructions | 31,682,839,785 | 35,044,361,112 | 10.61% |

The correction does not qualify whole-provider CPU cost. Delete the private
installation feature and keep ordinary observation and memory-query activation
closed. Do not infer an isolated tuple speed gain from earlier executables
containing other source differences. Further changes need actual remaining
caller attribution, rather than another index layout or a larger packet.

## Combined publication allocation reductions

The next frozen source additionally reserves import descriptor maps only when
their families occur and retains data-construction argument prefixes by count.
Existing descriptor-family rollback laws and real-BEAM construction oracles
pass. The same matched release protocol and selected provider apply; every
execution returns `1562`. Raw evidence remains outside Git.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User task-clock | 2852.54 ms | 3186.32 ms | 11.70% |
| User cycles | 14,365,706,482 | 16,053,662,315 | 11.75% |
| User instructions | 31,595,711,213 | 34,816,948,421 | 10.20% |

Every measured pair exceeds the unchanged five percent CPU gate. Delete the
private installation feature and keep memory activation closed. Stop this
series of small caller and index changes: it establishes no qualified provider
installation. Completing activation needs a source-backed architectural
reduction of allocation observation work or a fresh governing observer design,
alongside complete asynchronous context coverage. Neither smaller instruction
counts nor certification alone closes the CPU blocker.

## Complete receiver Fragment import cut

Ordinary single-source mailbox delivery now uses the existing checked
nonmoving append transaction for fitting tuple and cons graphs. The regression
fails before the cut and passes afterward; affected ownership, literal,
refusal and GC-root laws pass. The same matched release protocol measures
this complete receiver boundary, including the original asynchronous context
corrections. Every execution returns `1562`.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User task-clock | 2720.69 ms | 3035.26 ms | 11.56% |
| User cycles | 13,667,785,186 | 15,291,941,426 | 11.88% |
| User instructions | 28,338,710,564 | 31,600,275,511 | 11.51% |

Every measured pair still exceeds the CPU gate. Delete the private feature;
retain the qualified receiver transaction without claiming that it qualifies
the observer. End caller and index experiments here. Exact observation cost
remains unresolved, and no source-backed faster allocator-origin mechanism is
qualified. Memory support and ordinary observer installation stay closed.

## Provider-owned graph-control buffers

The qualified original-origin handle seam now carries private Fragment graph
planning vectors, lookup maps and boxed control fields through their complete
producer and consumer. Nested payloads, semantic map schedules and final
B5/root owners keep their existing routes. Isolated allocator laws and pinned
strict-provenance Miri pass; all affected term and GC tests pass.

The same committed-source matched release comparison uses the selected
provider around jemalloc, the existing fixture, CPU affinity, scheduler count
and warm-pair protocol. The actual global-instance probe publishes the handle
route before VM construction without certifying memory queries. Every result
is `1562`; raw output and binaries remain outside Git.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User task-clock | 2723.00 ms | 2999.20 ms | 10.14% |
| User cycles | 13,692,951,266 | 15,129,350,208 | 10.49% |
| User instructions | 28,641,154,690 | 31,543,699,946 | 10.13% |

Each measured pair still exceeds the five percent gate. Baseline execution
time is essentially unchanged from the preceding receiver cut, so this result
does not manufacture an acceptance by slowing the comparison class. Delete
the private installation feature. The handle seam and safe graph-control
custody do not qualify ordinary installation; memory support remains closed.
Further integration needs a complete remaining control-buffer boundary before
another comparison, rather than another isolated caller or index variant.

## Complete prepared-build control custody

The complete private builder, prepared plan, destination staging and tail
writer now retain provider-owned allocator handles. Imported payloads and
escaping B5/root owners preserve their existing custody. All affected term
and GC tests and strict production lints pass; independent review finds no
source-backed custody or refusal defect.

The same committed-source matched release protocol probes the actual global
provider around jemalloc before VM construction. Every execution returns
`1562`. Raw output and binaries remain outside Git.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User task-clock | 2793.02 ms | 3009.43 ms | 7.75% |
| User cycles | 14,032,319,426 | 15,150,469,277 | 7.97% |
| User instructions | 28,866,161,224 | 31,314,914,917 | 8.48% |

Each measured pair exceeds the unchanged five percent limit. The baseline
also increases relative to the preceding executable, so a smaller relative
overhead is not evidence of an isolated execution-time improvement. Delete
the private installation feature. Keep ordinary memory activation closed.
Further work needs evidence for a complete remaining ownership boundary,
rather than another caller or index variant or repeated qualification packet.

## Complete remaining graph-control custody

Canonical Fragment map discovery, retained map schedules, detach traversal
and B5 reachability controls now retain their original allocator through
construction, refresh, consumption and cancellation. Full graph validation,
including non-map roots, remains unchanged. Independent review, strict
affected lints and existing term and GC ownership tests pass.

The same committed-source matched release protocol returns `1562` on every
execution. Raw output and executables remain outside Git.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User task-clock | 2881.73 ms | 3050.77 ms | 5.87% |
| User cycles | 14,523,941,467 | 15,391,894,431 | 5.98% |
| User instructions | 29,307,173,718 | 30,960,908,284 | 5.64% |

Every measured pair exceeds the unchanged five percent bound. Baseline
execution is slower than before these control migrations; the smaller
relative overhead supplies no isolated execution-time improvement proof.
Delete the private installation feature and leave memory activation closed.
Do not chase the remaining fraction with another caller or index variant.
The separate ordinary CLI run-account construction gap remains a correctness
join to close before certification; fixing it cannot waive CPU qualification.

## Complete canonical Fragment payload custody

New canonical Fragment words, packed starts, sealed directories, roots,
literal-origin sidecars and manifests retain the qualified allocator through
sharing and final release. Imported standard buffers keep their original
backing. Existing fault, privacy and ownership laws, actual-provider import
and cross-thread retirement, strict affected lints and pinned provenance
Miri pass before measurement.

The unchanged matched release ring protocol returns `1562` throughout.
Raw output and executables remain outside Git.

| Metric | Baseline | Observer | Increase |
| --- | ---: | ---: | ---: |
| User task-clock | 2909.37 ms | 3017.24 ms | 3.71% |
| User cycles | 14,635,692,588 | 15,208,233,668 | 3.91% |
| User instructions | 29,332,940,094 | 30,767,555,704 | 4.89% |

Every measured task-time pair stays below the unchanged five percent bound.
The baseline is slightly slower than the preceding cut, while the observed
executable is slightly faster; this establishes the matched activation bound,
not an isolated attribution of execution-time gain. Remove the measurement
selector and install the same provider around the ordinary selected backend.
Certify only the original accounts supplied before CLI run and daemon
construction. Ordinary memory, Observer, integrated tests and final preflight
remain the acceptance requirements.
