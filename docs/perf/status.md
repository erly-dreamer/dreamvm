# Performance status

C1/C3 ownership acceptance and performance recovery are different results.
The runtime has a coherent ownership base, but no evidence establishes recovery
of the complete original benchmark basket or general same-pid Rust interop.
The [joint delivery plan](../plans/runtime-architecture-ceiling-removal.md)
requires both before shipping.

The [literal-origin import selection](runs/literal-origin-import-2026-10-22.md)
uses direct scans through 64 origins and binary search above that bound.
Owning Term measurements retain large-vector gains and explicitly accept
small-input costs, including confirmed medium independent CPU +1.446%.
This narrow result does not establish original application-row recovery or
universal noninferiority. Separate ordinary controls retain small positive point estimates with
confirmation intervals crossing zero; no blanket noninferiority is claimed.

## Published CPU standing against pre-C1/C3

The [October 22 refresh](runs/runtime-basket-refresh-2026-10-22.md) compares the published
ordinary release product with a reconstructed August 2 historical default,
including its retained counter lowering. That coherent pre-C1/C3 product is
the recovery reference. All seventeen measured commands still cost more CPU;
none has recovered against that historical CPU reference in this frozen
comparison. The performance arc is paused; later correctness checks and local
improvements do not refresh these rows or establish complete basket recovery.
Selected rows follow; the dated record contains all seventeen commands.

| Workload | CPU cost vs historical |
| --- | ---: |
| External call, 5M | 3.61x |
| Append call, 5M | 7.72x |
| Counters, authored 4 x 3M | 1.75x |
| ETF, 500 | 10.44x |
| Parser, authored 1 MiB x 200 | 4.95x |
| Ring, 1,000 x 750K | 4.38x |
| gen_server, 300K | 4.97x |
| Fibonacci, 37 | 1.50x |
| Mutual recursion, authored 40 | 1.06x |
| Tail chain, authored 100M | 1.20x |
| External call, authored 100M | 3.25x |
| Append call, authored 200M | 13.60x |

Cost is current divided by historical; lower is better. The historical binary
is rebuilt from recorded source and its original toolchain, not the original
August executable. Both products run on the same host and frozen inputs.
Whole-child CPU includes startup and shutdown. The dated record retains
hardware instructions, peak RSS, noise controls, output checks and the
larger mutual-recursion confirmation. This refresh covers its frozen published source. Later literal-origin,
iterator and receive-control changes are outside this frozen comparison and
do not change these historical-relative rows. It does not measure the complete
subsystem, application, startup, density or scaling basket.

Against a separate October 20 intermediate product, ETF uses 84.65% less CPU,
parser 61.66% less, and the long gen_server command 75.34% less. Those are
recent progress measures. The historical-relative costs above determine
recovery standing; gains from separate campaigns cannot be added together.

## Qualified campaigns and prototype evidence

The selected [incremental map iterator](runs/map-next-union-2026-10-22.md)
uses 15.506% to 58.501% less child CPU on its targeted owning Jemalloc
commands. Full enumeration retains its snapshot producer. Independent control
confirmations cost +0.395% ordered, +0.629% keys/values and +0.642% physically
Flat CPU; those small costs are accepted. The 32-entry interval includes zero.
This closes the measured iterator finding, not original-basket recovery or
memory qualification.

The selected [construction and subtraction root-order cuts](runs/root-order-consumers-2026-10-22.md)
use 10.637% and 82.279% less whole-CLI CPU on their nested-key commands,
with 12.183% and 85.969% fewer instructions. Independent short-control
confirmations remain consistent with neutral CPU. The unchanged reduction
corpus produced identical baseline/candidate rows at that frozen source,
including a then-existing `re_split` allowance failure. The later required
regex checks pass for both backends. These construction/subtraction results
establish neither original-benchmark recovery nor memory savings; iterator
qualification has its own selected result above.

The selected [bounded integer machine-child capability](runs/native-machine-child-default-2026-10-22.md)
uses 23.829% less whole-CLI CPU and 30.433% fewer instructions on the
cross-module command. Confirmed Fibonacci and nested-call controls cost
1.383% and 2.998% more CPU. This explicit capability tradeoff is accepted;
broader S4, native lifecycle qualification and original-basket recovery remain
open. The earlier [broad tagged transport](runs/native-machine-child-transport-2026-10-22.md)
is rejected; its source and measurements do not describe the selected product.

