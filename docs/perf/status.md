# Performance status

Performance recovery remains incomplete until every original row meets its
recorded metric on the retained workload and input. Ownership correctness and
component improvements do not establish recovery. The coherent August 2
product, including retained counter lowering, is the reference; do not select
per-row minima from incompatible products. The
[historical baseline](runs/pre-c1-c3-baseline-summary.md) preserves its workloads
and settings. Current pinned OTP separately owns semantic correctness.

The latest measured, unpromoted [scoped native transaction candidate](runs/scoped-transaction-2026-10-28.md#matched-source-coverage-comparison-2026-10-29)
costs 1.385x CPU and 1.571x instructions for ring, and 1.590x CPU and 1.660x
instructions for gen_server, against ordinary default builds of the same
source. Five pairs have separated ranges. Source controls exercise the real
reply reference guard and generated hot ring-loop arithmetic; useful coverage
does not make this native configuration faster. It remains default off. The
subsequent [adjacent projection experiment](runs/scoped-transaction-2026-10-28.md#adjacent-projection-experiment)
is rejected and removed: ordinary ring improves, but native gen_server slows
with separated ranges. The next candidate is the canonical-state native run,
replacing the generic per-frontier operation bridge. Earlier qualification and
rejected compact-boundary results remain in the report.
This experiment does not replace the selected-product standing below.

## Latest focused comparison

The [completed scheduler result comparison](runs/completed-slot-results-2026-10-28.md)
reduces whole-child CPU for ring, gen_server and ETF in all five pairs, with
separated ranges. ETF instructions increase slightly despite lower CPU.
Append and external-call CPU ranges overlap. Command RSS ranges overlap; the
unchanged parent has lower residency than in the preceding campaign, so the
earlier increase is not established as a fixed heap cost. This candidate passes
the integrated gate and focused checks, not a new workspace sweep or full
preflight. A direct historical whole-child comparison costs 4.048x for ring,
4.641x for gen_server and 6.127x for ETF against the reconstruction. Density
and original recovery remain open.

## Earlier empty-seat comparison

The [empty materialization seat comparison](runs/empty-materialization-2026-10-28.md)
checks the existing seat before moving its large value. Five-pair whole-child
CPU ranges improve without overlap for ETF and short append; ring, gen_server
and external-call ranges overlap. Command peak RSS rises by roughly 18-21 MiB;
a held-startup probe observes increased executable mapping residency without
establishing its cause or a heap attribution. Source reviews and focused
scheduler checks pass; the candidate has not repeated the full gate or
workspace sweep. Original recovery and population density remain open.

## Earlier retained-Young comparison

The retained-Young collector has completed private
geometry controls and an ordinary CLI fixed-work GC comparison. Large-Old
256-round CPU falls 12.84% with separated ranges. A fifteen-pair repeat of
the smaller rows has overlapping CPU ranges but consistent paired improvements
and separated lower instruction ranges; median CPU changes are descriptive.
The private dense-fresh control has overlapping CPU ranges, with eight of nine
pairs slower; its collection-clock ranges also overlap. The [dated report](runs/young-only-collection-2026-10-27.md#retained-young-backing)
separates test-build and whole-child results. An initial original-workload
screen has overlapping ring and gen_server CPU ranges. An ETF repeat confirms
lower separated CPU ranges, with all twelve pairs improving; short external
call separates in the initial screen. Direct historical whole-child CPU costs
are 4.185x for ring, 4.686x for gen_server and 6.286x for ETF against the
reconstruction. The integrated gate and workspace nextest pass; broader
qualification remains pending. No original recovery claim follows.

## Earlier scalar tuple-copy and cold ACCEPT comparison

The [scalar tuple-copy and cold ACCEPT comparison](runs/selected-send-copy-2026-10-28.md#scalar-tuple-copy-and-cold-accept-storage)
uses an initial five-pair screen and an independent seven-pair repeat for ring,
gen_server and ETF. Ring CPU improves in all twelve pairs, with overlapping
repeat ranges; instructions decrease about 2.44% with separated ranges in both.
Gen_server CPU ranges overlap while instructions decrease about 0.146%. ETF
CPU is slower in eleven of twelve pairs, with overlapping ranges; the repeated
median increase indicates a small cost without qualifying a precise percentage.
Short append and external-call CPU ranges overlap in the initial screen. These
are whole-child measurements and do not establish original recovery.
A direct historical comparison of this product costs 4.141x CPU for ring and
4.668x for gen_server against the reconstruction. Other historical rows and
the original startup-subtracted metrics are not refreshed.

## Earlier compact construction comparison

The [compact construction comparison](runs/selected-send-copy-2026-10-28.md#compact-result-construction)
reduces original gen_server instructions by 3.387% against the rootless
process-BIF product, confirmed by independent five-pair and seven-pair
campaigns with disjoint instruction ranges. CPU medians are 2.075% and 1.663%
lower; ten of twelve paired CPU observations improve, but ranges overlap.
This suggests a modest CPU benefit without qualifying a precise percentage.
Ring CPU ranges overlap in both campaigns; no ring CPU change is qualified.
Its instruction cost increases about 0.011%. Command RSS ranges overlap and
population density remains unqualified.

A direct historical comparison costs 4.499x CPU and 3.982x instructions for
ring, and 4.673x CPU and 3.594x instructions for gen_server. These are
whole-child costs against the coherent reconstruction, not original
startup-subtracted metrics. Other historical and native rows have not been
refreshed for this product.

The compact source is published, with strict owning lint, independent reviews,
affected semantic controls and the integrated gate passing. Its simplified
gen-call diagnostic reports about 42.1 allocations per round, and the law now
enforces the original ceiling of 52. These are optimized-test counts, separate
from release timing. Full S3 transaction and resource acceptance remain open.

The preceding [rootless process-BIF comparison](runs/selected-send-copy-2026-10-28.md#rootless-process-bif-results)
qualifies its own frozen product: gen_server CPU decreases 11.037% and
instructions 5.807% against its selected-send parent, with disjoint ranges.
Its ring CPU ranges overlap. These gains are not multiplied into a current
recovery claim; each product has its own direct comparison.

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

The published scalar tuple-copy and cold ACCEPT storage cuts pass independent
reviews, affected checks and the complete workspace sweep: 10,952 passed,
165 skipped, no failures. The integration gate's generated-lock failure is
resolved by actual application assemblies and a passing focused lock check;
its other stages pass. The transaction-law target enforces all original
allocation ceilings: ring 2.2 against 2.5, self-send 1.8 against 5, gen-call
42.1 against 52. These are optimized-test controls. The active classic ACCEPT
control has overlapping CPU ranges for one and 32 calls. At 100,000 empty parked BEAM workers, same-child marginal PSS falls
from 41.811 to 34.881 KiB per worker against the compact parent across three
paired campaigns. At 10,000 workers, retained-float and mixed-tuple PSS also
falls with disjoint ranges. Native, post-peak and historical density remain
open. Final DREAM/erly preflights, wider lifecycle qualification and original
recovery remain open.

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
current ordinary-release performance qualification remains open. Wider semantic
copy-debit qualification, broad native execution, density, scaling and final
green preflights remain unfinished. Focused correctness repairs and a passing
publication gate do not close that acceptance.
