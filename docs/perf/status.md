# Performance status

Performance recovery remains incomplete until every original row meets its
recorded metric on the retained workload and input. Ownership correctness and
component improvements do not establish recovery. The coherent August 2
product, including retained counter lowering, is the reference; do not select
per-row minima from incompatible products. The
[historical baseline](runs/pre-c1-c3-baseline-summary.md) preserves its workloads
and settings. Current pinned OTP separately owns semantic correctness.

## Latest focused comparison

The [rootless process-BIF comparison](runs/selected-send-copy-2026-10-28.md#rootless-process-bif-results)
lowers original gen_server whole-child CPU by 11.037% and instructions by
5.807% against its selected-send parent, with disjoint ranges and all five
paired CPU observations improving. Ring CPU ranges overlap in both the first
screen and a larger repeat; no CPU change is qualified. Ring instructions
increase about 0.028% in the repeat.

A fresh historical gen_server comparison still costs 4.749x CPU and 3.720x
instructions against the coherent reconstruction. Those are whole-child costs,
not original startup-subtracted metrics. Other historical and native rows
have not been refreshed for this later product. Command peak RSS rises; its
cause and population density remain unqualified.

The rootless result and monitor-origin cut passes affected interpreter and
scheduler tests, strict lint and independent reviews. Its simplified gen-call
law records about 2.08 dispatcher entries, 0.06 operand settlements and 60.6
allocations. Recurring process-BIF and selected-send stops are removed in that
control; the allocation target is 52. These are optimized-test diagnostics.
Compact leaf construction and full S3 acceptance remain open.

## Earlier selected-send comparison

The [selected-send comparison](runs/selected-send-copy-2026-10-28.md) measures
the copy-accounting and ordering cut against the borrowed-context parent.
Independent repeats confirm higher whole-child CPU: ring +2.753% and gen_server
+3.055%, with disjoint ranges. Instructions increase about 0.71% and 0.48%.
Command peak RSS rises by about 20 MiB. A held-startup probe attributes most of
that difference to executable file-backed residency; it does not establish
per-process heap growth or a cause in message storage.

This earlier native comparison also finds separated, slower raw and typed
service rows and Fiber control. Other native ranges overlap; no native gain
is qualified. Its historical CPU comparison costs 4.043x for ring and 5.362x
for gen_server against the reconstruction. The dated report preserves each
product and method; full transaction, density, scaling and original-metric
recovery remain required.

## Earlier focused comparisons

The [borrowed dispatcher context comparison](runs/runtime-cost-refresh-2026-10-27.md#focused-borrowed-dispatcher-context)
measures a later product than the complete screen below. Ring uses 3.240% less
whole-child CPU than its matched parent, with disjoint ranges and all paired
observations improving. gen_server and external-call CPU ranges overlap, so
their median changes do not qualify gains. Instruction ranges are disjoint in
the improving direction for all three. No historical comparison was measured
for this candidate; command peak RSS is not density.

The preceding [joined ETF list comparison](runs/runtime-cost-refresh-2026-10-27.md#focused-etf-list-traversal)
and [ETF frame admission comparison](runs/runtime-cost-refresh-2026-10-27.md#focused-etf-frame-admission)
qualify their own frozen products. Their focused gains and historical ETF
comparisons do not refresh the complete basket. The joined-list product's
direct historical ETF comparison costs 6.307x CPU; that row has not been
remeasured on the context product.

The preceding [Young-only collection control](runs/young-only-collection-2026-10-27.md)
compares the published collector with its preceding ordinary release. For 256
confirmed Minor requests with fixed 32-cell temporary batches, whole-child CPU
falls 14.72%, 70.36% and 87.27% at 1,024, 32,768 and 262,144 retained Old
list cells. In a separate matched comparison, removing redundant vacant-tail
validation reduces CPU by a further 12.24%, 14.18% and 36.54% against that
collector. Setup CPU ranges overlap in both campaigns. Remaining work grows
with the retained list; Young capacity, initialization and per-round overhead
need further attribution. These are whole-child controls, not isolated GC
latency or proof of Old-size independence. The latest historical CPU basket
remains above its reference; recovery is not established.

The preceding [cold detach storage comparison](runs/cold-detach-operation-core-2026-10-27.md)
found lower whole-child CPU for ring, gen_server, external call and ETF against
its own parent, and lower native batch time on its maintained controls. Its
matched historical controls still exceed the pre-C1/C3 CPU reference: ring
4.09x, gen_server 5.15x, ETF 8.73x, external call 2.47x, long append 1.71x
and short append 5.91x. These describe that older frozen product, not the new
collector. Command peak RSS is not parked-process density.

The selected-send consumers and workspace repairs pass the integrated gate,
focused checks and independent reviews. Workspace sweeps have run on the joined
source; their failures pass focused reruns, including the final two controls
under the workspace feature composition. A final green full sweep and
ordinary-release measurement remain required, including final DREAM and erly
preflights.

## Latest complete CPU screen

The [October 27 refresh](runs/runtime-cost-refresh-2026-10-27.md) compares the
published vacant-tail deletion product with the reconstructed pre-C1/C3 product.
All seventeen retained CPU commands cost more than the historical product. Each
uses seven A/A pairs and seven alternating A/B pairs, complete pinned-OTP output
agreement and full counter coverage. Every historical/current CPU range is
disjoint, with higher current cost.

| Selected workload | CPU cost vs historical |
| --- | ---: |
| Ring, 1,000 x 750K | 4.117x |
| gen_server, 300K | 5.347x |
| Append, 200M with `[0]` | 1.691x |
| External call, 100M | 2.447x |
| ETF roundtrip, 500 | 7.829x |
| Mutual recursion, 40 | 1.212x |

Cost is current divided by historical; lower is better. No measured command
reaches historical CPU parity. The dated report contains all seventeen rows,
frozen product and input identities, and the method.

The historical executable is a source/build-class reconstruction, not the
original August executable. Whole-child CPU includes startup and shutdown;
user hardware counters include the common wrapper and child. Neither is the
original startup-subtracted metric. Pinned OTP supplies the complete correctness
answer here, not a timed performance leg. Command peak RSS is not density.

## Attributed work

An earlier ordinary-release gen_server profile identified unconditional
stack probing in owner-transfer service, before it tests for actual custody.
Source and debug-layout inspection also find large repeated detach state in
inactive operation holders and terminal cleanup. The reviewed and measured ownership cut
admits shared operation storage once and preserves typed transfer and
post-lease cancellation. A private service leaf keeps its large frame behind
the actual migration-home check. Preserve quiet online acknowledgements, halt, refusal, panic containment
and actual migration behavior in further changes.

The [earlier append forwarding](runs/reader-bound-forwarding-2026-10-24.md)
and [native-child](runs/native-child-body-2026-10-25.md) improvements qualify
their frozen products. Their numbers do not describe the newer ownership
batch, cancel its regressions, or establish recovery.

## Remaining coverage

The numerical refresh covers seventeen fixed CPU commands only. Original
startup-subtracted counters, wall inputs, socket/TLS, compression, timers,
compiler, distribution, startup, memory-density and scaling workloads still
need matched current qualification on their original metrics. CPU, latency,
throughput, startup and footprint remain separate observations.

Compiler artifact-set and no-op controls pass, but compiler recovery remains
open. Same-pid Rust calls and native-home receive still need complete first/warm,
nested-call, cancellation, mixed-load, footprint and scaling measurements.
The Rust/mixed 10K and 100K population observation completes its functional
lifecycle, while RSS remains elevated after logical reclamation. It establishes
neither physical shrink nor scheduler throughput.

The [recovery lessons](c1-c3-recovery-lessons.md),
[performance plan](../plans/otp-performance-gap-closure.md) and
[runtime operation design](../design/runtime-operation-costs.md) own the next
work. Young-only collection and semantic GC accounting are integrated; their
current ordinary-release performance qualification remains open. Exact semantic
copy debit, broad native execution, density, scaling and final green preflights
remain unfinished. Focused correctness repairs and a passing publication gate
do not close that acceptance.