The selected [printer root-order cut](runs/printer-root-order-2026-10-21.md)
uses 5.190% less whole-CLI CPU on the deep-key command. The stable-output
control costs +1.143% initially and +1.136% in independent confirmation; that
small regression is accepted for the simpler canonical comparison boundary.
No whole-runtime or memory-saving claim is made. Iterator qualification has its
own selected result above.

The [bounded Hybrid schedule merge](runs/hybrid-schedule-merge-2026-10-21.md)
is rejected against its frozen System/global optimized-libtest baseline.
Every initial component command costs more CPU; separate confirmations retain
+2.468% to +20.518% costs. The candidate adds index scratch and changes metadata
allocation geometry, with overlapping RSS ranges and no memory-saving claim.
That rejected schedule does not qualify iterator ordering. The separate
selected iterator result above owns that evidence. This is no ordinary CLI,
printer, Jemalloc or whole-runtime result.

The [retained ETF input candidate](runs/retained-etf-decode-input-2026-10-21.md)
is rejected against the frozen ordinary CLI baseline: confirmed 32 KiB and
container commands cost +0.436% and +1.579% CPU. The temporary implementation
is removed. Broader S5 decode costs remain live; this is no whole-runtime result.

The selected [snapshot Association tail](runs/snapshot-association-tail-2026-10-21.md)
uses 38.345% to 89.827% less whole-child CPU on eligible native Store-backed
commands. The confirmed compound/33 merge fallback costs +0.463% CPU; that
small cost is accepted for the large eligible gains and unified checked writer.
Ordinary imports normalize to overlays, so these are not all-map-producer or
whole-runtime gains. No allocation or peak-memory saving is measured.

The [generic owned-input grouping indexes](runs/owned-input-grouping-2026-10-21.md)
are rejected. Large component commands improve, but confirmed shared, mixed
and small controls cost more CPU after the final geometry revision. Existing
linear grouping remains selected; this establishes no whole-runtime result.

The selected [map-key census stamps](runs/map-census-stamps-2026-10-21.md)
use 42.915% to 45.975% less scheduled task CPU on the final observed Jemalloc
host-thread 1,024-map construction commands. Singleton CPU costs +2.347% and
+4.562%; System-backed synchronous 32-map/deep/shared commands cost +5.282% to
+6.751%. Each builder and partial transfer grows by 24 bytes; keyed builders
retain a 96-byte owner and larger mark capacities. These costs are accepted
for repeated-map construction. Empty maps allocate no census scratch. Evidence
does not establish scheduler or whole-runtime recovery or total peak savings.

The selected [inline map match metadata](runs/inline-map-match-2026-10-21.md)
uses 3.776% less scheduled task CPU on the final repeated wide-match consumer.
The single-key control remains within noise. Each interpreter Task grows by
560 bytes (1.420%); allocated lexical and hybrid workspaces also grow. This
cost is accepted for the measured gain and simpler one-value metadata. Evidence
covers the fixed GetMapElements commands and actual compiled type sizes.

The selected [literal-origin sealing](runs/literal-origin-sealing-2026-10-21.md)
uses about 81% less child CPU and 74% fewer instructions on the confirmed
large unrelated/late commands. A single actual traced node keeps the original
scan; larger indexed traces add one allocation. Tiny-hit CPU costs +3.740%,
small-copy +1.479% and small-early +1.756%; these small costs are accepted
explicitly. The universal-index precursor is rejected. These are owning Term
libtests with no whole-runtime, heap-footprint or input-frequency claim.

The selected [receiver forest totals](runs/fragment-forest-totals-2026-10-21.md)
use 14.797% less child CPU and 14.467% fewer instructions on the measured
1,024-role independent-backing command. The workspace adds 16 inline bytes;
short shared-backing CPU controls remain noisy. This qualifies local Term
accounting, without blanket noninferiority, S5 or whole-runtime recovery claims.

The selected [safe RegionSet physical owner](runs/safe-region-owner-2026-10-21.md)
removes the raw kernel and uses 2.837% to 5.053% less child CPU on the measured
ordinary CLI fixed work. Float-heavy receivers cost +9.727% median paired PSS
at 50K workers; that material whole-worker cost is accepted explicitly.
All A/B payload cells reach 100K under the retained guards, but retries prepare
host state and only one accepted pair per payload establishes viability.
This does not establish cold-host reliability, an unbiased 100K cost comparison,
preserving Minor, S5 completion or original-basket recovery.

