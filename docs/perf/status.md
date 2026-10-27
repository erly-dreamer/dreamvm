# Performance status

Performance recovery remains incomplete until every original row meets its
recorded metric on the retained workload and input. Ownership correctness and
component improvements do not establish recovery. The coherent August 2
product, including retained counter lowering, is the reference; do not select
per-row minima from incompatible products. The
[historical baseline](runs/pre-c1-c3-baseline-summary.md) preserves its workloads
and settings. Current pinned OTP separately owns semantic correctness.

## Latest focused comparison

The [cold detach storage comparison](runs/cold-detach-operation-core-2026-10-27.md)
measures the reviewed operation-storage candidate on its ordinary release.
Against its published parent, ring uses 35.5% less whole-child CPU, gen_server
15.6% less, external call 13.4% less and ETF 4.9% less. Short append improves
4.3%; long append is effectively flat. The maintained native controls improve
2.0% for a small compound and 6.5% for a 64 KiB binary batch, each with eight
concurrent round trips. Their measured units and build class differ from CLI
CPU and from serial request latency.

Ring command peak RSS falls from about 393 to 204 MiB; the other command peaks
increase modestly. This is not a parked-process density result. Direct matched
historical controls still cost 4.09x CPU for ring, 5.15x for gen_server, 8.73x
for ETF, 2.47x for external call and 1.71x for long append. Short append costs
5.91x. None reaches the historical CPU reference.

Source reviews, required gate stages and focused ownership controls pass.
Workspace nextest finds one stale iterator fault-injection target; its repair
passes the focused map family and preserves terminal-failure and live-GC
controls. All other executed workspace tests pass. Local gains do not close full
original metrics or final release checks.

## Latest complete CPU screen

The [October 27 refresh](runs/runtime-cost-refresh-2026-10-27.md) measures the
published map/literal ownership, native progress, large-result export and map
enumeration batch before the newer cold-storage cut. Its ordinary release is a
different frozen product from the focused comparison above. All seventeen retained CPU
commands cost more than the reconstructed pre-C1/C3 product. Each command has
seven A/A pairs and seven alternating A/B pairs, complete pinned-OTP output
agreement and full counter coverage. Every historical/current CPU range is
disjoint, with higher current cost.

| Selected workload | CPU cost vs historical |
| --- | ---: |
| Ring, 1,000 x 750K | 6.65x |
| gen_server, 300K | 6.17x |
| Append, 200M with `[0]` | 1.70x |
| External call, 100M | 2.84x |
| ETF roundtrip, 500 | 9.23x |
| Mutual recursion, 40 | 1.22x |

Cost is current divided by historical; lower is better. No measured command
reaches historical CPU parity. The dated report contains all seventeen rows,
frozen product and input identities, method, ranges and the matched comparison
with the previous published product.

The historical executable is a source/build-class reconstruction, not the
original August executable. Whole-child CPU includes startup and shutdown;
user hardware counters include the common wrapper and child. Neither is the
original startup-subtracted metric. Pinned OTP supplies the complete correctness
answer here, not a timed performance leg. Command peak RSS is not density.

The matched previous-product controls also regress: ring CPU increases 40.1%,
gen_server 22.6%, ETF 19.0%, external call 15.9%, and long append 9.3%.
Short append increases 89.6%. All six have higher instructions and disjoint CPU
ranges; A/A drift stays within 0.34%. These regressions require attribution and
removal, alongside recovery against the historical reference.

## Attributed work

The published parent's ordinary-release gen_server profile identifies unconditional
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
