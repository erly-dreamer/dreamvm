# Performance status

Performance recovery remains incomplete until every original row meets its
recorded metric on the retained workload and input. Ownership correctness, local
component improvements, and beating a slower OTP row do not establish that
recovery. The [historical baseline](runs/pre-c1-c3-baseline-summary.md) preserves
original measurements and source/build settings. The coherent August 2 product,
including retained counter lowering, is the recovery reference; do not select
per-row minima from incompatible products. Current pinned OTP separately owns
semantic correctness and provides the contemporary performance comparator.

The measurements below qualify their frozen sources. They do not measure the
newer unpublished map/literal integration candidate. Its test-profile reader
timings are correctness/performance diagnostics, not an ordinary-release refresh.

## Latest focused comparison

The [bound native-child comparison](runs/native-child-body-2026-10-25.md)
measures the original external-call workload on the selected ordinary release.
It uses 24.3% less child CPU and 31.0% fewer instructions than its published
parent, while still costing 2.42x the pre-C1/C3 reconstruction's CPU and 1.73x
its instructions. Append and ring controls are near flat. A gen_server CPU
increase repeats at +1.69% and +1.41% with unchanged instructions and low
sibling activity; that regression still needs attribution. This is a focused
native-call improvement with an explicit control tradeoff, not full recovery.

## Append recovery reference

The [reader-bound forwarding comparison](runs/reader-bound-forwarding-2026-10-24.md)
measures the selected ordinary release on the original append workloads.
Against its published parent, 5M append uses 61.6% less child CPU and 70.4%
fewer instructions; 200M uses 88.2% less CPU and 83.4% fewer instructions.
The final frozen build's external-call control is near flat across fourteen
paired samples. These are focused product results,
not a refreshed complete basket or general BIF improvement.

| Original append workload | CPU cost vs historical | Instruction cost vs historical |
| --- | ---: | ---: |
| 5M, `[0]` | 3.14x | 2.40x |
| 200M, `[0]` | 1.55x | 1.50x |

Both rows still exceed the pre-C1/C3 reconstruction. Whole-command peak RSS
remains about 149 to 150 MiB versus about 85 MiB; this is not density recovery.
The dated report binds the frozen source, executable, inputs and method.

## Latest complete CPU basket

The [October 24 refresh](runs/runtime-cost-refresh-2026-10-24.md) measures the
complete seventeen-command CPU basket on the published ordinary release,
including BIF facts and tuple reads, physical Old-preserving Minor collection,
owned decoding, retained logical allowance and canonical checkpoint repairs.
All seventeen commands on that frozen source cost more CPU than the
reconstructed coherent August 2 default. The focused comparisons above
supersede its append and external-call rows for their later selected sources. No measured row
has recovered on its historical CPU metric.

| Selected workload | CPU cost vs historical |
| --- | ---: |
| Ring, 1,000 x 750K | 4.71x |
| gen_server, 300K | 5.21x |
| ETF roundtrip, 500 | 8.05x |

Cost is candidate divided by historical; lower is better. The dated report
contains all seventeen rows and binds DREAM, erly, toolchains, embedded
runtimes, features, executable hashes, inputs and counter scopes. Both products
use the same frozen inputs and complete pinned-OTP output checks. The
historical side is a source/build-class reconstruction, not the original August
executable. Whole-child CPU includes startup and shutdown; hardware
instructions and whole-command RSS have their own scopes and do not establish
throughput or density recovery.

A separate matched comparison with the October 23 product finds long append
uses 2.87% less CPU and 5.10% fewer instructions; ring CPU is near flat.
Independent campaigns find gen_server CPU +1.58% and +4.07%, with overlapping
CPU ranges but a stable +2.46% instruction increase. Short append CPU increases
+2.28% and +2.51% despite 2.59% fewer instructions. ETF CPU increases +1.86%
and +1.68%, with disjoint CPU ranges despite approximately 2% fewer
instructions. These are separate campaign estimates. The regressions need
attribution and further work; local gains do not add into a recovery claim or
justify hiding a slower row.

## Remaining coverage

The numerical refresh above covers seventeen CPU commands on its frozen
source. Original socket/TLS, compression, timer, application compiler,
distribution, startup, memory-density and scaling workloads still need matched current measurements.
Report CPU, latency, throughput, startup and footprint separately, with the
original inputs and complete output checks. Missing evidence stays open.

Compiler artifact-set and no-op checks pass, but compiler recovery remains
open. Earlier compiler captures are not a matched comparison with this product.

Same-pid Rust calls and native-home receive also need complete first/warm,
nested-call, cancellation, mixed-load, footprint and scaling measurements.
The integrated Rust/mixed 10K and 100K population observation completes its
functional lifecycle, but RSS remains elevated after logical reclamation.
That observation establishes neither physical shrink nor scheduler throughput.

The [recovery lessons](c1-c3-recovery-lessons.md) retain current causes and
constraints. The [performance plan](../plans/otp-performance-gap-closure.md)
and [runtime operation design](../design/runtime-operation-costs.md) own the
next work. Selected component outcomes belong beside their mechanism or dated
comparison; they do not update these numerical standing claims without a new
matched basket.