The selected [bounded Fragment head memo](runs/fragment-head-memo-2026-10-21.md)
uses 2.0% to 6.3% less child CPU on the measured large independent-head
commands. One-head nested commands cost 0.55% to 0.81% more CPU, and promotion
at 65 flat heads costs 0.35% CPU and 1.41% instructions. Large independent
nested scratch grows by 135,184 requested bytes. The earlier all-Map form is
rejected. This is an owning Term libtest tradeoff, with no input-frequency,
whole-runtime recovery or memory-saving claim.

The [short-leaf policy experiment](runs/native-leaf-policy-2026-10-21.md)
is rejected: current-ABI callee handoff costs 53.94 times the child CPU and
34.10 times the instructions of the existing host scalar projection on the
unchanged five-million-call target. Ordinary nomination and projection remain
selected. This does not establish a machine-native link or close S4.

The selected [qualified Binary value preflight](runs/point-binary-validation-2026-10-21.md)
uses 22.5% to 91.6% less child CPU on the measured large-payload point-put and
Hybrid detach/import commands. The small scalar point control costs 4.1% more
CPU; small Hybrid controls cost about 0.5% to 0.6%. This accepts a private
validation tradeoff without whole-runtime recovery or memory-saving claims.

The [native parent-storage comparison](runs/native-parent-storage-2026-10-21.md)
measures another 2.081% less child CPU and 2.633% fewer instructions beyond
ready-callee admission on the recursive cross-module consumer. All seven
paired CPU samples improve. Quiet-refill and zero-capacity changes are
measured together. Ordinary external-call instructions increase 1.203%;
Fibonacci CPU remains within noise. This does not refresh historical recovery
or establish footprint savings.

The selected [collection lease census receipts](runs/collection-lease-census-2026-10-21.md)
reduce child CPU by 15.6% to 82.2% on the measured populated-map collection
preparations. A longer direct-only control shows no measured regression.
Separate allocation diagnostics reduce preparation calls while adding a bounded
116 requested bytes of receipt scratch on these inputs, retired before return.
This is owning-crate release libtest evidence, without whole-runtime recovery
or total transient peak-memory claims.

The [ready native call comparison](runs/native-ready-calls-2026-10-20.md)
uses 26.0% fewer instructions and 35.9% less child CPU on 5,000 alternating
recursive descents of depth 16, including startup and teardown. RSS ranges
overlap. The original tiny-leaf external-call control does not exercise this
admission path and costs 0.1% more instructions; its timing difference is not
attributed to the change. This qualifies the scoped ready driver, without
generated link cells, fenced codecs or historical basket recovery.

The [structural runtime batch](runs/structural-runtime-batch-2026-10-20.md)
uses 89.6% fewer instructions and 71.8% less child CPU on the same bounded
30,000-call gen_server input, including startup and teardown. Peak RSS rises
1.7%. This qualifies the combined frozen batch, without individual-change
attribution, original 300,000-call recovery or a full-basket claim. Later
retained external callers and fenced ETF encoding are absent from these
products.

The [claim-backed custody and Dispatcher-send batch](runs/custody-and-dispatcher-effects-2026-10-20.md)
uses 9.1% fewer instructions and 6.0% less child CPU on ring, and 1.9% fewer
instructions and 4.4% less CPU on gen_server. These matched ordinary CLI runs
include startup and teardown. They qualify the combined source batch, without
individual-change attribution, historical recovery or later monitor/demonitor
evidence. RSS ranges overlap.

The selected [resident binary reader](runs/resident-binary-reader-2026-10-20.md)
reduces component CPU by 74% to 87% for the measured signed/little-endian,
float and UTF-32 reads, and by 20% to 22% for UTF-8/16. Extended aligned
unsigned controls have flat CPU with 1.23% more instructions; the arbitrary-width
fallback costs 0.56% more CPU. This accepts a measured component tradeoff,
without establishing parser throughput or historical recovery.

The selected [scoped published-source consumers](runs/local-published-opener-2026-10-20.md)
avoid repeated unrelated cold-directory scans. Extended small-owner tests use
6% less child CPU for bounded map projection, 12% less for referenced byte size
and 3% less for writer detachment; gains increase with cold occupancy. The
unchanged control is flat within noise. These are direct-crate unit-test
measurements, with no socket-throughput, allocation or recovery claim.

The selected [shifted-byte binary copier](runs/binary-copy-shifted-2026-10-20.md)
uses 76% to 98% fewer instructions on unaligned direct copies and fitting,
growing and copy-on-write appends. Extended aligned controls show unchanged
instruction work and overlapping timing ranges. This is optimized direct-crate
unit-test evidence; the whole-runtime recovery basket remains unqualified.

The selected [child-request cleanup sender](runs/sched-child-request-lazy-sender-2026-10-15.md)
captures its owners only after the first dequeue. In the recorded comparison,
empty-drain CPU falls 34.466%/34.101% and cutoff CPU falls 55.976%/55.738%
for one/four sibling owners. Abandoned-request CPU rises 2.157%/2.021% and
cycles rise 1.970%/1.871%; that measured cost is accepted for the recurring
empty path. Accepted/compute CPU and all RSS ranges overlap. No application
throughput or memory improvement is established.

The selected [ETS match-binding scope](runs/sched-ets-binding-root-scope-2026-10-15.md)
skips a discarded root census while retaining its lexical owner guards. Match
workloads use 0.347–0.894% fewer instructions; CPU, cycle and RSS ranges overlap.
This supports the simpler boundary without establishing a speed or memory gain.
Four-owner controls use independent VMs and do not establish shared-VM scaling.

The selected [scheduler host-sender capture](runs/sched-host-op-capture-2026-10-15.md)
reduces ordinary empty-drive component CPU 75.880% with one owner and 64.927%
with four sibling owners. Compute and real-effect CPU ranges overlap; no
application-throughput improvement is established. The active scope grows
56 bytes and ordinary ELF sections grow 4128 bytes. First actual use adds one
directory Arc retain/release pair; process RSS ranges overlap.

The [current-runtime campaign](runs/c1-c3-current-runtime-2026-10-09.md) and
[broader campaign](runs/c1-c3-broader-runtime-2026-10-11.md) describe their frozen
ordinary and experimental products. Their early large regressions are not
current-tip ratios. Source changes since those captures need their own matched
evidence; passing ownership fixtures does not update a baseline.

The earlier imported recovery-spike evidence is the
[retained comparison](runs/c1-c3-recovery-spike-2026-10-14.md). Its complete
matched subset precedes the last metadata and native-entry-adapter changes.
Those changes have narrower paired results, not a refreshed release basket.
The spike is not integrated production or full lifecycle qualification.

| Retained workload | Spike CPU s | Historical default CPU s | Remaining ratio |
| --- | ---: | ---: | ---: |
| External calls, 5M | 0.18176 | 0.04214 | 4.31 |
| Identity append, 5M | 0.23081 | 0.02750 | 8.39 |
| ETF, 500 | 2.75794 | 0.71607 | 3.85 |
| Parser, retained 20-pass input | 1.49676 | 0.22340 | 6.70 |
| Ring, 1000 x 750K | 4.60499 | 0.88571 | 5.20 |
| Gen_server, 300K | 21.25814 | 2.92724 | 7.26 |
| Full counters, 4 x 3M | 0.98076 | 0.61677 | 1.59 |
| Fib 37 | 0.33538 | 0.13363 | 2.51 |

Whole-command CPU includes startup. All retained commands finish and stdout
agrees with both historical executables. None of these rows recovers the old
product. The dated record includes the full subset, instructions and
interpreter controls, input identity, local wins, and qualification limits.

## Integrated delivery screen

The [binary-operation comparison](runs/binary-operation-reuse-2026-10-15.md)
qualifies a local parser reduction from scanner, validated-lease and aligned
scalar reuse: median paired instructions fall 5.60 percent and task-clock
2.48 percent on the original 1 MiB x 200 input. ETF changes slightly;
gen_server has overlapping timing ranges and no established non-regression.
The source bundle is retained for its complete parser improvement, without
per-change attribution or historical recovery. A separate ETF profile directs
the next semantic-comparison and codec source audit.

The [atom-guard admission screen](runs/native-atom-guard-rejection-2026-10-15.md)
rejects and deletes an extension that admits atom assertions and terminal
Badmatch while preserving the per-call handoff. The complete 300K client
returns the right result on default, prior scoped and candidate scoped
products, but the one-round screen gives no reason to keep the extra work.
Qualified semantic controls and rejected source remain in history. Scoped
default activation remains rejected; no small-gain or regression-size claim
is made from this screen.

The [expanded CPU screen](runs/runtime-expanded-basket-2026-10-15.md) refreshes
the retained basket and restores full authored parser, mutual-recursion,
tail-call, external-call and append inputs. All outputs agree across current,
historical default/interpreter and pinned OTP, but every row still misses
historical default performance in this single round. Full parser takes
13.53980 perf task-clock seconds versus 2.05602 historically; gen_server 300K
takes 20.75270 versus 2.93649. Separate current profiles guide binary-scanner
and common runtime source inspection without assigning isolated costs to
generic helper symbols. Wider subsystem and application rows remain open.

The [integrated population observation](runs/native-owner-service-integrated-population-2026-10-15.md)
completes the original 10,000- and 100,000-process inputs in both Rust-only and
mixed mode inside the unchanged bound. Every run reaches zero occupied heap
words and empty receiving, then exact capture retirement, one remaining live
process and drained shutdown. Receiving RSS is 96,436 and 654,500 KiB for Rust,
and 155,776 and 1,203,568 KiB for mixed populations. RSS remains far above
baseline after logical reclamation. Phase intervals include per-process
introspection and do not establish raw admission or scheduler throughput.
Physical shrink, other homes and population states remain unqualified.

The [relationship-trace readiness comparison](runs/sched-relationship-trace-read-2026-10-15.md)
selects an in-place read with the original lease validation. Ordinary-source
successful query rows use 44.1–53.4% less child CPU; the exhausted-generation
error control costs 3.5% more. Static sections grow by 24,528 bytes. Peak RSS
medians vary by −0.8% to +1.3%, including one disjoint parked-row range with a
280 KiB median increase. These component results establish neither application
throughput nor a memory saving; the report includes the error and footprint costs.

The [scheduler finalizer guard comparison](runs/sched-resource-finalizer-production-2026-10-15.md)
selects the existing pending flag before empty bounded drains. Ordinary-source
replays reduce empty helper CPU about 94–99% and complete idle-entry CPU about
0.6–2.9%. Populated timings remain mixed; compute has no attributable gain.
The measured component RSS increase of 18.6–32.5% is explicitly accepted:
paired smaps attributes roughly 8.6 MiB to executable-file pages, with anonymous
memory within 4 KiB. Heap diagnostics establish no allocation saving. This
qualifies a narrow CPU/footprint trade, not application throughput, memory
improvement or historical recovery.

The [native owner-service population observation](runs/native-owner-service-population-2026-10-15.md)
completes the original Rust-only 10,000-process receiving, capture retirement,
live-VM reclamation and drained shutdown inside the unchanged bound. Admission
still takes approximately 47 seconds, and RSS remains near its receiving level
after logical reclamation. The 100,000-process attempt reaches only baseline
before its bound and becomes load-contended after workers resume. Density,
physical backing return, mixed population and scaling are unqualified by that
earlier record. The later observation adds population completion at both
inputs; scheduler throughput remains unqualified.

The [retained native gen_server comparison](runs/native-retained-gen-server-2026-10-15.md)
rejects default activation of scoped term-control execution on its frozen
source. All thirty original 300,000-call runs return the expected result, but
enabling the feature increases median child CPU by 19.48 percent and user
instructions by 13.43 percent, with disjoint ranges and overlapping A/A noise.
Peak RSS ranges overlap. Functional native returns and natural heap suspension
are qualified separately; this comparison does not establish historical
recovery or measure the later event-driven native service cut.

The [earlier integration screen](runs/caller-native-basket-screen-2026-10-15.md)
refreshes the retained subset with frozen current and historical executables.
All outputs agree, but every row still misses historical default performance.
It is one round without noise qualification, so it prioritizes work rather
than certifying recovery or small gains. ETF roundtrip takes 13.55 scheduled
task-clock seconds versus 0.71 historically on that source. Its current
profile directs further semantic and encoding work without assigning an
isolated cost to generic helper names. The checked-multiplication extension
and native refusal repair follow that capture and are not measured there.

The [earlier delivery screen](runs/runtime-delivery-screen-2026-10-14.md)
precedes the upstream performance rebase. It and the spike table above remain
evidence for their own frozen sources, rather than current-tip ratios.

The later [Fibonacci attribution and CLI follow-up](runs/native-fib-attribution-2026-10-14.md)
use separate frozen products after that rebase. The prepared scheduler run
accounts for nearly all logical debit in native execution. A single ordinary
CLI screen records 414.95 ms of scheduled task-clock on the retained input,
without reproducing the earlier seven-second screen. Neither observation
refreshes the complete basket or establishes historical recovery.

The subsequent [paired comparison](runs/rooted-semantic-slices-2026-10-14.md)
selects bounded source-pair lending. On the unchanged ETF roundtrip, perf
task-clock falls 14.55 percent and instructions 10.66 percent beyond A/A noise;
peak RSS ranges overlap. The selected production path removes the private
feature and obsolete probing. This is an attributed local improvement, not
historical recovery or a refresh of the other rows.

The later [ETF string-projection comparison](runs/etf-list-string-projection-2026-10-15.md)
removes disproved per-head classification with 0.50 percent fewer user-mode
instructions; CPU and RSS ranges overlap. The
[current-loan stamp comparison](runs/lexical-semantic-local-stamp-2026-10-15.md)
measures 1.13 percent less child CPU and 0.26 percent fewer instructions with
disjoint A/B ranges and overlapping A/A controls. RSS still overlaps. These
same-source comparisons qualify their own narrow changes. Their ratios cannot
be combined with earlier captures or substituted for historical recovery.

The [rooted semantic comparison](runs/rooted-semantic-slices-2026-10-14.md)
also measures Async and Thread same-pid apply inside the original
Rust process: warm MFA means are about 23 to 26 microseconds, and queued send
plus selective receive about 70 microseconds. These timings exclude VM startup
and process creation. First calls, confidence intervals, and raw samples are
recorded separately; mixed-load latency, other homes, cancellation, footprint,
and scaling remain open.

The later [native-host signal comparison](runs/native-host-signal-selection-2026-10-15.md)
measures complete four-call batches through Async, Thread, Fiber and typed
services with one and four configured schedulers. Every control/candidate
range overlaps; no gain or busy-host nonregression is qualified. Actual caller
and sibling placement is reported separately from configuration. The 10K
Rust-only population reaches empty receiving, but the unchanged controller
bound expires before live-VM reclamation. Final retirement, shutdown, 100K
behavior and complete resource scaling remain open.

## Application compiler workload

The latest adapter control is about 28.27 CPU seconds for rebuild and 2.53 for
no-op, with effectively unchanged physical work against its parent. An earlier
controlled historical screen records 3.821 and 0.528 seconds. These are not a
new interleaved old/current pair. Artifact-set and no-op preservation checks
pass; differing BEAM hashes do not establish byte-identical compiler output.
Compiler recovery remains open.

## What the evidence establishes

The [recovery lessons](c1-c3-recovery-lessons.md) distinguish concrete
mechanisms from hypotheses:

- missing native coverage explains some call and numeric cost, but losses
  against the historical interpreter persist in message, ETF, and parser work;
- current minor collection recopies old storage, unlike the historical
  collector, while both promote all young survivors;
- construction can replace existing storage for capacities other than young
  words; complete miss attribution precedes a layout choice;
- avoiding shared prepared-atom ownership traffic gives a large S4 counter CPU
  gain with nearly flat instructions;
- wrapper removal and scoped reuse give useful gains, with broader tradeoffs;
  and
- general native reentry, semantic operation work, and compiler construction
  remain costs, not problems proved solved by another small fast path.

No claim proves that B5 cannot be competitive or that separate allocations are
necessary. No claim proves that polishing the current interfaces will close
all gaps. The [operation-cost design](../design/runtime-operation-costs.md)
sets the next consumer questions.

## Original benchmark and shipping obligations

The [preserved baseline summary](runs/pre-c1-c3-baseline-summary.md) and
[full baseline](runs/v0.8-full-baseline-2026-08-02.md) retain original CPU,
subsystem, message, macro, memory, startup, distribution, interop, and scaling
rows. Exact historical source and toolchain are selected from the dated
records; the reconstructed pre-cut product is an additional matched control.
Do not apply retired movement profiles or old JIT policy explanations to the
current runtime without new evidence.

Full-size original socket/TLS, compression, timer, application, compiler,
distribution, and scaling obligations still need current matched results.
The subset above does not close them. Same-pid calls, native-home receive,
first/warm transitions, nested calls, cancellation, and mixed-load latency
also need measured complete consumers.

Each original metric recovers against its own DREAM reference. Pinned OTP is
reported separately; a slower OTP row cannot hide loss of a previous DREAM win.
Report startup, CPU, latency, throughput, and footprint distinctly. Missing or
unfinished evidence remains open rather than being averaged away.

## Update this page

Keep this page short: current standing, evidence boundary, and open product
obligations. Dated runs own source, command, samples, and rejected experiments.
Source history owns prototype chronology. Use the
[performance plan](../plans/otp-performance-gap-closure.md) to choose and qualify
changes; do not grow another diary of every layout or helper experiment here.
